//! codex driver: `items` (task D2).
//!
//! Codex thread items → contract items (DESIGN §2.3, §16.1). [`Items`] keeps
//! what the driver has said about every item of the session, so each frame
//! becomes the events that move the item on: an `item.upsert` when its body
//! or status changed, `item.append_text` / `item.append_output` for deltas,
//! `item.close` when a turn settles it.
//!
//! **Ids** come from `codeg_history::item_ids::codex` (A20b), so a live item
//! has the id the parser gives it in history: messages by their ordinal in
//! the turn, everything else by its native id. A message seen before its
//! turn's start gets a provisional id until the driver lists the turn
//! ([`Items::awaits_list`], [`Items::turn_listed`]). An item the driver never
//! sent, from before a resume or a fork, is found by its id: it names the
//! thread and the turn ([`Items::native_turn_of`]).
//!
//! **Drafts.** Agent messages, reasoning and plans stream. One that a
//! `willRetry` error supersedes is closed `retracted`, as the next attempt
//! says it again; so is one that a turn which ended well never completed (an
//! answer to an async question can interrupt it). A message gives its number
//! back ([`Items::retract_drafts`]). One that a stop or a failure of its turn
//! cuts off keeps what it said, which the user may be reading, and
//! ends with the turn's status ([`Items::settle_turn`]). The rollout has
//! none of them, so the text is gone once the conversation is opened again.
//! Nothing is sent for a retracted item after. One that completes blank
//! (Codex sends reasoning without a summary, and empty messages between tool
//! calls) is no item either, in history or here; an `agentMessage` keeps its
//! number, as the rollout counts it.
//!
//! **Agent messages** show what history shows for them: file citations as
//! links, no heartbeat block of an automation
//! (`codeg_history::parsers::codex_agent_message_text`). While one streams,
//! an end that may still become either is held back.
//!
//! **Stop.** What a stopped turn was waiting on ends `cancelled`, also when
//! Codex closes it as failed because of the stop ([`Items::stop_turn`]). A
//! command that already gave the model its turn back (a dev server in the
//! background, [`Items::commands_returned`]) is not stopped, unless the user
//! stops everything: it runs on, and ends `completed` with the turn, as
//! history has it.
//!
//! **Background.** A command its turn leaves running gets a card of its own,
//! a background task, which stays until the command ends
//! ([`Items::leave_running`], [`Items::command_ended`]). The card goes up with
//! the turn's end, so the session never looks idle, and goes again unless
//! Codex then lists the command ([`Items::terminals_listed`]).
//!
//! **Native ids.** A tool call's `extra` holds the id Codex gave the item
//! ([`NATIVE_CALL_ID_KEY`]), as in history: what Codeg recorded about the
//! call (an approval, a delegated child) is joined on it.
//!
//! **Text offsets** (`item.append_text.from`) are UTF-8 byte offsets into
//! the item's text.

mod questions;

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, TimeZone, Utc};
use codeg_history::canonical::canonical_tool;
use codeg_history::history_events::NATIVE_CALL_ID_KEY;
use codeg_history::item_ids::codex::{self as ids, HistoryRef, LiveOrdinals};
use codeg_history::parsers::codex_agent_message_text::{
    render_agent_message_text, AgentMessageTextStream,
};
use codeg_history::parsers::codex_async_questions::AsyncReply;
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, BackgroundTaskKind, Failure, FileChange, FileOp, Image,
    IntentAction, IntentScope, Item, ItemBody, ItemId, ItemStatus, NoticeSeverity, OptionIntent,
    RequestId, TextChannel, TodoEntry, TodoStatus, ToolApproval, ToolCall, ToolKind, TurnId,
    UserBlock, UserMessageSource, UNMODELLED_PAYLOAD_CAP,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Map, Value};

pub(super) use questions::reply_of;

use super::types::{
    CollabAgentTool, CollabAgentToolCallItem, CollabAgentToolCallStatus, CommandExecutionItem,
    CommandExecutionSource, DynamicToolCallItem, ExecutionStatus, FileChangeItem, FileUpdateChange,
    McpToolCallItem, PatchChangeKind, SleepItem, SubAgentActivityKind, ThreadItem, ToolCallStatus,
    Turn, TurnPlanStep, UserInput,
};

/// Wire types whose text streams and may be retracted.
const DRAFT_TYPES: [&str; 3] = ["agentMessage", "reasoning", "plan"];

/// The native id the turn plan (`turn/plan/updated`) is keyed under: one
/// todo list per turn.
const TURN_PLAN_ID: &str = "turn-plan";

/// The key that names the operation of a `collab_agent` call, as the parser
/// (`COLLAB_OP_KEY`) and the frontend (`collab-tool.ts`) have it.
const COLLAB_OP_KEY: &str = "__codegCollabOp";

/// The commands a stopped turn waited on ([`Items::stop_turn`]).
#[derive(Debug, Default)]
pub struct StoppedCommands {
    /// Their processes, as far as Codex named them.
    pub processes: Vec<String>,
    /// The native ids of the others: a command's start may leave its process
    /// out.
    pub unnamed: Vec<String>,
}

impl StoppedCommands {
    pub fn is_empty(&self) -> bool {
        self.processes.is_empty() && self.unnamed.is_empty()
    }
}

/// A running command, as Codex lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    /// The native id of its item.
    pub item: String,
    /// Its process. A command's start may leave it out, the list never does.
    pub process: Option<String>,
    /// The command line.
    pub command: String,
}

impl Terminal {
    /// Whether the command `item`, run as `process`, is this one.
    fn is(&self, item: &str, process: Option<&str>) -> bool {
        let same_process = match (self.process.as_deref(), process) {
            (Some(own), Some(process)) => own == process,
            _ => true,
        };
        self.item == item && same_process
    }
}

/// A command that runs on in the background, and the card that says so.
#[derive(Debug, Clone)]
struct Background {
    terminal: Terminal,
    card: Item,
    /// Codex listed it.
    listed: bool,
    /// The user stopped it: a failure after that is the stop's.
    stopped: bool,
}

/// The end of a command in the background ([`Items::command_ended`]).
#[derive(Debug)]
pub struct BackgroundEnd {
    /// Its card closes.
    pub closed: AgentEvent,
    /// Its command line, unless the user stopped it.
    pub by_itself: Option<String>,
}

/// What a list of the running commands changed ([`Items::terminals_listed`]).
#[derive(Debug, Default)]
pub struct Listed {
    pub events: Vec<AgentEvent>,
    /// The command lines of those that ended by themselves without Codex
    /// saying so.
    pub ended: Vec<String>,
}

/// What a sub-agent's thread did, as its card shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildRun {
    /// `InProgress` while a turn of it runs, else how the last one ended.
    pub status: ItemStatus,
    /// How long its turns took, once none runs.
    pub took_ms: Option<u64>,
}

impl ChildRun {
    pub const WORKING: Self = Self {
        status: ItemStatus::InProgress,
        took_ms: None,
    };
}

/// Where a frame's item belongs.
#[derive(Debug, Clone)]
pub struct ItemCx<'a> {
    /// The Codex thread whose history holds the item.
    pub thread: &'a str,
    /// Its Codex turn.
    pub native_turn: &'a str,
    /// The contract turn it is part of, when the driver knows it.
    pub turn_id: Option<TurnId>,
    /// The sub-agent card a child thread's items hang under.
    pub parent_id: Option<ItemId>,
    /// How a user message got there (prompt, steer, …).
    pub user_source: UserMessageSource,
    /// The dispatch a user message echoes.
    pub op_id: Option<String>,
}

impl<'a> ItemCx<'a> {
    pub fn new(thread: &'a str, native_turn: &'a str, turn_id: Option<TurnId>) -> Self {
        Self {
            thread,
            native_turn,
            turn_id,
            parent_id: None,
            user_source: UserMessageSource::Prompt,
            op_id: None,
        }
    }
}

/// How much a command in the background may have printed, in bytes, before
/// its call keeps only the last half of it.
const BACKGROUND_OUTPUT_MAX: usize = 128 * 1024;

/// The whole lines among the last `max` bytes of `text`; all of those bytes
/// when no line begins there.
fn last_lines(text: &str, max: usize) -> &str {
    let mut from = text.len().saturating_sub(max);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let tail = &text[from..];
    match tail.split_once('\n') {
        Some((_, lines)) if from > 0 && !lines.is_empty() => lines,
        _ => tail,
    }
}

/// What the driver has said about one item.
#[derive(Debug, Clone)]
struct Tracked {
    thread: String,
    native_turn: String,
    native_id: String,
    item_type: String,
    turn_id: Option<TurnId>,
    parent_id: Option<ItemId>,
    at: Option<DateTime<Utc>>,
    /// The last body upserted; `None` while only deltas came.
    body: Option<ItemBody>,
    status: ItemStatus,
    /// The text streamed so far (messages, reasoning, plans), as shown.
    text: String,
    /// An agent message: what holds back the end of its text.
    prose: AgentMessageTextStream,
    /// How much text, as Codex wrote it, went into `prose`.
    prose_len: usize,
    /// The output streamed so far (commands, file changes, MCP progress).
    output: String,
    /// Reasoning: a summary delta came, so raw-text deltas are not shown.
    summary_seen: bool,
    /// Reasoning: the summary part the last delta extended.
    summary_index: Option<i64>,
    /// A command the model runs, which a stop ends ([`is_model_command`]).
    model_command: bool,
    /// Its process, once Codex said which.
    process: Option<String>,
    /// A command that runs on in the background: the model has its result.
    returned: bool,
    /// The user stopped it: a failure after that is the stop's.
    stopped: bool,
    /// A sub-agent's card: what its thread did ([`Items::child_run`]).
    child: Option<ChildRun>,
}

impl Tracked {
    fn new(
        cx: &ItemCx<'_>,
        item_type: &str,
        native_id: &str,
        status: ItemStatus,
        at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            thread: cx.thread.to_owned(),
            native_turn: cx.native_turn.to_owned(),
            native_id: native_id.to_owned(),
            item_type: item_type.to_owned(),
            turn_id: cx.turn_id.clone(),
            parent_id: cx.parent_id.clone(),
            at,
            body: None,
            status,
            text: String::new(),
            prose: AgentMessageTextStream::default(),
            prose_len: 0,
            output: String::new(),
            summary_seen: false,
            summary_index: None,
            model_command: false,
            process: None,
            returned: false,
            stopped: false,
            child: None,
        }
    }

    fn is_of(&self, thread: &str, turn: &str) -> bool {
        self.thread == thread && self.native_turn == turn
    }

    fn is_open(&self) -> bool {
        matches!(self.status, ItemStatus::Pending | ItemStatus::InProgress)
    }

    /// The card of a sub-agent at work: its own thread says when it ends.
    fn child_works(&self) -> bool {
        self.child == Some(ChildRun::WORKING)
    }

    fn is_draft(&self) -> bool {
        DRAFT_TYPES.contains(&self.item_type.as_str())
    }

    /// An agent message goes on by `delta`: what that adds to its text.
    fn stream_prose(&mut self, delta: &str, cwd: &str) -> String {
        self.prose_len += delta.len();
        self.prose.push(delta, cwd)
    }

    /// The text to show for an agent message a frame carries as `text`. A
    /// frame with less than what streamed keeps what streamed.
    fn prose_text(&mut self, text: &str, cwd: &str, completed: bool) -> String {
        if completed && !text.is_empty() {
            self.text = render_agent_message_text(text, cwd);
        } else if completed {
            let rest = self.prose.flush(cwd);
            self.text.push_str(&rest);
        } else if text.len() > self.prose_len {
            self.prose = AgentMessageTextStream::default();
            self.prose_len = 0;
            self.text = self.stream_prose(text, cwd);
        }
        self.text.clone()
    }

    fn item(&self, id: &ItemId) -> Option<Item> {
        Some(Item {
            id: id.clone(),
            turn_id: self.turn_id.clone(),
            parent_id: self.parent_id.clone(),
            status: self.status,
            at: self.at,
            body: self.body.clone()?,
        })
    }
}

/// The session's items.
#[derive(Debug)]
pub struct Items {
    segment: String,
    /// The session's folder, which a cited file's path is relative to.
    cwd: String,
    ordinals: LiveOrdinals,
    tracked: HashMap<ItemId, Tracked>,
    /// Async calls and the messages that answered them, per Codex thread.
    questions: HashMap<String, questions::Questions>,
    /// Retracted items, `(thread, turn, native id)`: nothing more is sent
    /// for them. Keyed natively, since a retracted message's number goes to
    /// the next message.
    retracted: Vec<(String, String, String)>,
    /// Every `(thread, turn)` in the order the driver first saw it.
    turn_order: Vec<(String, String)>,
    /// The `(thread, turn)`s the user stopped.
    stopped_turns: Vec<(String, String)>,
    /// The commands of the session's own thread that run in the background.
    background: Vec<Background>,
    /// What Codex's reviewer decided about calls that don't show yet.
    reviews: HashMap<ItemId, ToolApproval>,
    /// Counter for the ids of Codeg's own notices.
    notices: u64,
}

impl Items {
    pub fn new(segment: impl Into<String>) -> Self {
        Self {
            segment: segment.into(),
            cwd: String::new(),
            ordinals: LiveOrdinals::new(),
            tracked: HashMap::new(),
            questions: HashMap::new(),
            retracted: Vec::new(),
            turn_order: Vec::new(),
            stopped_turns: Vec::new(),
            background: Vec::new(),
            reviews: HashMap::new(),
            notices: 0,
        }
    }

    pub fn segment(&self) -> &str {
        &self.segment
    }

    /// The folder the session's thread runs in, as history has it
    /// (`session_meta.cwd`).
    pub fn set_cwd(&mut self, cwd: impl Into<String>) {
        self.cwd = cwd.into();
    }

    /// The live id of an item a frame names.
    pub fn live_id(
        &mut self,
        thread: &str,
        turn: &str,
        item_type: &str,
        native_id: &str,
    ) -> ItemId {
        ids::live_id(
            &self.segment,
            &mut self.ordinals,
            thread,
            turn,
            item_type,
            native_id,
        )
    }

    /// The id of a turn's first message (its prompt): what `thread.truncate`
    /// names when the turn is reverted.
    pub fn first_message_id(&self, thread: &str, turn: &str) -> ItemId {
        ids::history_id(
            &self.segment,
            thread,
            turn,
            HistoryRef::Message { ordinal: 0 },
        )
    }

    /// The driver saw the turn begin.
    pub fn turn_started(&mut self, thread: &str, turn: &str) {
        self.ordinals.turn_started(thread, turn);
        self.saw_turn(thread, turn);
    }

    pub fn awaits_list(&self, thread: &str, turn: &str) -> bool {
        self.ordinals.awaits_list(thread, turn)
    }

    /// A full list of the turn's items (`thread/items/list{turnId}`, a
    /// `full` turn list): the rebinds of its provisional message ids.
    pub fn turn_listed(
        &mut self,
        thread: &str,
        turn: &str,
        items: &[ThreadItem],
    ) -> Vec<AgentEvent> {
        let message_ids: Vec<&str> = items
            .iter()
            .filter(|item| item.tag().is_some_and(ids::is_message_type))
            .filter_map(ThreadItem::id)
            .collect();
        let events = self
            .ordinals
            .turn_listed(&self.segment, thread, turn, &message_ids);
        self.rebound(&events);
        events
    }

    /// The Codex turn of `thread` that holds the item `id`: one the driver
    /// sent, or one only history has. `None` for another thread's item.
    pub fn native_turn_of(&self, thread: &str, id: &ItemId) -> Option<String> {
        match self.tracked.get(id) {
            Some(tracked) => (tracked.thread == thread).then(|| tracked.native_turn.clone()),
            None => turn_in_id(thread, id).map(str::to_owned),
        }
    }

    /// `turn` and the thread's turns seen after it, in order. A turn the
    /// driver never saw is from before it opened the thread: every turn it
    /// saw came after.
    pub fn turns_from(&self, thread: &str, turn: &str) -> Vec<String> {
        let known = self.knows_turn(thread, turn);
        let mut turns: Vec<String> = self
            .turn_order
            .iter()
            .filter(|(known, _)| known == thread)
            .map(|(_, known)| known.clone())
            .skip_while(|seen| known && seen != turn)
            .collect();
        if !known {
            turns.insert(0, turn.to_owned());
        }
        turns
    }

    /// Whether the driver saw `turn` of `thread` (a frame, a list).
    pub fn knows_turn(&self, thread: &str, turn: &str) -> bool {
        self.turn_order
            .iter()
            .any(|(known, seen)| known == thread && seen == turn)
    }

    /// Forget the items of `turns` (reverted).
    pub fn forget_turns(&mut self, thread: &str, turns: &[String]) -> Vec<AgentEvent> {
        self.tracked
            .retain(|_, tracked| tracked.thread != thread || !turns.contains(&tracked.native_turn));
        self.turn_order
            .retain(|(known, turn)| known != thread || !turns.contains(turn));
        self.questions
            .get_mut(thread)
            .map_or_else(Vec::new, |questions| {
                questions.rewind(&mut self.tracked, turns)
            })
    }

    fn saw_turn(&mut self, thread: &str, turn: &str) {
        let known = self
            .turn_order
            .iter()
            .any(|(known, seen)| known == thread && seen == turn);
        if !known {
            self.turn_order.push((thread.to_owned(), turn.to_owned()));
        }
    }

    fn is_retracted(&self, thread: &str, turn: &str, native_id: &str) -> bool {
        self.retracted
            .iter()
            .any(|(known, seen, id)| known == thread && seen == turn && id == native_id)
    }

    /// `item/started` (`completed: false`) or `item/completed`, also items
    /// from a list (load, resync), which are final.
    pub fn observe(
        &mut self,
        cx: &ItemCx<'_>,
        item: &ThreadItem,
        completed: bool,
        at: Option<DateTime<Utc>>,
    ) -> Vec<AgentEvent> {
        self.observe_with_reply(cx, item, completed, at, reply_of(item))
    }

    /// Live delivery needs to identify a reply before assigning a dispatch.
    pub(super) fn observe_with_reply(
        &mut self,
        cx: &ItemCx<'_>,
        item: &ThreadItem,
        completed: bool,
        at: Option<DateTime<Utc>>,
        reply: Option<AsyncReply>,
    ) -> Vec<AgentEvent> {
        let item_type = item.tag().unwrap_or("unknown").to_owned();
        let Some(native_id) = item.id().map(str::to_owned) else {
            return vec![self.unmodelled(cx, item)];
        };
        if self.is_retracted(cx.thread, cx.native_turn, &native_id) || ends_child(item) {
            return Vec::new();
        }
        self.saw_turn(cx.thread, cx.native_turn);
        let id = self.live_id(cx.thread, cx.native_turn, &item_type, &native_id);
        // Even a folded message keeps its ordinal, as it does in the rollout.
        let display = if let Some(reply) = reply {
            match self.answer_question(cx, &id, &native_id, reply) {
                Ok(events) => return events,
                Err(text) => Some(text),
            }
        } else {
            None
        };
        let existing = self.tracked.get(&id).cloned();
        if !completed && existing.as_ref().is_some_and(|known| !known.is_open()) {
            // A rejoin replay of an item that already completed.
            return Vec::new();
        }
        let known = existing.is_some();
        let mut tracked = existing.unwrap_or_else(|| {
            Tracked::new(cx, &item_type, &native_id, ItemStatus::InProgress, at)
        });
        if tracked.turn_id.is_none() {
            tracked.turn_id = cx.turn_id.clone();
        }
        if let ThreadItem::CommandExecution(command) = item {
            if is_model_command(command) {
                tracked.model_command = true;
                tracked.process = command.process_id.clone().or(tracked.process);
            }
        }
        let (mut body, mut status) = map_item(cx, item, completed);
        if let (Some(text), ItemBody::UserMessage { content, .. }) = (display, &mut body) {
            *content = vec![UserBlock::Text { text }];
        }
        if let ThreadItem::AgentMessage(message) = item {
            if let Some(card) = self.question_card(cx.thread, &id, message) {
                body = card;
            }
        }
        if let ItemBody::ToolCall(call) = &mut body {
            name_call(call, &native_id);
        }
        if tracked.stopped && status == ItemStatus::Failed {
            status = ItemStatus::Cancelled;
            if let ItemBody::ToolCall(call) = &mut body {
                // The killed process's, not the command's.
                call.exit_code = None;
            }
        }
        if let (ThreadItem::AgentMessage(_), ItemBody::AssistantText { text }) = (item, &mut body) {
            *text = tracked.prose_text(text, &self.cwd, completed);
        }
        if let ItemBody::Subagent { duration_ms, .. } = &mut body {
            match tracked.child {
                Some(run) => {
                    *duration_ms = run.took_ms;
                    status = run.status;
                }
                // It was sent to work, not done with it.
                None if starts_child(item) && tracked.is_open() => {
                    status = ItemStatus::InProgress;
                }
                None => {}
            }
        }
        merge_streamed(&mut tracked, &mut body, completed);
        if completed && tracked.is_draft() && is_blank(&body) && !asks(item) {
            self.tracked.remove(&id);
            self.retracted
                .push((tracked.thread, tracked.native_turn, native_id));
            let close = AgentEvent::ItemClose {
                item_id: id,
                status: ItemStatus::Retracted,
            };
            return known.then_some(close).into_iter().collect();
        }
        if tracked.body.as_ref() == Some(&body) && tracked.status == status {
            return Vec::new();
        }
        tracked.body = Some(body);
        tracked.status = status;
        self.remember_after_answer(cx, &id);
        let review = self.reviews.remove(&id);
        let event = tracked.item(&id).map(|item| AgentEvent::ItemUpsert {
            item: with_review(item, review),
        });
        self.tracked.insert(id, tracked);
        event.into_iter().collect()
    }

    /// Codex's reviewer decided about the call `native_id`, for `why`: the
    /// call as it shows, with that on it; one that doesn't show yet will have
    /// it from the start. Told once: an upsert without an approval leaves the
    /// one there is, so a later one of the user's stays.
    pub fn reviewed(
        &mut self,
        thread: &str,
        turn: &str,
        native_id: &str,
        approved: bool,
        why: Option<String>,
    ) -> Option<AgentEvent> {
        let id = ids::history_id(
            &self.segment,
            thread,
            turn,
            HistoryRef::Other { native_id },
        );
        let review = ToolApproval {
            request_id: RequestId::new(format!("review:{native_id}")),
            option_id: None,
            label: why,
            intent: Some(OptionIntent {
                action: if approved {
                    IntentAction::Allow
                } else {
                    IntentAction::Reject
                },
                scope: IntentScope::Once,
            }),
            origin: Some(AnswerOrigin::AutoReview),
            at: Some(Utc::now()),
        };
        let shown = self
            .tracked
            .get(&id)
            .and_then(|tracked| Some((tracked.item(&id)?, &tracked.output)));
        let Some((mut item, output)) = shown else {
            self.reviews.insert(id, review);
            return None;
        };
        if let ItemBody::ToolCall(call) = &mut item.body {
            // What it printed so far: the body was sent before that.
            if call.output.as_ref().map_or(0, String::len) < output.len() {
                call.output = Some(output.clone());
            }
        }
        Some(AgentEvent::ItemUpsert {
            item: with_review(item, Some(review)),
        })
    }

    /// What the sub-agent of the card `card` did changed. Its launch by an
    /// older Codex is a call, which has its own status.
    pub fn child_run(&mut self, card: &ItemId, run: ChildRun) -> Vec<AgentEvent> {
        let Some(tracked) = self.tracked.get_mut(card) else {
            return Vec::new();
        };
        let Some(ItemBody::Subagent { duration_ms, .. }) = &mut tracked.body else {
            return Vec::new();
        };
        if tracked.child == Some(run) {
            return Vec::new();
        }
        *duration_ms = run.took_ms;
        tracked.child = Some(run);
        tracked.status = run.status;
        let item = tracked.item(card);
        item.map(|item| AgentEvent::ItemUpsert { item }).into_iter().collect()
    }

    /// The task that stands for the sub-agent `thread` while it works on
    /// without the turn that sent it; its card is `card`. Stopped by the
    /// thread's id; its item is one of the turn `native`, since a closed one
    /// is not told again.
    pub fn child_task(&self, thread: &str, native: &str, card: &ItemId) -> Item {
        let tracked = self.tracked.get(card);
        let named = match tracked.and_then(|tracked| tracked.body.as_ref()) {
            Some(ItemBody::Subagent { title, agent, .. }) => title.clone().or_else(|| agent.clone()),
            _ => None,
        };
        Item {
            id: ItemId::new(format!(
                "{}:{}:{thread}:~background@{native}",
                self.segment,
                ids::PROVIDER,
            )),
            turn_id: tracked.and_then(|tracked| tracked.turn_id.clone()),
            parent_id: Some(card.clone()),
            status: ItemStatus::InProgress,
            at: Some(Utc::now()),
            body: ItemBody::BackgroundTask {
                task_id: thread.to_owned(),
                kind: BackgroundTaskKind::Agent,
                name: named.unwrap_or_else(|| thread.to_owned()),
                description: None,
                can_stop: true,
                summary: None,
                output_path: None,
                tool_call: Some(card.clone()),
                phase: None,
                current_agent: None,
                last_tool: None,
            },
        }
    }

    /// A text delta of a message, plan or reasoning item (`channel` text).
    pub fn text_delta(
        &mut self,
        cx: &ItemCx<'_>,
        item_type: &str,
        native_id: &str,
        delta: &str,
    ) -> Vec<AgentEvent> {
        let cwd = self.cwd.clone();
        let Some((id, tracked)) = self.open_entry(cx, item_type, native_id) else {
            return Vec::new();
        };
        if item_type != "agentMessage" {
            return append_text(tracked, &id, delta);
        }
        let shown = tracked.stream_prose(delta, &cwd);
        append_text(tracked, &id, &shown)
    }

    /// `item/reasoning/summaryTextDelta`.
    pub fn summary_delta(
        &mut self,
        cx: &ItemCx<'_>,
        native_id: &str,
        index: i64,
        delta: &str,
    ) -> Vec<AgentEvent> {
        let Some((id, tracked)) = self.open_entry(cx, "reasoning", native_id) else {
            return Vec::new();
        };
        if !tracked.summary_seen {
            // The summary replaces whatever raw text was shown.
            tracked.summary_seen = true;
            if !tracked.text.is_empty() {
                tracked.text.clear();
                return reset_reasoning(tracked, &id, delta, index);
            }
        }
        let mut text = String::new();
        if tracked.summary_index.is_some_and(|last| last != index) && !tracked.text.is_empty() {
            text.push_str("\n\n");
        }
        tracked.summary_index = Some(index);
        text.push_str(delta);
        append_text(tracked, &id, &text)
    }

    /// `item/reasoning/summaryPartAdded`: a new summary part begins.
    pub fn summary_part(
        &mut self,
        cx: &ItemCx<'_>,
        native_id: &str,
        index: i64,
    ) -> Vec<AgentEvent> {
        let Some((id, tracked)) = self.open_entry(cx, "reasoning", native_id) else {
            return Vec::new();
        };
        tracked.summary_seen = true;
        if tracked.summary_index.is_some_and(|last| last != index) && !tracked.text.is_empty() {
            tracked.summary_index = Some(index);
            return append_text(tracked, &id, "\n\n");
        }
        tracked.summary_index = Some(index);
        Vec::new()
    }

    /// `item/reasoning/textDelta`: shown only while no summary came.
    pub fn reasoning_text_delta(
        &mut self,
        cx: &ItemCx<'_>,
        native_id: &str,
        delta: &str,
    ) -> Vec<AgentEvent> {
        let Some((id, tracked)) = self.open_entry(cx, "reasoning", native_id) else {
            return Vec::new();
        };
        if tracked.summary_seen {
            return Vec::new();
        }
        append_text(tracked, &id, delta)
    }

    /// A command's or file change's output delta, an MCP call's progress.
    pub fn output_delta(
        &mut self,
        cx: &ItemCx<'_>,
        item_type: &str,
        native_id: &str,
        delta: &str,
    ) -> Vec<AgentEvent> {
        let Some((id, tracked)) = self.open_entry(cx, item_type, native_id) else {
            return self.background_output(cx, native_id, delta);
        };
        tracked.output.push_str(delta);
        vec![AgentEvent::ItemAppendOutput {
            item_id: id,
            text: delta.to_owned(),
            replace: false,
        }]
    }

    /// A command in the background wrote `delta`: the call that started it,
    /// closed with its turn, goes on showing what it prints. A server may
    /// print for hours, so only the last of it once that is long; its end
    /// brings the whole output.
    fn background_output(
        &mut self,
        cx: &ItemCx<'_>,
        native_id: &str,
        delta: &str,
    ) -> Vec<AgentEvent> {
        if !self.background.iter().any(|task| task.terminal.item == native_id) {
            return Vec::new();
        }
        let id = self.live_id(cx.thread, cx.native_turn, "commandExecution", native_id);
        let shown = self.tracked.get_mut(&id).filter(|tracked| tracked.body.is_some());
        let Some(tracked) = shown else {
            return Vec::new();
        };
        tracked.output.push_str(delta);
        let replace = tracked.output.len() > BACKGROUND_OUTPUT_MAX;
        let text = if replace {
            tracked.output = last_lines(&tracked.output, BACKGROUND_OUTPUT_MAX / 2).to_owned();
            tracked.output.clone()
        } else {
            delta.to_owned()
        };
        vec![AgentEvent::ItemAppendOutput {
            item_id: id,
            text,
            replace,
        }]
    }

    /// `item/fileChange/patchUpdated`: the patch so far.
    pub fn patch_updated(
        &mut self,
        cx: &ItemCx<'_>,
        native_id: &str,
        changes: &[FileUpdateChange],
    ) -> Vec<AgentEvent> {
        let Some((id, tracked)) = self.open_entry(cx, "fileChange", native_id) else {
            return Vec::new();
        };
        let mut call = match tracked.body.take() {
            Some(ItemBody::ToolCall(call)) => call,
            _ => Box::new(file_change_call(changes)),
        };
        name_call(&mut call, native_id);
        call.changes = file_changes(changes);
        call.input = Some(file_change_input(changes));
        tracked.body = Some(ItemBody::ToolCall(call));
        tracked.item(&id).map(|item| AgentEvent::ItemUpsert { item }).into_iter().collect()
    }

    /// `turn/plan/updated`: the turn's todo list.
    pub fn plan_updated(&mut self, cx: &ItemCx<'_>, steps: &[TurnPlanStep]) -> Vec<AgentEvent> {
        self.saw_turn(cx.thread, cx.native_turn);
        let id = self.live_id(cx.thread, cx.native_turn, "todo", TURN_PLAN_ID);
        let entries = steps
            .iter()
            .map(|step| TodoEntry {
                content: step.step.clone(),
                status: todo_status(&step.status),
            })
            .collect();
        let body = ItemBody::Todo { entries };
        self.remember_after_answer(cx, &id);
        let tracked = self.tracked.entry(id.clone()).or_insert_with(|| {
            let at = Some(Utc::now());
            Tracked::new(cx, "todo", TURN_PLAN_ID, ItemStatus::Completed, at)
        });
        if tracked.body.as_ref() == Some(&body) {
            return Vec::new();
        }
        tracked.body = Some(body);
        tracked.item(&id).map(|item| AgentEvent::ItemUpsert { item }).into_iter().collect()
    }

    /// A retry or a successful end superseded unfinished drafts. Their
    /// messages never made it into the rollout, so return their ordinals.
    pub fn retract_drafts(&mut self, thread: &str, turn: &str) -> Vec<AgentEvent> {
        let drafts: Vec<ItemId> = self
            .tracked
            .iter()
            .filter(|(_, tracked)| {
                tracked.is_of(thread, turn) && tracked.is_open() && tracked.is_draft()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut events = Vec::new();
        let mut messages = Vec::new();
        for id in sorted(drafts) {
            let Some(tracked) = self.tracked.remove(&id) else {
                continue;
            };
            if let Some(questions) = self.questions.get_mut(thread) {
                questions.retracted(&id);
            }
            events.push(AgentEvent::ItemClose {
                item_id: id,
                status: ItemStatus::Retracted,
            });
            self.retracted.push((
                thread.to_owned(),
                turn.to_owned(),
                tracked.native_id.clone(),
            ));
            if tracked.item_type == "agentMessage" {
                messages.push(tracked.native_id);
            }
        }
        // Close every draft before renumbering: a rebind can move another
        // draft, and string order is not ordinal order (m:10 precedes m:9).
        for native_id in messages {
            let rebinds = self
                .ordinals
                .retract(&self.segment, thread, turn, &native_id);
            self.rebound(&rebinds);
            events.extend(rebinds);
        }
        events
    }

    /// The model has the results of the turn's commands (Codex counts a
    /// response's tokens once its tools answered): one still open runs on in
    /// the background.
    pub fn commands_returned(&mut self, thread: &str, turn: &str) {
        for tracked in self.tracked.values_mut() {
            if tracked.is_of(thread, turn)
                && tracked.is_open()
                && !tracked.stopped
                && tracked.item_type == "commandExecution"
            {
                tracked.returned = true;
            }
        }
    }

    /// The user stops the turn: what it waits on is stopped with it, and with
    /// `all` what it left running in the background too. Its commands, whose
    /// processes `turn/interrupt` leaves running.
    pub fn stop_turn(&mut self, thread: &str, turn: &str, all: bool) -> StoppedCommands {
        if !self.is_stopped(thread, turn) {
            self.stopped_turns
                .push((thread.to_owned(), turn.to_owned()));
        }
        let mut stopped = StoppedCommands::default();
        for tracked in self.tracked.values_mut() {
            if tracked.is_of(thread, turn) && tracked.is_open() && (all || !tracked.returned) {
                tracked.stopped = true;
                match &tracked.process {
                    Some(process) => stopped.processes.push(process.clone()),
                    None if tracked.model_command => {
                        stopped.unnamed.push(tracked.native_id.clone())
                    }
                    None => {}
                }
            }
        }
        stopped.processes.sort();
        stopped.unnamed.sort();
        stopped
    }

    /// The turn wasn't stopped after all ([`Items::stop_turn`]): Codex refused
    /// to, or it was done before. Its commands were: by their processes.
    pub fn not_stopped(&mut self, thread: &str, turn: &str) {
        self.stopped_turns
            .retain(|(known, stopped)| known != thread || stopped != turn);
        for tracked in self.tracked.values_mut() {
            if tracked.is_of(thread, turn) && tracked.is_open() && !tracked.model_command {
                tracked.stopped = false;
            }
        }
    }

    /// Whether the user stopped the turn: a command it still starts is
    /// stopped too ([`Items::stop_turn`] again).
    pub fn is_stopped(&self, thread: &str, turn: &str) -> bool {
        self.stopped_turns
            .iter()
            .any(|(known, stopped)| known == thread && stopped == turn)
    }

    /// The user stops one command of the thread, by its process.
    pub fn stop_process(&mut self, thread: &str, process: &str) {
        for tracked in self.tracked.values_mut() {
            if tracked.thread == thread && tracked.process.as_deref() == Some(process) {
                tracked.stopped = true;
            }
        }
        for task in &mut self.background {
            if task.terminal.process.as_deref() == Some(process) {
                task.stopped = true;
            }
        }
    }

    /// The turn is about to end: each command the model started in it that
    /// still runs, and that a stop doesn't end, gets its card. Codex may know
    /// better: ask it, and tell [`Items::terminals_listed`].
    pub fn leave_running(&mut self, thread: &str, turn: &str) -> Vec<AgentEvent> {
        let running: Vec<ItemId> = self
            .tracked
            .iter()
            .filter(|(_, tracked)| {
                tracked.is_of(thread, turn)
                    && tracked.is_open()
                    && tracked.model_command
                    && !tracked.stopped
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut events = Vec::new();
        for id in sorted(running) {
            let Some(tracked) = self.tracked.get(&id) else {
                continue;
            };
            let command = match &tracked.body {
                Some(ItemBody::ToolCall(call)) => call.title.clone(),
                _ => None,
            };
            let terminal = Terminal {
                item: tracked.native_id.clone(),
                process: tracked.process.clone(),
                command: command.unwrap_or_else(|| tracked.native_id.clone()),
            };
            let turn_id = tracked.turn_id.clone();
            let card = self.background_card(thread, &terminal, turn_id, Some(id));
            events.push(self.runs_on(terminal, card, false));
        }
        events
    }

    /// The user stops everything: the commands in the background as well.
    pub fn stop_background(&mut self) -> StoppedCommands {
        let mut stopped = StoppedCommands::default();
        for task in &mut self.background {
            task.stopped = true;
            match &task.terminal.process {
                Some(process) => stopped.processes.push(process.clone()),
                None => stopped.unnamed.push(task.terminal.item.clone()),
            }
        }
        stopped
    }

    /// Whether a command runs in the background.
    pub fn has_background(&self) -> bool {
        !self.background.is_empty()
    }

    /// The cards of the commands in the background: what to ask Codex about.
    pub fn background_cards(&self) -> Vec<ItemId> {
        self.background
            .iter()
            .map(|task| task.card.id.clone())
            .collect()
    }

    /// Codex listed the thread's running commands, all of them when
    /// `complete`, for the cards `asked`. One it lists stays (and is sent
    /// again, which counts as a sign of life). One it doesn't was never in the
    /// background, or ended without Codeg hearing of it. With `adopt` every
    /// command it lists gets a card: the ones from before the session was
    /// opened here.
    pub fn terminals_listed(
        &mut self,
        thread: &str,
        asked: &[ItemId],
        listed: &[Terminal],
        complete: bool,
        adopt: bool,
    ) -> Listed {
        let mut events = Vec::new();
        let mut ended = Vec::new();
        for mut task in std::mem::take(&mut self.background) {
            if !asked.contains(&task.card.id) {
                self.background.push(task);
                continue;
            }
            let own = &task.terminal;
            let found = listed
                .iter()
                .find(|listed| listed.is(&own.item, own.process.as_deref()));
            let Some(found) = found else {
                if task.listed && !complete {
                    self.background.push(task);
                    continue;
                }
                let status = if task.listed {
                    ItemStatus::Completed
                } else {
                    ItemStatus::Retracted
                };
                events.push(close_of(&task.card.id, status));
                if task.listed && !task.stopped {
                    ended.push(task.terminal.command);
                }
                continue;
            };
            if task.terminal.process.is_none() {
                // The card names its process, by which it is stopped: this
                // one needs another.
                events.push(close_of(&task.card.id, ItemStatus::Retracted));
                task.terminal.process = found.process.clone();
                let Item {
                    turn_id, parent_id, ..
                } = task.card;
                task.card = self.background_card(thread, &task.terminal, turn_id, parent_id);
            }
            task.listed = true;
            events.push(AgentEvent::ItemUpsert {
                item: task.card.clone(),
            });
            self.background.push(task);
        }
        if !adopt {
            return Listed { events, ended };
        }
        for terminal in listed {
            let shown = self
                .background
                .iter()
                .any(|task| terminal.is(&task.terminal.item, task.terminal.process.as_deref()));
            // Its end was read before the list was.
            let over = self.tracked.values().any(|tracked| {
                tracked.thread == thread
                    && !tracked.is_open()
                    && terminal.is(&tracked.native_id, tracked.process.as_deref())
            });
            if !shown && !over {
                let card = self.background_card(thread, terminal, None, None);
                events.push(self.runs_on(terminal.clone(), card, true));
            }
        }
        Listed { events, ended }
    }

    /// `command` of the thread's `turn` ended ([`Items::observe`] has read
    /// it): so does its card in the background, if it has one.
    pub fn command_ended(
        &mut self,
        thread: &str,
        turn: &str,
        command: &CommandExecutionItem,
    ) -> Option<BackgroundEnd> {
        let process = command.process_id.as_deref();
        let at = self
            .background
            .iter()
            .position(|task| task.terminal.is(&command.id, process))?;
        let task = self.background.remove(at);
        let id = self.live_id(thread, turn, "commandExecution", &command.id);
        let status = match self.tracked.get(&id).map(|tracked| tracked.status) {
            Some(ItemStatus::Failed) if task.stopped => ItemStatus::Cancelled,
            Some(status @ (ItemStatus::Failed | ItemStatus::Cancelled)) => status,
            _ => ItemStatus::Completed,
        };
        Some(BackgroundEnd {
            closed: close_of(&task.card.id, status),
            by_itself: (!task.stopped).then_some(task.terminal.command),
        })
    }

    /// Codex ended the background command that ran as `process`.
    pub fn background_stopped(&mut self, process: &str) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        self.background.retain(|task| {
            let stopped = task.terminal.process.as_deref() == Some(process);
            if stopped {
                events.push(close_of(&task.card.id, ItemStatus::Cancelled));
            }
            !stopped
        });
        events
    }

    /// The session is over, and its background commands with it.
    pub fn end_background(&mut self) -> Vec<AgentEvent> {
        self.background
            .drain(..)
            .map(|task| close_of(&task.card.id, ItemStatus::Cancelled))
            .collect()
    }

    /// Keep `terminal` as running in the background, and show its card.
    fn runs_on(&mut self, terminal: Terminal, card: Item, listed: bool) -> AgentEvent {
        self.background.push(Background {
            terminal,
            card: card.clone(),
            listed,
            stopped: false,
        });
        AgentEvent::ItemUpsert { item: card }
    }

    /// The card of a command in the background, which the call `call` of
    /// `turn_id` started, when Codeg saw that.
    fn background_card(
        &self,
        thread: &str,
        terminal: &Terminal,
        turn_id: Option<TurnId>,
        call: Option<ItemId>,
    ) -> Item {
        let Terminal {
            item,
            process,
            command,
        } = terminal;
        let task_id = process.as_ref().unwrap_or(item);
        let id = ItemId::new(format!(
            "{}:{}:{thread}:~background@{item}@{task_id}",
            self.segment,
            ids::PROVIDER,
        ));
        Item {
            id,
            turn_id,
            parent_id: call.clone(),
            status: ItemStatus::InProgress,
            at: Some(Utc::now()),
            body: ItemBody::BackgroundTask {
                task_id: task_id.clone(),
                kind: BackgroundTaskKind::Shell,
                name: command.clone(),
                description: None,
                can_stop: process.is_some(),
                summary: None,
                output_path: None,
                tool_call: call,
                phase: None,
                current_agent: None,
                last_tool: None,
            },
        }
    }

    /// Whether the call of `command` was sent, by a frame or a replay of its
    /// turn.
    pub fn is_shown(&mut self, thread: &str, turn: &str, command: &str) -> bool {
        let id = self.live_id(thread, turn, "commandExecution", command);
        self.tracked
            .get(&id)
            .is_some_and(|tracked| tracked.body.is_some())
    }

    /// The turn ended (`status` from its end): close every item of it still
    /// open. A draft that says nothing yet is retracted, and so is one that a
    /// turn which ended well never completed; what the user stopped is
    /// cancelled; a background command is done as far as a stopped turn goes;
    /// a sub-agent at work goes on; everything else takes the turn's status.
    pub fn settle_turn(&mut self, thread: &str, turn: &str, status: ItemStatus) -> Vec<AgentEvent> {
        self.reviews
            .retain(|id, _| turn_in_id(thread, id) != Some(turn));
        // Answering a question can interrupt a streamed message without
        // item/completed or willRetry. Only the replacement is in history.
        let mut events = if status == ItemStatus::Completed {
            self.retract_drafts(thread, turn)
        } else {
            Vec::new()
        };
        let open: Vec<ItemId> = self
            .tracked
            .iter()
            .filter(|(_, tracked)| {
                tracked.is_of(thread, turn) && tracked.is_open() && !tracked.child_works()
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in sorted(open) {
            let Some(tracked) = self.tracked.get_mut(&id) else {
                continue;
            };
            let closed = if tracked.is_draft() && tracked.text.trim().is_empty() {
                ItemStatus::Retracted
            } else if tracked.stopped {
                ItemStatus::Cancelled
            } else if tracked.returned && status == ItemStatus::Cancelled {
                ItemStatus::Completed
            } else {
                status
            };
            events.push(AgentEvent::ItemClose {
                item_id: id.clone(),
                status: closed,
            });
            if closed == ItemStatus::Retracted {
                let native = (
                    tracked.thread.clone(),
                    tracked.native_turn.clone(),
                    tracked.native_id.clone(),
                );
                self.tracked.remove(&id);
                self.retracted.push(native);
            } else {
                tracked.status = closed;
            }
        }
        events
    }

    /// The thread's turns that still have open items: what a resync
    /// settles when the thread says it is idle.
    pub fn open_turns(&self, thread: &str) -> Vec<String> {
        let mut turns = Vec::new();
        for tracked in self.tracked.values() {
            let open = tracked.thread == thread && tracked.is_open();
            if open && !turns.contains(&tracked.native_turn) {
                turns.push(tracked.native_turn.clone());
            }
        }
        turns
    }

    /// Why a turn failed, as history shows it (a `task_complete`'s `error`).
    pub fn turn_failed(&self, cx: &ItemCx<'_>, failure: Failure) -> AgentEvent {
        let native_id = ids::TURN_ERROR;
        AgentEvent::ItemUpsert {
            item: Item {
                id: ids::history_id(
                    &self.segment,
                    cx.thread,
                    cx.native_turn,
                    HistoryRef::Other { native_id },
                ),
                turn_id: cx.turn_id.clone(),
                parent_id: cx.parent_id.clone(),
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::Error { failure },
            },
        }
    }

    /// One of Codeg's notices (a warning, a model reroute, an MCP server
    /// that failed to start).
    pub fn notice(
        &mut self,
        thread: &str,
        turn_id: Option<TurnId>,
        severity: NoticeSeverity,
        text: String,
        detail: Option<String>,
    ) -> AgentEvent {
        self.notices += 1;
        let id = ItemId::new(format!(
            "{}:{}:{thread}:~notice@{}",
            self.segment,
            ids::PROVIDER,
            self.notices
        ));
        AgentEvent::ItemUpsert {
            item: Item {
                id,
                turn_id,
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::Notice {
                    severity,
                    text,
                    detail,
                    code: None,
                    params: BTreeMap::new(),
                },
            },
        }
    }

    /// What Codeg answers a command with ([`super::commands`]).
    pub fn reply(&mut self, thread: &str, turn_id: TurnId, text: String) -> AgentEvent {
        self.notices += 1;
        let id = ItemId::new(format!(
            "{}:{}:{thread}:~reply@{}",
            self.segment,
            ids::PROVIDER,
            self.notices
        ));
        AgentEvent::ItemUpsert {
            item: Item {
                id,
                turn_id: Some(turn_id),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::AssistantText { text },
            },
        }
    }

    /// Replay listed turns as items (`load_session`, a resync): every item
    /// final, ids as history gives them.
    pub fn replay_turns(
        &mut self,
        thread: &str,
        turns: &[Turn],
        turn_id: impl Fn(&Turn) -> Option<TurnId>,
    ) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        for turn in turns {
            self.turn_started(thread, &turn.id);
            let mut users = 0;
            for item in &turn.items {
                let mut cx = ItemCx::new(thread, &turn.id, turn_id(turn));
                if matches!(item, ThreadItem::UserMessage(_)) {
                    cx.user_source = if users == 0 {
                        UserMessageSource::Prompt
                    } else {
                        UserMessageSource::Steer
                    };
                    users += 1;
                }
                let at = turn
                    .started_at
                    .and_then(|secs| Utc.timestamp_opt(secs, 0).single());
                events.extend(self.observe(&cx, item, true, at));
            }
        }
        events
    }

    /// Follow rebinds in the tracked map.
    fn rebound(&mut self, events: &[AgentEvent]) {
        for event in events {
            if let AgentEvent::ItemRebind { from, to } = event {
                if let Some(tracked) = self.tracked.remove(from) {
                    if let Some(questions) = self.questions.get_mut(&tracked.thread) {
                        questions.rebind(from, to);
                    }
                    self.tracked.insert(to.clone(), tracked);
                }
            }
        }
    }

    /// The open entry a delta extends, with its id, created when the delta
    /// comes first (a rejoin replay); `None` for a retracted or closed item.
    fn open_entry(
        &mut self,
        cx: &ItemCx<'_>,
        item_type: &str,
        native_id: &str,
    ) -> Option<(ItemId, &mut Tracked)> {
        if self.is_retracted(cx.thread, cx.native_turn, native_id) {
            return None;
        }
        self.saw_turn(cx.thread, cx.native_turn);
        let id = self.live_id(cx.thread, cx.native_turn, item_type, native_id);
        self.remember_after_answer(cx, &id);
        let tracked = self.tracked.entry(id.clone()).or_insert_with(|| {
            let at = Some(Utc::now());
            Tracked::new(cx, item_type, native_id, ItemStatus::InProgress, at)
        });
        if tracked.is_open() {
            Some((id, tracked))
        } else {
            None
        }
    }

    fn unmodelled(&mut self, cx: &ItemCx<'_>, item: &ThreadItem) -> AgentEvent {
        self.notices += 1;
        let id = ItemId::new(format!(
            "{}:{}:{}:{}:~unmodelled@{}",
            self.segment,
            ids::PROVIDER,
            cx.thread,
            cx.native_turn,
            self.notices
        ));
        AgentEvent::ItemUpsert {
            item: Item {
                id,
                turn_id: cx.turn_id.clone(),
                parent_id: cx.parent_id.clone(),
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: unmodelled_body(item),
            },
        }
    }
}

/// The turn an id of `thread` names (`<segment>:codex:<thread>:<turn>:…`,
/// `codeg_history::item_ids::codex`).
fn turn_in_id<'a>(thread: &str, id: &'a ItemId) -> Option<&'a str> {
    let (_segment, rest) = id.as_str().split_once(':')?;
    let rest = rest.strip_prefix(ids::PROVIDER)?.strip_prefix(':')?;
    let rest = rest.strip_prefix(thread)?.strip_prefix(':')?;
    let (turn, _item) = rest.split_once(':')?;
    (!turn.is_empty()).then_some(turn)
}

/// Whether `turn` is the parser's own count (`t3`), for a rollout too old to
/// name its turns: Codex has no such turn, and neither forks nor reverts at
/// the ids it makes up for one (`thread_rollout_truncation.rs`).
pub fn is_counted_turn(turn: &str) -> bool {
    turn.strip_prefix('t')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether `item` only says that a sub-agent's turn ended: the card its
/// spawn opened shows that, and the rollout has no call for it.
fn ends_child(item: &ThreadItem) -> bool {
    matches!(item, ThreadItem::SubAgentActivity(activity)
        if activity.kind == SubAgentActivityKind::Completed)
}

/// Whether `item` is the card of a sub-agent that was just sent to work.
fn starts_child(item: &ThreadItem) -> bool {
    matches!(item, ThreadItem::SubAgentActivity(activity)
        if activity.kind == SubAgentActivityKind::Started)
}

/// Whether a draft's text has nothing to show.
fn is_blank(body: &ItemBody) -> bool {
    match body {
        ItemBody::AssistantText { text }
        | ItemBody::Plan { text }
        | ItemBody::Reasoning { text } => text.trim().is_empty(),
        _ => false,
    }
}

/// Whether a question hangs under this message's card.
fn asks(item: &ThreadItem) -> bool {
    matches!(item, ThreadItem::AgentMessage(message)
        if message.questions.as_ref().is_some_and(|questions| !questions.is_empty()))
}

/// `item` with what the reviewer decided about it, when it is a call.
fn with_review(mut item: Item, review: Option<ToolApproval>) -> Item {
    if let (Some(review), ItemBody::ToolCall(call)) = (review, &mut item.body) {
        call.approval = Some(review);
    }
    item
}

/// Ids sorted, so events come in a stable order.
fn sorted(mut ids: Vec<ItemId>) -> Vec<ItemId> {
    ids.sort();
    ids
}

fn close_of(id: &ItemId, status: ItemStatus) -> AgentEvent {
    AgentEvent::ItemClose {
        item_id: id.clone(),
        status,
    }
}

/// Append `delta` to a streaming item's text.
fn append_text(tracked: &mut Tracked, id: &ItemId, delta: &str) -> Vec<AgentEvent> {
    if delta.is_empty() {
        return Vec::new();
    }
    let from = tracked.text.len() as u64;
    tracked.text.push_str(delta);
    vec![AgentEvent::ItemAppendText {
        item_id: id.clone(),
        channel: TextChannel::Text,
        from,
        text: delta.to_owned(),
    }]
}

/// The first summary delta of a reasoning item whose raw text was shown:
/// the item is upserted with the summary in its place.
fn reset_reasoning(tracked: &mut Tracked, id: &ItemId, delta: &str, index: i64) -> Vec<AgentEvent> {
    tracked.summary_index = Some(index);
    tracked.text.push_str(delta);
    tracked.body = Some(ItemBody::Reasoning {
        text: tracked.text.clone(),
    });
    tracked.item(id).map(|item| AgentEvent::ItemUpsert { item }).into_iter().collect()
}

/// Keep what streamed when a frame carries less (an `item/started` replay
/// after deltas, a completion of a command whose output came as deltas).
fn merge_streamed(tracked: &mut Tracked, body: &mut ItemBody, completed: bool) {
    match body {
        ItemBody::AssistantText { text }
        | ItemBody::Plan { text }
        | ItemBody::Reasoning { text } => {
            if completed && !text.is_empty() {
                tracked.text = text.clone();
            } else if text.len() < tracked.text.len() {
                text.clone_from(&tracked.text);
            } else {
                tracked.text = text.clone();
            }
        }
        ItemBody::ToolCall(call) => {
            let output = call.output.clone().unwrap_or_default();
            if completed && call.output.is_some() {
                tracked.output = output;
            } else if output.len() < tracked.output.len() {
                call.output = Some(tracked.output.clone());
            } else if !output.is_empty() {
                tracked.output = output;
            }
        }
        // How the message got there was decided on its first frame.
        ItemBody::UserMessage { source, op_id, .. } => {
            if let Some(ItemBody::UserMessage {
                source: kept,
                op_id: kept_op,
                ..
            }) = &tracked.body
            {
                *source = *kept;
                if op_id.is_none() {
                    op_id.clone_from(kept_op);
                }
            }
        }
        _ => {}
    }
}

/// An item's body and status.
fn map_item(cx: &ItemCx<'_>, item: &ThreadItem, completed: bool) -> (ItemBody, ItemStatus) {
    let phase = if completed {
        ItemStatus::Completed
    } else {
        ItemStatus::InProgress
    };
    match item {
        ThreadItem::UserMessage(message) => (
            ItemBody::UserMessage {
                source: cx.user_source,
                content: message.content.iter().filter_map(user_block).collect(),
                op_id: cx.op_id.clone().or_else(|| message.client_id.clone()),
            },
            phase,
        ),
        ThreadItem::HookPrompt(hook) => (
            ItemBody::UserMessage {
                source: UserMessageSource::Rewritten,
                content: hook
                    .fragments
                    .iter()
                    .filter_map(|fragment| {
                        fragment
                            .get("text")
                            .and_then(Value::as_str)
                            .map(|text| UserBlock::Text {
                                text: text.to_owned(),
                            })
                    })
                    .collect(),
                op_id: None,
            },
            phase,
        ),
        ThreadItem::AgentMessage(message) => (
            ItemBody::AssistantText {
                text: message.text.clone(),
            },
            phase,
        ),
        ThreadItem::Plan(plan) => (
            ItemBody::Plan {
                text: plan.text.clone(),
            },
            phase,
        ),
        ThreadItem::Reasoning(reasoning) => {
            let parts = if reasoning.summary.is_empty() {
                &reasoning.content
            } else {
                &reasoning.summary
            };
            (
                ItemBody::Reasoning {
                    text: parts.join("\n\n"),
                },
                phase,
            )
        }
        ThreadItem::CommandExecution(command) => (
            ItemBody::ToolCall(Box::new(command_call(command))),
            execution_status(&command.status, phase),
        ),
        ThreadItem::FileChange(change) => (
            ItemBody::ToolCall(Box::new(file_change_item_call(change))),
            execution_status(&change.status, phase),
        ),
        ThreadItem::McpToolCall(call) => (
            ItemBody::ToolCall(Box::new(mcp_call(call))),
            tool_status(&call.status, phase),
        ),
        ThreadItem::DynamicToolCall(call) => (
            ItemBody::ToolCall(Box::new(dynamic_call(call))),
            tool_status(&call.status, phase),
        ),
        ThreadItem::CollabAgentToolCall(call) => (
            ItemBody::ToolCall(Box::new(collab_call(call))),
            collab_status(&call.status, phase),
        ),
        ThreadItem::SubAgentActivity(activity) => (
            ItemBody::Subagent {
                child_session_id: Some(activity.agent_thread_id.clone()),
                title: activity.agent_path.clone(),
                agent: activity.model.clone(),
                duration_ms: None,
                progress: None,
            },
            phase,
        ),
        ThreadItem::WebSearch(search) => {
            let mut input = json!({ "type": "webSearch", "query": search.query });
            if let Some(action) = &search.action {
                input["action"] = action.clone();
            }
            let mut call = tool_call("web_search", input, Some(ToolKind::Fetch));
            call.extra = search
                .results
                .as_ref()
                .map(|results| json!({ "results": results }));
            (ItemBody::ToolCall(Box::new(call)), phase)
        }
        ThreadItem::ImageView(view) => {
            let input = json!({ "path": view.path });
            let mut call = tool_call("view_image", input, Some(ToolKind::Read));
            call.images = vec![Image {
                mime_type: mime_for_path(&view.path).to_owned(),
                data: None,
                uri: Some(view.path.clone()),
            }];
            (ItemBody::ToolCall(Box::new(call)), phase)
        }
        ThreadItem::ImageGeneration(generation) => {
            let images = generation
                .saved_path
                .iter()
                .map(|path| Image {
                    mime_type: mime_for_path(path).to_owned(),
                    data: None,
                    uri: Some(path.clone()),
                })
                .collect();
            let status = match generation.status.as_str() {
                "completed" => ItemStatus::Completed,
                "failed" => ItemStatus::Failed,
                _ => phase,
            };
            (
                ItemBody::ImageGeneration {
                    prompt: generation.revised_prompt.clone(),
                    images,
                },
                status,
            )
        }
        ThreadItem::EnteredReviewMode(review) => (
            ItemBody::Notice {
                severity: NoticeSeverity::Info,
                text: "Review started".to_owned(),
                detail: (!review.review.is_empty()).then(|| review.review.clone()),
                code: None,
                params: BTreeMap::new(),
            },
            phase,
        ),
        ThreadItem::ExitedReviewMode(review) => (
            ItemBody::AssistantText {
                text: review.review.clone(),
            },
            phase,
        ),
        ThreadItem::ContextCompaction(_) => (compaction_body(), phase),
        ThreadItem::Sleep(sleep) => (ItemBody::ToolCall(Box::new(sleep_call(sleep))), phase),
        ThreadItem::Unknown(_) => (unmodelled_body(item), phase),
    }
}

/// A context compaction, as the history converter has one.
fn compaction_body() -> ItemBody {
    ItemBody::Unmodelled {
        frame: "context_compaction".to_owned(),
        payload: Some(json!({ "meta": { "contextCompaction": { "version": 1 } } })),
        truncated: false,
    }
}

fn unmodelled_body(item: &ThreadItem) -> ItemBody {
    let payload = serde_json::to_value(item).unwrap_or(Value::Null);
    let frame = item.tag().unwrap_or("unknown").to_owned();
    let truncated = payload.to_string().len() > UNMODELLED_PAYLOAD_CAP;
    ItemBody::Unmodelled {
        frame,
        payload: (!truncated).then_some(payload),
        truncated,
    }
}

fn execution_status(status: &ExecutionStatus, phase: ItemStatus) -> ItemStatus {
    match status {
        ExecutionStatus::InProgress => ItemStatus::InProgress,
        ExecutionStatus::Completed => ItemStatus::Completed,
        ExecutionStatus::Failed => ItemStatus::Failed,
        ExecutionStatus::Declined => ItemStatus::Cancelled,
        ExecutionStatus::Unknown(_) => phase,
    }
}

fn tool_status(status: &ToolCallStatus, phase: ItemStatus) -> ItemStatus {
    match status {
        ToolCallStatus::InProgress => ItemStatus::InProgress,
        ToolCallStatus::Completed => ItemStatus::Completed,
        ToolCallStatus::Failed => ItemStatus::Failed,
        ToolCallStatus::Unknown(_) => phase,
    }
}

fn collab_status(status: &CollabAgentToolCallStatus, phase: ItemStatus) -> ItemStatus {
    match status {
        CollabAgentToolCallStatus::InProgress => ItemStatus::InProgress,
        CollabAgentToolCallStatus::Completed => ItemStatus::Completed,
        CollabAgentToolCallStatus::Failed => ItemStatus::Failed,
        CollabAgentToolCallStatus::Interrupted => ItemStatus::Cancelled,
        CollabAgentToolCallStatus::Unknown(_) => phase,
    }
}

fn todo_status(status: &Value) -> TodoStatus {
    match status.as_str() {
        Some("completed") => TodoStatus::Completed,
        Some("inProgress") | Some("in_progress") => TodoStatus::InProgress,
        _ => TodoStatus::Pending,
    }
}

/// A tool call named `name` with `input`, its family from
/// `codeg_history::canonical`.
pub(super) fn tool_call(name: &str, input: Value, kind: Option<ToolKind>) -> ToolCall {
    ToolCall {
        name: name.to_owned(),
        canonical: canonical_tool(AgentType::Codex, name, Some(&input)),
        title: None,
        kind,
        input: Some(input),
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

/// Put the call's native id into its `extra`, an object by then.
fn name_call(call: &mut ToolCall, native_id: &str) {
    let extra = call.extra.get_or_insert_with(|| json!({}));
    extra[NATIVE_CALL_ID_KEY] = json!(native_id);
}

fn command_call(command: &CommandExecutionItem) -> ToolCall {
    let mut input = json!({ "command": command.command });
    if let Some(cwd) = &command.cwd {
        input["cwd"] = json!(cwd);
    }
    if !command.command_actions.is_empty() {
        input["commandActions"] =
            serde_json::to_value(&command.command_actions).unwrap_or(Value::Null);
    }
    let mut call = tool_call("exec_command", input, Some(ToolKind::Execute));
    call.title = (!command.command.is_empty()).then(|| command.command.clone());
    call.output = command.aggregated_output.clone();
    call.exit_code = command.exit_code.and_then(|code| i32::try_from(code).ok());
    call.terminal_ref = command.process_id.clone();
    call
}

/// A command the model runs, whose process a stop ends. Not the user's own
/// shell command, nor input to a command that runs already.
fn is_model_command(command: &CommandExecutionItem) -> bool {
    matches!(
        command.source,
        Some(CommandExecutionSource::Agent | CommandExecutionSource::UnifiedExecStartup)
    )
}

/// A sleep as the rollout has its call: `sleep` with `duration_ms`, and once
/// it ended the words Codex answers the model with. The item has only its
/// times, so waking early reads from them.
fn sleep_call(sleep: &SleepItem) -> ToolCall {
    let input = json!({ "duration_ms": sleep.duration_ms });
    let mut call = tool_call("sleep", input, None);
    call.output = sleep
        .started_at_ms
        .zip(sleep.completed_at_ms)
        .map(|(started, completed)| {
            let slept = (completed - started).max(0);
            let end = if slept < sleep.duration_ms {
                "Sleep interrupted by new input."
            } else {
                "Sleep completed."
            };
            format!("Wall time: {:.4} seconds\n{end}", slept as f64 / 1_000.0)
        });
    call
}

fn file_change_input(changes: &[FileUpdateChange]) -> Value {
    json!({
        "changes": changes
            .iter()
            .map(|change| json!({ "path": change.path, "diff": change.diff }))
            .collect::<Vec<_>>(),
    })
}

fn file_change_call(changes: &[FileUpdateChange]) -> ToolCall {
    let mut call = tool_call("apply_patch", file_change_input(changes), Some(ToolKind::Edit));
    call.changes = file_changes(changes);
    call
}

fn file_change_item_call(change: &FileChangeItem) -> ToolCall {
    file_change_call(&change.changes)
}

fn file_changes(changes: &[FileUpdateChange]) -> Vec<FileChange> {
    changes
        .iter()
        .map(|change| {
            let (op, path, from_path) = match &change.kind {
                PatchChangeKind::Add(_) => (FileOp::Add, change.path.clone(), None),
                PatchChangeKind::Delete(_) => (FileOp::Delete, change.path.clone(), None),
                PatchChangeKind::Update(update) => match &update.move_path {
                    Some(to) => (FileOp::Move, to.clone(), Some(change.path.clone())),
                    None => (FileOp::Update, change.path.clone(), None),
                },
                PatchChangeKind::Unknown(_) => (FileOp::Update, change.path.clone(), None),
            };
            FileChange {
                op,
                path,
                from_path,
                old: None,
                new: None,
                hunks: Vec::new(),
                unified: (!change.diff.is_empty()).then(|| change.diff.clone()),
            }
        })
        .collect()
}

fn mcp_call(call: &McpToolCallItem) -> ToolCall {
    let name = format!("mcp__{}__{}", call.server, call.tool);
    let input = json!({
        "server": call.server,
        "tool": call.tool,
        "arguments": call.arguments,
    });
    let mut tool = tool_call(&name, input, None);
    tool.output = match (&call.result, &call.error) {
        (_, Some(error)) => Some(error.message.clone()),
        (Some(result), None) => mcp_text(&result.content),
        (None, None) => None,
    };
    tool.images = call
        .result
        .iter()
        .flat_map(|result| &result.content)
        .filter_map(mcp_image)
        .collect();
    tool.extra = call
        .result
        .as_ref()
        .and_then(|result| result.structured_content.as_ref())
        .map(|content| json!({ "structuredContent": content }));
    tool
}

/// An MCP result's text, as `parsers::codex` has it: its text blocks, joined
/// as they are.
fn mcp_text(content: &[Value]) -> Option<String> {
    let text: String = content
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect();
    (!text.is_empty()).then_some(text)
}

/// The image an MCP result's block holds.
fn mcp_image(block: &Value) -> Option<Image> {
    if block.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let data = block.get("data")?.as_str()?;
    let mime_type = block.get("mimeType")?.as_str()?;
    (!data.is_empty() && mime_type.starts_with("image/")).then(|| Image {
        mime_type: mime_type.to_owned(),
        data: Some(data.to_owned()),
        uri: None,
    })
}

fn dynamic_call(call: &DynamicToolCallItem) -> ToolCall {
    let name = match &call.namespace {
        Some(namespace) if !namespace.is_empty() => format!("{namespace}.{}", call.tool),
        _ => call.tool.clone(),
    };
    let mut tool = tool_call(&name, call.arguments.clone(), None);
    tool.output = call
        .content_items
        .as_ref()
        .map(|items| content_text(items));
    tool
}

fn collab_call(call: &CollabAgentToolCallItem) -> ToolCall {
    let name = match &call.tool {
        CollabAgentTool::SpawnAgent => "spawn_agent",
        CollabAgentTool::SendInput => "send_input",
        CollabAgentTool::ResumeAgent => "resume_agent",
        CollabAgentTool::Wait => return collab_capsule(call, "wait"),
        CollabAgentTool::CloseAgent => "close_agent",
        CollabAgentTool::SendMessage => "send_message",
        CollabAgentTool::FollowupTask => "followup_task",
        CollabAgentTool::InterruptAgent => "interrupt_agent",
        CollabAgentTool::ListAgents => return collab_capsule(call, "list"),
        CollabAgentTool::Unknown(_) => "collab_agent",
    };
    let mut input = Map::new();
    input.insert("senderThreadId".to_owned(), json!(call.sender_thread_id));
    input.insert("receiverThreadIds".to_owned(), json!(call.receiver_thread_ids));
    if let Some(prompt) = &call.prompt {
        input.insert("prompt".to_owned(), json!(prompt));
    }
    if let Some(model) = &call.model {
        input.insert("model".to_owned(), json!(model));
    }
    input.insert(
        "agentsStates".to_owned(),
        serde_json::to_value(&call.agents_states).unwrap_or(Value::Null),
    );
    let mut tool = tool_call(name, Value::Object(input), None);
    let messages: Vec<&str> = call
        .agents_states
        .values()
        .filter_map(|state| state.message.as_deref())
        .collect();
    tool.output = (!messages.is_empty()).then(|| messages.join("\n\n"));
    tool
}

/// A wait or a roster as history has it: one `collab_agent` call whose input
/// says what became of each agent, and no output.
fn collab_capsule(call: &CollabAgentToolCallItem, op: &str) -> ToolCall {
    let mut input = json!({
        "senderThreadId": "",
        "receiverThreadIds": call.receiver_thread_ids,
        "agentsStates": call.agents_states,
        "status": call.status,
    });
    input[COLLAB_OP_KEY] = json!(op);
    tool_call("collab_agent", input, None)
}

/// The text parts of an MCP / dynamic tool result.
fn content_text(content: &[Value]) -> String {
    content
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn user_block(input: &UserInput) -> Option<UserBlock> {
    match input {
        UserInput::Text(text) => Some(UserBlock::Text {
            text: text.text.clone(),
        }),
        UserInput::Image(image) => {
            let url = image.url.clone()?;
            Some(match split_data_url(&url) {
                Some((mime_type, data)) => UserBlock::Image {
                    data,
                    mime_type,
                    uri: None,
                },
                None => UserBlock::Image {
                    data: String::new(),
                    mime_type: "image/*".to_owned(),
                    uri: Some(url),
                },
            })
        }
        UserInput::LocalImage(image) => Some(UserBlock::Image {
            data: String::new(),
            mime_type: mime_for_path(&image.path).to_owned(),
            uri: Some(image.path.clone()),
        }),
        UserInput::Skill(named) => Some(UserBlock::Text {
            text: format!("${}", named.name),
        }),
        UserInput::Mention(named) => Some(UserBlock::Text {
            text: format!("@{}", named.path),
        }),
        UserInput::Unknown(_) => None,
    }
}

/// `data:<mime>;base64,<data>` → (mime, data).
pub fn split_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    Some((mime.to_owned(), data.to_owned()))
}

fn mime_for_path(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    match lower.rsplit_once('.').map(|(_, ext)| ext) {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "image/*",
    }
}
