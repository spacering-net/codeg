//! Pi RPC events as contract items (DESIGN §2.3, §16.1, §16.9).
//!
//! [`Projector`] turns one process's frames into `item.*` events, with the
//! item IDs of `codeg_history::item_ids::pi` (the module docs there are the
//! rules; this follows them):
//!
//! | Pi frame | item |
//! |---|---|
//! | `message_start` `user` | `user_message`, whole, at Pi's start (never at `prompt`) |
//! | `message_update` `text_*` / `thinking_*` | `assistant_text` / `reasoning` per content block, opened by [`ids::streamed_part`], then `item.append_text` (UTF-8 byte offsets) |
//! | `message_update` `toolcall_*` | `tool_call`, arguments streamed on the `input` channel |
//! | `message_end` `assistant` | the final message reconciled with [`ids::assistant_parts`]: open parts it lacks are retracted, missing ones added; `stopReason:"error"` adds an `error` item |
//! | `agent_settled`, the next `user`, after a `stopReason:"length"` nothing followed | that message's `error` item: the output token limit cut the reply off ([`CutOff`]) |
//! | `tool_execution_*` | the tool call it names by `toolCallId` (output, status) |
//! | `toolResult` message | no item |
//! | `bashExecution` message / entry | one `bash` tool call |
//! | `compaction_*` | one `unmodelled` item, frame [`COMPACTION_FRAME`], as history has it (the divider every agent's compaction renders as) |
//! | text, thinking, a prompt or a note that is blank | no item, as in history |
//! | `entry_appended` `custom_message` (`display`) / `branch_summary` | a `notice` |
//!
//! `message_update` carries no `message` (1.5.1, 1.10.0): its deltas belong
//! to the message `message_start` opened, until its `message_end`.
//!
//! A tool call's `extra` holds Pi's `toolCallId` ([`NATIVE_CALL_ID_KEY`]), as
//! in history: what Codeg recorded about the call is joined on it. A bash run
//! has none until its entry is known (history names it after the entry).
//!
//! Every live item starts provisional (`~<live ref>`); once Pi has persisted
//! its entry, [`Projector::bind`] matches it ([`ids::find_entry`]) and
//! publishes `item.rebind` to the durable ID. When the process ends,
//! [`Projector::finish`] binds what is left from the session file and
//! retracts what Pi never wrote. A session file's own items, for
//! `load_session`, are history's (`parsers::pi::pi_session_events`), keyed
//! the same way.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use codeg_history::canonical::canonical_tool;
use codeg_history::history_events::NATIVE_CALL_ID_KEY;
use codeg_history::item_ids::pi::{self as ids, EntryMatch, EntryRef, LiveRef, Part};
use codeg_history::parsers::pi::tool_result_content_text;
use codeg_history::parsers::truncated_reply_text;
use codeg_protocol::agent::{
    AgentEvent, CredentialBinding, Failure, FailureClass, Image, Item, ItemBody, ItemId,
    ItemStatus, NoticeSeverity, TextChannel, ToolCall, ToolCanonical, ToolKind, TurnId, UserBlock,
    UserMessageSource,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};

use super::limits::{self, FailureContext};

/// The frame a compaction is (`parsers::pi`, `history_events`).
pub const COMPACTION_FRAME: &str = "context_compaction";

/// The tool a `bashExecution` run renders as: Pi's own `bash`.
const BASH_TOOL: &str = "bash";

/// The name of a call Pi gave none, as `parsers::pi` has it.
const UNNAMED_TOOL: &str = "unknown";

/// How a live item finds the entry Pi persisted for it ([`EntryMatch`],
/// owned).
#[derive(Debug, Clone, PartialEq)]
enum Want {
    Message {
        role: String,
        timestamp: i64,
    },
    Custom {
        custom_type: String,
        content: Value,
    },
    Bash {
        command: String,
        output: String,
        exit_code: Option<i64>,
    },
    Compaction {
        first_kept_entry_id: String,
        summary: String,
    },
}

impl Want {
    fn of_message(message: &Value) -> Option<Self> {
        Some(match EntryMatch::of_message(message)? {
            EntryMatch::Message { role, timestamp } => Self::Message {
                role: role.to_owned(),
                timestamp,
            },
            EntryMatch::Custom {
                custom_type,
                content,
            } => Self::Custom {
                custom_type: custom_type.to_owned(),
                content: content.clone(),
            },
            EntryMatch::Bash {
                command,
                output,
                exit_code,
            } => Self::Bash {
                command: command.to_owned(),
                output: output.to_owned(),
                exit_code,
            },
            EntryMatch::Compaction {
                first_kept_entry_id,
                summary,
            } => Self::Compaction {
                first_kept_entry_id: first_kept_entry_id.to_owned(),
                summary: summary.to_owned(),
            },
        })
    }

    fn as_match(&self) -> EntryMatch<'_> {
        match self {
            Self::Message { role, timestamp } => EntryMatch::Message {
                role,
                timestamp: *timestamp,
            },
            Self::Custom {
                custom_type,
                content,
            } => EntryMatch::Custom {
                custom_type,
                content,
            },
            Self::Bash {
                command,
                output,
                exit_code,
            } => EntryMatch::Bash {
                command,
                output,
                exit_code: *exit_code,
            },
            Self::Compaction {
                first_kept_entry_id,
                summary,
            } => EntryMatch::Compaction {
                first_kept_entry_id,
                summary,
            },
        }
    }
}

/// Live items waiting for their entry.
#[derive(Debug)]
struct Unbound {
    want: Want,
    parts: Vec<(Part, ItemId)>,
}

/// The assistant message being streamed.
#[derive(Debug)]
struct Streaming {
    timestamp: i64,
    turn_id: Option<TurnId>,
    /// Content index → its item, for every block opened so far.
    parts: BTreeMap<usize, ItemId>,
}

/// A reply the output token limit cut off (`stopReason:"length"`), until it is
/// known whether Pi carries on after it: it does after one that made tool calls,
/// or that it compacts and retries. History holds the same line the same way.
#[derive(Debug)]
struct CutOff {
    timestamp: i64,
    turn_id: Option<TurnId>,
    text: String,
    /// Its entry, once the message was bound to it.
    entry: Option<EntryRef>,
}

/// What a compaction's end means beside its item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionOutcome {
    pub reason: Option<String>,
    /// `errorMessage` of a compaction that failed.
    pub error: Option<String>,
}

/// One process's frames as items (module docs).
#[derive(Debug)]
pub struct Projector {
    segment: String,
    session: String,
    binding: CredentialBinding,
    /// Every item not retracted that may still change: open, or not bound.
    held: HashMap<ItemId, Item>,
    retracted: HashSet<ItemId>,
    streaming: Option<Streaming>,
    cut_off: Option<CutOff>,
    unbound: Vec<Unbound>,
    /// `toolCallId` → its item.
    tools: HashMap<String, ItemId>,
    compactions: u32,
    compaction: Option<ItemId>,
    /// Entries some item already stands for.
    taken: HashSet<EntryRef>,
    /// The last entry a live item was bound to (or the last one a resumed
    /// file already held): the next `get_entries` `since`. Entries after it
    /// may still be some item's.
    cursor: Option<String>,
}

impl Projector {
    /// The projector of a process on session `session` (the file's header
    /// id, `get_state.sessionId`), its items in transcript segment
    /// `segment` (`OpenSession::segment`).
    pub fn new(
        segment: impl Into<String>,
        session: impl Into<String>,
        binding: CredentialBinding,
    ) -> Self {
        Self {
            segment: segment.into(),
            session: session.into(),
            binding,
            held: HashMap::new(),
            retracted: HashSet::new(),
            streaming: None,
            cut_off: None,
            unbound: Vec::new(),
            tools: HashMap::new(),
            compactions: 0,
            compaction: None,
            taken: HashSet::new(),
            cursor: None,
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn segment(&self) -> &str {
        &self.segment
    }

    /// The entries a resumed file already holds: history has their items,
    /// so no live item may bind to them (two identical prompts).
    pub fn claim_existing(&mut self, records: &[Value]) {
        for (entry, _) in ids::entry_refs(records) {
            if let EntryRef::Id(id) = &entry {
                self.cursor = Some(id.clone());
            }
            self.taken.insert(entry);
        }
    }

    /// Whether live items still wait for their entry.
    pub fn has_unbound(&self) -> bool {
        !self.unbound.is_empty()
    }

    /// The `since` for the next `get_entries`.
    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    /// The item an ID currently names, while the projector holds it.
    pub fn held(&self, id: &ItemId) -> Option<&Item> {
        self.held.get(id)
    }

    // -- user messages ------------------------------------------------------

    /// A `user` message started: its item, attributed to `source` / `op_id`.
    pub fn user_started(
        &mut self,
        message: &Value,
        source: UserMessageSource,
        op_id: Option<String>,
        turn_id: Option<&TurnId>,
    ) -> Vec<AgentEvent> {
        let Some(live) = LiveRef::of_message(message) else {
            return Vec::new();
        };
        let id = ids::live_id(&self.segment, &self.session, live, Part::Whole);
        if self.held.contains_key(&id) || self.retracted.contains(&id) {
            return Vec::new();
        }
        let content = user_blocks(message.get("content"));
        if content.is_empty() {
            return Vec::new();
        }
        let item = Item {
            id,
            turn_id: turn_id.cloned(),
            parent_id: None,
            status: ItemStatus::Completed,
            at: millis(message.get("timestamp")),
            body: ItemBody::UserMessage {
                source,
                content,
                op_id,
            },
        };
        let cut_off = self.tell_cut_off();
        cut_off.into_iter().chain([self.upsert(item)]).collect()
    }

    // -- assistant messages -------------------------------------------------

    /// An `assistant` message started streaming.
    pub fn assistant_started(
        &mut self,
        message: &Value,
        turn_id: Option<&TurnId>,
    ) -> Vec<AgentEvent> {
        let events = self.abandon_streaming();
        self.cut_off = None;
        if let Some(timestamp) = message.get("timestamp").and_then(Value::as_i64) {
            self.streaming = Some(Streaming {
                timestamp,
                turn_id: turn_id.cloned(),
                parts: BTreeMap::new(),
            });
        }
        events
    }

    /// One `message_update` of the streaming assistant message. Pi sends it
    /// without `message` (`message` is `Null` then): it continues the stream
    /// `message_start` opened. Only a `message` with another timestamp
    /// starts another stream.
    pub fn assistant_update(
        &mut self,
        message: &Value,
        event: &Value,
        turn_id: Option<&TurnId>,
    ) -> Vec<AgentEvent> {
        let timestamp = message.get("timestamp").and_then(Value::as_i64);
        let restart = match (timestamp, self.streaming.as_ref()) {
            (Some(timestamp), Some(streaming)) => streaming.timestamp != timestamp,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if restart {
            let mut events = self.assistant_started(message, turn_id);
            events.extend(self.assistant_update_inner(message, event));
            return events;
        }
        self.assistant_update_inner(message, event)
    }

    fn assistant_update_inner(&mut self, message: &Value, event: &Value) -> Vec<AgentEvent> {
        let Some(Part::Content(index)) = ids::streamed_part(event) else {
            return Vec::new();
        };
        let Some(streaming) = self.streaming.as_ref() else {
            return Vec::new();
        };
        let timestamp = streaming.timestamp;
        let turn_id = streaming.turn_id.clone();
        let kind = str_of(event, "type").unwrap_or_default();
        let existing = streaming.parts.get(&index).cloned();
        let mut events = Vec::new();
        match kind {
            "text_delta" | "thinking_delta" => {
                let delta = str_of(event, "delta").unwrap_or_default();
                match existing {
                    Some(id) => events.extend(self.append_text(&id, delta)),
                    None => {
                        let body = if kind == "text_delta" {
                            ItemBody::AssistantText {
                                text: delta.to_owned(),
                            }
                        } else {
                            ItemBody::Reasoning {
                                text: delta.to_owned(),
                            }
                        };
                        events.push(self.open_part(timestamp, index, turn_id, body).1);
                    }
                }
            }
            "text_end" | "thinking_end" => {
                let content = str_of(event, "content").unwrap_or_default().to_owned();
                match existing {
                    Some(id) => {
                        if let Some(mut item) = self.held.get(&id).cloned() {
                            let differs = match &mut item.body {
                                ItemBody::AssistantText { text } | ItemBody::Reasoning { text }
                                    if *text != content =>
                                {
                                    *text = content;
                                    true
                                }
                                _ => false,
                            };
                            if differs {
                                events.push(self.upsert(item));
                            }
                        }
                    }
                    None => {
                        let body = if kind == "text_end" {
                            ItemBody::AssistantText { text: content }
                        } else {
                            ItemBody::Reasoning { text: content }
                        };
                        events.push(self.open_part(timestamp, index, turn_id, body).1);
                    }
                }
            }
            "toolcall_start" | "toolcall_delta" | "toolcall_end" => {
                let block = message
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|content| content.get(index));
                let finished = event.get("toolCall").or(if kind == "toolcall_end" {
                    block
                } else {
                    None
                });
                let call_id = str_of(event, "id")
                    .or_else(|| finished.and_then(|call| str_of(call, "id")))
                    .or_else(|| block.and_then(|block| str_of(block, "id")))
                    .map(str::to_owned);
                let name = str_of(event, "toolName")
                    .or_else(|| finished.and_then(|call| str_of(call, "name")))
                    .or_else(|| block.and_then(|block| str_of(block, "name")))
                    .unwrap_or(UNNAMED_TOOL)
                    .to_owned();
                let id = match existing {
                    Some(id) => id,
                    None => {
                        let mut call = tool_call(&name, None);
                        call.input_streaming = Some(String::new());
                        if let Some(call_id) = &call_id {
                            name_call(&mut call, call_id);
                        }
                        let body = ItemBody::ToolCall(Box::new(call));
                        let (id, event) = self.open_part(timestamp, index, turn_id, body);
                        if let Some(call_id) = &call_id {
                            self.tools.insert(call_id.clone(), id.clone());
                        }
                        events.push(event);
                        id
                    }
                };
                if kind == "toolcall_delta" {
                    let delta = str_of(event, "delta").unwrap_or_default();
                    events.extend(self.append_input(&id, delta));
                } else if kind == "toolcall_end" {
                    let arguments = finished.and_then(|call| call.get("arguments")).cloned();
                    if let Some(mut item) = self.held.get(&id).cloned() {
                        if let ItemBody::ToolCall(call) = &mut item.body {
                            let full = tool_call(&name, arguments.as_ref());
                            call.canonical = full.canonical;
                            call.kind = full.kind;
                            call.title = full.title;
                            call.input = arguments;
                            call.input_streaming = None;
                            if let Some(call_id) = &call_id {
                                name_call(call, call_id);
                            }
                        }
                        events.push(self.upsert(item));
                    }
                    if let Some(call_id) = call_id {
                        self.tools.insert(call_id, id);
                    }
                }
            }
            _ => {}
        }
        events
    }

    fn open_part(
        &mut self,
        timestamp: i64,
        index: usize,
        turn_id: Option<TurnId>,
        body: ItemBody,
    ) -> (ItemId, AgentEvent) {
        let live = LiveRef::Message {
            role: "assistant",
            timestamp,
        };
        let id = ids::live_id(&self.segment, &self.session, live, Part::Content(index));
        if let Some(streaming) = self.streaming.as_mut() {
            streaming.parts.insert(index, id.clone());
        }
        let status = match body {
            ItemBody::ToolCall(_) => ItemStatus::Pending,
            _ => ItemStatus::InProgress,
        };
        let event = self.upsert(Item {
            id: id.clone(),
            turn_id,
            parent_id: None,
            status,
            at: DateTime::from_timestamp_millis(timestamp),
            body,
        });
        (id, event)
    }

    /// The assistant message ended: reconcile its items with the final
    /// message (module docs) and queue them for binding.
    pub fn assistant_ended(
        &mut self,
        message: &Value,
        turn_id: Option<&TurnId>,
    ) -> Vec<AgentEvent> {
        let Some(timestamp) = message.get("timestamp").and_then(Value::as_i64) else {
            return self.abandon_streaming();
        };
        let mut events = Vec::new();
        let streaming = match self.streaming.take() {
            Some(streaming) if streaming.timestamp == timestamp => Some(streaming),
            Some(other) => {
                self.streaming = Some(other);
                events.extend(self.abandon_streaming());
                None
            }
            None => None,
        };
        let turn_id = streaming
            .as_ref()
            .and_then(|streaming| streaming.turn_id.clone())
            .or_else(|| turn_id.cloned());
        let opened = streaming.map(|streaming| streaming.parts).unwrap_or_default();
        let parts = ids::assistant_parts(message);
        for (index, id) in &opened {
            if !parts.contains(&Part::Content(*index)) {
                events.extend(self.retract(id));
            }
        }
        let stop = str_of(message, "stopReason");
        let content = message.get("content").and_then(Value::as_array);
        let mut bound = Vec::new();
        for part in parts {
            let id = match part {
                Part::Content(index) => opened.get(&index).cloned(),
                _ => None,
            }
            .unwrap_or_else(|| {
                let live = LiveRef::Message {
                    role: "assistant",
                    timestamp,
                };
                ids::live_id(&self.segment, &self.session, live, part)
            });
            let body = match part {
                Part::Content(index) => {
                    let Some(block) = content.and_then(|content| content.get(index)) else {
                        continue;
                    };
                    let previous = self.held.get(&id).cloned();
                    match block_body(block, previous.as_ref()) {
                        // Blank text is no item in history.
                        Some(body) if is_blank(&body) => {
                            if previous.is_some() {
                                events.extend(self.retract(&id));
                            }
                            continue;
                        }
                        Some(body) => body,
                        None => continue,
                    }
                }
                Part::Error => ItemBody::Error {
                    failure: limits::classify(
                        str_of(message, "errorMessage").unwrap_or("pi request failed"),
                        &FailureContext {
                            provider: str_of(message, "provider"),
                            model: str_of(message, "model"),
                            binding: &self.binding,
                        },
                    ),
                },
                Part::Whole => continue,
            };
            let status = match (&body, stop) {
                (ItemBody::ToolCall(_), Some("aborted")) => ItemStatus::Cancelled,
                (ItemBody::ToolCall(_), Some("error")) => ItemStatus::Failed,
                (ItemBody::ToolCall(_), _) => self
                    .held
                    .get(&id)
                    .map(|item| item.status)
                    .filter(|status| *status != ItemStatus::Retracted)
                    .unwrap_or(ItemStatus::Pending),
                _ => ItemStatus::Completed,
            };
            if let (ItemBody::ToolCall(_), Part::Content(index)) = (&body, part) {
                let call_id = content
                    .and_then(|content| content.get(index))
                    .and_then(|block| str_of(block, "id"));
                if let Some(call_id) = call_id {
                    self.tools.insert(call_id.to_owned(), id.clone());
                }
            }
            events.push(self.upsert(Item {
                id: id.clone(),
                turn_id: turn_id.clone(),
                parent_id: None,
                status,
                at: millis(message.get("timestamp")),
                body,
            }));
            bound.push((part, id));
        }
        self.cut_off = (stop == Some("length")).then(|| CutOff {
            timestamp,
            turn_id,
            text: truncated_reply_text(message.pointer("/usage/output").and_then(Value::as_u64)),
            entry: None,
        });
        // A cut-off message waits for its entry even with nothing in it: its
        // error item is keyed by it.
        if !bound.is_empty() || self.cut_off.is_some() {
            self.unbound.push(Unbound {
                want: Want::Message {
                    role: "assistant".to_owned(),
                    timestamp,
                },
                parts: bound,
            });
        }
        events
    }

    /// `message_end` of any role.
    pub fn message_ended(
        &mut self,
        message: &Value,
        turn_id: Option<&TurnId>,
        user_source: UserMessageSource,
        user_op: Option<String>,
    ) -> Vec<AgentEvent> {
        match str_of(message, "role") {
            Some("assistant") => self.assistant_ended(message, turn_id),
            Some("user") => {
                let events = self.user_started(message, user_source, user_op, turn_id);
                if let (Some(live), Some(want)) =
                    (LiveRef::of_message(message), Want::of_message(message))
                {
                    let id = ids::live_id(&self.segment, &self.session, live, Part::Whole);
                    if self.held.contains_key(&id) && !self.is_queued(&id) {
                        self.unbound.push(Unbound {
                            want,
                            parts: vec![(Part::Whole, id)],
                        });
                    }
                }
                events
            }
            Some("bashExecution") => {
                let Some(live) = LiveRef::of_message(message) else {
                    return Vec::new();
                };
                let id = ids::live_id(&self.segment, &self.session, live, Part::Whole);
                let body = ItemBody::ToolCall(Box::new(bash_call(message)));
                let status = bash_status(message);
                let event = self.upsert(Item {
                    id: id.clone(),
                    turn_id: turn_id.cloned(),
                    parent_id: None,
                    status,
                    at: millis(message.get("timestamp")),
                    body,
                });
                if let Some(want) = Want::of_message(message) {
                    self.unbound.push(Unbound {
                        want,
                        parts: vec![(Part::Whole, id)],
                    });
                }
                vec![event]
            }
            Some("custom") => {
                if message.get("display").and_then(Value::as_bool) != Some(true) {
                    return Vec::new();
                }
                let Some(live) = LiveRef::of_message(message) else {
                    return Vec::new();
                };
                let body = notice(text_of(message.get("content")));
                if is_blank(&body) {
                    return Vec::new();
                }
                let id = ids::live_id(&self.segment, &self.session, live, Part::Whole);
                let event = self.upsert(Item {
                    id: id.clone(),
                    turn_id: turn_id.cloned(),
                    parent_id: None,
                    status: ItemStatus::Completed,
                    at: millis(message.get("timestamp")),
                    body,
                });
                if let Some(want) = Want::of_message(message) {
                    self.unbound.push(Unbound {
                        want,
                        parts: vec![(Part::Whole, id)],
                    });
                }
                vec![event]
            }
            // `toolResult` completes its call through `tool_execution_end`;
            // `system` is no item.
            Some("toolResult") => {
                self.cut_off = None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The run ended on a cut-off reply: say so, once.
    fn tell_cut_off(&mut self) -> Option<AgentEvent> {
        let cut_off = self.cut_off.take()?;
        let timestamp = cut_off.timestamp;
        let id = match &cut_off.entry {
            Some(entry) => ids::history_id(&self.segment, &self.session, entry, Part::Error),
            None => {
                let live = LiveRef::Message {
                    role: "assistant",
                    timestamp,
                };
                let id = ids::live_id(&self.segment, &self.session, live, Part::Error);
                let want = Want::Message {
                    role: "assistant".to_owned(),
                    timestamp,
                };
                let part = (Part::Error, id.clone());
                match self.unbound.iter_mut().find(|unbound| unbound.want == want) {
                    Some(unbound) => unbound.parts.push(part),
                    None => self.unbound.push(Unbound {
                        want,
                        parts: vec![part],
                    }),
                }
                id
            }
        };
        Some(self.upsert(Item {
            id,
            turn_id: cut_off.turn_id,
            parent_id: None,
            status: ItemStatus::Completed,
            at: DateTime::from_timestamp_millis(timestamp),
            body: ItemBody::Error {
                failure: Failure::new(FailureClass::Other, cut_off.text),
            },
        }))
    }

    fn is_queued(&self, id: &ItemId) -> bool {
        self.unbound
            .iter()
            .any(|unbound| unbound.parts.iter().any(|(_, queued)| queued == id))
    }

    // -- tool execution -----------------------------------------------------

    /// `tool_execution_start`.
    pub fn tool_started(&mut self, event: &Value) -> Vec<AgentEvent> {
        let Some(id) = str_of(event, "toolCallId").and_then(|call| self.tools.get(call)).cloned()
        else {
            return Vec::new();
        };
        let Some(mut item) = self.held.get(&id).cloned() else {
            return Vec::new();
        };
        if let ItemBody::ToolCall(call) = &mut item.body {
            if call.input.is_none() {
                call.input = event.get("args").cloned();
            }
        }
        item.status = ItemStatus::InProgress;
        vec![self.upsert(item)]
    }

    /// `tool_execution_update`: the output so far.
    pub fn tool_updated(&mut self, event: &Value) -> Vec<AgentEvent> {
        let Some(id) = str_of(event, "toolCallId").and_then(|call| self.tools.get(call)).cloned()
        else {
            return Vec::new();
        };
        let text = text_of(event.get("partialResult").and_then(|r| r.get("content")));
        if text.is_empty() {
            return Vec::new();
        }
        if let Some(ItemBody::ToolCall(call)) = self.held.get_mut(&id).map(|item| &mut item.body) {
            call.output = Some(text.clone());
        }
        vec![AgentEvent::ItemAppendOutput {
            item_id: id,
            text,
            replace: true,
        }]
    }

    /// `tool_execution_end`: the result, and the call's status.
    pub fn tool_ended(&mut self, event: &Value) -> Vec<AgentEvent> {
        let Some(call_id) = str_of(event, "toolCallId") else {
            return Vec::new();
        };
        let Some(id) = self.tools.remove(call_id) else {
            return Vec::new();
        };
        let Some(mut item) = self.held.get(&id).cloned() else {
            return Vec::new();
        };
        if let ItemBody::ToolCall(call) = &mut item.body {
            let result = event.get("result").unwrap_or(&Value::Null);
            call.output = result_output(result);
            call.images = images_of(result.get("content"));
        }
        item.status = if event.get("isError").and_then(Value::as_bool) == Some(true) {
            ItemStatus::Failed
        } else {
            ItemStatus::Completed
        };
        vec![self.upsert(item)]
    }

    // -- compaction ---------------------------------------------------------

    /// `compaction_start`.
    pub fn compaction_started(&mut self, turn_id: Option<&TurnId>) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        if let Some(previous) = self.compaction.take() {
            events.extend(self.retract(&previous));
        }
        let ordinal = self.compactions;
        self.compactions += 1;
        let id = ids::live_id(
            &self.segment,
            &self.session,
            LiveRef::Compaction { ordinal },
            Part::Whole,
        );
        self.compaction = Some(id.clone());
        events.push(self.upsert(Item {
            id,
            turn_id: turn_id.cloned(),
            parent_id: None,
            status: ItemStatus::InProgress,
            at: Some(Utc::now()),
            body: compaction_body(None, None),
        }));
        events
    }

    /// `compaction_end`: what it compacted, or a retraction when it failed.
    pub fn compaction_ended(&mut self, event: &Value) -> (Vec<AgentEvent>, CompactionOutcome) {
        let outcome = CompactionOutcome {
            reason: str_of(event, "reason").map(str::to_owned),
            error: str_of(event, "errorMessage").map(str::to_owned),
        };
        let Some(id) = self.compaction.take() else {
            return (Vec::new(), outcome);
        };
        let result = event.get("result").filter(|result| result.is_object());
        let Some(result) = result else {
            return (self.retract(&id).into_iter().collect(), outcome);
        };
        let summary = str_of(result, "summary").unwrap_or_default().to_owned();
        let first_kept = str_of(result, "firstKeptEntryId").unwrap_or_default().to_owned();
        let Some(mut item) = self.held.get(&id).cloned() else {
            return (Vec::new(), outcome);
        };
        let trigger = match outcome.reason.as_deref() {
            Some("manual") => "manual",
            _ => "automatic",
        };
        item.body = compaction_body(Some(trigger), result.get("tokensBefore"));
        item.status = ItemStatus::Completed;
        let event = self.upsert(item);
        self.unbound.push(Unbound {
            want: Want::Compaction {
                first_kept_entry_id: first_kept,
                summary,
            },
            parts: vec![(Part::Whole, id)],
        });
        (vec![event], outcome)
    }

    // -- persisted entries --------------------------------------------------

    /// `entry_appended{entry}`: an entry an extension added. It binds a live
    /// item of ours, or is an item of its own, durable at once.
    pub fn entry_appended(&mut self, entry: &Value, turn_id: Option<&TurnId>) -> Vec<AgentEvent> {
        let before = self.unbound.len();
        let events = self.bind(std::slice::from_ref(entry));
        if self.unbound.len() < before {
            return events;
        }
        let Some(id) = entry.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            return events;
        };
        let entry_ref = EntryRef::Id(id.to_owned());
        if self.taken.contains(&entry_ref) {
            return events;
        }
        let Some((body, status)) = entry_body(entry).filter(|(body, _)| !is_blank(body)) else {
            return events;
        };
        self.taken.insert(entry_ref.clone());
        let item = Item {
            id: ids::history_id(&self.segment, &self.session, &entry_ref, Part::Whole),
            turn_id: turn_id.cloned(),
            parent_id: None,
            status,
            at: entry_time(entry),
            body,
        };
        let mut events = events;
        events.push(AgentEvent::ItemUpsert { item });
        events
    }

    /// Bind every live item whose entry `entries` holds (a `get_entries`
    /// answer, or the session file's records): `item.rebind` to its durable
    /// ID.
    pub fn bind(&mut self, entries: &[Value]) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        let mut still = Vec::new();
        let mut matched: HashSet<EntryRef> = HashSet::new();
        for unbound in std::mem::take(&mut self.unbound) {
            let taken = &self.taken;
            let found = ids::find_entry(entries, &unbound.want.as_match(), |entry| {
                taken.contains(entry)
            });
            let Some(entry) = found else {
                still.push(unbound);
                continue;
            };
            self.taken.insert(entry.clone());
            matched.insert(entry.clone());
            if let Some(cut_off) = &mut self.cut_off {
                let want = Want::Message {
                    role: "assistant".to_owned(),
                    timestamp: cut_off.timestamp,
                };
                if unbound.want == want {
                    cut_off.entry = Some(entry.clone());
                }
            }
            for (part, from) in unbound.parts {
                let to = ids::history_id(&self.segment, &self.session, &entry, part);
                events.extend(self.rebind(&from, to));
            }
        }
        self.unbound = still;
        // Only through the entries bound now: one after them may be the
        // entry of a frame not handled yet.
        let last_bound = ids::entry_refs(entries)
            .filter(|(entry, _)| matched.contains(entry))
            .filter_map(|(entry, _)| match entry {
                EntryRef::Id(id) => Some(id),
                EntryRef::Position(_) => None,
            })
            .last();
        if let Some(last) = last_bound {
            self.cursor = Some(last);
        }
        self.forget_settled();
        events
    }

    // -- run and process ends -----------------------------------------------

    /// `agent_settled`: a message still streaming was abandoned (retracted),
    /// and every tool call of the run still open is closed: cancelled after a
    /// stop, completed otherwise. A run that ended on a cut-off reply says so.
    pub fn settle(&mut self, aborted: bool) -> Vec<AgentEvent> {
        let mut events = self.abandon_streaming();
        if aborted {
            self.cut_off = None;
        }
        events.extend(self.tell_cut_off());
        let mut open: Vec<ItemId> = self
            .held
            .values()
            .filter(|item| matches!(item.body, ItemBody::ToolCall(_)) && is_open(item.status))
            .map(|item| item.id.clone())
            .collect();
        open.sort();
        let status = if aborted {
            ItemStatus::Cancelled
        } else {
            ItemStatus::Completed
        };
        for id in open {
            events.extend(self.close(&id, status));
        }
        self.tools.clear();
        self.forget_settled();
        events
    }

    /// The process ended: bind what is left from the session file's
    /// `records` (empty when it can't be read), complete tool calls whose
    /// result only the file has, retract what Pi never wrote, cancel what is
    /// still open.
    pub fn finish(&mut self, records: &[Value]) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        // The message streaming when stdin closed: Pi persisted it as
        // `aborted`, its content possibly shorter than what streamed.
        if let Some(timestamp) = self.streaming.as_ref().map(|streaming| streaming.timestamp) {
            let persisted = records.iter().find_map(|record| {
                let message = record.get("message")?;
                (record.get("type").and_then(Value::as_str) == Some("message")
                    && str_of(message, "role") == Some("assistant")
                    && message.get("timestamp").and_then(Value::as_i64) == Some(timestamp))
                .then_some(message)
            });
            match persisted {
                Some(message) => events.extend(self.assistant_ended(message, None)),
                None => events.extend(self.abandon_streaming()),
            }
        }
        events.extend(self.tell_cut_off());
        events.extend(self.bind(records));
        // Results that only reached the file (a stop during a tool).
        let open_tools: Vec<(String, ItemId)> = self
            .tools
            .iter()
            .map(|(call, id)| (call.clone(), id.clone()))
            .collect();
        for (call_id, id) in open_tools {
            let result = records.iter().rev().find_map(|record| {
                let message = record.get("message")?;
                (str_of(message, "role") == Some("toolResult")
                    && str_of(message, "toolCallId") == Some(call_id.as_str()))
                .then_some(message)
            });
            let Some(result) = result else {
                continue;
            };
            if let Some(mut item) = self.held.get(&id).cloned() {
                if let ItemBody::ToolCall(call) = &mut item.body {
                    call.output = result_output(result);
                    call.images = images_of(result.get("content"));
                }
                item.status = if result.get("isError").and_then(Value::as_bool) == Some(true) {
                    ItemStatus::Failed
                } else {
                    ItemStatus::Completed
                };
                events.push(self.upsert(item));
            }
        }
        self.tools.clear();
        // Never written: retracted (§16.1).
        let unbound: Vec<ItemId> = std::mem::take(&mut self.unbound)
            .into_iter()
            .flat_map(|unbound| unbound.parts.into_iter().map(|(_, id)| id))
            .collect();
        for id in unbound {
            events.extend(self.retract(&id));
        }
        if let Some(id) = self.compaction.take() {
            events.extend(self.retract(&id));
        }
        let mut open: Vec<ItemId> = self
            .held
            .values()
            .filter(|item| is_open(item.status))
            .map(|item| item.id.clone())
            .collect();
        open.sort();
        for id in open {
            let status = match self.held.get(&id).map(|item| &item.body) {
                Some(ItemBody::ToolCall(_)) => ItemStatus::Cancelled,
                _ => ItemStatus::Completed,
            };
            events.extend(self.close(&id, status));
        }
        self.held.clear();
        events
    }

    // -- helpers ------------------------------------------------------------

    fn upsert(&mut self, item: Item) -> AgentEvent {
        self.held.insert(item.id.clone(), item.clone());
        AgentEvent::ItemUpsert { item }
    }

    fn append_text(&mut self, id: &ItemId, delta: &str) -> Option<AgentEvent> {
        if delta.is_empty() {
            return None;
        }
        let item = self.held.get_mut(id)?;
        let (ItemBody::AssistantText { text } | ItemBody::Reasoning { text }) = &mut item.body
        else {
            return None;
        };
        let from = text.len() as u64;
        text.push_str(delta);
        Some(AgentEvent::ItemAppendText {
            item_id: id.clone(),
            channel: TextChannel::Text,
            from,
            text: delta.to_owned(),
        })
    }

    fn append_input(&mut self, id: &ItemId, delta: &str) -> Option<AgentEvent> {
        if delta.is_empty() {
            return None;
        }
        let item = self.held.get_mut(id)?;
        let ItemBody::ToolCall(call) = &mut item.body else {
            return None;
        };
        let streaming = call.input_streaming.get_or_insert_with(String::new);
        let from = streaming.len() as u64;
        streaming.push_str(delta);
        Some(AgentEvent::ItemAppendText {
            item_id: id.clone(),
            channel: TextChannel::Input,
            from,
            text: delta.to_owned(),
        })
    }

    fn close(&mut self, id: &ItemId, status: ItemStatus) -> Option<AgentEvent> {
        let item = self.held.get_mut(id)?;
        if !is_open(item.status) {
            return None;
        }
        item.status = status;
        Some(AgentEvent::ItemClose {
            item_id: id.clone(),
            status,
        })
    }

    /// Remove an item: `item.close{retracted}`, and nothing about it after.
    fn retract(&mut self, id: &ItemId) -> Option<AgentEvent> {
        if !self.retracted.insert(id.clone()) {
            return None;
        }
        self.held.remove(id);
        self.tools.retain(|_, held| held != id);
        for unbound in &mut self.unbound {
            unbound.parts.retain(|(_, queued)| queued != id);
        }
        self.unbound.retain(|unbound| !unbound.parts.is_empty());
        Some(AgentEvent::ItemClose {
            item_id: id.clone(),
            status: ItemStatus::Retracted,
        })
    }

    fn rebind(&mut self, from: &ItemId, to: ItemId) -> Option<AgentEvent> {
        if *from == to || self.retracted.contains(from) {
            return None;
        }
        if let Some(mut item) = self.held.remove(from) {
            item.id = to.clone();
            self.held.insert(to.clone(), item);
        }
        for held in self.tools.values_mut() {
            if held == from {
                *held = to.clone();
            }
        }
        if self.compaction.as_ref() == Some(from) {
            self.compaction = Some(to.clone());
        }
        if let Some(streaming) = self.streaming.as_mut() {
            for held in streaming.parts.values_mut() {
                if held == from {
                    *held = to.clone();
                }
            }
        }
        Some(AgentEvent::ItemRebind {
            from: from.clone(),
            to,
        })
    }

    /// Retract the parts of a message that stopped streaming without its
    /// `message_end` (a dropped or retried stream).
    fn abandon_streaming(&mut self) -> Vec<AgentEvent> {
        let Some(streaming) = self.streaming.take() else {
            return Vec::new();
        };
        streaming
            .parts
            .values()
            .filter_map(|id| self.retract(id))
            .collect()
    }

    /// Drop items that are bound and closed: nothing changes them any more.
    fn forget_settled(&mut self) {
        let waiting: HashSet<ItemId> = self
            .unbound
            .iter()
            .flat_map(|unbound| unbound.parts.iter().map(|(_, id)| id.clone()))
            .chain(self.tools.values().cloned())
            .chain(self.compaction.clone())
            .chain(
                self.streaming
                    .iter()
                    .flat_map(|streaming| streaming.parts.values().cloned()),
            )
            .collect();
        self.held
            .retain(|id, item| is_open(item.status) || waiting.contains(id));
    }
}

fn is_open(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
}

/// A tool call named `name`: its family from `canonical_tool`, its ACP-ish
/// kind, a title from its arguments.
fn tool_call(name: &str, input: Option<&Value>) -> ToolCall {
    let canonical = canonical_tool(AgentType::Pi, name, input);
    ToolCall {
        name: name.to_owned(),
        canonical,
        title: input.and_then(title_of),
        kind: kind_of(canonical),
        input: input.cloned(),
        input_streaming: None,
        output: None,
        images: Vec::new(),
        exit_code: None,
        changes: Vec::new(),
        terminal_ref: None,
        locations: Vec::new(),
        approval: None,
        subagent_ref: None,
        extra: None,
    }
}

/// Put the call's native id into its `extra`.
fn name_call(call: &mut ToolCall, call_id: &str) {
    let extra = call.extra.get_or_insert_with(|| json!({}));
    extra[NATIVE_CALL_ID_KEY] = json!(call_id);
}

/// A compaction as `parsers::pi` has it. The summary stays out, as there: it
/// may be longer than an `unmodelled` payload holds.
fn compaction_body(trigger: Option<&str>, tokens_before: Option<&Value>) -> ItemBody {
    let mut compaction = json!({ "version": 1 });
    if let Some(trigger) = trigger {
        compaction["trigger"] = json!(trigger);
    }
    if let Some(tokens) = tokens_before.and_then(Value::as_u64) {
        compaction["preTokens"] = json!(tokens);
    }
    ItemBody::Unmodelled {
        frame: COMPACTION_FRAME.to_owned(),
        payload: Some(json!({ "meta": { "contextCompaction": compaction } })),
        truncated: false,
    }
}

fn kind_of(canonical: ToolCanonical) -> Option<ToolKind> {
    Some(match canonical {
        ToolCanonical::Shell => ToolKind::Execute,
        ToolCanonical::Read | ToolCanonical::ImageView => ToolKind::Read,
        ToolCanonical::Write | ToolCanonical::Edit => ToolKind::Edit,
        ToolCanonical::Search | ToolCanonical::Glob => ToolKind::Search,
        ToolCanonical::WebFetch | ToolCanonical::WebSearch => ToolKind::Fetch,
        _ => return None,
    })
}

fn title_of(input: &Value) -> Option<String> {
    ["command", "path", "file_path", "pattern", "url", "query"]
        .iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str))
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
}

/// A `bashExecution` message as a `bash` call.
fn bash_call(run: &Value) -> ToolCall {
    let command = str_of(run, "command").unwrap_or_default();
    let input = json!({ "command": command });
    let mut call = tool_call(BASH_TOOL, Some(&input));
    call.title = Some(command.to_owned());
    call.output = bash_output(run);
    call.exit_code = run
        .get("exitCode")
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    call
}

/// What a run printed, and what became of it in Pi's own words, as
/// `parsers::pi` puts them.
fn bash_output(run: &Value) -> Option<String> {
    let mut lines: Vec<String> = str_of(run, "output")
        .filter(|output| !output.is_empty())
        .map(str::to_owned)
        .into_iter()
        .collect();
    if run.get("cancelled").and_then(Value::as_bool) == Some(true) {
        lines.push("[cancelled]".to_owned());
    }
    if run.get("truncated").and_then(Value::as_bool) == Some(true) {
        lines.push(
            match (str_of(run, "fullOutputPath"), str_of(run, "fullOutputError")) {
                (Some(path), _) => format!("[output truncated by pi; full output: {path}]"),
                (None, Some(error)) => {
                    format!("[output truncated by pi; could not save the full output: {error}]")
                }
                (None, None) => "[output truncated by pi]".to_owned(),
            },
        );
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A run that was cancelled, or has no exit code of 0, failed.
fn bash_status(run: &Value) -> ItemStatus {
    let cancelled = run.get("cancelled").and_then(Value::as_bool) == Some(true);
    let succeeded = run.get("exitCode").and_then(Value::as_i64) == Some(0);
    if succeeded && !cancelled {
        ItemStatus::Completed
    } else {
        ItemStatus::Failed
    }
}

/// What a tool's result shows: the diff of an edit (`details.patch`), else
/// its text, as `parsers::pi` has it.
fn result_output(result: &Value) -> Option<String> {
    let patch = result.pointer("/details/patch").and_then(Value::as_str);
    if let Some(patch) = patch.filter(|patch| is_unified_diff(patch)) {
        return Some(patch.to_owned());
    }
    result.get("content").and_then(tool_result_content_text)
}

fn is_unified_diff(text: &str) -> bool {
    ["--- ", "+++ ", "@@ "]
        .iter()
        .all(|start| text.lines().any(|line| line.starts_with(*start)))
}

/// Whether a text item has nothing to show.
fn is_blank(body: &ItemBody) -> bool {
    match body {
        ItemBody::AssistantText { text }
        | ItemBody::Reasoning { text }
        | ItemBody::Notice { text, .. } => text.trim().is_empty(),
        _ => false,
    }
}

/// The body of an assistant content block that is an item; a tool call
/// keeps what `previous` (its live item) already has.
fn block_body(block: &Value, previous: Option<&Item>) -> Option<ItemBody> {
    match str_of(block, "type")? {
        "text" => Some(ItemBody::AssistantText {
            text: str_of(block, "text").unwrap_or_default().to_owned(),
        }),
        "thinking" => Some(ItemBody::Reasoning {
            text: str_of(block, "thinking")
                .or_else(|| str_of(block, "text"))
                .unwrap_or_default()
                .to_owned(),
        }),
        "toolCall" => {
            let name = str_of(block, "name").unwrap_or(UNNAMED_TOOL);
            let arguments = block.get("arguments");
            let mut call = tool_call(name, arguments);
            if let Some(call_id) = str_of(block, "id") {
                name_call(&mut call, call_id);
            }
            if let Some(ItemBody::ToolCall(previous)) = previous.map(|item| &item.body) {
                call.output = previous.output.clone();
                call.images = previous.images.clone();
            }
            Some(ItemBody::ToolCall(Box::new(call)))
        }
        _ => None,
    }
}

/// An entry that is an item of its own (not a message): its body and status.
fn entry_body(entry: &Value) -> Option<(ItemBody, ItemStatus)> {
    match str_of(entry, "type")? {
        "compaction" => {
            let from_hook = entry.get("fromHook").and_then(Value::as_bool) == Some(true);
            let trigger = if from_hook { "manual" } else { "automatic" };
            let body = compaction_body(Some(trigger), entry.get("tokensBefore"));
            Some((body, ItemStatus::Completed))
        }
        "branch_summary" => Some((
            notice(str_of(entry, "summary").unwrap_or_default().to_owned()),
            ItemStatus::Completed,
        )),
        "custom_message" if entry.get("display").and_then(Value::as_bool) == Some(true) => Some((
            notice(text_of(entry.get("content"))),
            ItemStatus::Completed,
        )),
        "bashExecution" => {
            let mut call = bash_call(entry);
            if let Some(id) = str_of(entry, "id") {
                name_call(&mut call, &format!("bash-{id}"));
            }
            Some((ItemBody::ToolCall(Box::new(call)), bash_status(entry)))
        }
        _ => None,
    }
}

fn notice(text: String) -> ItemBody {
    ItemBody::Notice {
        severity: NoticeSeverity::Info,
        text,
        detail: None,
        code: None,
        params: BTreeMap::new(),
    }
}

/// A user message's `content` (a string, or text / image blocks) as history
/// has it: its text as one block, unless it is blank, then its images.
fn user_blocks(content: Option<&Value>) -> Vec<UserBlock> {
    let text = Some(text_of(content)).filter(|text| !text.trim().is_empty());
    let images = images_of(content).into_iter().map(|image| UserBlock::Image {
        data: image.data.unwrap_or_default(),
        mime_type: image.mime_type,
        uri: None,
    });
    text.map(|text| UserBlock::Text { text })
        .into_iter()
        .chain(images)
        .collect()
}

/// The text of a `content` (a string, or the text blocks, which Pi joins
/// with nothing between).
fn text_of(content: Option<&Value>) -> String {
    content.and_then(tool_result_content_text).unwrap_or_default()
}

fn images_of(content: Option<&Value>) -> Vec<Image> {
    content
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| str_of(block, "type") == Some("image"))
        .filter_map(|block| {
            let data = str_of(block, "data").filter(|data| !data.is_empty())?;
            Some(Image {
                mime_type: str_of(block, "mimeType").unwrap_or("image/png").to_owned(),
                data: Some(data.to_owned()),
                uri: None,
            })
        })
        .collect()
}

fn str_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn millis(value: Option<&Value>) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(value?.as_i64()?)
}

fn entry_time(entry: &Value) -> Option<DateTime<Utc>> {
    let text = str_of(entry, "timestamp")?;
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    //! Each recorded case read both ways: the wire through a [`Projector`]
    //! (bound with the session file, the way the driver binds with
    //! `get_entries` answers and at exit), and the session file through
    //! history's `pi_session_events` (A30): the live IDs must be history's.

    use super::*;
    use codeg_history::history_events::native_call_id;
    use codeg_history::parsers::pi::pi_session_events;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// A segment other than the first, so the IDs show they follow it.
    const SEG: &str = "s2";

    fn recording(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/pi")
            .join(rel)
    }

    fn json_lines(path: &Path) -> Vec<Value> {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// The session file whose name ends with `_<session>.jsonl`.
    fn transcript_path(case: &str, session: &str) -> PathBuf {
        let dir = recording(case).join("transcript");
        let suffix = format!("_{session}.jsonl");
        fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(&suffix))
            })
            .unwrap_or_else(|| panic!("no *{suffix} in {}", dir.display()))
    }

    /// The case's one session file.
    fn only_transcript(case: &str) -> PathBuf {
        let dir = recording(case).join("transcript");
        fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path()
    }

    fn binding() -> CredentialBinding {
        CredentialBinding::new("pi:fixture")
    }

    /// What a reducer ends up holding after `events`: item id → status.
    fn reduce(events: &[AgentEvent]) -> BTreeMap<ItemId, ItemStatus> {
        let mut items = BTreeMap::new();
        let mut retracted = HashSet::new();
        for event in events {
            match event {
                AgentEvent::ItemUpsert { item } => {
                    assert!(!retracted.contains(&item.id), "{} upserted after retraction", item.id);
                    items.insert(item.id.clone(), item.status);
                }
                AgentEvent::ItemClose { item_id, status } => {
                    assert!(!retracted.contains(item_id), "{item_id} closed after retraction");
                    assert!(!is_open(*status), "{item_id} closed with an open status");
                    if *status == ItemStatus::Retracted {
                        retracted.insert(item_id.clone());
                        items.remove(item_id);
                    } else {
                        items.insert(item_id.clone(), *status);
                    }
                }
                AgentEvent::ItemRebind { from, to } => {
                    assert!(!retracted.contains(from), "{from} rebound after retraction");
                    if let Some(status) = items.remove(from) {
                        items.insert(to.clone(), status);
                    }
                }
                AgentEvent::ItemAppendText { item_id, .. }
                | AgentEvent::ItemAppendOutput { item_id, .. } => {
                    assert!(!retracted.contains(item_id), "{item_id} appended after retraction");
                }
                _ => {}
            }
        }
        items
    }

    /// One process's stdout through a projector, the way the driver's
    /// session does it, binding with `records` after every frame that
    /// persists an entry and once more at the end (the process exit). Pi's
    /// `message_update` has no `message`: it goes in as `Null`.
    fn replay(
        case: &str,
        file: &str,
        session: &str,
        records: &[Value],
        exit: bool,
    ) -> Vec<AgentEvent> {
        let frames = json_lines(&recording(case).join(file));
        let mut projector = Projector::new(SEG, session, binding());
        let mut events = Vec::new();
        for frame in &frames {
            let line = &frame["line"];
            if !line.is_object() || frame["dir"] != "a2c" {
                continue;
            }
            let kind = line["type"].as_str().unwrap_or_default();
            let message = &line["message"];
            match kind {
                "message_start" if message["role"] == "user" => events.extend(
                    projector.user_started(message, UserMessageSource::Prompt, None, None),
                ),
                "message_start" if message["role"] == "assistant" => {
                    events.extend(projector.assistant_started(message, None))
                }
                "message_update" => events.extend(projector.assistant_update(
                    message,
                    &line["assistantMessageEvent"],
                    None,
                )),
                "message_end" => {
                    events.extend(projector.message_ended(
                        message,
                        None,
                        UserMessageSource::Prompt,
                        None,
                    ));
                    events.extend(projector.bind(records));
                }
                "tool_execution_start" => events.extend(projector.tool_started(line)),
                "tool_execution_update" => events.extend(projector.tool_updated(line)),
                "tool_execution_end" => events.extend(projector.tool_ended(line)),
                "compaction_start" => events.extend(projector.compaction_started(None)),
                "compaction_end" => {
                    events.extend(projector.compaction_ended(line).0);
                    events.extend(projector.bind(records));
                }
                "agent_settled" => {
                    events.extend(projector.settle(line["aborted"].as_bool() == Some(true)))
                }
                _ => {}
            }
        }
        if exit {
            events.extend(projector.finish(records));
        }
        events
    }

    /// The item IDs history reads from the session file at `path`.
    fn history_ids(path: &Path) -> BTreeSet<ItemId> {
        pi_session_events(path, SEG)
            .1
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item.id),
                _ => None,
            })
            .collect()
    }

    /// The bodies `events` leave, by (rebound) item id.
    fn bodies(events: &[AgentEvent]) -> BTreeMap<ItemId, ItemBody> {
        let mut bodies = BTreeMap::new();
        for event in events {
            match event {
                AgentEvent::ItemUpsert { item } => {
                    bodies.insert(item.id.clone(), item.body.clone());
                }
                AgentEvent::ItemRebind { from, to } => {
                    if let Some(body) = bodies.remove(from) {
                        bodies.insert(to.clone(), body);
                    }
                }
                AgentEvent::ItemClose {
                    item_id,
                    status: ItemStatus::Retracted,
                } => {
                    bodies.remove(item_id);
                }
                _ => {}
            }
        }
        bodies
    }

    /// The native id of every tool call among `bodies`.
    fn native_ids(bodies: &BTreeMap<ItemId, ItemBody>) -> BTreeMap<&ItemId, Option<&str>> {
        bodies
            .iter()
            .filter_map(|(id, body)| match body {
                ItemBody::ToolCall(call) => Some((id, native_call_id(call))),
                _ => None,
            })
            .collect()
    }

    /// A process that wrote its whole session file: live and history agree
    /// item for item, on the tool calls' native ids too, and nothing is left
    /// provisional.
    fn assert_parity(case: &str, session: &str) -> BTreeMap<ItemId, ItemStatus> {
        let path = transcript_path(case, session);
        let records = json_lines(&path);
        let events = replay(case, "wire.ndjson", session, &records, true);
        let live = reduce(&events);
        let live_ids: BTreeSet<ItemId> = live.keys().cloned().collect();
        assert_eq!(live_ids, history_ids(&path), "{case}");
        let (told, kept) = (bodies(&events), bodies(&pi_session_events(&path, SEG).1));
        assert_eq!(native_ids(&told), native_ids(&kept), "{case}");
        assert!(native_ids(&told).values().all(Option::is_some), "{case}");
        for id in &live_ids {
            assert!(!id.as_str().contains(":~"), "{case}: {id} stayed provisional");
            assert!(id.as_str().starts_with(&format!("{SEG}:pi:{session}:")), "{id}");
        }
        live
    }

    #[test]
    fn repeated_prompts_get_one_item_each() {
        let live = assert_parity("1.10.0/repeated-prompt", "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8");
        assert_eq!(live.len(), 4);
    }

    #[test]
    fn a_cleared_queue_records_nothing_and_an_aborted_stream_keeps_its_text() {
        let live = assert_parity(
            "1.10.0/streaming-behavior",
            "e01c4a83-043e-448d-a927-dc94f59350f6",
        );
        // Two prompts, two replies: the queued and steered prompts were cleared.
        assert_eq!(live.len(), 4);
    }

    #[test]
    fn a_stop_during_a_tool_fails_the_call_and_adds_no_empty_message() {
        let session = "4d27f94b-8c44-46b1-a350-2cb8d9c731ef";
        let live = assert_parity("1.10.0/stop-during-tool", session);
        let tools: Vec<_> = live
            .values()
            .filter(|status| **status == ItemStatus::Failed)
            .collect();
        assert_eq!(tools.len(), 1, "the aborted bash call");
        assert_eq!(live.len(), 2, "the prompt and the call");
    }

    #[test]
    fn an_interrupted_stream_binds_its_partial_text() {
        assert_parity("1.10.0/interrupted-stream", "37de0df7-4e2d-4b30-904a-437ff24494ea");
        let session = only_transcript("1.5.1/interrupted-stream");
        let records = json_lines(&session);
        let id = header_of(&records);
        let events = replay("1.5.1/interrupted-stream", "wire.ndjson", &id, &records, true);
        let live: BTreeSet<ItemId> = reduce(&events).keys().cloned().collect();
        assert_eq!(live, history_ids(&session));
    }

    #[test]
    fn a_failure_is_an_error_item_of_the_message() {
        let session = "5040f53b-9ceb-4a60-bde4-08d8e677179f";
        let live = assert_parity("1.10.0/failure", session);
        assert!(live.keys().any(|id| id.as_str().ends_with(":error")));
        let records = json_lines(&transcript_path("1.10.0/failure", session));
        let error = replay("1.10.0/failure", "wire.ndjson", session, &records, true)
            .into_iter()
            .find_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match item.body {
                    ItemBody::Error { failure } => Some(failure),
                    _ => None,
                },
                _ => None,
            })
            .expect("an error item");
        assert_eq!(error.class, codeg_protocol::agent::FailureClass::Auth);
    }

    #[test]
    fn an_invalid_model_fails_the_turn_with_a_request_error() {
        assert_parity(
            "1.10.0/failure-invalid-model",
            "25420300-4cb7-4902-af94-3c9f83edf15f",
        );
    }

    #[test]
    fn bash_execution_entries_are_history_s_alone() {
        // Codeg sends no RPC `bash`: the runs this file holds were made
        // elsewhere, and only history shows them.
        let case = "1.10.0/bash-execution";
        let session = "4e814a38-d329-431d-843d-986d84ba1942";
        let path = transcript_path(case, session);
        let records = json_lines(&path);
        let events = replay(case, "wire.ndjson", session, &records, true);
        let live: BTreeSet<ItemId> = reduce(&events).keys().cloned().collect();
        let history = history_ids(&path);
        assert_eq!(live.len(), 2, "the prompt and the reply");
        assert!(live.is_subset(&history));
        assert_eq!(history.len(), 4, "and the two runs");
    }

    #[test]
    fn a_compaction_is_one_item_bound_to_its_entry() {
        let case = "1.10.0/compact";
        let session = "15615b7e-ea30-4130-9add-d0dcd7cfb5c0";
        assert_parity(case, session);

        // It is what history has: the divider's frame, with the size before.
        let path = transcript_path(case, session);
        let events = replay(case, "wire.ndjson", session, &json_lines(&path), true);
        let compactions = |events: &[AgentEvent]| -> Vec<(ItemId, Value)> {
            bodies(events)
                .into_iter()
                .filter_map(|(id, body)| match body {
                    ItemBody::Unmodelled { frame, payload, .. } if frame == COMPACTION_FRAME => {
                        let tokens = "/meta/contextCompaction/preTokens";
                        Some((id, payload?.pointer(tokens)?.clone()))
                    }
                    _ => None,
                })
                .collect()
        };
        let live = compactions(&events);
        assert_eq!(live, compactions(&pi_session_events(&path, SEG).1));
        assert!(matches!(&live[..], [(_, tokens)] if tokens.is_u64()), "{live:?}");
    }

    #[test]
    fn nothing_to_compact_leaves_no_item() {
        let case = "1.10.0/compact-nothing-to-compact";
        let session = "9bac0a3e-790d-4eaf-9f8b-f64056896a55";
        let path = transcript_path(case, session);
        let records = json_lines(&path);
        let events = replay(case, "wire.ndjson", session, &records, true);
        let retracted = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::ItemClose {
                        item_id,
                        status: ItemStatus::Retracted
                    } if item_id.as_str().contains("~compaction@0")
                )
            })
            .count();
        assert_eq!(retracted, 1);
        assert_eq!(
            reduce(&events).keys().cloned().collect::<BTreeSet<_>>(),
            history_ids(&path)
        );
    }

    #[test]
    fn closing_stdin_mid_stream_binds_the_partial_message_from_the_file() {
        // Deltas without `message`, then no `message_end`: the stream is
        // the one `message_start` opened, and the file has it aborted.
        for version in ["1.10.0", "1.5.1"] {
            let case = format!("{version}/shutdown-mid-stream");
            let path = only_transcript(&case);
            let records = json_lines(&path);
            let session = header_of(&records);
            let events = replay(&case, "wire.ndjson", &session, &records, true);
            let appended = events
                .iter()
                .filter(|event| matches!(event, AgentEvent::ItemAppendText { .. }))
                .count();
            assert!(appended > 0, "{case}: the deltas streamed");
            let live = reduce(&events);
            assert!(!live.is_empty(), "{case}");
            assert_eq!(
                live.keys().cloned().collect::<BTreeSet<_>>(),
                history_ids(&path),
                "{case}"
            );
        }
    }

    #[test]
    fn a_shutdown_during_a_tool_takes_the_result_from_the_file() {
        let session = "26e80182-a8b3-49ae-a113-9eb69ec75515";
        let live = assert_parity("1.10.0/shutdown-during-tool", session);
        assert!(live.values().all(|status| !is_open(*status)));
    }

    #[test]
    fn a_fresh_fork_keys_copied_entries_by_its_own_session() {
        let case = "1.10.0/fork";
        let fork = "e2b2b93b-9d33-4c0e-9294-b80482d136d0";
        let seed = "38d6cb4c-73e3-4717-8ad2-5f472d76c789";
        let fork_path = transcript_path(case, fork);
        let records = json_lines(&fork_path);
        let events = replay(case, "wire.fresh-fork.ndjson", fork, &records, true);
        let live: BTreeSet<ItemId> = reduce(&events).keys().cloned().collect();
        let fork_history = history_ids(&fork_path);
        assert!(!live.is_empty());
        assert!(live.is_subset(&fork_history));
        // The copied entries keep their ids, under the fork's session.
        let seed_history = history_ids(&transcript_path(case, seed));
        assert!(fork_history.is_disjoint(&seed_history));
    }

    #[test]
    fn a_resumed_session_appends_items_of_the_same_session() {
        for (case, file) in [
            ("1.10.0/resume", "wire.ndjson"),
            ("1.10.0/resume-model-fallback", "wire.ndjson"),
            ("1.5.1/resume", "wire.ndjson"),
        ] {
            let path = only_transcript(case);
            let records = json_lines(&path);
            let session = header_of(&records);
            let events = replay(case, file, &session, &records, true);
            let live: BTreeSet<ItemId> = reduce(&events).keys().cloned().collect();
            assert_eq!(live.len(), 2, "{case}: the prompt and the reply");
            assert!(live.is_subset(&history_ids(&path)), "{case}");
        }
    }

    #[test]
    fn a_session_dir_shared_between_instances_binds_in_either_file() {
        let case = "1.10.0/p4-shared-session-dir";
        let b = "35ab9ec5-d428-4858-9766-dba50259c349";
        assert_parity(case, b);
        let a = "b99595c4-def2-447b-916a-9b5c81ffba13";
        let path = transcript_path(case, a);
        let records = json_lines(&path);
        let events = replay(case, "wire.b-resume-a.ndjson", a, &records, true);
        let live: BTreeSet<ItemId> = reduce(&events).keys().cloned().collect();
        assert_eq!(live.len(), 2);
        assert!(live.is_subset(&history_ids(&path)));
    }

    #[test]
    fn delta_only_updates_continue_the_stream_with_utf8_byte_offsets() {
        let mut projector = Projector::new(SEG, "s", binding());
        let message = json!({"role": "assistant", "content": [], "timestamp": 7});
        projector.assistant_started(&message, None);
        let delta = |text: &str| json!({"type": "text_delta", "contentIndex": 0, "delta": text});
        // As Pi sends them: no `message`.
        let first = projector.assistant_update(&Value::Null, &delta("héllo"), None);
        let second = projector.assistant_update(&Value::Null, &delta(" wörld"), None);
        match &first[..] {
            [AgentEvent::ItemUpsert { item }] => {
                assert_eq!(item.at, DateTime::from_timestamp_millis(7));
                assert!(item.id.as_str().starts_with(&format!("{SEG}:pi:s:~")));
            }
            other => panic!("expected the part to open, got {other:?}"),
        }
        match &second[..] {
            [AgentEvent::ItemAppendText {
                from,
                text,
                channel: TextChannel::Text,
                ..
            }] => {
                assert_eq!(*from, "héllo".len() as u64);
                assert_eq!(*from, 6);
                assert_eq!(text, " wörld");
            }
            other => panic!("expected one append, got {other:?}"),
        }
        // A message with another timestamp is another stream.
        let next = json!({"role": "assistant", "content": [], "timestamp": 8});
        let restarted = projector.assistant_update(&next, &delta("again"), None);
        assert!(restarted.iter().any(|event| matches!(
            event,
            AgentEvent::ItemClose { status: ItemStatus::Retracted, .. }
        )));
    }

    #[test]
    fn a_bare_start_opens_nothing_and_a_dropped_part_is_retracted() {
        let mut projector = Projector::new(SEG, "s", binding());
        let streaming = json!({"role": "assistant", "content": [], "timestamp": 9});
        projector.assistant_started(&streaming, None);
        let start = json!({"type": "thinking_start", "contentIndex": 0});
        assert!(projector.assistant_update(&Value::Null, &start, None).is_empty());
        let empty_end = json!({"type": "thinking_end", "contentIndex": 0, "content": ""});
        assert!(projector.assistant_update(&Value::Null, &empty_end, None).is_empty());
        let delta = json!({"type": "text_delta", "contentIndex": 1, "delta": "draft"});
        projector.assistant_update(&Value::Null, &delta, None);
        // An extension replaced the message: block 1 is gone.
        let final_message = json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "final"}],
            "stopReason": "stop",
            "timestamp": 9
        });
        let events = projector.assistant_ended(&final_message, None);
        let draft = ids::live_id(
            SEG,
            "s",
            LiveRef::Message {
                role: "assistant",
                timestamp: 9,
            },
            Part::Content(1),
        );
        assert!(events.contains(&AgentEvent::ItemClose {
            item_id: draft,
            status: ItemStatus::Retracted
        }));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ItemUpsert { item } if item.id.as_str().ends_with(":0")
                && item.status == ItemStatus::Completed
        )));
    }

    #[test]
    fn a_tool_call_streams_from_the_event_fields_alone() {
        let mut projector = Projector::new(SEG, "s", binding());
        let message = json!({"role": "assistant", "content": [], "timestamp": 3});
        projector.assistant_started(&message, None);
        let start = json!({"type": "toolcall_start", "contentIndex": 0, "id": "call-1",
                           "toolName": "bash"});
        let opened = projector.assistant_update(&Value::Null, &start, None);
        let delta = json!({"type": "toolcall_delta", "contentIndex": 0, "delta": "{\"command\""});
        let streamed = projector.assistant_update(&Value::Null, &delta, None);
        let end = json!({"type": "toolcall_end", "contentIndex": 0,
                         "toolCall": {"id": "call-1", "name": "bash",
                                      "arguments": {"command": "ls"}}});
        let ended = projector.assistant_update(&Value::Null, &end, None);
        match &opened[..] {
            [AgentEvent::ItemUpsert { item }] => match &item.body {
                ItemBody::ToolCall(call) => {
                    assert_eq!(call.name, "bash");
                    assert_eq!(native_call_id(call), Some("call-1"));
                }
                other => panic!("not a tool call: {other:?}"),
            },
            other => panic!("expected the call to open, got {other:?}"),
        }
        assert!(matches!(
            &streamed[..],
            [AgentEvent::ItemAppendText {
                channel: TextChannel::Input,
                ..
            }]
        ));
        match &ended[..] {
            [AgentEvent::ItemUpsert { item }] => match &item.body {
                ItemBody::ToolCall(call) => {
                    assert_eq!(call.input, Some(json!({"command": "ls"})));
                    assert_eq!(call.input_streaming, None);
                    assert_eq!(native_call_id(call), Some("call-1"));
                }
                other => panic!("not a tool call: {other:?}"),
            },
            other => panic!("expected the arguments, got {other:?}"),
        }
        // `tool_execution_*` finds it by `toolCallId`.
        let result = json!({"toolCallId": "call-1", "isError": false,
                            "result": {"content": [{"type": "text", "text": "a.rs"}]}});
        assert_eq!(projector.tool_ended(&result).len(), 1);
    }

    /// A session whose first reply was cut off, whose second went on after a
    /// cut-off tool call, and whose last was cut off with nothing in it.
    fn cut_off_session() -> Vec<Value> {
        let reply = |stop: &str, content: Value, timestamp: i64| {
            json!({"role": "assistant", "content": content, "stopReason": stop,
                   "usage": {"input": 100, "output": 4096}, "timestamp": timestamp})
        };
        let text = |text: &str| json!([{"type": "text", "text": text}]);
        let call = json!([{"type": "toolCall", "id": "c1", "name": "bash",
                           "arguments": {"command": "ls"}}]);
        let messages = [
            ("u1", json!({"role": "user", "content": "go", "timestamp": 1})),
            ("a1", reply("length", text("The answer so far is"), 2)),
            ("u2", json!({"role": "user", "content": "continue", "timestamp": 3})),
            ("a2", reply("length", call, 4)),
            (
                "r2",
                json!({"role": "toolResult", "toolCallId": "c1", "toolName": "bash",
                       "isError": true, "content": text("truncated"), "timestamp": 5}),
            ),
            ("a3", reply("stop", text("done"), 6)),
            ("u3", json!({"role": "user", "content": "more", "timestamp": 7})),
            ("a4", reply("length", json!([]), 8)),
        ];
        let mut records = vec![json!({"type": "session", "version": 3, "id": "cut",
                                      "timestamp": "2026-12-24T00:00:00.000Z", "cwd": "/w"})];
        let mut parent = Value::Null;
        for (id, message) in messages {
            records.push(json!({"type": "message", "id": id, "parentId": parent,
                                "timestamp": "2026-12-24T00:00:01.000Z", "message": message}));
            parent = json!(id);
        }
        records
    }

    /// The error items of `events` as (id at the end, message).
    fn errors(events: &[AgentEvent]) -> Vec<(String, String)> {
        let mut errors: Vec<(ItemId, String)> = Vec::new();
        for event in events {
            match event {
                AgentEvent::ItemUpsert { item } => {
                    if let ItemBody::Error { failure } = &item.body {
                        errors.push((item.id.clone(), failure.message.clone()));
                    }
                }
                AgentEvent::ItemRebind { from, to } => {
                    for (id, _) in &mut errors {
                        if id == from {
                            *id = to.clone();
                        }
                    }
                }
                _ => {}
            }
        }
        errors
            .into_iter()
            .map(|(id, message)| (id.to_string(), message))
            .collect()
    }

    #[test]
    fn a_cut_off_reply_says_why_it_stops_as_history_does() {
        let records = cut_off_session();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026_cut.jsonl");
        let lines: Vec<String> = records.iter().map(Value::to_string).collect();
        fs::write(&path, lines.join("\n")).unwrap();
        let (session, history) = pi_session_events(&path, SEG);
        let said = "Response was truncated: the model reached its output token limit \
                    (4096 output tokens).";
        let expected = vec![
            (format!("{SEG}:pi:cut:a1:error"), said.to_owned()),
            (format!("{SEG}:pi:cut:a4:error"), said.to_owned()),
        ];
        assert_eq!(errors(&history), expected);

        // Bound as Pi persists, and only from the file at the end.
        for bind_as_it_goes in [true, false] {
            let mut projector = Projector::new(SEG, session.as_str(), binding());
            let mut events = Vec::new();
            for record in &records[1..] {
                let message = &record["message"];
                let source = UserMessageSource::Prompt;
                match message["role"].as_str() {
                    Some("user") => {
                        events.extend(projector.settle(false));
                        events.extend(projector.user_started(message, source, None, None));
                    }
                    Some("assistant") => events.extend(projector.assistant_started(message, None)),
                    _ => {}
                }
                events.extend(projector.message_ended(message, None, source, None));
                if bind_as_it_goes {
                    events.extend(projector.bind(&records));
                }
            }
            events.extend(projector.settle(false));
            events.extend(projector.finish(&records));
            assert_eq!(errors(&events), expected, "{bind_as_it_goes}");
            assert_eq!(
                reduce(&events).keys().cloned().collect::<BTreeSet<_>>(),
                history_ids(&path),
                "{bind_as_it_goes}"
            );
        }
    }

    #[test]
    fn a_stopped_run_blames_no_token_limit() {
        let mut projector = Projector::new(SEG, "s", binding());
        let message = json!({"role": "assistant", "stopReason": "length", "timestamp": 2,
                             "content": [{"type": "text", "text": "so far"}]});
        projector.assistant_ended(&message, None);
        assert!(errors(&projector.settle(true)).is_empty());
        // The next message the user sends comes after the line, as in history.
        projector.assistant_ended(&message, None);
        let steer = json!({"role": "user", "content": "and", "timestamp": 3});
        let events = projector.user_started(&steer, UserMessageSource::Steer, None, None);
        assert_eq!(errors(&events).len(), 1);
        assert!(matches!(
            events.last(),
            Some(AgentEvent::ItemUpsert { item })
                if matches!(item.body, ItemBody::UserMessage { .. })
        ));
        assert!(errors(&projector.settle(false)).is_empty());
    }

    #[test]
    fn blank_parts_and_messages_are_no_items() {
        let mut projector = Projector::new(SEG, "s", binding());
        let blank = json!({"role": "user", "content": " ", "timestamp": 1});
        let source = UserMessageSource::Prompt;
        assert!(projector.user_started(&blank, source, None, None).is_empty());
        assert!(projector.message_ended(&blank, None, source, None).is_empty());
        let note = json!({"role": "custom", "customType": "x", "display": true,
                          "content": "", "timestamp": 2});
        assert!(projector.message_ended(&note, None, source, None).is_empty());
        assert!(!projector.has_unbound());

        let message = json!({"role": "assistant", "content": [], "timestamp": 3});
        projector.assistant_started(&message, None);
        let delta = json!({"type": "thinking_delta", "contentIndex": 0, "delta": "\n"});
        let opened = projector.assistant_update(&Value::Null, &delta, None);
        assert_eq!(opened.len(), 1);
        let ended = projector.assistant_ended(
            &json!({"role": "assistant", "stopReason": "stop", "timestamp": 3, "content": [
                {"type": "thinking", "thinking": "\n"}, {"type": "text", "text": "Done."}]}),
            None,
        );
        assert!(matches!(
            &ended[..],
            [
                AgentEvent::ItemClose { status: ItemStatus::Retracted, .. },
                AgentEvent::ItemUpsert { item },
            ] if item.body == ItemBody::AssistantText { text: "Done.".to_owned() }
        ));
    }

    #[test]
    fn a_prompt_and_a_result_read_as_the_parser_reads_them() {
        let picture = json!({"type": "image", "data": "QUJD", "mimeType": "image/png"});
        let content = json!([
            picture,
            {"type": "text", "text": "Look"},
            {"type": "text", "text": " here."},
        ]);
        assert_eq!(
            user_blocks(Some(&content)),
            [
                UserBlock::Text {
                    text: "Look here.".to_owned(),
                },
                UserBlock::Image {
                    data: "QUJD".to_owned(),
                    mime_type: "image/png".to_owned(),
                    uri: None,
                },
            ]
        );
        let patch = "--- a.txt\n+++ a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let receipt = json!([{"type": "text", "text": "Replaced 1 block."}]);
        let edit = json!({"content": receipt, "details": {"patch": patch}});
        assert_eq!(result_output(&edit).as_deref(), Some(patch));
        let plain = json!({"content": receipt, "details": {"patch": "not a diff"}});
        assert_eq!(result_output(&plain).as_deref(), Some("Replaced 1 block."));
        assert_eq!(result_output(&json!({"content": []})), None);
    }

    #[test]
    fn a_bash_run_succeeds_only_with_exit_code_0() {
        let run = json!({"command": "ls", "output": "a", "exitCode": 0});
        assert_eq!(bash_status(&run), ItemStatus::Completed);
        assert_eq!(bash_output(&run).as_deref(), Some("a"));
        let stopped = json!({"command": "ls", "output": "a", "cancelled": true,
                             "truncated": true});
        assert_eq!(bash_status(&stopped), ItemStatus::Failed);
        assert_eq!(
            bash_output(&stopped).as_deref(),
            Some("a\n[cancelled]\n[output truncated by pi]")
        );
        assert_eq!(bash_status(&json!({"exitCode": 2})), ItemStatus::Failed);
    }

    #[test]
    fn the_cursor_stops_at_the_last_bound_entry() {
        let mut projector = Projector::new(SEG, "s", binding());
        let user = json!({"role": "user", "content": "hi", "timestamp": 1});
        projector.message_ended(&user, None, UserMessageSource::Prompt, None);
        // The answer already holds the next message, whose frames the
        // session hasn't handled yet.
        let entries = [
            json!({"type": "message", "id": "u1", "parentId": null, "message": user}),
            json!({"type": "message", "id": "a1", "parentId": "u1",
                   "message": {"role": "assistant", "content": [], "timestamp": 2}}),
        ];
        let events = projector.bind(&entries);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(projector.cursor(), Some("u1"));
        // Nothing bound: the cursor stays.
        projector.bind(&entries[1..]);
        assert_eq!(projector.cursor(), Some("u1"));
    }

    #[test]
    fn a_process_killed_before_pi_wrote_retracts_the_provisional_items() {
        let mut projector = Projector::new(SEG, "s", binding());
        let user = json!({
            "role": "user",
            "content": [{"type": "text", "text": "hi"}],
            "timestamp": 1,
        });
        projector.user_started(&user, UserMessageSource::Prompt, Some("op-1".into()), None);
        projector.message_ended(&user, None, UserMessageSource::Prompt, Some("op-1".into()));
        let events = projector.finish(&[]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AgentEvent::ItemClose {
                status: ItemStatus::Retracted,
                ..
            }
        ));
    }

    fn header_of(records: &[Value]) -> String {
        records
            .iter()
            .find(|record| record["type"] == "session")
            .and_then(|header| header["id"].as_str())
            .expect("a header")
            .to_owned()
    }
}
