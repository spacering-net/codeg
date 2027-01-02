//! History records → normalized events (DESIGN §2.3 "History: codeg-history
//! parsers emit the same items with the same IDs as live sessions"). A parser
//! hands the `UnifiedMessage` list it builds before `group_into_turns`, an
//! [`ItemIdScheme`] and its [`ConvertHooks`] to [`events_from_messages`];
//! out come `turn.started`, `item.upsert`… and `turn.completed` per turn, each
//! item once and already final (history has no deltas).
//!
//! # `ContentBlock` → `Item`
//!
//! Every item's `at` is its message's timestamp and its `turn_id` the turn it
//! falls in. A block the scheme gives no ID makes no item.
//!
//! | Block | Role | Item |
//! |---|---|---|
//! | `Text`, `Image` | user | the message's one `user_message`: its text and image parts in order, `source` `prompt` (`agent` when [`ConvertHooks::agent_turn`] says so), ID from its first part |
//! | `Text` | assistant, tool | `assistant_text` |
//! | `Text` | system | `notice` (`info`) |
//! | `Thinking` | any | `reasoning` |
//! | `Text`, `Thinking` of only whitespace | any | none |
//! | `Image` | assistant, system, tool | `image_generation` holding the image, no prompt |
//! | `ImageGeneration` | any | `image_generation` (`prompt` = `revised_prompt`); `in_progress` while it has no image |
//! | `ToolUse` | any | `tool_call`: `name`, `canonical` from [`canonical_tool`], `input` = `input_preview` parsed as JSON (kept as a JSON string when it isn't), `extra` = the block's `meta` plus the native call id (`tool_use_id`) under [`NATIVE_CALL_ID_KEY`]; status from the block's `status`, else `completed` |
//! | `ToolUse` with `meta.contextCompaction` | any | `unmodelled` (`frame` = the tool name, `payload` = `{input, meta, output}`), capped at [`UNMODELLED_PAYLOAD_CAP`]: over it, without `output` (the summary), and without a payload only if that is still too large; `truncated` either way |
//! | `ToolUse` with `meta["codeg.delegation"].task_id` | any | its `tool_call`, then a `delegation` item `<call id>:delegation` whose `parent_id` is the call |
//! | `ToolResult` | any | no item: it updates its call (the one its `tool_use_id` names, else an ID-less call in the block right before it): `output`, `exit_code`, `images`; `failed` when `is_error`, else the call keeps its own status |
//! | `ToolResult` with `agent_stats` | any | also a `subagent` item `<call id>:subagent` (`child_session_id`, `title` = the input's `description`, `agent` = the stats' `agent_type` or the input's `subagent_type`, `duration_ms` = the stats' `total_duration_ms`), named by the call's `subagent_ref`, with the child's own `agent_stats.status` (else the call's); then what the child did, nested under the call as live nests it (see "A sub-agent's own items") |
//! | `ToolResult` whose call never appeared | any | none |
//! | `TurnError` | any | `error` (`FailureClass::Other`); the turn's outcome is not changed by it (a retry may have recovered) |
//!
//! The message model has no plan, to-do or background-task blocks: those are
//! tool calls here (`ExitPlanMode`, `TodoWrite`, `BashOutput`, …), which a
//! parser's [`ConvertHooks::refine`] turns into `plan` / `todo` /
//! `background_task` items where its store says more. An item a hook drops
//! takes the items derived from it along.
//!
//! An ID the scheme gives twice names one item: the later block updates the
//! first one in place (a tool call keeps the result it already has).
//!
//! # A sub-agent's own items
//!
//! Most agents keep a sub-agent's work in a store of its own, which their
//! parser folds into the launch's `agent_stats`. Its `timeline` gives the
//! items under the launch call, in order: `text` an `assistant_text`,
//! `thinking` a `reasoning`, `tool_call` the `tool_calls` entry it points to.
//! Tool calls no entry points to follow (all of them, for a parser that
//! records no timeline). They come right behind the call, in its turn, so a
//! page never parts them from it. The stats keep no native ids: a tool call
//! is `<call id>:child:tool:<index in tool_calls>`, a text or a thought
//! `<call id>:child:entry:<index in timeline>`.
//!
//! A `recovered_result` is the child's last `assistant_text`
//! (`<call id>:child:result`), only where the launch reads failed and the
//! child completed: anywhere else the report was delivered.
//!
//! A parser that has the sub-agents' own records among its messages nests
//! those itself, under the ids they have live, and leaves both lists empty:
//! Claude's (`ClaudeParser::read_events`, from `subagents/agent-<id>.jsonl`),
//! whose `get_conversation` fills them all the same. A launch a hook turned
//! into something else than a `tool_call` gets none: Codex's is its
//! `subagent` card, under which its parser nests the items of the child's own
//! rollout (`CodexParser::read_events`).
//!
//! # Turns
//!
//! A user-role message opens a turn when it makes a `user_message`,
//! [`ConvertHooks::agent_turn`] says the agent started it (`TurnOrigin::Agent`,
//! with or without a user item), or [`ConvertHooks::prompt_turn`] says it is
//! the user's act all the same (a command they ran: a prompt turn holding only
//! its tool call). Any other message, a user message whose
//! parts all have no ID (`[Request interrupted by user]`), and one
//! [`ConvertHooks::joins_turn`] knows for a steer, stays in the turn
//! before it. Items before the first such message go into a leading turn,
//! ordinal 0, with no opener. Each turn ends `end_turn` unless
//! [`ConvertHooks::turn_end`] knows better (an error the agent never
//! recovered from, an interrupt); its messages run from its opener to the next
//! one.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

use codeg_protocol::agent::{
    AgentInstanceId, Failure, FailureClass, Image, Item, ItemBody, ItemStatus, NoticeSeverity,
    StopReason, ToolCall, TurnOrigin, UserBlock, UserMessageSource, UNMODELLED_PAYLOAD_CAP,
};
pub use codeg_protocol::agent::{AgentEvent, ItemId, TurnId};

use crate::canonical::{canonical_tool, codeg_tool_name};
use crate::models::{
    AgentExecutionStats, AgentToolCall, AgentType, ContentBlock, ImageData, MessageRole,
    MessageTurn, TurnRole, UnifiedMessage,
};

/// What an ID scheme sees for one content block.
#[derive(Debug, Clone, Copy)]
pub struct BlockCtx<'a> {
    pub segment: &'a str,
    /// The native session id the record belongs to.
    pub session: &'a str,
    /// The record (its `id` = the parser's native key).
    pub message: &'a UnifiedMessage,
    /// Position in the session's message list.
    pub message_index: usize,
    /// The n-th message of this role in the session (0-based).
    pub role_ordinal: usize,
    /// The 0-based logical turn in this segment.
    pub turn_ordinal: usize,
    /// Index in `message.content`.
    pub block_index: usize,
    pub block: &'a ContentBlock,
}

#[derive(Debug, Clone, Copy)]
pub struct TurnCtx<'a> {
    pub segment: &'a str,
    pub session: &'a str,
    /// The user message that opened it (`None`: leading items).
    pub opener: Option<&'a UnifiedMessage>,
    pub turn_ordinal: usize,
}

pub trait ItemIdScheme {
    /// The item ID for this block, or `None` when the block makes no item
    /// (a tool result, an empty part, bookkeeping).
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId>;
    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId;
}

/// The default for kinds with no proven scheme:
/// `<segment>:<kind>:<session>:<ref>`, `<kind>` being the kind's wire name
/// (`gemini`, `custom:<id>`), where ref = `tool:<tool_use_id>` for tool calls
/// that have one, else `m:<message.id>:<block_index>`, or
/// `p:<message_index>:<block_index>` when the message id is empty. An empty
/// (or blank) `tool_use_id` or message id counts as absent: the next rule
/// applies. Turn ids are `t<turn_ordinal>`.
#[derive(Debug, Clone, Copy)]
pub struct NativeIds {
    pub kind: AgentType,
}

impl ItemIdScheme for NativeIds {
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
        let reference = match cx.block {
            ContentBlock::ToolResult { .. } => return None,
            ContentBlock::ToolUse {
                tool_use_id: Some(id),
                ..
            } if !id.trim().is_empty() => format!("tool:{id}"),
            _ if !cx.message.id.trim().is_empty() => {
                format!("m:{}:{}", cx.message.id, cx.block_index)
            }
            _ => format!("p:{}:{}", cx.message_index, cx.block_index),
        };
        Some(ItemId::new(format!(
            "{}:{}:{}:{reference}",
            cx.segment,
            self.kind.as_wire(),
            cx.session
        )))
    }

    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
        TurnId::new(format!("t{}", cx.turn_ordinal))
    }
}

/// Per-parser hooks for blocks the shared mapping can't know. Defaults do
/// nothing.
pub trait ConvertHooks {
    /// Replace or refine the item the shared mapping made for a block (return
    /// `None` to drop it). Also sees the items derived from a tool call (its
    /// `delegation` and `subagent`, not what the sub-agent did), under the
    /// call's block.
    fn refine(&self, _cx: &BlockCtx<'_>, item: Item) -> Option<Item> {
        Some(item)
    }

    /// How the turn ended, when the parser knows (else `EndTurn`, even after
    /// an `error` item: the agent may have retried and recovered). `messages`
    /// are the turn's: its opener up to the next turn's.
    fn turn_end(
        &self,
        _cx: &TurnCtx<'_>,
        _messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        None
    }

    /// Whether a user-role message opens an agent-started turn instead of a
    /// prompt turn.
    fn agent_turn(&self, _message: &UnifiedMessage) -> bool {
        false
    }

    /// Whether a user-role message without text or images still opens a
    /// prompt turn (a command the user ran, recorded as a tool call).
    fn prompt_turn(&self, _message: &UnifiedMessage) -> bool {
        false
    }

    /// Whether a user-role message was handed to the agent in the turn before
    /// it, and so opens none.
    fn joins_turn(&self, _message: &UnifiedMessage) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;

impl ConvertHooks for NoHooks {}

/// The converter: messages (as the parser built them, before
/// `group_into_turns`) → `turn.started`, `item.upsert`…, `turn.completed` per
/// turn, in order. See the module docs for the mapping.
pub fn events_from_messages(
    kind: AgentType,
    segment: &str,
    session: &str,
    messages: &[UnifiedMessage],
    ids: &dyn ItemIdScheme,
    hooks: &dyn ConvertHooks,
) -> Vec<AgentEvent> {
    let mut builder = Builder {
        kind,
        segment,
        session,
        ids,
        hooks,
        turns: Vec::new(),
        positions: HashMap::new(),
        calls: HashMap::new(),
        idless_call: None,
    };
    let mut role_counts = [0usize; 4];
    for (message_index, message) in messages.iter().enumerate() {
        let slot = match message.role {
            MessageRole::User => 0,
            MessageRole::Assistant => 1,
            MessageRole::System => 2,
            MessageRole::Tool => 3,
        };
        let role_ordinal = role_counts[slot];
        role_counts[slot] += 1;
        builder.message(message_index, role_ordinal, message);
    }
    builder.finish(messages)
}

/// [`events_from_messages`] over a parsed detail's turns, each turn read as
/// one message (the default `AgentParser::read_events`).
pub(crate) fn events_from_turns(
    kind: AgentType,
    segment: &str,
    session: &str,
    turns: &[MessageTurn],
    ids: &dyn ItemIdScheme,
    hooks: &dyn ConvertHooks,
) -> Vec<AgentEvent> {
    let messages: Vec<UnifiedMessage> = turns
        .iter()
        .map(|turn| UnifiedMessage {
            id: turn.id.clone(),
            role: match turn.role {
                TurnRole::User => MessageRole::User,
                TurnRole::Assistant => MessageRole::Assistant,
                TurnRole::System => MessageRole::System,
            },
            content: turn.blocks.clone(),
            timestamp: turn.timestamp,
            usage: turn.usage.clone(),
            duration_ms: turn.duration_ms,
            model: turn.model.clone(),
            completed_at: turn.completed_at,
            agent_message_id: turn.agent_message_id.clone(),
        })
        .collect();
    events_from_messages(kind, segment, session, &messages, ids, hooks)
}

/// History replays the one attempt each turn had.
const ATTEMPT: u32 = 1;

/// The `ToolUse` meta key of a context compaction (claude, codex-acp,
/// Antigravity), which no item models.
pub(crate) const COMPACTION_META_KEY: &str = "contextCompaction";

/// The `ToolUse` meta key Codeg's delegation lifecycle writes.
const DELEGATION_META_KEY: &str = "codeg.delegation";

/// The key of a `tool_call`'s `extra` holding the call's native id (the
/// block's `tool_use_id`, the id the agent's ACP tool calls carry), which an
/// item id doesn't always spell out (Cline keys a call by its message). What
/// Codeg's own records of a call (a child conversation's
/// `parent_tool_use_id`, an approval's `tool_call_id`) are joined on.
pub const NATIVE_CALL_ID_KEY: &str = "codeg.native_call_id";

/// A tool call's `extra`: the block's `meta`, with the call's native id under
/// [`NATIVE_CALL_ID_KEY`] when it has one. A `meta` that isn't an object is
/// kept as it is, with no id.
fn call_extra(meta: Option<&Value>, native: Option<&str>) -> Option<Value> {
    let Some(native) = native else {
        return meta.cloned();
    };
    let mut extra = match meta {
        None => Map::new(),
        Some(Value::Object(meta)) => meta.clone(),
        Some(other) => return Some(other.clone()),
    };
    extra.insert(NATIVE_CALL_ID_KEY.to_owned(), Value::String(native.to_owned()));
    Some(Value::Object(extra))
}

/// The native id of a `tool_call` (see [`NATIVE_CALL_ID_KEY`]), when the
/// history converter recorded one.
pub fn native_call_id(call: &ToolCall) -> Option<&str> {
    call.extra.as_ref()?.get(NATIVE_CALL_ID_KEY)?.as_str()
}

/// An entry's turn and index in it.
type Position = (usize, usize);

/// Where an entry's block is, to rebuild its [`BlockCtx`].
#[derive(Debug, Clone, Copy)]
struct Place {
    message_index: usize,
    role_ordinal: usize,
    turn_ordinal: usize,
    block_index: usize,
}

struct Entry {
    item: Item,
    place: Place,
    /// Derived from a delegating call.
    delegation: Option<Item>,
    /// Derived from a call's subagent stats.
    subagent: Option<Item>,
    /// What that subagent did.
    children: Vec<Item>,
}

struct TurnSpan<'a> {
    id: TurnId,
    ordinal: usize,
    origin: TurnOrigin,
    opener: Option<&'a UnifiedMessage>,
    /// Index of its first message; it runs to the next turn's.
    first_message: usize,
    entries: Vec<Entry>,
}

struct Builder<'a> {
    kind: AgentType,
    segment: &'a str,
    session: &'a str,
    ids: &'a dyn ItemIdScheme,
    hooks: &'a dyn ConvertHooks,
    turns: Vec<TurnSpan<'a>>,
    /// Where each item went, so a repeated ID updates its first item.
    positions: HashMap<ItemId, Position>,
    /// Tool calls by their native id; the latest one wins.
    calls: HashMap<String, Position>,
    /// The ID-less call the previous block made, which an ID-less result in
    /// the very next block answers.
    idless_call: Option<Position>,
}

impl<'a> Builder<'a> {
    fn message(&mut self, message_index: usize, role_ordinal: usize, message: &'a UnifiedMessage) {
        let user = matches!(message.role, MessageRole::User);
        let mut user_item: Option<(usize, Item)> = None;
        if user {
            let agent = self.hooks.agent_turn(message);
            let joins = !self.turns.is_empty() && self.hooks.joins_turn(message);
            let turn_ordinal = self.turns.len() - usize::from(joins);
            let mut first: Option<(ItemId, usize)> = None;
            let mut content = Vec::new();
            for (block_index, block) in message.content.iter().enumerate() {
                let Some(part) = user_part(block) else {
                    continue;
                };
                let place = Place {
                    message_index,
                    role_ordinal,
                    turn_ordinal,
                    block_index,
                };
                if let Some(id) = self.ids.block_id(&self.block_cx(message, place)) {
                    if first.is_none() {
                        first = Some((id, block_index));
                    }
                    content.push(part);
                }
            }
            if !joins && (agent || first.is_some() || self.hooks.prompt_turn(message)) {
                let origin = if agent {
                    TurnOrigin::Agent
                } else {
                    TurnOrigin::Prompt
                };
                self.open_turn(message_index, message, origin);
            }
            user_item = first.map(|(id, block_index)| {
                let source = if agent {
                    UserMessageSource::Agent
                } else {
                    UserMessageSource::Prompt
                };
                let body = ItemBody::UserMessage {
                    source,
                    content,
                    op_id: None,
                };
                (block_index, item(id, ItemStatus::Completed, message, body))
            });
        }

        let turn_ordinal = self.turns.len().saturating_sub(1);
        for (block_index, block) in message.content.iter().enumerate() {
            let place = Place {
                message_index,
                role_ordinal,
                turn_ordinal,
                block_index,
            };
            let previous_call = self.idless_call.take();
            if user && matches!(block, ContentBlock::Text { .. } | ContentBlock::Image { .. }) {
                if user_item.as_ref().is_some_and(|(first, _)| *first == block_index) {
                    if let Some((_, item)) = user_item.take() {
                        self.push(place, item);
                    }
                }
                continue;
            }
            self.block(place, message, previous_call);
        }
    }

    /// One block that is not a user message's text or image.
    fn block(
        &mut self,
        place: Place,
        message: &'a UnifiedMessage,
        previous_call: Option<Position>,
    ) {
        let block = &message.content[place.block_index];
        match block {
            ContentBlock::ToolResult { tool_use_id, .. } => {
                let call = match tool_use_id.as_deref().filter(|id| !id.trim().is_empty()) {
                    Some(id) => self.calls.get(id).copied(),
                    None => previous_call,
                };
                if let Some((turn, entry)) = call {
                    apply_result(self.kind, &mut self.turns[turn].entries[entry], block);
                }
                return;
            }
            ContentBlock::Text { text } | ContentBlock::Thinking { text }
                if text.trim().is_empty() =>
            {
                return;
            }
            _ => {}
        }
        let Some(id) = self.ids.block_id(&self.block_cx(message, place)) else {
            return;
        };
        let (status, body) = match block {
            ContentBlock::Text { text } if matches!(message.role, MessageRole::System) => (
                ItemStatus::Completed,
                ItemBody::Notice {
                    severity: NoticeSeverity::Info,
                    text: text.clone(),
                    detail: None,
                    code: None,
                    params: BTreeMap::new(),
                },
            ),
            ContentBlock::Text { text } => (
                ItemStatus::Completed,
                ItemBody::AssistantText { text: text.clone() },
            ),
            ContentBlock::Thinking { text } => (
                ItemStatus::Completed,
                ItemBody::Reasoning { text: text.clone() },
            ),
            ContentBlock::Image {
                data,
                mime_type,
                uri,
            } => (
                ItemStatus::Completed,
                ItemBody::ImageGeneration {
                    prompt: None,
                    images: vec![image(data, mime_type, uri.as_deref())],
                },
            ),
            ContentBlock::ImageGeneration {
                revised_prompt,
                image: generated,
            } => (
                if generated.is_some() {
                    ItemStatus::Completed
                } else {
                    ItemStatus::InProgress
                },
                ItemBody::ImageGeneration {
                    prompt: revised_prompt.clone(),
                    images: generated.iter().map(image_of).collect(),
                },
            ),
            ContentBlock::ToolUse { .. } => {
                self.tool_use(place, id, message, block);
                return;
            }
            ContentBlock::TurnError { message: error } => (
                ItemStatus::Completed,
                ItemBody::Error {
                    failure: Failure::new(FailureClass::Other, error.clone()),
                },
            ),
            ContentBlock::ToolResult { .. } => return,
        };
        self.push(place, item(id, status, message, body));
    }

    fn tool_use(
        &mut self,
        place: Place,
        id: ItemId,
        message: &'a UnifiedMessage,
        block: &ContentBlock,
    ) {
        let ContentBlock::ToolUse {
            tool_use_id,
            tool_name,
            input_preview,
            status,
            meta,
        } = block
        else {
            return;
        };
        let input = parse_input(input_preview.as_deref());
        let codegs = codeg_tool_name(self.kind, tool_name);
        let tool_name = codegs.as_ref().unwrap_or(tool_name);
        let native = tool_use_id.as_deref().filter(|id| !id.trim().is_empty());
        let status = status
            .as_deref()
            .and_then(tool_status)
            .unwrap_or(ItemStatus::Completed);
        let mut delegation = None;
        let body = match meta
            .as_ref()
            .filter(|meta| meta.get(COMPACTION_META_KEY).is_some())
        {
            Some(meta) => {
                let mut payload = Map::new();
                if let Some(input) = input {
                    payload.insert("input".to_owned(), input);
                }
                payload.insert("meta".to_owned(), meta.clone());
                ItemBody::Unmodelled {
                    frame: tool_name.clone(),
                    payload: Some(Value::Object(payload)),
                    truncated: false,
                }
            }
            None => {
                delegation = meta.as_ref().and_then(delegation_body);
                ItemBody::ToolCall(Box::new(ToolCall {
                    name: tool_name.clone(),
                    canonical: canonical_tool(self.kind, tool_name, input.as_ref()),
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
                    extra: call_extra(meta.as_ref(), native),
                }))
            }
        };
        let position = self.push(place, item(id, status, message, body));
        if let Some((status, body)) = delegation {
            let entry = &mut self.turns[position.0].entries[position.1];
            entry.delegation = Some(Item {
                id: ItemId::new(format!("{}:delegation", entry.item.id)),
                turn_id: entry.item.turn_id.clone(),
                parent_id: Some(entry.item.id.clone()),
                status,
                at: entry.item.at,
                body,
            });
        }
        match native {
            Some(native) => {
                self.calls.insert(native.to_owned(), position);
            }
            None => self.idless_call = Some(position),
        }
    }

    /// Adds `item` to the current turn (the leading turn when there is none
    /// yet), or folds it into the item an earlier block made under the same
    /// ID. Returns where it went.
    fn push(&mut self, place: Place, mut item: Item) -> Position {
        if let Some(&(turn, entry)) = self.positions.get(&item.id) {
            merge(&mut self.turns[turn].entries[entry].item, item);
            return (turn, entry);
        }
        self.ensure_turn();
        let turn_index = self.turns.len() - 1;
        let turn = &mut self.turns[turn_index];
        item.turn_id = Some(turn.id.clone());
        let position = (turn_index, turn.entries.len());
        self.positions.insert(item.id.clone(), position);
        turn.entries.push(Entry {
            item,
            place,
            delegation: None,
            subagent: None,
            children: Vec::new(),
        });
        position
    }

    /// Opens the leading turn when no turn is open yet.
    fn ensure_turn(&mut self) {
        if !self.turns.is_empty() {
            return;
        }
        let id = self.ids.turn_id(&TurnCtx {
            segment: self.segment,
            session: self.session,
            opener: None,
            turn_ordinal: 0,
        });
        self.turns.push(TurnSpan {
            id,
            ordinal: 0,
            origin: TurnOrigin::Prompt,
            opener: None,
            first_message: 0,
            entries: Vec::new(),
        });
    }

    fn open_turn(&mut self, message_index: usize, opener: &'a UnifiedMessage, origin: TurnOrigin) {
        let ordinal = self.turns.len();
        let id = self.ids.turn_id(&TurnCtx {
            segment: self.segment,
            session: self.session,
            opener: Some(opener),
            turn_ordinal: ordinal,
        });
        self.turns.push(TurnSpan {
            id,
            ordinal,
            origin,
            opener: Some(opener),
            first_message: message_index,
            entries: Vec::new(),
        });
    }

    fn block_cx(&self, message: &'a UnifiedMessage, place: Place) -> BlockCtx<'a> {
        BlockCtx {
            segment: self.segment,
            session: self.session,
            message,
            message_index: place.message_index,
            role_ordinal: place.role_ordinal,
            turn_ordinal: place.turn_ordinal,
            block_index: place.block_index,
            block: &message.content[place.block_index],
        }
    }

    fn finish(self, messages: &'a [UnifiedMessage]) -> Vec<AgentEvent> {
        let Builder {
            segment,
            session,
            hooks,
            turns,
            ..
        } = self;
        let starts: Vec<usize> = turns.iter().map(|turn| turn.first_message).collect();
        let mut events = Vec::new();
        for (index, turn) in turns.into_iter().enumerate() {
            let TurnSpan {
                id,
                ordinal,
                origin,
                opener,
                first_message,
                entries,
            } = turn;
            events.push(AgentEvent::TurnStarted {
                turn_id: id.clone(),
                attempt: ATTEMPT,
                origin,
            });
            for entry in entries {
                let Entry {
                    item,
                    place,
                    delegation,
                    subagent,
                    children,
                } = entry;
                let message = &messages[place.message_index];
                let cx = BlockCtx {
                    segment,
                    session,
                    message,
                    message_index: place.message_index,
                    role_ordinal: place.role_ordinal,
                    turn_ordinal: place.turn_ordinal,
                    block_index: place.block_index,
                    block: &message.content[place.block_index],
                };
                let Some(item) = hooks.refine(&cx, item) else {
                    continue;
                };
                let is_call = matches!(item.body, ItemBody::ToolCall(_));
                events.push(AgentEvent::ItemUpsert {
                    item: capped(item),
                });
                for derived in [delegation, subagent].into_iter().flatten() {
                    if let Some(derived) = hooks.refine(&cx, derived) {
                        events.push(AgentEvent::ItemUpsert {
                            item: capped(derived),
                        });
                    }
                }
                if is_call {
                    events.extend(
                        children
                            .into_iter()
                            .map(|item| AgentEvent::ItemUpsert { item }),
                    );
                }
            }
            let end = starts.get(index + 1).copied().unwrap_or(messages.len());
            let cx = TurnCtx {
                segment,
                session,
                opener,
                turn_ordinal: ordinal,
            };
            let (stop_reason, failure) = hooks
                .turn_end(&cx, &messages[first_message..end])
                .unwrap_or((StopReason::EndTurn, None));
            events.push(AgentEvent::TurnCompleted {
                turn_id: id,
                attempt: ATTEMPT,
                origin,
                stop_reason,
                failure,
            });
        }
        events
    }
}

/// An item of `message`, not yet in a turn.
fn item(id: ItemId, status: ItemStatus, message: &UnifiedMessage, body: ItemBody) -> Item {
    Item {
        id,
        turn_id: None,
        parent_id: None,
        status,
        at: Some(message.timestamp),
        body,
    }
}

/// A user message's part: non-blank text, or an image.
fn user_part(block: &ContentBlock) -> Option<UserBlock> {
    match block {
        ContentBlock::Text { text } if !text.trim().is_empty() => {
            Some(UserBlock::Text { text: text.clone() })
        }
        ContentBlock::Image {
            data,
            mime_type,
            uri,
        } => Some(UserBlock::Image {
            data: data.clone(),
            mime_type: mime_type.clone(),
            uri: uri.clone(),
        }),
        _ => None,
    }
}

fn image(data: &str, mime_type: &str, uri: Option<&str>) -> Image {
    Image {
        mime_type: mime_type.to_owned(),
        data: Some(data.to_owned()).filter(|data| !data.is_empty()),
        uri: uri.map(str::to_owned),
    }
}

fn image_of(image_data: &ImageData) -> Image {
    image(
        &image_data.data,
        &image_data.mime_type,
        image_data.uri.as_deref(),
    )
}

/// A tool call's input: the preview as JSON, or as the text it is.
fn parse_input(preview: Option<&str>) -> Option<Value> {
    let raw = preview?;
    if raw.trim().is_empty() {
        return None;
    }
    Some(serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned())))
}

/// A `ToolUse` block's or a child agent's own status (`pending` /
/// `in_progress` / `running` / `completed` / `failed` / `error`, and a
/// cancel). `None` for one it doesn't name.
fn tool_status(status: &str) -> Option<ItemStatus> {
    Some(match status.trim().to_ascii_lowercase().as_str() {
        "pending" => ItemStatus::Pending,
        "in_progress" | "running" => ItemStatus::InProgress,
        "completed" => ItemStatus::Completed,
        "failed" | "error" | "failure" => ItemStatus::Failed,
        "cancelled" | "canceled" => ItemStatus::Cancelled,
        _ => return None,
    })
}

fn is_open(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
}

/// The `delegation` item a call's `meta["codeg.delegation"]` describes, when
/// it names the broker's task.
fn delegation_body(meta: &Value) -> Option<(ItemStatus, ItemBody)> {
    let delegation = meta.get(DELEGATION_META_KEY)?;
    let text = |key: &str| -> Option<String> {
        delegation
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let number = |key: &str| -> Option<i32> {
        delegation
            .get(key)
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
    };
    let task_id = text("task_id")?;
    let status = match delegation.get("status").and_then(Value::as_str) {
        Some("completed") => ItemStatus::Completed,
        Some("failed") => ItemStatus::Failed,
        Some("cancelled" | "canceled") => ItemStatus::Cancelled,
        _ => ItemStatus::InProgress,
    };
    Some((
        status,
        ItemBody::Delegation {
            task_id,
            child_conversation_id: number("child_conversation_id"),
            child_connection_id: text("child_connection_id"),
            agent: text("agent_type").and_then(|kind| kind.parse::<AgentInstanceId>().ok()),
            preview: text("task_preview"),
            assistant_id: number("assistant_id"),
            assistant_name: text("assistant_name"),
        },
    ))
}

/// A tool result's update to the call it answers.
fn apply_result(kind: AgentType, entry: &mut Entry, block: &ContentBlock) {
    let ContentBlock::ToolResult {
        output_preview,
        is_error,
        agent_stats,
        images,
        exit_code,
        ..
    } = block
    else {
        return;
    };
    let item = &mut entry.item;
    // A successful result leaves the call's own status alone: Grok writes an
    // empty placeholder result beside a call that is still running, and a
    // call with no status of its own is `completed` already.
    if *is_error {
        item.status = ItemStatus::Failed;
    }
    match &mut item.body {
        ItemBody::ToolCall(call) => {
            if let Some(output) = output_preview {
                call.output = Some(output.clone());
            }
            if let Some(code) = exit_code {
                call.exit_code = i32::try_from(*code).ok();
            }
            call.images.extend(images.iter().map(image_of));
            if let Some(stats) = agent_stats {
                let field = |key: &str| -> Option<String> {
                    call.input
                        .as_ref()
                        .and_then(|input| input.get(key))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                };
                let body = ItemBody::Subagent {
                    child_session_id: stats.child_session_id.clone(),
                    title: field("description"),
                    agent: stats.agent_type.clone().or_else(|| field("subagent_type")),
                    duration_ms: stats.total_duration_ms,
                    progress: None,
                };
                // The child's own status: a background launch succeeds while
                // its child is still running (OpenCode).
                let status = stats
                    .status
                    .as_deref()
                    .and_then(tool_status)
                    .unwrap_or(item.status);
                let id = ItemId::new(format!("{}:subagent", item.id));
                call.subagent_ref = Some(id.clone());
                entry.subagent = Some(Item {
                    id,
                    turn_id: item.turn_id.clone(),
                    parent_id: None,
                    status,
                    at: item.at,
                    body,
                });
            }
        }
        ItemBody::Unmodelled {
            payload: Some(Value::Object(payload)),
            ..
        } => {
            if let Some(output) = output_preview {
                payload.insert("output".to_owned(), Value::String(output.clone()));
            }
        }
        _ => {}
    }
    if let (ItemBody::ToolCall(_), Some(stats)) = (&entry.item.body, agent_stats) {
        entry.children = child_items(kind, &entry.item, stats);
    }
}

/// What the sub-agent `launch` started did, as `stats` has it, nested under
/// the launch (module docs, "A sub-agent's own items").
fn child_items(kind: AgentType, launch: &Item, stats: &AgentExecutionStats) -> Vec<Item> {
    let child = |reference: String, status: ItemStatus, body: ItemBody| Item {
        id: ItemId::new(format!("{}:child:{reference}", launch.id)),
        turn_id: launch.turn_id.clone(),
        parent_id: Some(launch.id.clone()),
        status,
        at: launch.at,
        body,
    };
    let tool = |index: usize, call: &AgentToolCall| {
        let status = if call.is_error {
            ItemStatus::Failed
        } else {
            ItemStatus::Completed
        };
        let body = child_call(kind, call);
        child(format!("tool:{index}"), status, body)
    };
    let mut items = Vec::new();
    let mut placed = vec![false; stats.tool_calls.len()];
    let mut last_text = None;
    for (index, entry) in stats.timeline.iter().enumerate() {
        let text = entry.text.as_deref().filter(|text| !text.trim().is_empty());
        let body = match (entry.entry_type.as_str(), text) {
            ("text", Some(text)) => {
                last_text = Some(text.trim());
                ItemBody::AssistantText {
                    text: text.to_owned(),
                }
            }
            ("thinking", Some(text)) => ItemBody::Reasoning {
                text: text.to_owned(),
            },
            ("tool_call", _) => {
                let call = entry
                    .child_index
                    .and_then(|at| Some((at, stats.tool_calls.get(at)?)));
                if let Some((at, call)) = call {
                    if !std::mem::replace(&mut placed[at], true) {
                        items.push(tool(at, call));
                    }
                }
                continue;
            }
            _ => continue,
        };
        items.push(child(format!("entry:{index}"), ItemStatus::Completed, body));
    }
    for (index, call) in stats.tool_calls.iter().enumerate() {
        if !placed[index] {
            items.push(tool(index, call));
        }
    }
    let completed = stats.status.as_deref().and_then(tool_status) == Some(ItemStatus::Completed);
    let undelivered = stats
        .recovered_result
        .as_deref()
        .filter(|_| completed && launch.status == ItemStatus::Failed)
        .filter(|report| !report.trim().is_empty() && last_text != Some(report.trim()));
    if let Some(report) = undelivered {
        let body = ItemBody::AssistantText {
            text: report.to_owned(),
        };
        items.push(child("result".to_owned(), ItemStatus::Completed, body));
    }
    items
}

/// A sub-agent's tool call, as a call of the conversation's own is made.
fn child_call(kind: AgentType, call: &AgentToolCall) -> ItemBody {
    let input = parse_input(call.input_preview.as_deref());
    let name = codeg_tool_name(kind, &call.tool_name).unwrap_or_else(|| call.tool_name.clone());
    ItemBody::ToolCall(Box::new(ToolCall {
        canonical: canonical_tool(kind, &name, input.as_ref()),
        name,
        title: None,
        kind: None,
        input,
        input_streaming: None,
        output: call.output_preview.clone(),
        images: Vec::new(),
        exit_code: None,
        changes: Vec::new(),
        terminal_ref: None,
        locations: Vec::new(),
        approval: None,
        subagent_ref: None,
        extra: None,
    }))
}

/// Folds a later item with the same ID into the first one: the later body
/// wins, but a tool call keeps the result it has, a user message gains the
/// later parts, and a failed or settled status is not reopened.
fn merge(first: &mut Item, later: Item) {
    let Item { status, body, .. } = later;
    if first.status != ItemStatus::Failed && (!is_open(status) || is_open(first.status)) {
        first.status = status;
    }
    match (&mut first.body, body) {
        (ItemBody::ToolCall(kept), ItemBody::ToolCall(mut call)) => {
            if call.output.is_none() {
                call.output = kept.output.take();
            }
            if call.images.is_empty() {
                call.images = std::mem::take(&mut kept.images);
            }
            if call.exit_code.is_none() {
                call.exit_code = kept.exit_code;
            }
            if call.subagent_ref.is_none() {
                call.subagent_ref = kept.subagent_ref.take();
            }
            *kept = call;
        }
        (
            ItemBody::UserMessage { content: kept, .. },
            ItemBody::UserMessage { content, .. },
        ) => kept.extend(content),
        (kept, body) => *kept = body,
    }
}

/// `item`, with an `unmodelled` payload over [`UNMODELLED_PAYLOAD_CAP`] bytes
/// of JSON cut and marked `truncated`: a compaction loses its summary (the
/// `output`) and keeps its record (the token counts); what is still too large,
/// or no compaction's, is dropped.
fn capped(mut item: Item) -> Item {
    if let ItemBody::Unmodelled {
        payload, truncated, ..
    } = &mut item.body
    {
        if payload.as_ref().is_some_and(is_over_cap) {
            *truncated = true;
            if let Some(Value::Object(fields)) = payload.as_mut() {
                let compaction = fields
                    .get("meta")
                    .is_some_and(|meta| meta.get(COMPACTION_META_KEY).is_some());
                if compaction {
                    fields.remove("output");
                }
            }
            if payload.as_ref().is_some_and(is_over_cap) {
                *payload = None;
            }
        }
    }
    item
}

fn is_over_cap(payload: &Value) -> bool {
    serde_json::to_vec(payload).map_or(true, |bytes| bytes.len() > UNMODELLED_PAYLOAD_CAP)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use chrono::{DateTime, Utc};
    use codeg_protocol::agent::ToolCanonical;
    use serde_json::json;

    use super::*;
    use crate::acp::agent_mentions::append_agent_routes;
    use crate::acp::types::PromptInputBlock;
    use crate::models::{AgentTimelineEntry, ConversationDetail, ConversationSummary};
    use crate::parsers::{AgentParser, ParseError};

    const NATIVE: NativeIds = NativeIds {
        kind: AgentType::ClaudeCode,
    };

    fn at(second: u32) -> DateTime<Utc> {
        format!("2026-03-01T10:00:{second:02}Z")
            .parse()
            .expect("valid timestamp")
    }

    fn message(
        id: &str,
        role: MessageRole,
        second: u32,
        content: Vec<ContentBlock>,
    ) -> UnifiedMessage {
        UnifiedMessage {
            id: id.into(),
            role,
            content,
            timestamp: at(second),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
        }
    }

    fn text(text: &str) -> ContentBlock {
        ContentBlock::Text { text: text.into() }
    }

    fn thinking(text: &str) -> ContentBlock {
        ContentBlock::Thinking { text: text.into() }
    }

    fn png() -> ContentBlock {
        ContentBlock::Image {
            data: "iVBO".into(),
            mime_type: "image/png".into(),
            uri: None,
        }
    }

    fn png_image() -> Image {
        Image {
            mime_type: "image/png".into(),
            data: Some("iVBO".into()),
            uri: None,
        }
    }

    fn tool_use(id: Option<&str>, name: &str, input: Option<&str>) -> ContentBlock {
        ContentBlock::ToolUse {
            tool_use_id: id.map(str::to_owned),
            tool_name: name.into(),
            input_preview: input.map(str::to_owned),
            status: None,
            meta: None,
        }
    }

    fn with_status(mut block: ContentBlock, value: &str) -> ContentBlock {
        if let ContentBlock::ToolUse { status, .. } = &mut block {
            *status = Some(value.into());
        }
        block
    }

    fn with_meta(mut block: ContentBlock, value: Value) -> ContentBlock {
        if let ContentBlock::ToolUse { meta, .. } = &mut block {
            *meta = Some(value);
        }
        block
    }

    fn tool_result(id: Option<&str>, output: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.map(str::to_owned),
            output_preview: Some(output.into()),
            is_error,
            agent_stats: None,
            images: Vec::new(),
            exit_code: None,
        }
    }

    fn convert(messages: &[UnifiedMessage]) -> Vec<AgentEvent> {
        events_from_messages(AgentType::ClaudeCode, "seg", "sess", messages, &NATIVE, &NoHooks)
    }

    fn items(events: &[AgentEvent]) -> Vec<&Item> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect()
    }

    fn item_type(item: &Item) -> String {
        serde_json::to_value(&item.body).expect("an item body serializes")["type"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// One line per event: `start <turn> <origin>`, `<item type> <id> in
    /// <turn>`, `end <turn> <stop reason>`.
    fn shape(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                AgentEvent::TurnStarted {
                    turn_id, origin, ..
                } => format!("start {turn_id} {origin:?}"),
                AgentEvent::ItemUpsert { item } => format!(
                    "{} {} in {}",
                    item_type(item),
                    item.id,
                    item.turn_id
                        .as_ref()
                        .map_or_else(|| "-".to_owned(), ToString::to_string)
                ),
                AgentEvent::TurnCompleted {
                    turn_id,
                    stop_reason,
                    ..
                } => format!("end {turn_id} {stop_reason:?}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn tool_call(item: &Item) -> &ToolCall {
        let ItemBody::ToolCall(call) = &item.body else {
            panic!("not a tool call: {:?}", item.body);
        };
        call
    }

    #[test]
    fn a_prompt_and_its_reply_make_one_turn() {
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("hello")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![thinking("hmm"), text("hi there"), text("  ")],
            ),
        ]);
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "reasoning seg:claude_code:sess:m:a1:0 in t0",
                "assistant_text seg:claude_code:sess:m:a1:1 in t0",
                "end t0 EndTurn",
            ]
        );
        let items = items(&events);
        assert_eq!(
            items[0].body,
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: "hello".into()
                }],
                op_id: None,
            }
        );
        assert_eq!(items[0].at, Some(at(0)));
        assert_eq!(
            items[1].body,
            ItemBody::Reasoning { text: "hmm".into() }
        );
        assert_eq!(
            items[2].body,
            ItemBody::AssistantText {
                text: "hi there".into()
            }
        );
        assert_eq!(items[2].at, Some(at(1)));
        assert!(items
            .iter()
            .all(|item| item.status == ItemStatus::Completed && item.parent_id.is_none()));
    }

    #[test]
    fn a_result_updates_its_call_and_an_orphan_result_makes_nothing() {
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("list the files")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![tool_use(Some("call-1"), "Bash", Some(r#"{"command":"ls"}"#))],
            ),
            message(
                "r1",
                MessageRole::Tool,
                2,
                vec![
                    ContentBlock::ToolResult {
                        tool_use_id: Some("call-1".into()),
                        output_preview: Some("a.txt".into()),
                        is_error: false,
                        agent_stats: None,
                        images: Vec::new(),
                        exit_code: Some(0),
                    },
                    tool_result(Some("ghost"), "lost", false),
                ],
            ),
        ]);
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "tool_call seg:claude_code:sess:tool:call-1 in t0",
                "end t0 EndTurn",
            ]
        );
        let items = items(&events);
        assert_eq!(items[1].status, ItemStatus::Completed);
        assert_eq!(items[1].at, Some(at(1)));
        let call = tool_call(items[1]);
        assert_eq!(call.name, "Bash");
        assert_eq!(call.canonical, ToolCanonical::Shell);
        assert_eq!(call.input, Some(json!({"command": "ls"})));
        assert_eq!(call.output.as_deref(), Some("a.txt"));
        assert_eq!(call.exit_code, Some(0));
        assert_eq!(call.extra, Some(json!({NATIVE_CALL_ID_KEY: "call-1"})));
        assert_eq!(native_call_id(call), Some("call-1"));
    }

    #[test]
    fn a_failed_result_fails_its_call_and_brings_its_images_and_exit_code() {
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("look")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![
                    with_status(
                        tool_use(Some("c1"), "Read", Some(r#"{"file_path":"a.png"}"#)),
                        "in_progress",
                    ),
                    with_status(
                        tool_use(Some("c2"), "Bash", Some(r#"{"command":"sleep 9"}"#)),
                        "in_progress",
                    ),
                    tool_use(Some("c3"), "Bash", Some("ls -la")),
                ],
            ),
            message(
                "r1",
                MessageRole::Tool,
                2,
                vec![ContentBlock::ToolResult {
                    tool_use_id: Some("c1".into()),
                    output_preview: Some("denied".into()),
                    is_error: true,
                    agent_stats: None,
                    images: vec![ImageData {
                        data: "iVBO".into(),
                        mime_type: "image/png".into(),
                        uri: None,
                    }],
                    exit_code: Some(2),
                }],
            ),
        ]);
        let items = items(&events);
        assert_eq!(items.len(), 4);
        assert_eq!(items[1].status, ItemStatus::Failed);
        let read = tool_call(items[1]);
        assert_eq!(read.canonical, ToolCanonical::Read);
        assert_eq!(read.output.as_deref(), Some("denied"));
        assert_eq!(read.exit_code, Some(2));
        assert_eq!(read.images, vec![png_image()]);
        // No result yet: still running, as its own status says.
        assert_eq!(items[2].status, ItemStatus::InProgress);
        // An input that is not JSON is kept as it was written.
        assert_eq!(
            tool_call(items[3]).input,
            Some(Value::String("ls -la".into()))
        );
        assert_eq!(tool_call(items[3]).canonical, ToolCanonical::Shell);
    }

    #[test]
    fn images_go_to_the_user_message_or_an_image_item() {
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("see this"), png()]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![
                    png(),
                    ContentBlock::ImageGeneration {
                        revised_prompt: Some("a cat".into()),
                        image: None,
                    },
                ],
            ),
        ]);
        let items = items(&events);
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[0].body,
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![
                    UserBlock::Text {
                        text: "see this".into()
                    },
                    UserBlock::Image {
                        data: "iVBO".into(),
                        mime_type: "image/png".into(),
                        uri: None,
                    },
                ],
                op_id: None,
            }
        );
        assert_eq!(
            items[1].body,
            ItemBody::ImageGeneration {
                prompt: None,
                images: vec![png_image()],
            }
        );
        assert_eq!(items[1].status, ItemStatus::Completed);
        assert_eq!(
            items[2].body,
            ItemBody::ImageGeneration {
                prompt: Some("a cat".into()),
                images: Vec::new(),
            }
        );
        assert_eq!(items[2].status, ItemStatus::InProgress);
    }

    fn last_completion(events: &[AgentEvent]) -> Option<(StopReason, Option<Failure>)> {
        events.iter().rev().find_map(|event| match event {
            AgentEvent::TurnCompleted {
                stop_reason,
                failure,
                ..
            } => Some((*stop_reason, failure.clone())),
            _ => None,
        })
    }

    /// A transient failure the agent retried past (Antigravity records both):
    /// the error item stays, the turn still ends `end_turn`.
    fn retried_failure() -> [UnifiedMessage; 3] {
        [
            message("u1", MessageRole::User, 0, vec![text("go")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![ContentBlock::TurnError {
                    message: "API Error: 503 overloaded".into(),
                }],
            ),
            message("a2", MessageRole::Assistant, 2, vec![text("done after a retry")]),
        ]
    }

    #[test]
    fn a_turn_error_is_an_error_item_and_does_not_fail_the_turn_by_itself() {
        let events = convert(&retried_failure());
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "error seg:claude_code:sess:m:a1:0 in t0",
                "assistant_text seg:claude_code:sess:m:a2:0 in t0",
                "end t0 EndTurn",
            ]
        );
        assert_eq!(
            items(&events)[1].body,
            ItemBody::Error {
                failure: Failure::new(FailureClass::Other, "API Error: 503 overloaded"),
            }
        );
        assert_eq!(last_completion(&events), Some((StopReason::EndTurn, None)));
    }

    /// A parser that knows the turn died on its last error.
    struct FailsOnTrailingError;

    impl ConvertHooks for FailsOnTrailingError {
        fn turn_end(
            &self,
            _cx: &TurnCtx<'_>,
            messages: &[UnifiedMessage],
        ) -> Option<(StopReason, Option<Failure>)> {
            match messages.last()?.content.last()? {
                ContentBlock::TurnError { message } => Some((
                    StopReason::Error,
                    Some(Failure::new(FailureClass::Other, message.clone())),
                )),
                _ => None,
            }
        }
    }

    #[test]
    fn only_the_hook_ends_a_turn_with_an_error() {
        let failed = [
            message("u1", MessageRole::User, 0, vec![text("go")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![ContentBlock::TurnError {
                    message: "API Error: 500".into(),
                }],
            ),
        ];
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &failed,
            &NATIVE,
            &FailsOnTrailingError,
        );
        assert_eq!(
            last_completion(&events),
            Some((
                StopReason::Error,
                Some(Failure::new(FailureClass::Other, "API Error: 500"))
            ))
        );
        // The same hook says nothing about a turn that recovered.
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &retried_failure(),
            &NATIVE,
            &FailsOnTrailingError,
        );
        assert_eq!(last_completion(&events), Some((StopReason::EndTurn, None)));
    }

    #[test]
    fn a_successful_result_keeps_the_calls_own_status() {
        let placeholder = ContentBlock::ToolResult {
            tool_use_id: Some("g1".into()),
            output_preview: None,
            is_error: false,
            agent_stats: None,
            images: Vec::new(),
            exit_code: None,
        };
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("watch the build")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![
                    with_status(
                        tool_use(Some("g1"), "run_terminal_command", Some(r#"{"command":"make"}"#)),
                        "in_progress",
                    ),
                    with_status(
                        tool_use(Some("g2"), "run_terminal_command", Some(r#"{"command":"ls"}"#)),
                        "in_progress",
                    ),
                    tool_use(Some("g3"), "run_terminal_command", Some(r#"{"command":"pwd"}"#)),
                ],
            ),
            message(
                "r1",
                MessageRole::Tool,
                2,
                vec![
                    // Grok's placeholder beside a call that still runs.
                    placeholder,
                    tool_result(Some("g2"), "permission denied", true),
                    tool_result(Some("g3"), "/repo", false),
                ],
            ),
        ]);
        let items = items(&events);
        assert_eq!(items[1].status, ItemStatus::InProgress);
        assert_eq!(tool_call(items[1]).output, None);
        assert_eq!(items[2].status, ItemStatus::Failed);
        // No status of its own: completed, and the result keeps it so.
        assert_eq!(items[3].status, ItemStatus::Completed);
        assert_eq!(tool_call(items[3]).output.as_deref(), Some("/repo"));
    }

    #[test]
    fn a_subagent_takes_its_childs_status_not_its_launchers() {
        let launch = |id: &str| {
            tool_use(
                Some(id),
                "task",
                Some(r#"{"description":"Background review","subagent_type":"general"}"#),
            )
        };
        let result = |id: &str, status: Option<&str>| ContentBlock::ToolResult {
            tool_use_id: Some(id.into()),
            output_preview: Some("launched".into()),
            is_error: false,
            agent_stats: Some(AgentExecutionStats {
                status: status.map(str::to_owned),
                child_session_id: Some(format!("child-{id}")),
                ..AgentExecutionStats::default()
            }),
            images: Vec::new(),
            exit_code: None,
        };
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("review in the background")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![launch("b1"), launch("b2"), launch("b3")],
            ),
            message(
                "r1",
                MessageRole::Tool,
                2,
                vec![
                    result("b1", Some("running")),
                    result("b2", Some("error")),
                    result("b3", None),
                ],
            ),
        ]);
        assert_eq!(
            shape(&events)[2..8],
            [
                "tool_call seg:claude_code:sess:tool:b1 in t0",
                "subagent seg:claude_code:sess:tool:b1:subagent in t0",
                "tool_call seg:claude_code:sess:tool:b2 in t0",
                "subagent seg:claude_code:sess:tool:b2:subagent in t0",
                "tool_call seg:claude_code:sess:tool:b3 in t0",
                "subagent seg:claude_code:sess:tool:b3:subagent in t0",
            ]
        );
        let items = items(&events);
        // The launch succeeded; the child is still out.
        assert_eq!(items[1].status, ItemStatus::Completed);
        assert_eq!(items[2].status, ItemStatus::InProgress);
        assert_eq!(items[4].status, ItemStatus::Failed);
        // No status of the child's own: the call's.
        assert_eq!(items[6].status, ItemStatus::Completed);
    }

    fn child_tool(name: &str, input: &str, output: &str, is_error: bool) -> AgentToolCall {
        AgentToolCall {
            tool_name: name.into(),
            input_preview: Some(input.into()),
            output_preview: Some(output.into()),
            is_error,
        }
    }

    fn said(entry_type: &str, text: &str) -> AgentTimelineEntry {
        AgentTimelineEntry {
            entry_type: entry_type.into(),
            text: Some(text.into()),
            child_index: None,
        }
    }

    fn called(child_index: usize) -> AgentTimelineEntry {
        AgentTimelineEntry {
            entry_type: "tool_call".into(),
            text: None,
            child_index: Some(child_index),
        }
    }

    /// The result of the call `s1`, with what its sub-agent did.
    fn agent_result(is_error: bool, stats: AgentExecutionStats) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: Some("s1".into()),
            output_preview: Some("the report".into()),
            is_error,
            agent_stats: Some(stats),
            images: Vec::new(),
            exit_code: None,
        }
    }

    /// A turn launching the sub-agent `s1`, then `results`.
    fn launch_with(results: Vec<ContentBlock>) -> Vec<UnifiedMessage> {
        vec![
            message("u1", MessageRole::User, 0, vec![text("look around")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![
                    tool_use(Some("s1"), "Agent", Some(r#"{"subagent_type":"Explore"}"#)),
                    text("done"),
                ],
            ),
            message("r1", MessageRole::Tool, 2, results),
        ]
    }

    const LAUNCH: &str = "seg:claude_code:sess:tool:s1";

    /// The ids of the items under the launch, without its own.
    fn child_ids(events: &[AgentEvent]) -> Vec<String> {
        items(events)
            .iter()
            .filter(|item| item.parent_id.as_ref().map(ItemId::as_str) == Some(LAUNCH))
            .map(|item| item.id.as_str().replacen(LAUNCH, "", 1))
            .collect()
    }

    #[test]
    fn a_subagents_steps_nest_under_its_launch_in_timeline_order() {
        let stats = AgentExecutionStats {
            tool_calls: vec![
                child_tool("Read", r#"{"file_path":"a.rs"}"#, "fn a() {}", false),
                child_tool("Bash", "ls -la, cut sho", "no such file", true),
                child_tool("Grep", r#"{"pattern":"x"}"#, "none", false),
            ],
            timeline: vec![
                said("thinking", "Read it first."),
                called(0),
                said("text", "  "),
                said("text", "Now the listing."),
                called(2),
                // Neither again, nor one that isn't there.
                called(0),
                called(9),
                said("text", "Found it."),
            ],
            ..AgentExecutionStats::default()
        };
        let messages = launch_with(vec![agent_result(false, stats)]);
        let events = convert(&messages);
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "tool_call seg:claude_code:sess:tool:s1 in t0",
                "subagent seg:claude_code:sess:tool:s1:subagent in t0",
                "reasoning seg:claude_code:sess:tool:s1:child:entry:0 in t0",
                "tool_call seg:claude_code:sess:tool:s1:child:tool:0 in t0",
                "assistant_text seg:claude_code:sess:tool:s1:child:entry:3 in t0",
                "tool_call seg:claude_code:sess:tool:s1:child:tool:2 in t0",
                "assistant_text seg:claude_code:sess:tool:s1:child:entry:7 in t0",
                // No entry pointed to it.
                "tool_call seg:claude_code:sess:tool:s1:child:tool:1 in t0",
                "assistant_text seg:claude_code:sess:m:a1:1 in t0",
                "end t0 EndTurn",
            ]
        );
        assert_eq!(events, convert(&messages), "two reads differ");

        let items = items(&events);
        for child in &items[3..9] {
            assert_eq!(child.parent_id.as_ref().map(ItemId::as_str), Some(LAUNCH));
            assert_eq!(child.at, items[1].at);
        }
        let read = tool_call(items[4]);
        assert_eq!(read.name, "Read");
        assert_eq!(read.canonical, ToolCanonical::Read);
        assert_eq!(read.input, Some(json!({"file_path": "a.rs"})));
        assert_eq!(read.output.as_deref(), Some("fn a() {}"));
        assert_eq!(items[4].status, ItemStatus::Completed);
        // An input its parser cut short is kept as the text it is.
        let failed = tool_call(items[8]);
        assert_eq!(failed.canonical, ToolCanonical::Shell);
        assert_eq!(failed.input, Some(json!("ls -la, cut sho")));
        assert_eq!(items[8].status, ItemStatus::Failed);
    }

    #[test]
    fn a_later_result_replaces_the_subagents_steps() {
        let stats = |count: usize| AgentExecutionStats {
            tool_calls: vec![child_tool("Read", "{}", "text", false); count],
            ..AgentExecutionStats::default()
        };
        let events = convert(&launch_with(vec![
            agent_result(false, stats(1)),
            agent_result(false, stats(2)),
            // One with no stats of its own leaves them.
            tool_result(Some("s1"), "the report again", false),
        ]));
        assert_eq!(child_ids(&events), [":child:tool:0", ":child:tool:1"]);
    }

    /// The report shows as the child's last words only where the launch
    /// never delivered it, and once.
    #[test]
    fn a_recovered_report_shows_under_a_failed_launch_only() {
        let children = |is_error: bool, status: &str, timeline: Vec<AgentTimelineEntry>| {
            let stats = AgentExecutionStats {
                status: Some(status.into()),
                timeline,
                recovered_result: Some("All clear.".into()),
                ..AgentExecutionStats::default()
            };
            child_ids(&convert(&launch_with(vec![agent_result(is_error, stats)])))
        };
        let working = || vec![said("text", "Looking.")];
        assert_eq!(
            children(true, "completed", working()),
            [":child:entry:0", ":child:result"]
        );
        assert_eq!(children(false, "completed", working()), [":child:entry:0"]);
        assert_eq!(children(true, "failed", working()), [":child:entry:0"]);
        assert_eq!(
            children(true, "completed", vec![said("text", "All clear.\n")]),
            [":child:entry:0"]
        );
    }

    /// Codex's launches are `subagent` cards that open the child's thread.
    struct LaunchIsACard;

    impl ConvertHooks for LaunchIsACard {
        fn refine(&self, _cx: &BlockCtx<'_>, mut item: Item) -> Option<Item> {
            match item.body {
                ItemBody::ToolCall(_) => {
                    item.body = ItemBody::Subagent {
                        child_session_id: Some("thread".into()),
                        title: None,
                        agent: None,
                        duration_ms: None,
                        progress: None,
                    };
                    Some(item)
                }
                ItemBody::Subagent { .. } => None,
                _ => Some(item),
            }
        }
    }

    #[test]
    fn a_launch_a_hook_made_a_card_gets_no_steps() {
        let stats = AgentExecutionStats {
            tool_calls: vec![child_tool("Read", "{}", "text", false)],
            timeline: vec![said("text", "Looking.")],
            ..AgentExecutionStats::default()
        };
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &launch_with(vec![agent_result(false, stats)]),
            &NATIVE,
            &LaunchIsACard,
        );
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "subagent seg:claude_code:sess:tool:s1 in t0",
                "assistant_text seg:claude_code:sess:m:a1:1 in t0",
                "end t0 EndTurn",
            ]
        );
    }

    /// Records what [`ConvertHooks::turn_end`] is shown, and changes nothing.
    #[derive(Default)]
    struct TurnRecorder(RefCell<Vec<String>>);

    impl ConvertHooks for TurnRecorder {
        fn turn_end(
            &self,
            cx: &TurnCtx<'_>,
            messages: &[UnifiedMessage],
        ) -> Option<(StopReason, Option<Failure>)> {
            let ids: Vec<&str> = messages.iter().map(|message| message.id.as_str()).collect();
            self.0.borrow_mut().push(format!(
                "{} {} {ids:?}",
                cx.turn_ordinal,
                cx.opener.map_or("-", |opener| opener.id.as_str())
            ));
            None
        }
    }

    #[test]
    fn leading_items_get_a_turn_of_their_own_before_the_first_prompt() {
        let messages = [
            message("", MessageRole::System, 0, vec![text("session resumed")]),
            message("", MessageRole::Assistant, 1, vec![text("picking up")]),
            message("u1", MessageRole::User, 2, vec![text("one")]),
            message("a1", MessageRole::Assistant, 3, vec![text("first")]),
            message("u2", MessageRole::User, 4, vec![text("two")]),
            message("a2", MessageRole::Assistant, 5, vec![text("second")]),
        ];
        let recorder = TurnRecorder::default();
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &messages,
            &NATIVE,
            &recorder,
        );
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "notice seg:claude_code:sess:p:0:0 in t0",
                "assistant_text seg:claude_code:sess:p:1:0 in t0",
                "end t0 EndTurn",
                "start t1 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t1",
                "assistant_text seg:claude_code:sess:m:a1:0 in t1",
                "end t1 EndTurn",
                "start t2 Prompt",
                "user_message seg:claude_code:sess:m:u2:0 in t2",
                "assistant_text seg:claude_code:sess:m:a2:0 in t2",
                "end t2 EndTurn",
            ]
        );
        assert_eq!(
            recorder.0.into_inner(),
            [
                r#"0 - ["", ""]"#,
                r#"1 u1 ["u1", "a1"]"#,
                r#"2 u2 ["u2", "a2"]"#,
            ]
        );
        assert_eq!(
            items(&events)[0].body,
            ItemBody::Notice {
                severity: NoticeSeverity::Info,
                text: "session resumed".into(),
                detail: None,
                code: None,
                params: BTreeMap::new(),
            }
        );
    }

    const NOTIFICATION: &str = "<task-notification>build finished</task-notification>";

    fn is_notification(block: &ContentBlock) -> bool {
        matches!(block, ContentBlock::Text { text } if text.starts_with("<task-notification>"))
    }

    struct TaskNotifications;

    impl ConvertHooks for TaskNotifications {
        fn agent_turn(&self, message: &UnifiedMessage) -> bool {
            message.content.iter().any(is_notification)
        }
    }

    /// [`NativeIds`], except a task notification makes no item.
    struct NoNotificationItems;

    impl ItemIdScheme for NoNotificationItems {
        fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
            if is_notification(cx.block) {
                return None;
            }
            NATIVE.block_id(cx)
        }

        fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
            NATIVE.turn_id(cx)
        }
    }

    fn background_build() -> [UnifiedMessage; 4] {
        [
            message("u1", MessageRole::User, 0, vec![text("build it in the background")]),
            message("a1", MessageRole::Assistant, 1, vec![text("started")]),
            message("u2", MessageRole::User, 2, vec![text(NOTIFICATION)]),
            message("a2", MessageRole::Assistant, 3, vec![text("the build passed")]),
        ]
    }

    #[test]
    fn a_turn_the_agent_started_opens_with_agent_origin() {
        let messages = background_build();
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &messages,
            &NATIVE,
            &TaskNotifications,
        );
        assert_eq!(
            shape(&events)[4..],
            [
                "start t1 Agent",
                "user_message seg:claude_code:sess:m:u2:0 in t1",
                "assistant_text seg:claude_code:sess:m:a2:0 in t1",
                "end t1 EndTurn",
            ]
        );
        assert!(matches!(
            &items(&events)[2].body,
            ItemBody::UserMessage {
                source: UserMessageSource::Agent,
                ..
            }
        ));
        assert!(matches!(
            events.last(),
            Some(AgentEvent::TurnCompleted {
                origin: TurnOrigin::Agent,
                ..
            })
        ));

        // A notification the scheme gives no item still opens the turn.
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &messages,
            &NoNotificationItems,
            &TaskNotifications,
        );
        assert_eq!(
            shape(&events)[4..],
            [
                "start t1 Agent",
                "assistant_text seg:claude_code:sess:m:a2:0 in t1",
                "end t1 EndTurn",
            ]
        );

        // Without the hook it was a prompt like any other.
        let events = convert(&messages);
        assert_eq!(shape(&events)[4], "start t1 Prompt");
    }

    const INTERRUPTED: &str = "[Request interrupted by user]";

    fn is_interrupt(block: &ContentBlock) -> bool {
        matches!(block, ContentBlock::Text { text } if text == INTERRUPTED)
    }

    /// Claude's rule: the interrupt marker makes no item, and the turn it
    /// lands in ends cancelled.
    struct Interrupts;

    impl ItemIdScheme for Interrupts {
        fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
            if is_interrupt(cx.block) {
                return None;
            }
            NATIVE.block_id(cx)
        }

        fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
            NATIVE.turn_id(cx)
        }
    }

    impl ConvertHooks for Interrupts {
        fn turn_end(
            &self,
            _cx: &TurnCtx<'_>,
            messages: &[UnifiedMessage],
        ) -> Option<(StopReason, Option<Failure>)> {
            messages
                .iter()
                .flat_map(|message| &message.content)
                .any(is_interrupt)
                .then_some((StopReason::Cancelled, None))
        }
    }

    #[test]
    fn a_user_message_with_no_item_opens_no_turn_and_turn_end_decides() {
        let messages = [
            message("u1", MessageRole::User, 0, vec![text("do it")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![tool_use(Some("c1"), "Bash", Some(r#"{"command":"make"}"#))],
            ),
            message("u-int", MessageRole::User, 2, vec![text(INTERRUPTED)]),
            message("u2", MessageRole::User, 3, vec![text("again")]),
            message("a2", MessageRole::Assistant, 4, vec![text("done")]),
        ];
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &messages,
            &Interrupts,
            &Interrupts,
        );
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "tool_call seg:claude_code:sess:tool:c1 in t0",
                "end t0 Cancelled",
                "start t1 Prompt",
                "user_message seg:claude_code:sess:m:u2:0 in t1",
                "assistant_text seg:claude_code:sess:m:a2:0 in t1",
                "end t1 EndTurn",
            ]
        );
    }

    /// A user-role message holding a call is a command the user ran.
    struct UserCommands;

    impl ConvertHooks for UserCommands {
        fn prompt_turn(&self, message: &UnifiedMessage) -> bool {
            message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
        }
    }

    #[test]
    fn a_command_the_user_ran_opens_a_prompt_turn_when_the_hook_says_so() {
        let messages = [
            message("u1", MessageRole::User, 0, vec![text("hi")]),
            message("a1", MessageRole::Assistant, 1, vec![text("hello")]),
            message(
                "sh1",
                MessageRole::User,
                2,
                vec![
                    tool_use(Some("sh"), "bash", Some(r#"{"command":"ls"}"#)),
                    tool_result(Some("sh"), "README.md", false),
                ],
            ),
            message("a2", MessageRole::Assistant, 3, vec![text("I see a README")]),
        ];
        let events = events_from_messages(
            AgentType::ClaudeCode,
            "seg",
            "sess",
            &messages,
            &NATIVE,
            &UserCommands,
        );
        assert_eq!(
            shape(&events)[4..],
            [
                "start t1 Prompt",
                "tool_call seg:claude_code:sess:tool:sh in t1",
                "assistant_text seg:claude_code:sess:m:a2:0 in t1",
                "end t1 EndTurn",
            ]
        );
        // One item: the call, its result folded in.
        assert_eq!(tool_call(items(&events)[2]).output.as_deref(), Some("README.md"));

        // Without the hook the command stays in the turn before it.
        let events = convert(&messages);
        assert_eq!(
            shape(&events)[2..],
            [
                "assistant_text seg:claude_code:sess:m:a1:0 in t0",
                "tool_call seg:claude_code:sess:tool:sh in t0",
                "assistant_text seg:claude_code:sess:m:a2:0 in t0",
                "end t0 EndTurn",
            ]
        );
    }

    /// Drops reasoning; a reply starting `PLAN:` is a plan.
    struct Plans;

    impl ConvertHooks for Plans {
        fn refine(&self, _cx: &BlockCtx<'_>, item: Item) -> Option<Item> {
            let plan = match &item.body {
                ItemBody::Reasoning { .. } => return None,
                ItemBody::AssistantText { text } => text
                    .strip_prefix("PLAN:")
                    .map(|plan| plan.trim().to_owned()),
                _ => None,
            };
            Some(match plan {
                Some(text) => Item {
                    body: ItemBody::Plan { text },
                    ..item
                },
                None => item,
            })
        }
    }

    #[test]
    fn refine_drops_and_replaces_items() {
        let messages = [
            message("u1", MessageRole::User, 0, vec![text("plan it")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![thinking("secret"), text("PLAN: step one"), text("done")],
            ),
        ];
        let events =
            events_from_messages(AgentType::ClaudeCode, "seg", "sess", &messages, &NATIVE, &Plans);
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "plan seg:claude_code:sess:m:a1:1 in t0",
                "assistant_text seg:claude_code:sess:m:a1:2 in t0",
                "end t0 EndTurn",
            ]
        );
        assert_eq!(
            items(&events)[1].body,
            ItemBody::Plan {
                text: "step one".into()
            }
        );
    }

    fn block_id(
        scheme: &dyn ItemIdScheme,
        message: &UnifiedMessage,
        message_index: usize,
        block_index: usize,
    ) -> Option<String> {
        scheme
            .block_id(&BlockCtx {
                segment: "seg",
                session: "sess",
                message,
                message_index,
                role_ordinal: 0,
                turn_ordinal: 0,
                block_index,
                block: &message.content[block_index],
            })
            .map(|id| id.as_str().to_owned())
    }

    #[test]
    fn native_ids_name_tool_calls_then_messages_then_positions() {
        let blocks = vec![
            tool_use(Some("toolu_1"), "Bash", None),
            tool_use(None, "Bash", None),
            tool_result(Some("toolu_1"), "ok", false),
            tool_use(Some(""), "Bash", None),
            tool_use(Some("  "), "Bash", None),
        ];
        let named = message("m-9", MessageRole::Assistant, 0, blocks.clone());
        let anonymous = message("", MessageRole::Assistant, 0, blocks.clone());
        let blank = message("  ", MessageRole::Assistant, 0, blocks);

        assert_eq!(
            block_id(&NATIVE, &named, 3, 0).as_deref(),
            Some("seg:claude_code:sess:tool:toolu_1")
        );
        assert_eq!(
            block_id(&NATIVE, &named, 3, 1).as_deref(),
            Some("seg:claude_code:sess:m:m-9:1")
        );
        assert_eq!(block_id(&NATIVE, &named, 3, 2), None);
        assert_eq!(
            block_id(&NATIVE, &named, 3, 3).as_deref(),
            Some("seg:claude_code:sess:m:m-9:3")
        );
        assert_eq!(
            block_id(&NATIVE, &anonymous, 4, 0).as_deref(),
            Some("seg:claude_code:sess:tool:toolu_1")
        );
        assert_eq!(
            block_id(&NATIVE, &anonymous, 4, 1).as_deref(),
            Some("seg:claude_code:sess:p:4:1")
        );
        // An empty or blank id is no id: the next rule applies.
        assert_eq!(
            block_id(&NATIVE, &named, 3, 4).as_deref(),
            Some("seg:claude_code:sess:m:m-9:4")
        );
        assert_eq!(
            block_id(&NATIVE, &anonymous, 4, 3).as_deref(),
            Some("seg:claude_code:sess:p:4:3")
        );
        assert_eq!(
            block_id(&NATIVE, &blank, 5, 4).as_deref(),
            Some("seg:claude_code:sess:p:5:4")
        );
        assert_eq!(
            block_id(&NATIVE, &blank, 5, 0).as_deref(),
            Some("seg:claude_code:sess:tool:toolu_1")
        );

        let goose = NativeIds {
            kind: AgentType::custom("goose").expect("a valid custom agent id"),
        };
        assert_eq!(
            block_id(&goose, &named, 3, 1).as_deref(),
            Some("seg:custom:goose:sess:m:m-9:1")
        );
        let turn = NATIVE.turn_id(&TurnCtx {
            segment: "seg",
            session: "sess",
            opener: None,
            turn_ordinal: 3,
        });
        assert_eq!(turn.as_str(), "t3");
    }

    #[test]
    fn the_same_messages_give_the_same_events() {
        let messages = [
            message("", MessageRole::System, 0, vec![text("resumed")]),
            message("u1", MessageRole::User, 1, vec![text("run"), png()]),
            message(
                "",
                MessageRole::Assistant,
                2,
                vec![
                    thinking("ok"),
                    tool_use(None, "Bash", Some(r#"{"command":"ls"}"#)),
                ],
            ),
            message("", MessageRole::Tool, 3, vec![tool_result(None, "a", false)]),
            message("u2", MessageRole::User, 4, vec![text("more")]),
            message("a2", MessageRole::Assistant, 5, vec![text("done")]),
        ];
        let first = convert(&messages);
        assert_eq!(first, convert(&messages));
        // Three turns: the leading one, then one per prompt.
        assert_eq!(first.len(), 12);
        assert_eq!(tool_call(items(&first)[3]).output.as_deref(), Some("a"));
    }

    #[test]
    fn delegation_and_subagent_calls_get_their_items() {
        let delegate = with_meta(
            tool_use(
                Some("d1"),
                "mcp__codeg-mcp__delegate_to_agent",
                Some(r#"{"agent_type":"codex","task":"run the build"}"#),
            ),
            json!({"codeg.delegation": {
                "status": "completed",
                "task_id": "task-7",
                "child_conversation_id": 42,
                "agent_type": "codex",
                "task_preview": "run the build",
            }}),
        );
        let explore = tool_use(
            Some("s1"),
            "Agent",
            Some(r#"{"description":"Map the parsers","subagent_type":"Explore","prompt":"look"}"#),
        );
        let stats = AgentExecutionStats {
            child_session_id: Some("child-1".into()),
            total_duration_ms: Some(48_000),
            ..AgentExecutionStats::default()
        };
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("go")]),
            message("a1", MessageRole::Assistant, 1, vec![delegate, explore]),
            message(
                "r1",
                MessageRole::Tool,
                2,
                vec![ContentBlock::ToolResult {
                    tool_use_id: Some("s1".into()),
                    output_preview: Some("found 30".into()),
                    is_error: false,
                    agent_stats: Some(stats),
                    images: Vec::new(),
                    exit_code: None,
                }],
            ),
        ]);
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:sess:m:u1:0 in t0",
                "tool_call seg:claude_code:sess:tool:d1 in t0",
                "delegation seg:claude_code:sess:tool:d1:delegation in t0",
                "tool_call seg:claude_code:sess:tool:s1 in t0",
                "subagent seg:claude_code:sess:tool:s1:subagent in t0",
                "end t0 EndTurn",
            ]
        );
        let items = items(&events);
        let delegating = tool_call(items[1]);
        assert_eq!(delegating.canonical, ToolCanonical::Codeg);
        assert_eq!(
            delegating
                .extra
                .as_ref()
                .and_then(|meta| meta.get("codeg.delegation"))
                .and_then(|delegation| delegation.get("task_id")),
            Some(&json!("task-7"))
        );
        assert_eq!(
            items[2].parent_id.as_ref().map(ItemId::as_str),
            Some("seg:claude_code:sess:tool:d1")
        );
        assert_eq!(items[2].status, ItemStatus::Completed);
        assert_eq!(
            items[2].body,
            ItemBody::Delegation {
                task_id: "task-7".into(),
                child_conversation_id: Some(42),
                child_connection_id: None,
                agent: Some(AgentInstanceId::default_for(AgentType::Codex)),
                preview: Some("run the build".into()),
                assistant_id: None,
                assistant_name: None,
            }
        );
        let launching = tool_call(items[3]);
        assert_eq!(launching.canonical, ToolCanonical::Subagent);
        assert_eq!(
            launching.subagent_ref.as_ref().map(ItemId::as_str),
            Some("seg:claude_code:sess:tool:s1:subagent")
        );
        assert_eq!(
            items[4].body,
            ItemBody::Subagent {
                child_session_id: Some("child-1".into()),
                title: Some("Map the parsers".into()),
                agent: Some("Explore".into()),
                duration_ms: Some(48_000),
                progress: None,
            }
        );
        assert_eq!(items[4].status, ItemStatus::Completed);
    }

    #[test]
    fn a_compaction_is_an_unmodelled_item_within_the_cap() {
        let long = "x".repeat(UNMODELLED_PAYLOAD_CAP);
        let compaction = |id: &str, record: Value| {
            with_meta(
                tool_use(Some(id), "context_compaction", None),
                json!({ "contextCompaction": record }),
            )
        };
        let counts = json!({"version": 1, "preTokens": 3005, "postTokens": 2590});
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("keep going")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![
                    compaction("cc1", json!({"version": 1})),
                    compaction("cc2", counts.clone()),
                    compaction("cc3", json!({"version": 1, "error": long})),
                ],
            ),
            message(
                "r1",
                MessageRole::Tool,
                2,
                vec![
                    tool_result(Some("cc1"), "summary of the work", false),
                    tool_result(Some("cc2"), &long, false),
                    tool_result(Some("cc3"), "summary", false),
                ],
            ),
        ]);
        let items = items(&events);
        assert_eq!(
            items[1].body,
            ItemBody::Unmodelled {
                frame: "context_compaction".into(),
                payload: Some(json!({
                    "meta": {"contextCompaction": {"version": 1}},
                    "output": "summary of the work",
                })),
                truncated: false,
            }
        );
        // A long summary goes; the counts stay.
        assert_eq!(
            items[2].body,
            ItemBody::Unmodelled {
                frame: "context_compaction".into(),
                payload: Some(json!({ "meta": { "contextCompaction": counts } })),
                truncated: true,
            }
        );
        // Too large without it too.
        assert_eq!(
            items[3].body,
            ItemBody::Unmodelled {
                frame: "context_compaction".into(),
                payload: None,
                truncated: true,
            }
        );
    }

    #[test]
    fn an_id_less_result_answers_only_the_call_right_before_it() {
        let events = convert(&[
            message("u1", MessageRole::User, 0, vec![text("where am I")]),
            message(
                "a1",
                MessageRole::Assistant,
                1,
                vec![tool_use(None, "Bash", Some(r#"{"command":"pwd"}"#))],
            ),
            message("r1", MessageRole::Tool, 2, vec![tool_result(None, "/repo", false)]),
            message(
                "a2",
                MessageRole::Assistant,
                3,
                vec![
                    tool_use(None, "Bash", Some(r#"{"command":"ls"}"#)),
                    text("between"),
                ],
            ),
            message("r2", MessageRole::Tool, 4, vec![tool_result(None, "lost", false)]),
        ]);
        let items = items(&events);
        assert_eq!(items.len(), 4);
        assert_eq!(tool_call(items[1]).output.as_deref(), Some("/repo"));
        assert_eq!(tool_call(items[2]).output, None);
    }

    struct Fixture {
        turns: Vec<MessageTurn>,
    }

    fn summary() -> ConversationSummary {
        ConversationSummary {
            id: "conv-1".into(),
            agent_type: AgentType::ClaudeCode,
            folder_path: None,
            folder_name: None,
            title: None,
            started_at: at(0),
            ended_at: None,
            message_count: 0,
            model: None,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        }
    }

    impl AgentParser for Fixture {
        fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
            Ok(vec![summary()])
        }

        fn get_conversation(&self, _id: &str) -> Result<ConversationDetail, ParseError> {
            Ok(ConversationDetail {
                summary: summary(),
                turns: self.turns.clone(),
                session_stats: None,
                transcript_watermark: None,
            })
        }
    }

    fn turn(id: &str, role: TurnRole, blocks: Vec<ContentBlock>) -> MessageTurn {
        MessageTurn {
            id: id.into(),
            role,
            blocks,
            timestamp: at(0),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
            send_id: None,
            extension_appended: Vec::new(),
        }
    }

    #[test]
    fn the_default_read_events_converts_the_detail_by_position() {
        let parser = Fixture {
            turns: vec![
                turn("turn-0", TurnRole::User, vec![text("open a.rs")]),
                turn(
                    "turn-1",
                    TurnRole::Assistant,
                    vec![
                        text("reading"),
                        tool_use(Some("t1"), "Read", Some(r#"{"file_path":"a.rs"}"#)),
                        tool_result(Some("t1"), "fn main() {}", false),
                    ],
                ),
            ],
        };
        let events = parser
            .read_events("conv-1", "seg-a")
            .expect("the fixture parses");
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg-a:claude_code:conv-1:m:turn-0:0 in t0",
                "assistant_text seg-a:claude_code:conv-1:m:turn-1:0 in t0",
                "tool_call seg-a:claude_code:conv-1:tool:t1 in t0",
                "end t0 EndTurn",
            ]
        );
        let call = tool_call(items(&events)[2]);
        assert_eq!(call.canonical, ToolCanonical::Read);
        assert_eq!(call.output.as_deref(), Some("fn main() {}"));
    }

    /// The exact bytes `append_agent_routes` puts on the wire.
    fn routing_frame(agent_wire: &str) -> String {
        let mut blocks = vec![PromptInputBlock::Text {
            text: format!("ask [@A](codeg://agent/{agent_wire}) to help"),
        }];
        append_agent_routes(&mut blocks, true);
        match &blocks[1] {
            PromptInputBlock::Text { text } => text.clone(),
            _ => unreachable!("the routing block is text"),
        }
    }

    fn user_texts(events: &[AgentEvent]) -> Vec<Vec<String>> {
        items(events)
            .into_iter()
            .filter_map(|item| match &item.body {
                ItemBody::UserMessage { content, .. } => Some(
                    content
                        .iter()
                        .filter_map(|block| match block {
                            UserBlock::Text { text } => Some(text.clone()),
                            UserBlock::Image { .. } => None,
                        })
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_wrapper_strips_routing_frames_from_user_items() {
        let to_claude = "ask [@A](codeg://agent/claude_code) to help";
        let to_antigravity = "ask [@A](codeg://agent/antigravity) to help";
        let parser = crate::parsers::sanitized(Fixture {
            turns: vec![
                // The frame as its own block, as `append_agent_routes` sends it.
                turn(
                    "turn-0",
                    TurnRole::User,
                    vec![text(to_claude), text(&routing_frame("claude_code"))],
                ),
                turn("turn-1", TurnRole::Assistant, vec![text("on it")]),
                // The frame inside the prompt's one block.
                turn(
                    "turn-2",
                    TurnRole::User,
                    vec![text(&format!(
                        "{to_antigravity}\n{}",
                        routing_frame("antigravity")
                    ))],
                ),
                turn("turn-3", TurnRole::Assistant, vec![text("again")]),
            ],
        });
        let events = parser
            .read_events("conv-1", "seg")
            .expect("the fixture parses");
        assert_eq!(
            user_texts(&events),
            [vec![to_claude], vec![to_antigravity]]
        );
    }

    #[test]
    fn a_first_turn_that_was_only_a_routing_frame_leaves_no_turn() {
        let parser = crate::parsers::sanitized(Fixture {
            turns: vec![
                turn("turn-0", TurnRole::User, vec![text(&routing_frame("codex"))]),
                turn("turn-1", TurnRole::User, vec![text("hello")]),
                turn("turn-2", TurnRole::Assistant, vec![text("hi")]),
            ],
        });
        let events = parser
            .read_events("conv-1", "seg")
            .expect("the fixture parses");
        assert_eq!(
            shape(&events),
            [
                "start t1 Prompt",
                "user_message seg:claude_code:conv-1:m:turn-1:0 in t1",
                "assistant_text seg:claude_code:conv-1:m:turn-2:0 in t1",
                "end t1 EndTurn",
            ]
        );
    }

    /// A parser whose own `read_events` hands back these events.
    struct EventsFixture(Vec<AgentEvent>);

    impl AgentParser for EventsFixture {
        fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
            Ok(vec![summary()])
        }

        fn get_conversation(&self, _id: &str) -> Result<ConversationDetail, ParseError> {
            Ok(ConversationDetail {
                summary: summary(),
                turns: Vec::new(),
                session_stats: None,
                transcript_watermark: None,
            })
        }

        fn read_events(
            &self,
            _conversation_id: &str,
            _segment: &str,
        ) -> Result<Vec<AgentEvent>, ParseError> {
            Ok(self.0.clone())
        }
    }

    fn prompt_item(id: &str, turn: &str, prompt: &str) -> AgentEvent {
        AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(id),
                turn_id: Some(TurnId::new(turn)),
                parent_id: None,
                status: ItemStatus::Completed,
                at: None,
                body: ItemBody::UserMessage {
                    source: UserMessageSource::Prompt,
                    content: vec![UserBlock::Text {
                        text: prompt.into(),
                    }],
                    op_id: None,
                },
            },
        }
    }

    #[test]
    fn an_empty_trailing_frame_turn_keeps_the_completion_before_it() {
        let failed = AgentEvent::TurnCompleted {
            turn_id: TurnId::new("t0"),
            attempt: 1,
            origin: TurnOrigin::Prompt,
            stop_reason: StopReason::Error,
            failure: Some(Failure::new(FailureClass::Other, "API Error: 500")),
        };
        let started = |turn: &str| AgentEvent::TurnStarted {
            turn_id: TurnId::new(turn),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        };
        let before = vec![started("t0"), prompt_item("u0", "t0", "go"), failed];
        let mut events = before.clone();
        events.extend([
            started("t1"),
            prompt_item("u1", "t1", &routing_frame("codex")),
            AgentEvent::TurnCompleted {
                turn_id: TurnId::new("t1"),
                attempt: 1,
                origin: TurnOrigin::Prompt,
                stop_reason: StopReason::EndTurn,
                failure: None,
            },
        ]);
        let parser = crate::parsers::sanitized(EventsFixture(events));
        let events = parser
            .read_events("conv-1", "seg")
            .expect("the fixture parses");
        assert_eq!(events, before);
    }

    #[test]
    fn a_prompt_that_was_only_a_routing_frame_joins_the_turn_before_it() {
        let parser = crate::parsers::sanitized(Fixture {
            turns: vec![
                turn("turn-0", TurnRole::User, vec![text("first")]),
                turn("turn-1", TurnRole::Assistant, vec![text("a")]),
                turn("turn-2", TurnRole::User, vec![text(&routing_frame("codex"))]),
                turn("turn-3", TurnRole::Assistant, vec![text("b")]),
                turn("turn-4", TurnRole::User, vec![text("second")]),
                turn("turn-5", TurnRole::Assistant, vec![text("c")]),
            ],
        });
        let events = parser
            .read_events("conv-1", "seg")
            .expect("the fixture parses");
        assert_eq!(
            shape(&events),
            [
                "start t0 Prompt",
                "user_message seg:claude_code:conv-1:m:turn-0:0 in t0",
                "assistant_text seg:claude_code:conv-1:m:turn-1:0 in t0",
                "assistant_text seg:claude_code:conv-1:m:turn-3:0 in t0",
                "end t0 EndTurn",
                "start t2 Prompt",
                "user_message seg:claude_code:conv-1:m:turn-4:0 in t2",
                "assistant_text seg:claude_code:conv-1:m:turn-5:0 in t2",
                "end t2 EndTurn",
            ]
        );
    }
}
