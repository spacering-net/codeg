//! claude driver: `items` (task D7).
//!
//! Stream-json frames → contract items, keyed exactly as history keys the
//! same items (`codeg_history::item_ids::claude`), so a live session and the
//! transcript read back give one set of ids:
//!
//! - A text or thinking block streams under its provisional id
//!   (`~s:<api_message_id>:<index>`): it is upserted on its first
//!   non-blank delta (a block of only whitespace makes no item, as in
//!   history), then grows by `item.append_text` (`from` in UTF-8 bytes).
//!   Its `assistant` frame, which arrives while it is its message's only open
//!   block, binds it to `a:<uuid>:<index>` (`item.rebind`) and upserts the
//!   final text; `content_block_stop` closes it. A thinking block the frame
//!   lists in `narration_block_indexes` is reply text.
//! - A tool call is `t:<id>` from its `content_block_start`; its arguments
//!   stream on the `input` channel, its frame upserts the canonical input
//!   (`canonical_file_tool_input`, `canonical_tool`), its `tool_result`
//!   gives the output, the images, the status and, from `tool_use_result`,
//!   the diff a `structuredPatch` describes. A subagent's result is its
//!   report alone, without what the CLI adds for the model, cleaned by the
//!   parser's own functions, so the live card reads as the reopened one.
//! - `abandoned_blocks` on a `message_stop` retracts every block of that
//!   message from that index on that never had its frame, a cut tool call
//!   included (never a failed tool call). A block still unframed when its
//!   turn ends is retracted too: the transcript never holds it.
//! - Derived items: an `Agent`/`Task` call has its `subagent` item
//!   `<call id>:subagent` (as history derives it); `TodoWrite` its `todo`
//!   item `<call id>:todo` and `ExitPlanMode` its `plan` item
//!   `<call id>:plan`; a task the CLI runs in the background its
//!   `background_task` item `<call id>:background`. A subagent's own items
//!   (`parent_tool_use_id`) nest under its call.
//! - Background work outlives the turn: a background subagent, its items and
//!   the background task stay open until `task_notification` (or the task
//!   leaving `background_tasks_changed`) ends them. How one that left ended is
//!   what `task_updated` or the notification says, before or after it left;
//!   until one does, it reads completed. A task that started in the foreground
//!   is one once the CLI says it moved there (`task_updated`, or
//!   `background_tasks_changed` listing it).
//! - A compaction shows from its start under an id of its own
//!   (`compaction:<status uuid>`); its boundary binds it to `t:<uuid>`, the id
//!   history gives it (see [`super::compaction`]).
//! - What only the live stream has: the memories the CLI recalled, as a
//!   finished call; what a command answered ([`Items::reply`]); and notices
//!   ([`Items::notice`]).
//!
//! [`Items`] only builds events; the turn state decides which turn they
//! belong to and delivers them.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use codeg_history::canonical::canonical_tool;
use codeg_history::history_events::NATIVE_CALL_ID_KEY;
use codeg_history::item_ids::claude::{self as item_ids, LiveRef};
use codeg_history::models::ContentBlock;
use codeg_history::parsers::claude::{
    background_task_marker, canonical_file_tool_input, extract_tool_result_text,
    extract_user_content, unwrap_notes_without_report, BACKGROUND_RESULT_MAX_CHARS,
};
use codeg_history::parsers::truncate_str;
use codeg_protocol::agent::{
    AgentEvent, BackgroundTaskKind, DiffHunk, Failure, FailureClass, FileChange, FileOp, Image,
    Item, ItemBody, ItemId, ItemStatus, Location, StopReason, TextChannel, TodoEntry, TodoStatus,
    ToolCall, ToolCanonical, TurnId, UserBlock, UserMessageSource,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};

use super::compaction::{self, Compaction};
use super::notices::Announcement;
use super::schedule::Schedule;
use super::transport::{AssistantMessage, StreamEvent, StreamEventMessage};

/// What a session's item ids are keyed under.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Keys {
    segment: String,
    session: String,
}

impl Keys {
    fn live(&self, native: LiveRef<'_>) -> ItemId {
        item_ids::live_id(&self.segment, &self.session, native)
    }

    fn tool(&self, id: &str) -> ItemId {
        self.live(LiveRef::ToolUse { id })
    }

    /// A background task no tool call names.
    fn task(&self, task_id: &str) -> ItemId {
        ItemId::new(format!(
            "{}:{}:{}:task:{task_id}",
            self.segment,
            item_ids::PROVIDER,
            self.session
        ))
    }

    /// A compaction no boundary names yet, by the uuid of the status that
    /// announced it.
    fn compaction(&self, uuid: &str) -> ItemId {
        ItemId::new(format!(
            "{}:{}:{}:compaction:{uuid}",
            self.segment,
            item_ids::PROVIDER,
            self.session
        ))
    }

    /// A notice, which only the live stream has.
    fn notice(&self) -> ItemId {
        ItemId::new(format!(
            "{}:{}:{}:~n:{}",
            self.segment,
            item_ids::PROVIDER,
            self.session,
            uuid::Uuid::new_v4()
        ))
    }
}

fn derived(id: &ItemId, suffix: &str) -> ItemId {
    ItemId::new(format!("{id}:{suffix}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StreamKind {
    Text,
    Thinking,
    Tool(String),
}

/// A content block of a message still streaming.
#[derive(Debug)]
struct Stream {
    api_message_id: String,
    index: u32,
    kind: StreamKind,
    /// The id it has now: provisional until its frame binds it.
    id: ItemId,
    turn_id: Option<TurnId>,
    parent_id: Option<ItemId>,
    /// Text held back while it is only whitespace.
    pending: String,
    /// Bytes of text sent so far.
    len: u64,
    /// An item exists under `id`.
    upserted: bool,
    /// Its `assistant` frame arrived.
    framed: bool,
}

/// A tool call and what hangs off it.
#[derive(Debug)]
struct Tool {
    item: Item,
    /// Bytes of streamed input so far.
    input_len: u64,
    framed: bool,
    closed: bool,
    /// The call runs in the background (a background subagent or shell).
    background: bool,
    subagent: Option<Item>,
}

/// A task the CLI runs in the background.
#[derive(Debug)]
struct Task {
    tool_use_id: Option<String>,
    item: Item,
    /// How it ended, once `task_updated` said.
    ended: Option<ItemStatus>,
}

/// A task that ended by leaving the list, and what closed with it: how it
/// ended may be told after.
#[derive(Debug)]
struct LeftTask {
    item: Item,
    subagent: Option<Item>,
    /// The subagent's own calls that were still open.
    calls: Vec<ItemId>,
}

/// The stream → item state of one session.
#[derive(Debug)]
pub struct Items {
    keys: Keys,
    streams: Vec<Stream>,
    tools: HashMap<String, Tool>,
    /// Background tasks still running, by task id.
    tasks: HashMap<String, Task>,
    /// Background tasks that left the list before their notification, by task
    /// id.
    left: HashMap<String, LeftTask>,
    /// The calls that launched the background agents, by task id.
    launched: HashMap<String, Item>,
    /// Where the background commands write what they print, by task id.
    output_files: HashMap<String, String>,
    /// What `background_tasks_changed` last said of each task.
    task_info: HashMap<String, Value>,
    /// The `task_started` of the tasks running in the foreground, and the
    /// turn they started in, by task id.
    foreground: HashMap<String, (Value, Option<TurnId>)>,
    /// The message the last `message_start` opened, for stream events that
    /// don't name theirs.
    last_api_message_id: Option<String>,
    /// The compaction running, or done and waiting for its summary.
    compaction: Option<Compaction>,
    schedule: Schedule,
}

impl Items {
    pub fn new(segment: &str, session_id: &str) -> Self {
        Self {
            keys: Keys {
                segment: segment.to_string(),
                session: session_id.to_string(),
            },
            streams: Vec::new(),
            tools: HashMap::new(),
            tasks: HashMap::new(),
            left: HashMap::new(),
            launched: HashMap::new(),
            output_files: HashMap::new(),
            task_info: HashMap::new(),
            foreground: HashMap::new(),
            last_api_message_id: None,
            compaction: None,
            schedule: Schedule::default(),
        }
    }

    /// The session ids are keyed by changed (`/clear`).
    pub fn set_session(&mut self, session_id: &str) {
        self.keys.session = session_id.to_string();
    }

    pub fn session_id(&self) -> &str {
        &self.keys.session
    }

    /// The id of the user message `uuid` (a prompt or a steer).
    pub fn prompt_id(&self, uuid: &str) -> ItemId {
        self.keys.live(LiveRef::Prompt { uuid })
    }

    /// Whether a background task is still running.
    pub fn background_running(&self) -> bool {
        !self.tasks.is_empty()
    }

    /// [`Schedule::waits_until`].
    pub fn waits_until(&self) -> Option<DateTime<Utc>> {
        self.schedule.waits_until()
    }

    /// Whether the agent `agent_id` works on when the open turn ends: it is a
    /// background task, or at work for one, at any depth. An agent without a
    /// task is one of a workflow, which runs in the background.
    pub fn runs_in_background(&self, agent_id: &str) -> bool {
        if !self.tasks.contains_key(agent_id) && !self.foreground.contains_key(agent_id) {
            return self.background_running();
        }
        let mut agent = agent_id;
        for _ in 0..=self.foreground.len() {
            if self.tasks.contains_key(agent) {
                return true;
            }
            let Some((started, _)) = self.foreground.get(agent) else {
                break;
            };
            agent = text_field(started, "parent_task_id");
        }
        false
    }

    /// The turn a subagent's frame belongs to: its call's.
    fn call_turn(&self, parent_tool_use_id: Option<&str>) -> Option<Option<TurnId>> {
        let call = parent_tool_use_id?;
        self.tools.get(call).map(|tool| tool.item.turn_id.clone())
    }

    // -----------------------------------------------------------------------
    // User messages.
    // -----------------------------------------------------------------------

    /// The user message `uuid`, as Codeg sent it (a prompt or a steer).
    pub fn user_message(
        &self,
        uuid: &str,
        source: UserMessageSource,
        content: Vec<UserBlock>,
        op_id: Option<&str>,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        out.push(AgentEvent::ItemUpsert {
            item: item(
                self.prompt_id(uuid),
                turn_id.cloned(),
                None,
                ItemStatus::Completed,
                ItemBody::UserMessage {
                    source,
                    content,
                    op_id: op_id.map(str::to_string),
                },
            ),
        });
    }

    /// A user message the CLI took in that Codeg didn't send (a peer
    /// session's), from its frame. Nothing when it holds no text or image.
    pub fn user_message_from_frame(
        &self,
        uuid: &str,
        raw: &Value,
        source: UserMessageSource,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        let content: Vec<UserBlock> = extract_user_content(raw)
            .into_iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } if !text.trim().is_empty() => {
                    Some(UserBlock::Text { text })
                }
                ContentBlock::Image {
                    data,
                    mime_type,
                    uri,
                } => Some(UserBlock::Image {
                    data,
                    mime_type,
                    uri,
                }),
                _ => None,
            })
            .collect();
        if content.is_empty() {
            return;
        }
        self.user_message(uuid, source, content, None, turn_id, out);
    }

    // -----------------------------------------------------------------------
    // What only the live stream has.
    // -----------------------------------------------------------------------

    /// A notice for the user.
    pub fn notice(
        &self,
        notice: Announcement,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        out.push(AgentEvent::ItemUpsert {
            item: item(
                self.keys.notice(),
                turn_id.cloned(),
                None,
                ItemStatus::Completed,
                ItemBody::Notice {
                    severity: notice.severity,
                    text: notice.text,
                    detail: notice.detail,
                    code: None,
                    params: BTreeMap::new(),
                },
            ),
        });
    }

    /// Reply text no assistant frame has (a command's answer), from the
    /// message `uuid`.
    pub fn reply(
        &self,
        uuid: &str,
        text: &str,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        out.push(AgentEvent::ItemUpsert {
            item: item(
                self.keys.live(LiveRef::Block { uuid, index: 0 }),
                turn_id.cloned(),
                None,
                ItemStatus::Completed,
                ItemBody::AssistantText {
                    text: text.to_string(),
                },
            ),
        });
    }

    /// `system/memory_recall`: the memories the CLI gave the model, as a
    /// finished call: the files, or the text it made of them.
    pub fn memory_recall(&self, raw: &Value, turn_id: Option<&TurnId>, out: &mut Vec<AgentEvent>) {
        let memories = raw.get("memories").and_then(Value::as_array);
        let (uuid, Some(memories)) = (text_field(raw, "uuid"), memories) else {
            return;
        };
        if uuid.is_empty() || memories.is_empty() {
            return;
        }
        let synthesized = text_field(raw, "mode") == "synthesize";
        let texts = |key: &str| -> Vec<String> {
            memories
                .iter()
                .map(|memory| text_field(memory, key).to_string())
                .filter(|text| !text.is_empty())
                .collect()
        };
        let paths = if synthesized { Vec::new() } else { texts("path") };
        let output = if synthesized {
            texts("content").join("\n\n")
        } else {
            paths.join("\n")
        };
        let name = "memory_recall";
        let canonical = canonical_tool(AgentType::ClaudeCode, name, None);
        let mut body = tool_body(uuid, name.to_string(), canonical, None);
        if let ItemBody::ToolCall(call) = &mut body {
            call.title = Some(match memories.len() {
                _ if synthesized => "Recalled synthesized memory".to_string(),
                1 => "Recalled 1 memory".to_string(),
                count => format!("Recalled {count} memories"),
            });
            call.output = (!output.is_empty()).then_some(output);
            call.locations = paths
                .into_iter()
                .map(|path| Location { path, line: None })
                .collect();
        }
        out.push(AgentEvent::ItemUpsert {
            item: item(
                self.keys.tool(uuid),
                turn_id.cloned(),
                None,
                ItemStatus::Completed,
                body,
            ),
        });
    }

    // -----------------------------------------------------------------------
    // Stream events.
    // -----------------------------------------------------------------------

    pub fn on_stream(
        &mut self,
        message: &StreamEventMessage,
        raw: &Value,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        let api_message_id = message
            .api_message_id
            .clone()
            .or_else(|| {
                raw.pointer("/event/message/id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .or_else(|| self.last_api_message_id.clone());
        let parent = message.parent_tool_use_id.as_deref();
        let turn_id = self
            .call_turn(parent)
            .unwrap_or_else(|| turn_id.cloned());
        let parent_id = parent.map(|call| self.keys.tool(call));
        match &message.event {
            StreamEvent::MessageStart {} => {
                self.last_api_message_id = api_message_id;
            }
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                let Some(api_message_id) = api_message_id else {
                    return;
                };
                let block_type = content_block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let (kind, initial) = match block_type {
                    "text" => (StreamKind::Text, text_field(content_block, "text")),
                    "thinking" => (
                        StreamKind::Thinking,
                        text_field(content_block, "thinking"),
                    ),
                    kind if item_ids::is_tool_call_block(kind) => {
                        let Some(id) = content_block
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                        else {
                            return;
                        };
                        let name = content_block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        self.start_tool(id, name, turn_id.clone(), parent_id.clone(), out);
                        (StreamKind::Tool(id.to_string()), "")
                    }
                    _ => return,
                };
                let id = match &kind {
                    StreamKind::Tool(id) => self.keys.tool(id),
                    _ => self.keys.live(LiveRef::Streaming {
                        api_message_id: &api_message_id,
                        index: u64::from(*index),
                    }),
                };
                let initial = initial.to_string();
                self.streams.push(Stream {
                    api_message_id,
                    index: *index,
                    kind,
                    id,
                    turn_id,
                    parent_id,
                    pending: String::new(),
                    len: 0,
                    upserted: false,
                    framed: false,
                });
                if !initial.is_empty() {
                    let at = self.streams.len() - 1;
                    self.append_text(at, &initial, out);
                }
            }
            StreamEvent::ContentBlockDelta { index, delta } => {
                let Some(at) = self.stream_at(api_message_id.as_deref(), *index) else {
                    return;
                };
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        let text = text_field(delta, "text").to_string();
                        self.append_text(at, &text, out);
                    }
                    "thinking_delta" => {
                        let text = text_field(delta, "thinking").to_string();
                        self.append_text(at, &text, out);
                    }
                    "input_json_delta" => {
                        let text = text_field(delta, "partial_json");
                        if text.is_empty() {
                            return;
                        }
                        let StreamKind::Tool(call) = &self.streams[at].kind else {
                            return;
                        };
                        let Some(tool) = self.tools.get_mut(call) else {
                            return;
                        };
                        if tool.framed || tool.closed {
                            return;
                        }
                        out.push(AgentEvent::ItemAppendText {
                            item_id: tool.item.id.clone(),
                            channel: TextChannel::Input,
                            from: tool.input_len,
                            text: text.to_string(),
                        });
                        tool.input_len += text.len() as u64;
                    }
                    _ => {}
                }
            }
            StreamEvent::ContentBlockStop { index } => {
                let Some(at) = self.stream_at(api_message_id.as_deref(), *index) else {
                    return;
                };
                let stream = &self.streams[at];
                // An unframed block waits for `abandoned_blocks` or its
                // turn's end.
                if !stream.framed {
                    return;
                }
                let stream = self.streams.remove(at);
                if stream.upserted && !matches!(stream.kind, StreamKind::Tool(_)) {
                    out.push(AgentEvent::ItemClose {
                        item_id: stream.id,
                        status: ItemStatus::Completed,
                    });
                }
            }
            StreamEvent::MessageStop {} => {
                let Some(abandoned) = &message.abandoned_blocks else {
                    return;
                };
                let Some(cut) = abandoned.api_message_id.clone().or(api_message_id) else {
                    return;
                };
                let from = u64::from(abandoned.from_block_index);
                let (dropped, kept): (Vec<Stream>, Vec<Stream>) =
                    std::mem::take(&mut self.streams)
                        .into_iter()
                        .partition(|stream| {
                            !stream.framed
                                && item_ids::is_abandoned(
                                    &cut,
                                    from,
                                    &stream.api_message_id,
                                    u64::from(stream.index),
                                )
                        });
                self.streams = kept;
                for stream in dropped {
                    self.retract(stream, out);
                }
            }
            StreamEvent::MessageDelta { .. } | StreamEvent::Other => {}
        }
    }

    fn stream_at(&self, api_message_id: Option<&str>, index: u32) -> Option<usize> {
        let api_message_id = api_message_id?;
        self.streams
            .iter()
            .position(|stream| stream.api_message_id == api_message_id && stream.index == index)
    }

    /// Text for stream `at`: held back while it is blank, then upserted, then
    /// appended.
    fn append_text(&mut self, at: usize, text: &str, out: &mut Vec<AgentEvent>) {
        if text.is_empty() {
            return;
        }
        let stream = &mut self.streams[at];
        if stream.framed || matches!(stream.kind, StreamKind::Tool(_)) {
            return;
        }
        let thinking = stream.kind == StreamKind::Thinking;
        if stream.upserted {
            out.push(AgentEvent::ItemAppendText {
                item_id: stream.id.clone(),
                channel: TextChannel::Text,
                from: stream.len,
                text: text.to_string(),
            });
            stream.len += text.len() as u64;
            return;
        }
        stream.pending.push_str(text);
        if stream.pending.trim().is_empty() {
            return;
        }
        let text = std::mem::take(&mut stream.pending);
        stream.len = text.len() as u64;
        let body = if thinking {
            ItemBody::Reasoning { text }
        } else {
            ItemBody::AssistantText { text }
        };
        let upsert = item(
            stream.id.clone(),
            stream.turn_id.clone(),
            stream.parent_id.clone(),
            ItemStatus::InProgress,
            body,
        );
        stream.upserted = true;
        out.push(AgentEvent::ItemUpsert { item: upsert });
    }

    /// Close a block that will never get its frame.
    fn retract(&mut self, stream: Stream, out: &mut Vec<AgentEvent>) {
        match &stream.kind {
            StreamKind::Tool(call) => {
                if let Some(tool) = self.tools.remove(call) {
                    if !tool.closed {
                        out.push(AgentEvent::ItemClose {
                            item_id: tool.item.id,
                            status: ItemStatus::Retracted,
                        });
                    }
                }
            }
            _ if stream.upserted => out.push(AgentEvent::ItemClose {
                item_id: stream.id,
                status: ItemStatus::Retracted,
            }),
            _ => {}
        }
    }

    fn start_tool(
        &mut self,
        id: &str,
        name: String,
        turn_id: Option<TurnId>,
        parent_id: Option<ItemId>,
        out: &mut Vec<AgentEvent>,
    ) {
        if self.tools.contains_key(id) {
            return;
        }
        let canonical = canonical_tool(AgentType::ClaudeCode, &name, None);
        let item = item(
            self.keys.tool(id),
            turn_id,
            parent_id,
            ItemStatus::InProgress,
            tool_body(id, name, canonical, None),
        );
        out.push(AgentEvent::ItemUpsert { item: item.clone() });
        self.tools.insert(
            id.to_string(),
            Tool {
                item,
                input_len: 0,
                framed: false,
                closed: false,
                background: false,
                subagent: None,
            },
        );
    }

    // -----------------------------------------------------------------------
    // Assistant frames.
    // -----------------------------------------------------------------------

    /// An `assistant` frame: the final form of each block it holds.
    pub fn on_assistant(
        &mut self,
        message: &AssistantMessage,
        raw: &Value,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(uuid) = message.uuid.as_deref().filter(|uuid| !uuid.is_empty()) else {
            return;
        };
        let body = raw.get("message").unwrap_or(&Value::Null);
        let api_message_id = body.get("id").and_then(Value::as_str).unwrap_or("");
        let parent = message.parent_tool_use_id.as_deref();
        let turn_id = self
            .call_turn(parent)
            .unwrap_or_else(|| turn_id.cloned());
        let parent_id = parent.map(|call| self.keys.tool(call));
        let content: Vec<Value> = match body.get("content") {
            Some(Value::Array(blocks)) => blocks.clone(),
            Some(Value::String(text)) => vec![json!({"type": "text", "text": text})],
            _ => Vec::new(),
        };
        if message.is_api_error_message || message.error.is_some() {
            // The request failed for good: its text is the error (history
            // keys it like any block).
            let text: String = content
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect();
            if text.trim().is_empty() {
                return;
            }
            out.push(AgentEvent::ItemUpsert {
                item: item(
                    self.keys.live(LiveRef::Block { uuid, index: 0 }),
                    turn_id,
                    parent_id,
                    ItemStatus::Completed,
                    ItemBody::Error {
                        failure: Failure::new(FailureClass::Other, text),
                    },
                ),
            });
            return;
        }
        // The CLI's own words in the model's place (after a local command, or
        // for a turn without a reply): history doesn't show them either. What
        // a command printed is shown from the turn's `result`.
        if body.get("model").and_then(Value::as_str) == Some("<synthetic>") {
            return;
        }
        let narration = narration_indexes(raw);
        for (index, block) in content.iter().enumerate() {
            let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
            if item_ids::is_tool_call_block(block_type) {
                self.frame_tool(block, turn_id.clone(), parent_id.clone(), out);
                continue;
            }
            let (text, reply) = match block_type {
                "text" => (text_field(block, "text"), true),
                "thinking" => (text_field(block, "thinking"), narration.contains(&index)),
                _ => continue,
            };
            let body = if reply {
                ItemBody::AssistantText {
                    text: text.to_string(),
                }
            } else {
                ItemBody::Reasoning {
                    text: text.to_string(),
                }
            };
            let durable = self.keys.live(LiveRef::Block { uuid, index });
            let streamed = self.streams.iter().position(|stream| {
                stream.api_message_id == api_message_id
                    && !stream.framed
                    && matches!(stream.kind, StreamKind::Text | StreamKind::Thinking)
            });
            let blank = text.trim().is_empty();
            match streamed {
                Some(at) => {
                    let stream = &mut self.streams[at];
                    if stream.upserted {
                        out.push(item_ids::rebind_streamed(
                            &self.keys.segment,
                            &self.keys.session,
                            api_message_id,
                            u64::from(stream.index),
                            uuid,
                            index,
                        ));
                    }
                    stream.id = durable.clone();
                    stream.framed = true;
                    if blank {
                        continue;
                    }
                    stream.upserted = true;
                    // Still open: its `content_block_stop` closes it.
                    out.push(AgentEvent::ItemUpsert {
                        item: item(
                            durable,
                            stream.turn_id.clone(),
                            stream.parent_id.clone(),
                            ItemStatus::InProgress,
                            body,
                        ),
                    });
                }
                None if !blank => out.push(AgentEvent::ItemUpsert {
                    item: item(
                        durable,
                        turn_id.clone(),
                        parent_id.clone(),
                        ItemStatus::Completed,
                        body,
                    ),
                }),
                None => {}
            }
        }
    }

    /// A tool call's frame: its final input, and what derives from it.
    fn frame_tool(
        &mut self,
        block: &Value,
        turn_id: Option<TurnId>,
        parent_id: Option<ItemId>,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(id) = block
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let name = block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let raw_input = block.get("input").cloned().unwrap_or(Value::Null);
        let input = canonical_file_tool_input(&name, &raw_input).unwrap_or(raw_input);
        let canonical = canonical_tool(AgentType::ClaudeCode, &name, Some(&input));
        if let Some(at) = self
            .streams
            .iter()
            .position(|stream| stream.kind == StreamKind::Tool(id.to_string()))
        {
            self.streams.remove(at);
        }
        let item_id = self.keys.tool(id);
        let tool = self.tools.entry(id.to_string()).or_insert_with(|| Tool {
            item: item(
                item_id.clone(),
                turn_id.clone(),
                parent_id.clone(),
                ItemStatus::InProgress,
                tool_body(id, name.clone(), canonical, None),
            ),
            input_len: 0,
            framed: false,
            closed: false,
            background: false,
            subagent: None,
        });
        tool.framed = true;
        let mut call = tool_body(id, name.clone(), canonical, Some(input.clone()));
        let mut derived_items = Vec::new();
        if canonical == ToolCanonical::Subagent {
            let subagent_id = derived(&item_id, "subagent");
            if let ItemBody::ToolCall(call) = &mut call {
                call.subagent_ref = Some(subagent_id.clone());
            }
            let field = |key: &str| {
                input
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            };
            let subagent = item(
                subagent_id,
                tool.item.turn_id.clone(),
                None,
                ItemStatus::InProgress,
                ItemBody::Subagent {
                    child_session_id: None,
                    title: field("description"),
                    agent: field("subagent_type"),
                    duration_ms: None,
                    progress: None,
                },
            );
            tool.subagent = Some(subagent.clone());
            derived_items.push(subagent);
        }
        if name == "TodoWrite" {
            if let Some(entries) = todo_entries(&input) {
                derived_items.push(item(
                    derived(&item_id, "todo"),
                    tool.item.turn_id.clone(),
                    Some(item_id.clone()),
                    ItemStatus::Completed,
                    ItemBody::Todo { entries },
                ));
            }
        }
        if name == "ExitPlanMode" {
            if let Some(plan) = input
                .get("plan")
                .and_then(Value::as_str)
                .filter(|plan| !plan.trim().is_empty())
            {
                derived_items.push(item(
                    derived(&item_id, "plan"),
                    tool.item.turn_id.clone(),
                    Some(item_id.clone()),
                    ItemStatus::Completed,
                    ItemBody::Plan {
                        text: plan.to_string(),
                    },
                ));
            }
        }
        if let (ItemBody::ToolCall(old), ItemBody::ToolCall(new)) = (&tool.item.body, &mut call) {
            // A result that came first stays.
            new.output = old.output.clone();
            new.images = old.images.clone();
            new.changes = old.changes.clone();
            new.exit_code = old.exit_code;
        }
        tool.item.body = call;
        out.push(AgentEvent::ItemUpsert {
            item: tool.item.clone(),
        });
        out.extend(
            derived_items
                .into_iter()
                .map(|item| AgentEvent::ItemUpsert { item }),
        );
    }

    // -----------------------------------------------------------------------
    // Tool results.
    // -----------------------------------------------------------------------

    /// The `tool_result` blocks of a `user` frame: each settles its call.
    /// Whether the frame held any.
    pub fn on_tool_results(&mut self, raw: &Value, out: &mut Vec<AgentEvent>) -> bool {
        let Some(Value::Array(blocks)) = raw.pointer("/message/content") else {
            return false;
        };
        let structured = raw
            .get("tool_use_result")
            .or_else(|| raw.get("toolUseResult"))
            .filter(|result| result.is_object());
        let mut any = false;
        let mut structured_taken = false;
        for block in blocks {
            let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
            if !item_ids::is_tool_result_block(block_type) {
                continue;
            }
            any = true;
            let Some(call) = block.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(tool) = self.tools.get_mut(call) else {
                continue;
            };
            // The frame's structured result is its first result's.
            let structured = if structured_taken { None } else { structured };
            structured_taken = true;
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut output = extract_tool_result_text(block);
            let of_agent = matches!(
                &tool.item.body,
                ItemBody::ToolCall(call) if call.canonical == ToolCanonical::Subagent
            );
            if of_agent {
                // The frame of a subagent that delivered no report has no
                // header to tell it by, so the parser too takes it only from
                // an agent call.
                output = output.map(|text| unwrap_notes_without_report(&text).unwrap_or(text));
            }
            let mut changes = Vec::new();
            if let Some(result) = structured.filter(|_| !is_error) {
                if let ItemBody::ToolCall(call) = &tool.item.body {
                    self.schedule.on_result(&call.name, result, Utc::now());
                }
                if let Some((diff, change)) = file_change(result) {
                    if let Some(diff) = diff {
                        output = Some(diff);
                    }
                    changes.push(change);
                }
            }
            tool.item.status = if is_error {
                ItemStatus::Failed
            } else {
                ItemStatus::Completed
            };
            if let ItemBody::ToolCall(call) = &mut tool.item.body {
                if output.is_some() {
                    call.output = output;
                }
                let images = result_images(block);
                if !images.is_empty() {
                    call.images = images;
                }
                if !changes.is_empty() {
                    call.changes = changes;
                }
            }
            tool.closed = true;
            out.push(AgentEvent::ItemUpsert {
                item: tool.item.clone(),
            });
            let shell = structured.map_or("", |result| text_field(result, "backgroundTaskId"));
            if let (false, Some(path)) = (shell.is_empty(), output_file(&tool.item)) {
                set_output_path(&mut self.tasks, shell, &path, out);
                self.output_files.insert(shell.to_string(), path);
            }
            let Some(subagent) = tool.subagent.as_mut() else {
                continue;
            };
            let launched = structured
                .and_then(|result| result.get("status"))
                .and_then(Value::as_str);
            if let ItemBody::Subagent {
                agent, duration_ms, ..
            } = &mut subagent.body
            {
                // The agent that ran, also when the call named none.
                let ran = structured.map_or("", |result| text_field(result, "agentType"));
                if !ran.is_empty() {
                    *agent = Some(ran.to_string());
                }
                let took = structured
                    .and_then(|result| result.get("totalDurationMs"))
                    .and_then(Value::as_u64);
                if took.is_some() {
                    *duration_ms = took;
                }
            }
            match launched {
                // Running in the background: the task's end closes it.
                Some("async_launched") => {
                    tool.background = true;
                    let agent = structured.map_or("", |result| text_field(result, "agentId"));
                    self.launched.insert(agent.to_string(), tool.item.clone());
                }
                _ if is_error => subagent.status = ItemStatus::Failed,
                _ => subagent.status = ItemStatus::Completed,
            }
            out.push(AgentEvent::ItemUpsert {
                item: subagent.clone(),
            });
        }
        any
    }

    // -----------------------------------------------------------------------
    // Background tasks.
    // -----------------------------------------------------------------------

    /// `system/task_started`: a task left running in the background gets its
    /// `background_task` item.
    pub fn task_started(
        &mut self,
        raw: &Value,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(task_id) = raw.get("task_id").and_then(Value::as_str) else {
            return;
        };
        let backgrounded = raw
            .get("is_backgrounded")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if self.tasks.contains_key(task_id) {
            return;
        }
        if !backgrounded {
            let started = (raw.clone(), turn_id.cloned());
            self.foreground.insert(task_id.to_string(), started);
            return;
        }
        let tool_use_id = raw
            .get("tool_use_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let (item_id, turn_id) = match tool_use_id.as_deref().and_then(|id| self.tools.get_mut(id))
        {
            Some(tool) => {
                tool.background = true;
                (
                    derived(&tool.item.id, "background"),
                    tool.item.turn_id.clone(),
                )
            }
            None => (self.keys.task(task_id), turn_id.cloned()),
        };
        let info = self.task_info.get(task_id);
        let text = |key: &str| {
            info.and_then(|info| info.get(key))
                .or_else(|| raw.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let kind = match text("task_type").as_deref() {
            Some(kind) if kind.contains("bash") || kind.contains("shell") => {
                BackgroundTaskKind::Shell
            }
            Some(kind) if kind.contains("monitor") => BackgroundTaskKind::Monitor,
            Some(kind) if kind.contains("workflow") => BackgroundTaskKind::Workflow,
            Some(kind) if kind.contains("agent") => BackgroundTaskKind::Agent,
            _ => BackgroundTaskKind::Other,
        };
        let description = text("description");
        let name = text("subagent_type")
            .or_else(|| description.clone())
            .unwrap_or_else(|| task_id.to_string());
        let tool_call = tool_use_id.as_deref().map(|id| self.keys.tool(id));
        let item = item(
            item_id,
            turn_id,
            tool_call.clone(),
            ItemStatus::InProgress,
            ItemBody::BackgroundTask {
                task_id: task_id.to_string(),
                kind,
                name,
                description,
                can_stop: true,
                summary: None,
                output_path: text("output_file")
                    .or_else(|| self.output_files.get(task_id).cloned()),
                tool_call,
                phase: None,
                current_agent: None,
                last_tool: None,
            },
        );
        out.push(AgentEvent::ItemUpsert { item: item.clone() });
        let task = Task {
            tool_use_id,
            item,
            ended: None,
        };
        self.tasks.insert(task_id.to_string(), task);
    }

    /// The task `task_id`, if it runs in the foreground, moved to the
    /// background: its items outlive the turn from now on.
    fn moved_to_background(&mut self, task_id: &str, out: &mut Vec<AgentEvent>) {
        let Some((mut raw, turn_id)) = self.foreground.remove(task_id) else {
            return;
        };
        raw["is_backgrounded"] = Value::Bool(true);
        self.task_started(&raw, turn_id.as_ref(), out);
    }

    /// `system/task_updated`: whether a foreground task moved to the
    /// background, and how a background one ended (it closes as it leaves the
    /// list or its notification comes).
    pub fn task_updated(&mut self, raw: &Value, out: &mut Vec<AgentEvent>) {
        let task_id = text_field(raw, "task_id");
        let patch = raw.get("patch").unwrap_or(&Value::Null);
        if patch.get("is_backgrounded").and_then(Value::as_bool) == Some(true) {
            self.moved_to_background(task_id, out);
        }
        let Some(status) = end_status(patch) else {
            return;
        };
        match self.tasks.get_mut(task_id) {
            Some(task) => task.ended = Some(status),
            None => self.correct_end(task_id, status, None, out),
        }
    }

    /// `system/task_progress`: what a background task is doing.
    pub fn task_progress(&mut self, raw: &Value, out: &mut Vec<AgentEvent>) {
        let Some(task) = self.tasks.get_mut(text_field(raw, "task_id")) else {
            return;
        };
        let ItemBody::BackgroundTask {
            summary,
            phase,
            current_agent,
            last_tool,
            ..
        } = &mut task.item.body
        else {
            return;
        };
        let told = |value: &Value, key: &str| {
            let text = text_field(value, key).trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        // A workflow lists its phases and agents, the running one last.
        let steps = raw.get("workflow_progress").and_then(Value::as_array);
        let steps = || steps.into_iter().flatten().rev();
        let of = |kind: &'static str| {
            steps().find(move |step| {
                text_field(step, "type") == kind
                    && (kind == "workflow_phase" || text_field(step, "state") == "start")
            })
        };
        let news = [
            (summary, told(raw, "summary")),
            (last_tool, told(raw, "last_tool_name")),
            (
                phase,
                of("workflow_phase").and_then(|step| told(step, "title")),
            ),
            (
                current_agent,
                of("workflow_agent").and_then(|step| told(step, "label")),
            ),
        ];
        let mut changed = false;
        for (shown, new) in news {
            if new.is_some() && *shown != new {
                *shown = new;
                changed = true;
            }
        }
        if changed {
            out.push(AgentEvent::ItemUpsert {
                item: task.item.clone(),
            });
        }
    }

    /// `system/task_notification`: a background task ended (`completed`,
    /// `failed`, `killed`, `stopped`); its items close with it.
    pub fn task_notification(&mut self, raw: &Value, out: &mut Vec<AgentEvent>) {
        let Some(task_id) = raw.get("task_id").and_then(Value::as_str) else {
            return;
        };
        let Some(status) = end_status(raw) else {
            // Still running (an interim notification).
            return;
        };
        self.foreground.remove(task_id);
        if self.tasks.contains_key(task_id) {
            self.end_task(task_id, status, Some(raw), out);
        } else {
            self.correct_end(task_id, status, Some(raw), out);
            self.left.remove(task_id);
        }
        let told = text_field(raw, "summary");
        let (summary, report) = if raw.get("summary_is_report") == Some(&Value::Bool(true)) {
            (None, Some(truncate_str(told, BACKGROUND_RESULT_MAX_CHARS)))
        } else {
            ((!told.is_empty()).then_some(told), None)
        };
        let status = Some(text_field(raw, "status"));
        let marker = background_task_marker(task_id, status, summary, report.as_deref(), false);
        self.tell_launch(task_id, marker, out);
    }

    /// What became of the background agent `task_id` takes the place of its
    /// launch's note, as history has it. An agent that is sent more to do
    /// reports again.
    fn tell_launch(&mut self, task_id: &str, marker: String, out: &mut Vec<AgentEvent>) {
        let Some(call) = self.launched.get_mut(task_id) else {
            return;
        };
        let ItemBody::ToolCall(body) = &mut call.body else {
            return;
        };
        body.output = Some(marker);
        out.push(AgentEvent::ItemUpsert { item: call.clone() });
    }

    /// `system/background_tasks_changed`: the tasks running now. One that
    /// left the list without a notification ended.
    pub fn background_changed(&mut self, tasks: &[Value], out: &mut Vec<AgentEvent>) {
        let mut listed = HashSet::new();
        for task in tasks {
            if let Some(task_id) = task.get("task_id").and_then(Value::as_str) {
                listed.insert(task_id.to_string());
                self.task_info.insert(task_id.to_string(), task.clone());
            }
        }
        let gone: Vec<String> = self
            .tasks
            .keys()
            .filter(|task_id| !listed.contains(*task_id))
            .cloned()
            .collect();
        for task_id in gone {
            let told = self.tasks.get(&task_id).and_then(|task| task.ended);
            let status = told.unwrap_or(ItemStatus::Completed);
            if let Some(left) = self.end_task(&task_id, status, None, out) {
                let word = match status {
                    ItemStatus::Failed => "failed",
                    ItemStatus::Cancelled => "stopped",
                    _ => "completed",
                };
                let marker = background_task_marker(&task_id, Some(word), None, None, false);
                self.tell_launch(&task_id, marker, out);
                self.left.insert(task_id, left);
            }
        }
        let mut moved: Vec<String> = self
            .foreground
            .keys()
            .filter(|task_id| listed.contains(*task_id))
            .cloned()
            .collect();
        moved.sort();
        for task_id in moved {
            self.moved_to_background(&task_id, out);
        }
    }

    /// The task `task_id` ended with `status`; `told` is its notification.
    fn end_task(
        &mut self,
        task_id: &str,
        status: ItemStatus,
        told: Option<&Value>,
        out: &mut Vec<AgentEvent>,
    ) -> Option<LeftTask> {
        self.task_info.remove(task_id);
        let task = self.tasks.remove(task_id)?;
        let mut left = LeftTask {
            item: task.item,
            subagent: None,
            calls: Vec::new(),
        };
        set_summary(&mut left.item, told);
        left.item.status = status;
        out.push(AgentEvent::ItemUpsert {
            item: left.item.clone(),
        });
        let tool = task.tool_use_id.and_then(|call| self.tools.get_mut(&call));
        let Some(tool) = tool else {
            return Some(left);
        };
        tool.background = false;
        let call_id = tool.item.id.clone();
        if let Some(subagent) = tool.subagent.as_mut() {
            if is_open(subagent.status) {
                subagent.status = status;
                set_duration(subagent, told);
                out.push(AgentEvent::ItemUpsert {
                    item: subagent.clone(),
                });
                left.subagent = Some(subagent.clone());
            }
        }
        // The subagent's own work is over with it.
        left.calls = self.close_children(&call_id, work_status(status), out);
        Some(left)
    }

    /// How a task ended that left the list before this was told.
    fn correct_end(
        &mut self,
        task_id: &str,
        status: ItemStatus,
        told: Option<&Value>,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(left) = self.left.get_mut(task_id) else {
            return;
        };
        let shown = left.item.clone();
        set_summary(&mut left.item, told);
        left.item.status = status;
        if left.item != shown {
            out.push(AgentEvent::ItemUpsert {
                item: left.item.clone(),
            });
        }
        if let Some(subagent) = &mut left.subagent {
            let shown = subagent.clone();
            subagent.status = status;
            set_duration(subagent, told);
            if *subagent != shown {
                out.push(AgentEvent::ItemUpsert {
                    item: subagent.clone(),
                });
            }
        }
        if status == shown.status {
            return;
        }
        for item_id in &left.calls {
            out.push(AgentEvent::ItemClose {
                item_id: item_id.clone(),
                status: work_status(status),
            });
        }
    }

    /// Close the open items nested under the call `call_id`, at any depth;
    /// the calls among them.
    fn close_children(
        &mut self,
        call_id: &ItemId,
        status: ItemStatus,
        out: &mut Vec<AgentEvent>,
    ) -> Vec<ItemId> {
        let streams: Vec<Stream> = {
            let (children, kept): (Vec<Stream>, Vec<Stream>) =
                std::mem::take(&mut self.streams)
                    .into_iter()
                    .partition(|stream| stream.parent_id.as_ref() == Some(call_id));
            self.streams = kept;
            children
        };
        for stream in streams {
            self.close_stream(stream, status, out);
        }
        let mut children: Vec<&mut Tool> = self
            .tools
            .values_mut()
            .filter(|tool| !tool.closed && tool.item.parent_id.as_ref() == Some(call_id))
            .collect();
        children.sort_by(|a, b| a.item.id.cmp(&b.item.id));
        let mut calls = Vec::new();
        for tool in children {
            tool.closed = true;
            tool.item.status = status;
            out.push(AgentEvent::ItemClose {
                item_id: tool.item.id.clone(),
                status,
            });
            calls.push(tool.item.id.clone());
            if let Some(subagent) = tool.subagent.as_mut().filter(|s| is_open(s.status)) {
                subagent.status = status;
                out.push(AgentEvent::ItemClose {
                    item_id: subagent.id.clone(),
                    status,
                });
            }
        }
        let own = calls.clone();
        for call in own {
            calls.extend(self.close_children(&call, status, out));
        }
        calls
    }

    /// Close a stream block at its turn's end: a framed one with `status`
    /// (text: completed), an unframed one retracted.
    fn close_stream(&mut self, stream: Stream, status: ItemStatus, out: &mut Vec<AgentEvent>) {
        if !stream.framed {
            self.retract(stream, out);
            return;
        }
        if stream.upserted && !matches!(stream.kind, StreamKind::Tool(_)) {
            let status = if status == ItemStatus::Cancelled {
                ItemStatus::Completed
            } else {
                status
            };
            out.push(AgentEvent::ItemClose {
                item_id: stream.id,
                status,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Compactions.
    // -----------------------------------------------------------------------

    /// `system/status`: a compaction started (`status: "compacting"`) or is
    /// over (`compact_result`). One that worked settles with its boundary,
    /// which follows; `cancelled`: its turn is being stopped, so one that
    /// failed was.
    pub fn compaction_status(
        &mut self,
        raw: &Value,
        turn_id: Option<&TurnId>,
        cancelled: bool,
        out: &mut Vec<AgentEvent>,
    ) {
        if text_field(raw, "status") == "compacting" {
            let uuid = text_field(raw, "uuid");
            if uuid.is_empty() || self.compaction.as_ref().is_some_and(Compaction::is_open) {
                return;
            }
            let item = item(
                self.keys.compaction(uuid),
                turn_id.cloned(),
                None,
                ItemStatus::InProgress,
                compaction::unfinished(None),
            );
            out.push(AgentEvent::ItemUpsert { item: item.clone() });
            self.compaction = Some(Compaction {
                item,
                succeeded: false,
                boundary: None,
            });
            return;
        }
        match text_field(raw, "compact_result") {
            "success" => {
                if let Some(open) = self.compaction.as_mut() {
                    open.succeeded = true;
                }
            }
            "failed" => {
                let Some(open) = self.compaction.take_if(|open| open.is_open()) else {
                    return;
                };
                let (status, outcome) = if cancelled {
                    (ItemStatus::Cancelled, ("cancelled", Value::Bool(true)))
                } else {
                    let why = match text_field(raw, "compact_error") {
                        "" => "Claude Code could not compact the conversation",
                        why => why,
                    };
                    (ItemStatus::Failed, ("error", Value::from(why)))
                };
                let mut item = open.item;
                item.status = status;
                item.body = compaction::unfinished(Some(outcome));
                out.push(AgentEvent::ItemUpsert { item });
            }
            _ => {}
        }
    }

    /// `system/compact_boundary`: the context was compacted. The item takes
    /// the id and the body history gives it.
    pub fn compact_boundary(
        &mut self,
        raw: &Value,
        turn_id: Option<&TurnId>,
        out: &mut Vec<AgentEvent>,
    ) {
        let uuid = text_field(raw, "uuid");
        let Some(body) = compaction::finished(raw, None).filter(|_| !uuid.is_empty()) else {
            return;
        };
        let id = self.keys.tool(uuid);
        let turn_id = match self.compaction.take_if(|open| open.is_open()) {
            Some(open) => {
                out.push(AgentEvent::ItemRebind {
                    from: open.item.id,
                    to: id.clone(),
                });
                open.item.turn_id
            }
            None => turn_id.cloned(),
        };
        let item = item(id, turn_id, None, ItemStatus::Completed, body);
        out.push(AgentEvent::ItemUpsert { item: item.clone() });
        self.compaction = Some(Compaction {
            item,
            succeeded: true,
            boundary: Some(raw.clone()),
        });
    }

    /// The summary the last compaction goes on from, from its `user` frame:
    /// it belongs to the compaction's item. Whether the frame was one.
    pub fn compaction_summary(&mut self, raw: &Value, out: &mut Vec<AgentEvent>) -> bool {
        if !compaction::is_summary(raw) {
            return false;
        }
        let Some(open) = self.compaction.take_if(|open| !open.is_open()) else {
            return false;
        };
        let body = open
            .boundary
            .as_ref()
            .and_then(|boundary| compaction::finished(boundary, Some(raw)));
        if let Some(body) = body {
            out.push(AgentEvent::ItemUpsert {
                item: Item { body, ..open.item },
            });
        }
        true
    }

    /// Settle a compaction whose turn ended before its boundary came.
    pub(super) fn settle_compaction(&mut self, out: &mut Vec<AgentEvent>) {
        let Some(open) = self.compaction.take_if(|open| open.is_open()) else {
            self.compaction = None;
            return;
        };
        let mut item = open.item;
        if open.succeeded {
            item.status = ItemStatus::Completed;
        } else {
            item.status = ItemStatus::Cancelled;
            item.body = compaction::unfinished(Some(("cancelled", Value::Bool(true))));
        }
        out.push(AgentEvent::ItemUpsert { item });
    }

    // -----------------------------------------------------------------------
    // Turn end.
    // -----------------------------------------------------------------------

    /// Settle every open item of `turn_id` before its end is reported:
    /// unframed blocks are retracted, open tool calls close (`completed` on a
    /// normal end, `cancelled` otherwise). Background work and what nests
    /// under it outlive the turn.
    pub fn settle_turn(&mut self, turn_id: &TurnId, stop: StopReason, out: &mut Vec<AgentEvent>) {
        let status = if stop == StopReason::EndTurn {
            ItemStatus::Completed
        } else {
            ItemStatus::Cancelled
        };
        let background = self.background_calls();
        let outlives = |parent: Option<&ItemId>| parent.is_some_and(|id| background.contains(id));
        let (ending, kept): (Vec<Stream>, Vec<Stream>) = std::mem::take(&mut self.streams)
            .into_iter()
            .partition(|stream| {
                stream.turn_id.as_ref() == Some(turn_id) && !outlives(stream.parent_id.as_ref())
            });
        self.streams = kept;
        for stream in ending {
            self.close_stream(stream, status, out);
        }
        let mut open: Vec<&mut Tool> = self
            .tools
            .values_mut()
            .filter(|tool| {
                tool.item.turn_id.as_ref() == Some(turn_id)
                    && !tool.background
                    && !outlives(tool.item.parent_id.as_ref())
            })
            .collect();
        open.sort_by(|a, b| a.item.id.cmp(&b.item.id));
        for tool in open {
            if !tool.closed {
                tool.closed = true;
                tool.item.status = status;
                out.push(AgentEvent::ItemClose {
                    item_id: tool.item.id.clone(),
                    status,
                });
            }
            if let Some(subagent) = tool.subagent.as_mut().filter(|s| is_open(s.status)) {
                subagent.status = status;
                out.push(AgentEvent::ItemClose {
                    item_id: subagent.id.clone(),
                    status,
                });
            }
        }
        let compacted_in = self.compaction.as_ref().map(|open| &open.item.turn_id);
        if compacted_in.is_some_and(|turn| turn.as_ref() == Some(turn_id)) {
            self.settle_compaction(out);
        }
        self.forget_settled();
    }

    /// The calls that run in the background, and those of the agents among
    /// them, at any depth.
    fn background_calls(&self) -> HashSet<ItemId> {
        let mut calls: HashSet<ItemId> = self
            .tools
            .values()
            .filter(|tool| tool.background)
            .map(|tool| tool.item.id.clone())
            .collect();
        loop {
            let known = calls.len();
            let nested = self.tools.values().filter(|tool| {
                let parent = tool.item.parent_id.as_ref();
                parent.is_some_and(|parent| calls.contains(parent))
            });
            let nested: Vec<ItemId> = nested.map(|tool| tool.item.id.clone()).collect();
            calls.extend(nested);
            if calls.len() == known {
                return calls;
            }
        }
    }

    /// The process is gone: everything still open ends.
    pub fn settle_all(&mut self, out: &mut Vec<AgentEvent>) {
        self.settle_compaction(out);
        for stream in std::mem::take(&mut self.streams) {
            self.close_stream(stream, ItemStatus::Cancelled, out);
        }
        let mut tasks: Vec<Task> = self.tasks.drain().map(|(_, task)| task).collect();
        tasks.sort_by(|a, b| a.item.id.cmp(&b.item.id));
        for task in tasks {
            out.push(AgentEvent::ItemClose {
                item_id: task.item.id,
                status: task.ended.unwrap_or(ItemStatus::Cancelled),
            });
        }
        let mut tools: Vec<Tool> = self.tools.drain().map(|(_, tool)| tool).collect();
        tools.sort_by(|a, b| a.item.id.cmp(&b.item.id));
        for tool in tools {
            if !tool.closed {
                out.push(AgentEvent::ItemClose {
                    item_id: tool.item.id,
                    status: ItemStatus::Cancelled,
                });
            }
            if let Some(subagent) = tool.subagent.filter(|s| is_open(s.status)) {
                out.push(AgentEvent::ItemClose {
                    item_id: subagent.id,
                    status: ItemStatus::Cancelled,
                });
            }
        }
    }

    /// Drop the calls nothing can change any more.
    fn forget_settled(&mut self) {
        self.tools.retain(|_, tool| {
            !tool.closed
                || tool.background
                || tool
                    .subagent
                    .as_ref()
                    .is_some_and(|subagent| is_open(subagent.status))
        });
    }
}

/// An item of the running session, stamped now.
fn item(
    id: ItemId,
    turn_id: Option<TurnId>,
    parent_id: Option<ItemId>,
    status: ItemStatus,
    body: ItemBody,
) -> Item {
    Item {
        id,
        turn_id,
        parent_id,
        status,
        at: Some(Utc::now()),
        body,
    }
}

/// The call `native` (its `tool_use` id, which Codeg's own records of the call
/// are joined on: approvals, delegated conversations).
fn tool_body(
    native: &str,
    name: String,
    canonical: ToolCanonical,
    input: Option<Value>,
) -> ItemBody {
    ItemBody::ToolCall(Box::new(ToolCall {
        name,
        canonical,
        title: None,
        kind: None,
        input,
        input_streaming: None,
        output: None,
        images: Vec::new(),
        exit_code: None,
        changes: Vec::new(),
        terminal_ref: None,
        locations: Vec::new(),
        approval: None,
        subagent_ref: None,
        extra: Some(json!({ (NATIVE_CALL_ID_KEY): native })),
    }))
}

fn is_open(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
}

/// How a task ended, in the CLI's word for it (`status`); `None` while it
/// runs.
fn end_status(raw: &Value) -> Option<ItemStatus> {
    match text_field(raw, "status") {
        "completed" => Some(ItemStatus::Completed),
        "failed" | "error" => Some(ItemStatus::Failed),
        "killed" | "stopped" | "cancelled" | "canceled" => Some(ItemStatus::Cancelled),
        _ => None,
    }
}

/// What was open under a task that ended with `status`.
fn work_status(status: ItemStatus) -> ItemStatus {
    if status == ItemStatus::Completed {
        ItemStatus::Completed
    } else {
        ItemStatus::Cancelled
    }
}

/// Set the task `item`'s summary, when its notification has one.
fn set_summary(item: &mut Item, told: Option<&Value>) {
    let new = told.and_then(|told| told.get("summary")?.as_str());
    if let (ItemBody::BackgroundTask { summary, .. }, Some(new)) = (&mut item.body, new) {
        *summary = Some(new.to_string());
    }
}

/// Set how long the `subagent` took, when its notification says.
fn set_duration(subagent: &mut Item, told: Option<&Value>) {
    let took = told.and_then(|told| told.pointer("/usage/duration_ms")?.as_u64());
    if let (ItemBody::Subagent { duration_ms, .. }, Some(took)) = (&mut subagent.body, took) {
        *duration_ms = Some(took);
    }
}

/// Where the background command of `call` writes what it prints: only its
/// result says so, in words.
fn output_file(call: &Item) -> Option<String> {
    let ItemBody::ToolCall(call) = &call.body else {
        return None;
    };
    let (_, rest) = call.output.as_deref()?.rsplit_once("Output is being written to: ")?;
    let (path, _) = rest.split_once(".output")?;
    (!path.contains('\n')).then(|| format!("{path}.output"))
}

/// The task `task_id`, if it is shown, writes to `path`.
fn set_output_path(
    tasks: &mut HashMap<String, Task>,
    task_id: &str,
    path: &str,
    out: &mut Vec<AgentEvent>,
) {
    let Some(task) = tasks.get_mut(task_id) else {
        return;
    };
    let ItemBody::BackgroundTask { output_path, .. } = &mut task.item.body else {
        return;
    };
    if output_path.is_none() {
        *output_path = Some(path.to_string());
        out.push(AgentEvent::ItemUpsert {
            item: task.item.clone(),
        });
    }
}

fn text_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The content indexes an `assistant` frame marks as narration: thinking
/// blocks that are reply text.
fn narration_indexes(raw: &Value) -> Vec<usize> {
    raw.get("narration_block_indexes")
        .or_else(|| raw.pointer("/message/narration_block_indexes"))
        .and_then(Value::as_array)
        .map(|indexes| {
            indexes
                .iter()
                .filter_map(Value::as_u64)
                .filter_map(|index| usize::try_from(index).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The images a `tool_result` block shows, as the parser reads them.
fn result_images(block: &Value) -> Vec<Image> {
    let has_image = block
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|part| part.get("type").and_then(Value::as_str) == Some("image"))
        });
    if !has_image {
        return Vec::new();
    }
    extract_user_content(&json!({ "message": { "content": [block] } }))
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult { images, .. } => Some(images),
            _ => None,
        })
        .flatten()
        .map(|image| Image {
            mime_type: image.mime_type,
            data: Some(image.data).filter(|data| !data.is_empty()),
            uri: image.uri,
        })
        .collect()
}

/// `TodoWrite`'s list.
fn todo_entries(input: &Value) -> Option<Vec<TodoEntry>> {
    let todos = input.get("todos")?.as_array()?;
    Some(
        todos
            .iter()
            .filter_map(|todo| {
                let content = todo
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|content| !content.trim().is_empty())?;
                let status = match todo.get("status").and_then(Value::as_str) {
                    Some("in_progress") => TodoStatus::InProgress,
                    Some("completed") => TodoStatus::Completed,
                    _ => TodoStatus::Pending,
                };
                Some(TodoEntry {
                    content: content.to_string(),
                    status,
                })
            })
            .collect(),
    )
}

/// The file a `tool_use_result` changed: the unified diff its
/// `structuredPatch` makes (the call's output, as history shows it) and
/// the change.
fn file_change(result: &Value) -> Option<(Option<String>, FileChange)> {
    let path = result
        .get("filePath")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())?;
    let created = result.get("type").and_then(Value::as_str) == Some("create");
    let hunks: Vec<DiffHunk> = result
        .get("structuredPatch")
        .and_then(Value::as_array)
        .map(|hunks| hunks.iter().map(diff_hunk).collect())
        .unwrap_or_default();
    if hunks.is_empty() && !created {
        return None;
    }
    let unified = (!hunks.is_empty()).then(|| unified_diff(path, &hunks));
    let text = |key: &str| result.get(key).and_then(Value::as_str).map(str::to_string);
    let change = FileChange {
        op: if created { FileOp::Add } else { FileOp::Update },
        path: path.to_string(),
        from_path: None,
        old: text("originalFile"),
        new: if created { text("content") } else { None },
        hunks,
        unified: unified.clone(),
    };
    Some((unified, change))
}

fn diff_hunk(hunk: &Value) -> DiffHunk {
    let number = |key: &str, default: u32| {
        hunk.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(default)
    };
    DiffHunk {
        old_start: number("oldStart", 1),
        old_lines: number("oldLines", 0),
        new_start: number("newStart", 1),
        new_lines: number("newLines", 0),
        lines: hunk
            .get("lines")
            .and_then(Value::as_array)
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The same text history rebuilds from a `structuredPatch`.
fn unified_diff(path: &str, hunks: &[DiffHunk]) -> String {
    let mut text = format!("--- a/{path}\n+++ b/{path}\n");
    for hunk in hunks {
        text.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        ));
        for line in &hunk.lines {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// The tokens a request's `usage` reports: new input, input written to and
/// read from the cache, and output. Together they are what the context holds.
pub fn usage_tokens(usage: &Value) -> [u64; 4] {
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ]
    .map(|key| usage.get(key).and_then(Value::as_u64).unwrap_or(0))
}

/// The context window a root `result` reports (`modelUsage`) for `model`; the
/// largest one when it doesn't name that model.
pub fn context_window(raw: &Value, model: Option<&str>) -> Option<u64> {
    let base = |id: &str| id.trim_end_matches("[1m]").to_string();
    let model = model.map(base);
    let used = raw.get("modelUsage").and_then(Value::as_object)?;
    let windows = |named: bool| {
        used.iter()
            .filter(|(id, _)| !named || Some(base(id.as_str())) == model)
            .filter_map(|(_, usage)| usage.get("contextWindow").and_then(Value::as_u64))
            .filter(|size| *size > 0)
            .max()
    };
    windows(true).or_else(|| windows(false))
}

#[cfg(test)]
mod tests {
    use codeg_history::history_events::native_call_id;

    use super::*;
    use crate::drivers::claude::transport::{MessageKind, StreamMessage};

    fn feed(items: &mut Items, frame: Value, turn: &TurnId) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        let message = StreamMessage::parse(frame);
        match &message.kind {
            MessageKind::StreamEvent(event) => {
                items.on_stream(event, &message.raw, Some(turn), &mut out)
            }
            MessageKind::Assistant(assistant) => {
                items.on_assistant(assistant, &message.raw, Some(turn), &mut out)
            }
            MessageKind::User(_) => {
                items.on_tool_results(&message.raw, &mut out);
            }
            other => panic!("not an item frame: {other:?}"),
        }
        out
    }

    fn stream(event: Value) -> Value {
        json!({
            "type": "stream_event",
            "uuid": "e",
            "session_id": "sess",
            "parent_tool_use_id": null,
            "api_message_id": "msg_1",
            "event": event,
        })
    }

    /// Of the frames the CLI writes itself, only a failed request's is shown,
    /// as in history.
    #[test]
    fn a_synthetic_frame_is_an_error_or_nothing() {
        let frame = |failed: bool| {
            json!({
                "type": "assistant",
                "uuid": "a1",
                "session_id": "sess",
                "parent_tool_use_id": null,
                "is_api_error_message": failed,
                "message": {
                    "id": "m1",
                    "model": "<synthetic>",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "No response requested."}],
                },
            })
        };
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        assert!(feed(&mut items, frame(false), &turn).is_empty());
        match feed(&mut items, frame(true), &turn).as_slice() {
            [AgentEvent::ItemUpsert { item }] => match &item.body {
                ItemBody::Error { failure } => {
                    assert_eq!(failure.message, "No response requested.")
                }
                other => panic!("not an error: {other:?}"),
            },
            other => panic!("not one item: {other:?}"),
        }
    }

    #[test]
    fn a_streamed_text_block_is_rebound_to_its_frame() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let mut out = Vec::new();
        out.extend(feed(
            &mut items,
            stream(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}})),
            &turn,
        ));
        // Whitespace alone makes no item yet.
        out.extend(feed(
            &mut items,
            stream(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "\n"}})),
            &turn,
        ));
        assert!(out.is_empty(), "{out:?}");
        out.extend(feed(
            &mut items,
            stream(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "héllo"}})),
            &turn,
        ));
        out.extend(feed(
            &mut items,
            stream(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": " world"}})),
            &turn,
        ));
        out.extend(feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": "msg_1", "content": [{"type": "text", "text": "\nhéllo world"}]}}),
            &turn,
        ));
        out.extend(feed(
            &mut items,
            stream(json!({"type": "content_block_stop", "index": 0})),
            &turn,
        ));
        let provisional = ItemId::new("s0:claude:sess:~s:msg_1:0");
        let durable = ItemId::new("s0:claude:sess:a:a1:0");
        assert!(matches!(&out[0], AgentEvent::ItemUpsert { item }
            if item.id == provisional && item.body == ItemBody::AssistantText { text: "\nhéllo".to_string() }));
        // `from` counts UTF-8 bytes: "\nhéllo" is 7.
        assert_eq!(
            out[1],
            AgentEvent::ItemAppendText {
                item_id: provisional.clone(),
                channel: TextChannel::Text,
                from: 7,
                text: " world".to_string(),
            }
        );
        assert_eq!(
            out[2],
            AgentEvent::ItemRebind {
                from: provisional,
                to: durable.clone(),
            }
        );
        assert!(matches!(&out[3], AgentEvent::ItemUpsert { item } if item.id == durable));
        assert_eq!(
            out[4],
            AgentEvent::ItemClose {
                item_id: durable,
                status: ItemStatus::Completed,
            }
        );
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn narration_thinking_is_reply_text_and_blank_thinking_is_nothing() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let out = feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "narration_block_indexes": [1],
                "message": {"id": "msg_1", "content": [
                    {"type": "thinking", "thinking": "  ", "signature": "x"},
                    {"type": "thinking", "thinking": "Reading a.txt next.", "signature": "y"},
                ]}}),
            &turn,
        );
        assert_eq!(out.len(), 1, "{out:?}");
        let AgentEvent::ItemUpsert { item } = &out[0] else {
            panic!("{out:?}");
        };
        assert_eq!(item.id, ItemId::new("s0:claude:sess:a:a1:1"));
        assert_eq!(
            item.body,
            ItemBody::AssistantText {
                text: "Reading a.txt next.".to_string()
            }
        );
    }

    #[test]
    fn a_call_carries_its_native_id_from_its_first_event() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let mut out = feed(
            &mut items,
            stream(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "toolu_1", "name": "Bash"}})),
            &turn,
        );
        out.extend(feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": "msg_1", "content": [{"type": "tool_use", "id": "toolu_1",
                    "name": "Bash", "input": {"command": "ls"}}]}}),
            &turn,
        ));
        out.extend(feed(
            &mut items,
            json!({"type": "user", "uuid": "u2", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"role": "user", "content": [{"type": "tool_result",
                    "tool_use_id": "toolu_1", "content": "a.txt"}]}}),
            &turn,
        ));
        let named: Vec<Option<&str>> = out
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match &item.body {
                    ItemBody::ToolCall(call) => Some(native_call_id(call)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(named, [Some("toolu_1"); 3]);
    }

    fn status(fields: Value) -> Value {
        let mut frame = json!({"type": "system", "subtype": "status", "status": null,
            "session_id": "sess", "uuid": "s1"});
        for (key, value) in fields.as_object().unwrap() {
            frame[key.as_str()] = value.clone();
        }
        frame
    }

    fn boundary() -> Value {
        json!({"type": "system", "subtype": "compact_boundary", "session_id": "sess",
            "uuid": "b1", "compact_metadata": {"trigger": "manual", "pre_tokens": 3005,
                "post_tokens": 2590, "cumulative_dropped_tokens": 415, "duration_ms": 9}})
    }

    fn summary(text: &str) -> Value {
        json!({"type": "user", "uuid": "c1", "session_id": "sess", "isSynthetic": true,
            "message": {"role": "user", "content": format!(
                "This session is being continued from a previous conversation that ran out of \
                 context.\n\nSummary:\n{text}")}})
    }

    /// The status and the `contextCompaction` record of each upsert.
    fn compactions(events: &[AgentEvent]) -> Vec<(ItemStatus, Value)> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match &item.body {
                    ItemBody::Unmodelled {
                        frame,
                        payload: Some(payload),
                        ..
                    } if frame == "context_compaction" => {
                        Some((item.status, payload["meta"]["contextCompaction"].clone()))
                    }
                    body => panic!("not a compaction: {body:?}"),
                },
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_compaction_that_fails_or_is_stopped_says_so() {
        let turn = TurnId::new("t1");
        let start = status(json!({"status": "compacting"}));
        let failed = status(json!({"compact_result": "failed", "compact_error": "Too long"}));
        let running = (ItemStatus::InProgress, json!({"version": 1}));
        let stopped = (
            ItemStatus::Cancelled,
            json!({"version": 1, "cancelled": true}),
        );
        let told = |frames: &[(&Value, bool)], ends: Option<StopReason>| {
            let mut items = Items::new("s0", "sess");
            let mut out = Vec::new();
            for (frame, cancelled) in frames {
                items.compaction_status(frame, Some(&turn), *cancelled, &mut out);
            }
            match ends {
                Some(stop) => items.settle_turn(&turn, stop, &mut out),
                None => items.settle_all(&mut out),
            }
            compactions(&out)
        };
        assert_eq!(
            told(&[(&start, false), (&failed, false)], Some(StopReason::EndTurn)),
            [
                running.clone(),
                (
                    ItemStatus::Failed,
                    json!({"version": 1, "error": "Too long"})
                ),
            ]
        );
        // Stopped by the user, whatever the CLI calls it.
        assert_eq!(
            told(&[(&start, false), (&failed, true)], Some(StopReason::Cancelled)),
            [running.clone(), stopped.clone()]
        );
        // Its turn, or the process, ended with no word of it.
        for ends in [Some(StopReason::Cancelled), None] {
            assert_eq!(told(&[(&start, false)], ends), [running.clone(), stopped.clone()]);
        }
        // It worked, and only its boundary is missing. A repeated start is
        // the same compaction.
        let worked = status(json!({"compact_result": "success"}));
        assert_eq!(
            told(
                &[(&start, false), (&start, false), (&worked, false)],
                Some(StopReason::EndTurn)
            ),
            [
                running.clone(),
                (ItemStatus::Completed, json!({"version": 1}))
            ]
        );
        // A failure nobody saw start (nothing to compact) is no item.
        assert!(told(&[(&failed, false)], Some(StopReason::EndTurn)).is_empty());
    }

    #[test]
    fn a_summary_too_long_for_an_item_leaves_the_counts() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let mut out = Vec::new();
        // Without its start: the boundary alone makes the item.
        assert!(!items.compaction_summary(&summary("early"), &mut out));
        items.compact_boundary(&boundary(), Some(&turn), &mut out);
        assert!(items.compaction_summary(&summary(&"x".repeat(20 * 1024)), &mut out));
        items.settle_turn(&turn, StopReason::EndTurn, &mut out);
        let counts = (
            ItemStatus::Completed,
            json!({"version": 1, "trigger": "manual", "preTokens": 3005,
                "postTokens": 2590, "durationMs": 9}),
        );
        assert_eq!(compactions(&out), [counts.clone(), counts]);
        // The summary is left out, and the item says so, as in history.
        let Some(AgentEvent::ItemUpsert { item }) = out.last() else {
            panic!("{out:?}");
        };
        assert!(matches!(
            &item.body,
            ItemBody::Unmodelled { payload: Some(payload), truncated: true, .. }
                if payload.get("output").is_none()
        ));
    }

    #[test]
    fn a_structured_patch_is_the_calls_diff() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": "msg_1", "content": [{"type": "tool_use", "id": "toolu_1",
                    "name": "Edit", "input": {"file_path": "/w/a.txt", "old_string": "a", "new_string": "b"}}]}}),
            &turn,
        );
        let out = feed(
            &mut items,
            json!({"type": "user", "uuid": "u2", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"role": "user", "content": [{"type": "tool_result",
                    "tool_use_id": "toolu_1", "content": "The file has been updated."}]},
                "tool_use_result": {"filePath": "/w/a.txt", "originalFile": "a\n",
                    "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
                        "lines": ["-a", "+b"]}]}}),
            &turn,
        );
        let AgentEvent::ItemUpsert { item } = &out[0] else {
            panic!("{out:?}");
        };
        assert_eq!(item.status, ItemStatus::Completed);
        let ItemBody::ToolCall(call) = &item.body else {
            panic!("{item:?}");
        };
        let diff = "--- a//w/a.txt\n+++ b//w/a.txt\n@@ -1,1 +1,1 @@\n-a\n+b\n";
        assert_eq!(call.output.as_deref(), Some(diff));
        assert_eq!(call.canonical, ToolCanonical::Edit);
        let change = &call.changes[0];
        assert_eq!(change.op, FileOp::Update);
        assert_eq!(change.path, "/w/a.txt");
        assert_eq!(change.old.as_deref(), Some("a\n"));
        assert_eq!(change.hunks[0].lines, ["-a", "+b"]);
        assert_eq!(change.unified.as_deref(), Some(diff));
    }

    #[test]
    fn a_cut_tool_call_is_retracted() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let mut out = feed(
            &mut items,
            stream(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "toolu_cut", "name": "Bash", "input": {}}})),
            &turn,
        );
        out.extend(feed(
            &mut items,
            stream(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "input_json_delta", "partial_json": "{\"comm"}})),
            &turn,
        ));
        let mut stop = stream(json!({"type": "message_stop"}));
        stop["abandoned_blocks"] = json!({"api_message_id": "msg_1", "from_block_index": 0});
        out.extend(feed(&mut items, stop, &turn));
        let id = ItemId::new("s0:claude:sess:t:toolu_cut");
        assert_eq!(
            out.last(),
            Some(&AgentEvent::ItemClose {
                item_id: id,
                status: ItemStatus::Retracted,
            })
        );
        // Nothing is left for the turn's end to close.
        let mut end = Vec::new();
        items.settle_turn(&turn, StopReason::Cancelled, &mut end);
        assert!(end.is_empty(), "{end:?}");
    }

    #[test]
    fn todo_write_has_its_todo_item_and_an_agent_call_its_subagent() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let out = feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": "msg_1", "content": [
                    {"type": "tool_use", "id": "toolu_t", "name": "TodoWrite", "input": {"todos": [
                        {"content": "Write tests", "status": "in_progress", "activeForm": "Writing tests"},
                        {"content": "Ship", "status": "pending", "activeForm": "Shipping"}]}},
                    {"type": "tool_use", "id": "toolu_a", "name": "Agent", "input": {
                        "description": "Heron sentence", "prompt": "Say it.", "subagent_type": "general-purpose"}},
                ]}}),
            &turn,
        );
        let ids: Vec<&str> = out
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            [
                "s0:claude:sess:t:toolu_t",
                "s0:claude:sess:t:toolu_t:todo",
                "s0:claude:sess:t:toolu_a",
                "s0:claude:sess:t:toolu_a:subagent",
            ]
        );
        let AgentEvent::ItemUpsert { item } = &out[1] else {
            unreachable!()
        };
        assert_eq!(
            item.body,
            ItemBody::Todo {
                entries: vec![
                    TodoEntry {
                        content: "Write tests".to_string(),
                        status: TodoStatus::InProgress,
                    },
                    TodoEntry {
                        content: "Ship".to_string(),
                        status: TodoStatus::Pending,
                    },
                ]
            }
        );
        let AgentEvent::ItemUpsert { item } = &out[3] else {
            unreachable!()
        };
        assert_eq!(
            item.body,
            ItemBody::Subagent {
                child_session_id: None,
                title: Some("Heron sentence".to_string()),
                agent: Some("general-purpose".to_string()),
                duration_ms: None,
                progress: None,
            }
        );
    }

    #[test]
    fn an_agent_result_without_a_report_reads_as_the_parser_reads_it() {
        // The frame of a subagent that handed nothing back: notes, and the
        // trailer the CLI adds for the model.
        let framed = "  [harness: neutralized.]\n  <note>\n  \nagentId: a5631b9ba13ac2205 (use \
            SendMessage with to: 'a5631b9ba13ac2205', summary: '<5-10 word recap>' to continue \
            this agent)\n<usage>subagent_tokens: 354548\ntool_uses: 41\nduration_ms: \
            1378067</usage>";
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": "msg_1", "content": [
                    {"type": "tool_use", "id": "toolu_a", "name": "Agent", "input": {
                        "description": "Look", "prompt": "Look.", "subagent_type": "Explore"}},
                    {"type": "tool_use", "id": "toolu_b", "name": "Bash", "input": {
                        "command": "cat notes.txt"}},
                ]}}),
            &turn,
        );
        let result = |id: &str| {
            json!({"type": "tool_result", "tool_use_id": id,
                "content": [{"type": "text", "text": framed}]})
        };
        let out = feed(
            &mut items,
            json!({"type": "user", "uuid": "u1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"role": "user", "content": [result("toolu_a"), result("toolu_b")]}}),
            &turn,
        );
        let output = |id: &str| {
            out.iter()
                .rev()
                .find_map(|event| match event {
                    AgentEvent::ItemUpsert { item } if item.id.as_str() == id => {
                        match &item.body {
                            ItemBody::ToolCall(call) => call.output.clone(),
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no output of {id}: {out:?}"))
        };
        let read = extract_tool_result_text(&result("toolu_a")).unwrap();
        let cleaned = unwrap_notes_without_report(&read).expect("the parser cleans this frame");
        assert!(!cleaned.contains("<usage>"), "{cleaned}");
        assert_eq!(output("s0:claude:sess:t:toolu_a"), cleaned);
        // Only an agent call's: another tool may print the same text.
        assert_eq!(output("s0:claude:sess:t:toolu_b"), read);
    }

    #[test]
    fn a_result_gives_its_images_and_the_agent_that_ran() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        feed(
            &mut items,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": "msg_1", "content": [
                    {"type": "tool_use", "id": "toolu_r", "name": "Read", "input": {
                        "file_path": "chart.png"}},
                    {"type": "tool_use", "id": "toolu_a", "name": "Agent", "input": {
                        "description": "Look", "prompt": "Look."}},
                ]}}),
            &turn,
        );
        let mut out = feed(
            &mut items,
            json!({"type": "user", "uuid": "u1", "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_r", "content": [
                        {"type": "image", "source": {
                            "type": "base64", "media_type": "image/png", "data": "QUJD"}}]}]}}),
            &turn,
        );
        out.extend(feed(
            &mut items,
            json!({"type": "user", "uuid": "u2", "session_id": "sess",
                "parent_tool_use_id": null,
                "tool_use_result": {"status": "completed", "agentType": "general-purpose",
                    "totalDurationMs": 4100},
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_a", "content": [
                        {"type": "text", "text": "Seen."}]}]}}),
            &turn,
        ));
        let body = |id: &str| {
            out.iter()
                .rev()
                .find_map(|event| match event {
                    AgentEvent::ItemUpsert { item } if item.id.as_str() == id => {
                        Some(item.body.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no {id}: {out:?}"))
        };
        let ItemBody::ToolCall(read) = body("s0:claude:sess:t:toolu_r") else {
            panic!("the read is a tool call");
        };
        assert_eq!(
            read.images,
            [Image {
                mime_type: "image/png".to_string(),
                data: Some("QUJD".to_string()),
                uri: None,
            }]
        );
        assert_eq!(
            body("s0:claude:sess:t:toolu_a:subagent"),
            ItemBody::Subagent {
                child_session_id: None,
                title: Some("Look".to_string()),
                agent: Some("general-purpose".to_string()),
                duration_ms: Some(4100),
                progress: None,
            }
        );
    }

    #[test]
    fn the_window_is_the_models_the_turn_ran_on() {
        let usage = json!({"input_tokens": 2, "cache_creation_input_tokens": 7270,
            "cache_read_input_tokens": 13088, "output_tokens": 4});
        assert_eq!(usage_tokens(&usage), [2, 7270, 13088, 4]);
        assert_eq!(usage_tokens(&json!({})), [0; 4]);

        let raw = json!({"modelUsage": {
            "claude-haiku-5-5": {"contextWindow": 200_000},
            "claude-opus-5-5[1m]": {"contextWindow": 1_000_000},
        }});
        let window = |model| context_window(&raw, model);
        assert_eq!(window(Some("claude-haiku-5-5")), Some(200_000));
        assert_eq!(window(Some("claude-opus-5-5")), Some(1_000_000));
        assert_eq!(window(Some("gateway")), Some(1_000_000));
        assert_eq!(window(None), Some(1_000_000));
        assert_eq!(context_window(&json!({}), None), None);
    }

    /// The last form of each item in `out`, in first-seen order.
    fn upserted(out: &[AgentEvent]) -> Vec<Item> {
        let mut items: Vec<Item> = Vec::new();
        for event in out {
            let AgentEvent::ItemUpsert { item } = event else {
                continue;
            };
            match items.iter_mut().find(|known| known.id == item.id) {
                Some(known) => *known = item.clone(),
                None => items.push(item.clone()),
            }
        }
        items
    }

    #[test]
    fn a_task_moved_to_the_background_outlives_its_turn() {
        let turn = TurnId::new("t1");
        for listed in [false, true] {
            let mut items = Items::new("s0", "sess");
            let mut out = feed(
                &mut items,
                json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                    "parent_tool_use_id": null,
                    "message": {"id": "msg_1", "content": [
                        {"type": "tool_use", "id": "toolu_1", "name": "Agent",
                            "input": {"description": "Look", "prompt": "Look."}},
                    ]}}),
                &turn,
            );
            let started = json!({"task_id": "k1", "tool_use_id": "toolu_1",
                "description": "Look", "task_type": "local_agent", "is_backgrounded": false});
            items.task_started(&started, Some(&turn), &mut out);
            assert!(!items.background_running());
            if listed {
                items.background_changed(&[json!({"task_id": "k1"})], &mut out);
            } else {
                let moved = json!({"task_id": "k1", "patch": {"is_backgrounded": true}});
                items.task_updated(&moved, &mut out);
            }
            assert!(items.background_running());
            assert!(items.runs_in_background("k1"));
            out.extend(feed(
                &mut items,
                json!({"type": "user", "uuid": "u1", "session_id": "sess",
                    "parent_tool_use_id": null,
                    "tool_use_result": {"status": "async_launched", "agentId": "k1"},
                    "message": {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_1", "content": "Launched"},
                    ]}}),
                &turn,
            ));

            let progress = json!({"task_id": "k1", "summary": "Reading", "last_tool_name": "Read",
                "workflow_progress": [
                    {"type": "workflow_phase", "index": 0, "title": "Scan"},
                    {"type": "workflow_agent", "label": "one", "state": "done"},
                    {"type": "workflow_agent", "label": "two", "state": "start"},
                ]});
            items.task_progress(&progress, &mut out);
            let before = out.len();
            items.task_progress(&progress, &mut out);
            assert_eq!(out.len(), before, "nothing new");

            items.settle_turn(&turn, StopReason::EndTurn, &mut out);
            let shown = upserted(&out);
            let task = shown.last().unwrap();
            assert_eq!(task.id, ItemId::new("s0:claude:sess:t:toolu_1:background"));
            assert_eq!(task.status, ItemStatus::InProgress);
            assert!(matches!(&task.body, ItemBody::BackgroundTask {
                summary, last_tool, phase, current_agent, ..
            } if summary.as_deref() == Some("Reading")
                && last_tool.as_deref() == Some("Read")
                && phase.as_deref() == Some("Scan")
                && current_agent.as_deref() == Some("two")));

            let ended = json!({"task_id": "k1", "status": "completed", "summary": "Done"});
            items.task_notification(&ended, &mut out);
            assert!(!items.background_running());
            assert!(upserted(&out).iter().all(|item| !is_open(item.status)));
        }
    }

    /// What the CLI says of how a task ended counts, whether it comes before
    /// the task leaves the list or after.
    #[test]
    fn a_killed_agent_reads_cancelled_in_either_order() {
        use crate::acp::session_state::Transcript;

        let turn = TurnId::new("t1");
        for (word, ended) in [
            ("killed", ItemStatus::Cancelled),
            ("failed", ItemStatus::Failed),
            ("completed", ItemStatus::Completed),
        ] {
            let mut ends = Vec::new();
            for told_first in [true, false] {
                let mut items = Items::new("s0", "sess");
                let mut out = feed(
                    &mut items,
                    json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                        "parent_tool_use_id": null,
                        "message": {"id": "msg_1", "content": [
                            {"type": "tool_use", "id": "toolu_1", "name": "Agent",
                                "input": {"description": "Look", "prompt": "Look."}},
                        ]}}),
                    &turn,
                );
                let started = json!({"task_id": "k1", "tool_use_id": "toolu_1",
                    "description": "Look", "task_type": "local_agent", "is_backgrounded": true});
                items.task_started(&started, Some(&turn), &mut out);
                // At work on a call of its own.
                out.extend(feed(
                    &mut items,
                    json!({"type": "assistant", "uuid": "a2", "session_id": "sess",
                        "parent_tool_use_id": "toolu_1",
                        "message": {"id": "msg_2", "content": [
                            {"type": "tool_use", "id": "toolu_2", "name": "Bash",
                                "input": {"command": "sleep 60"}},
                        ]}}),
                    &turn,
                ));

                let updated = json!({"task_id": "k1", "patch": {"status": word}});
                if told_first {
                    items.task_updated(&updated, &mut out);
                    items.background_changed(&[], &mut out);
                } else {
                    items.background_changed(&[], &mut out);
                    items.task_updated(&updated, &mut out);
                }
                assert!(!items.background_running());
                let notified = json!({"task_id": "k1", "status": word, "summary": "Over"});
                items.task_notification(&notified, &mut out);

                let mut shown = Transcript::new();
                for (seq, event) in (1..).zip(&out) {
                    shown.apply_event(seq, event, Utc::now());
                }
                let end = |id: &str| shown.item(&ItemId::new(id)).expect("shown").clone();
                let task = end("s0:claude:sess:t:toolu_1:background");
                assert_eq!(task.status, ended, "{word}, told first: {told_first}");
                assert!(matches!(&task.body, ItemBody::BackgroundTask { summary, .. }
                    if summary.as_deref() == Some("Over")));
                assert_eq!(end("s0:claude:sess:t:toolu_1:subagent").status, ended);
                ends.push(end("s0:claude:sess:t:toolu_2").status);
            }
            assert_eq!(ends, [work_status(ended); 2], "{word}");
        }
    }

    /// An assistant frame with the call `id`, made under the call `parent`.
    fn call(id: &str, parent: Option<&str>, name: &str, input: Value) -> Value {
        json!({"type": "assistant", "uuid": format!("a-{id}"), "session_id": "sess",
            "parent_tool_use_id": parent,
            "message": {"id": format!("msg-{id}"), "content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}]}})
    }

    /// The result `text` of the call `id`, with its structured form.
    fn result(id: &str, structured: Value, text: &str) -> Value {
        json!({"type": "user", "uuid": format!("u-{id}"), "session_id": "sess",
            "parent_tool_use_id": null, "tool_use_result": structured,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": text}]}})
    }

    /// `toolu_1` launched the background agent `k1`, and its turn ended.
    fn launched(items: &mut Items, turn: &TurnId) -> Vec<AgentEvent> {
        let input = json!({"description": "Look", "prompt": "Look."});
        let mut out = feed(items, call("toolu_1", None, "Agent", input), turn);
        let started = json!({"task_id": "k1", "tool_use_id": "toolu_1",
            "description": "Look", "task_type": "local_agent", "is_backgrounded": true});
        items.task_started(&started, Some(turn), &mut out);
        let structured = json!({"status": "async_launched", "agentId": "k1"});
        out.extend(feed(items, result("toolu_1", structured, "Launched"), turn));
        items.settle_turn(turn, StopReason::EndTurn, &mut out);
        out
    }

    /// The launch's note gives way to the report, as in history, and the card
    /// says how long the agent took.
    #[test]
    fn a_background_agents_call_says_what_became_of_it() {
        let turn = TurnId::new("t1");
        for unlisted_first in [false, true] {
            let mut items = Items::new("s0", "sess");
            let mut out = launched(&mut items, &turn);
            let shown = |out: &[AgentEvent], id: &str| {
                let id = ItemId::new(format!("s0:claude:sess:t:{id}"));
                upserted(out).into_iter().find(|item| item.id == id).expect("shown")
            };
            let output = |out: &[AgentEvent]| match shown(out, "toolu_1").body {
                ItemBody::ToolCall(call) => call.output.expect("an output"),
                other => panic!("no call: {other:?}"),
            };
            assert_eq!(output(&out), "Launched");
            if unlisted_first {
                items.background_changed(&[], &mut out);
                let marker = background_task_marker("k1", Some("completed"), None, None, false);
                assert_eq!(output(&out), marker);
            }
            let told = json!({"task_id": "k1", "status": "completed", "summary": "All is well.",
                "summary_is_report": true, "usage": {"duration_ms": 1931}});
            items.task_notification(&told, &mut out);
            let report = Some("All is well.");
            let marker = background_task_marker("k1", Some("completed"), None, report, false);
            assert_eq!(output(&out), marker, "unlisted first: {unlisted_first}");
            let card = shown(&out, "toolu_1:subagent");
            assert_eq!(card.status, ItemStatus::Completed);
            assert!(
                matches!(card.body, ItemBody::Subagent { duration_ms, .. }
                    if duration_ms == Some(1931)),
                "{card:?}"
            );
        }
    }

    /// What an agent in the background has its own agents do goes on after the
    /// turn, and is over with it.
    #[test]
    fn the_agents_of_a_background_agent_are_at_work_as_long_as_it_is() {
        use crate::acp::session_state::Transcript;

        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let input = json!({"description": "Look", "prompt": "Look."});
        let mut out = feed(&mut items, call("toolu_1", None, "Agent", input.clone()), &turn);
        let started = json!({"task_id": "k1", "tool_use_id": "toolu_1",
            "description": "Look", "task_type": "local_agent", "is_backgrounded": true});
        items.task_started(&started, Some(&turn), &mut out);
        let nested = call("toolu_2", Some("toolu_1"), "Agent", input);
        out.extend(feed(&mut items, nested, &turn));
        let command = json!({"command": "sleep 60"});
        let inner = call("toolu_3", Some("toolu_2"), "Bash", command);
        out.extend(feed(&mut items, inner, &turn));

        let work = ["toolu_2", "toolu_2:subagent", "toolu_3"];
        let states = |out: &[AgentEvent]| {
            let mut shown = Transcript::new();
            for (seq, event) in (1..).zip(out) {
                shown.apply_event(seq, event, Utc::now());
            }
            work.map(|id| {
                let id = ItemId::new(format!("s0:claude:sess:t:{id}"));
                shown.item(&id).expect("shown").status
            })
        };
        items.settle_turn(&turn, StopReason::EndTurn, &mut out);
        assert!(states(&out).into_iter().all(is_open), "{:?}", states(&out));
        let told = json!({"task_id": "k1", "status": "completed", "summary": "Over"});
        items.task_notification(&told, &mut out);
        assert_eq!(states(&out), [ItemStatus::Completed; 3]);
    }

    /// The agent a background agent waits for works on with it, however deep;
    /// one the turn itself waits for doesn't.
    #[test]
    fn an_agent_at_work_for_a_background_one_is_in_the_background_too() {
        let turn = TurnId::new("t1");
        let mut items = Items::new("s0", "sess");
        let mut out = Vec::new();
        assert!(!items.runs_in_background("of-a-workflow"));
        let mut start = |items: &mut Items, id: &str, parent: Option<&str>, backgrounded: bool| {
            let started = json!({"task_id": id, "parent_task_id": parent,
                "task_type": "local_agent", "is_backgrounded": backgrounded});
            items.task_started(&started, Some(&turn), &mut out);
        };
        start(&mut items, "front", None, false);
        start(&mut items, "under-front", Some("front"), false);
        assert!(!items.runs_in_background("front"));
        start(&mut items, "back", None, true);
        start(&mut items, "under", Some("back"), false);
        start(&mut items, "deeper", Some("under"), false);
        start(&mut items, "orphan", Some("gone"), false);
        for (agent, background) in [
            ("back", true),
            ("under", true),
            ("deeper", true),
            ("of-a-workflow", true),
            ("front", false),
            ("under-front", false),
            ("orphan", false),
        ] {
            assert_eq!(items.runs_in_background(agent), background, "{agent}");
        }
    }

    /// The file a background command prints to is named by its result alone,
    /// which comes before or after the task.
    #[test]
    fn a_background_commands_output_file_is_known() {
        let turn = TurnId::new("t1");
        for told_first in [false, true] {
            let mut items = Items::new("s0", "sess");
            let input = json!({"command": "pnpm dev", "run_in_background": true});
            let mut out = feed(&mut items, call("toolu_1", None, "Bash", input), &turn);
            let started = json!({"task_id": "b1", "tool_use_id": "toolu_1",
                "description": "pnpm dev", "task_type": "local_bash", "is_backgrounded": true});
            let returned = result(
                "toolu_1",
                json!({"stdout": "", "backgroundTaskId": "b1"}),
                "Command running in background with ID: b1. Output is being written to: \
                 /x/my tasks/b1.output. You will be notified when it completes.",
            );
            if told_first {
                items.task_started(&started, Some(&turn), &mut out);
                out.extend(feed(&mut items, returned, &turn));
            } else {
                out.extend(feed(&mut items, returned, &turn));
                items.task_started(&started, Some(&turn), &mut out);
            }
            let path = upserted(&out).into_iter().find_map(|item| match item.body {
                ItemBody::BackgroundTask { output_path, .. } => output_path,
                _ => None,
            });
            assert_eq!(path.as_deref(), Some("/x/my tasks/b1.output"), "{told_first}");
        }
    }

    #[test]
    fn recalled_memories_are_a_finished_call() {
        let turn = TurnId::new("t1");
        let items = Items::new("s0", "sess");
        let recalled = |raw: Value| {
            let mut out = Vec::new();
            items.memory_recall(&raw, Some(&turn), &mut out);
            upserted(&out).pop().map(|item| {
                assert_eq!(item.status, ItemStatus::Completed);
                let ItemBody::ToolCall(call) = item.body else {
                    panic!("not a call");
                };
                (call.title.unwrap(), call.output, call.locations.len())
            })
        };
        assert_eq!(
            recalled(json!({"uuid": "m1", "mode": "select",
                "memories": [{"path": "/m/a.md"}, {"path": "/m/b.md"}]})),
            Some((
                "Recalled 2 memories".to_string(),
                Some("/m/a.md\n/m/b.md".to_string()),
                2
            ))
        );
        assert_eq!(
            recalled(json!({"uuid": "m2", "mode": "synthesize",
                "memories": [{"path": "<synthesis:x>", "content": "Use tabs."}]})),
            Some((
                "Recalled synthesized memory".to_string(),
                Some("Use tabs.".to_string()),
                0
            ))
        );
        assert_eq!(recalled(json!({"uuid": "m3", "memories": []})), None);
    }

    #[test]
    fn a_synthetic_message_that_names_an_error_is_one() {
        let turn = TurnId::new("t1");
        let frame = json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
            "parent_tool_use_id": null, "error": "billing_error",
            "message": {"id": "msg_1", "model": "<synthetic>",
                "content": [{"type": "text", "text": "Credit balance is too low"}]}});
        let out = feed(&mut Items::new("s0", "sess"), frame, &turn);
        assert!(matches!(
            &upserted(&out).pop().unwrap().body,
            ItemBody::Error { failure } if failure.message == "Credit balance is too low"
        ));
    }
}
