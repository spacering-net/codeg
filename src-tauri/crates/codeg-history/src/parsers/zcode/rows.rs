//! What a ZCode conversation shows, row by row, and the items of it.
//!
//! ZCode shows a conversation as rows. Its server sends them to the native
//! driver; its database has the messages they are made of, which
//! [`super::stored`] reads the way ZCode does. Both make a [`Row`] of what they
//! have, and the items come from that ([`items_of`], [`events_of`]): so what is
//! said live has the ids and the bodies it has in history
//! ([`crate::item_ids::zcode`]).
//!
//! # Goals
//!
//! A goal has no rows of its own but its [checks](Check): the user's message sets
//! it, and ZCode begins one turn after another until a check says that it is
//! reached. [`with_goal_cards`] tells of it with the cards every agent's goal has: one
//! opens behind the message, each check that sends the agent on says so in it, and
//! one closes it.

use std::borrow::Cow;
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentEvent, DiffHunk, Failure, FileChange, FileOp, Item, ItemBody, ItemId, ItemStatus,
    StopReason, TodoEntry, TodoStatus, TurnId, UserMessageSource,
};
use serde_json::{json, Value};

use crate::acp::codex_goal::{goal_marker, CodexGoalMarker};
use crate::history_events::{
    events_from_messages, BlockCtx, ConvertHooks, ItemIdScheme, TurnCtx, COMPACTION_META_KEY,
};
use crate::item_ids::zcode::{item_id, ItemRef};
use crate::models::{AgentExecutionStats, AgentType, ContentBlock, MessageRole, UnifiedMessage};
use crate::parsers::claude::extract_tool_result_text;

/// The tool that asks for the user's consent to a plan.
pub const PLAN_TOOL: &str = "ExitPlanMode";
const TODO_TOOL: &str = "TodoWrite";

/// One thing a conversation shows.
#[derive(Debug, Clone)]
pub struct Row {
    /// Its turn, by ZCode's name for it: the id of the message that began it.
    pub turn: String,
    /// The message it is of. A turn's error, which no row names, has its turn's.
    pub message_id: String,
    pub at: DateTime<Utc>,
    pub shows: Shows,
}

#[derive(Debug, Clone)]
pub enum Shows {
    User(UserRow),
    /// A turn begins, and nothing the user wrote began it.
    Begins(Begins),
    /// The `nth` text of a reply.
    Text { nth: usize, text: String },
    /// Its `nth` reasoning.
    Reasoning { nth: usize, text: String },
    Call(Box<CallRow>),
    Compaction(CompactionRow),
    /// Shown by the goal's cards alone.
    Check(Check),
    Goal(GoalCard),
    /// What ended the turn.
    Error(Failure),
}

#[derive(Debug, Clone, Default)]
pub struct UserRow {
    pub text: String,
    pub images: Vec<PictureRow>,
    /// It joined a turn that ran.
    pub guided: bool,
    /// It set a goal, which its text is, with or without `/goal`.
    pub goal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureRow {
    pub mime_type: String,
    /// In base64.
    pub data: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Begins {
    /// The user asked for a compaction.
    Compaction,
    /// The agent goes on with its goal.
    Goal,
    /// The agent began it for anything else, like background work that ended.
    Agent,
}

#[derive(Debug, Clone)]
pub struct CallRow {
    pub id: String,
    pub name: String,
    pub input: Option<Value>,
    pub status: ItemStatus,
    pub output: Option<String>,
    /// What it did to a file ([`change_of`]).
    pub change: Option<FileChange>,
    /// The sub-agent it started.
    pub agent: Option<ChildRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildRow {
    pub session: Option<String>,
    pub status: ItemStatus,
}

#[derive(Debug, Clone)]
pub struct CompactionRow {
    pub operation_id: String,
    pub manual: bool,
    pub status: ItemStatus,
    pub tokens_before: Option<u64>,
    pub tokens_after: Option<u64>,
}

/// Whether a goal is reached, as a model read it after a round.
#[derive(Debug, Clone)]
pub struct Check {
    /// The goal's id and the round.
    pub key: String,
    pub iteration: u64,
    pub outcome: Outcome,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nobody knows yet.
    Open,
    Reached,
    NotYet,
    Failed,
    /// It was stopped, which pauses the goal.
    Stopped,
}

#[derive(Debug, Clone)]
pub struct GoalCard {
    pub card: String,
    tool_name: &'static str,
    input: String,
    output: String,
}

/// How the turns that didn't end normally ended, by the message that began them.
pub type TurnEnds = HashMap<String, (StopReason, Option<Failure>)>;

impl Row {
    /// What its item is; `None` when it has none.
    fn item(&self) -> Option<ItemRef<'_>> {
        let message_id = self.message_id.as_str();
        Some(match &self.shows {
            Shows::User(_) => ItemRef::User { message_id },
            Shows::Text { nth, .. } => ItemRef::Text {
                message_id,
                nth: *nth,
            },
            Shows::Reasoning { nth, .. } => ItemRef::Reasoning {
                message_id,
                nth: *nth,
            },
            Shows::Call(call) => ItemRef::Call { call_id: &call.id },
            Shows::Compaction(compaction) => ItemRef::Compaction {
                operation_id: &compaction.operation_id,
            },
            Shows::Goal(goal) => ItemRef::Goal { card: &goal.card },
            Shows::Error(_) => ItemRef::Error { turn: &self.turn },
            Shows::Begins(_) | Shows::Check(_) => return None,
        })
    }

    /// The id of its item, among those of `session` in the segment `segment`.
    pub fn item_id(&self, segment: &str, session: &str) -> Option<ItemId> {
        Some(item_id(segment, session, self.item()?))
    }

    /// What it says, as a message of its own.
    pub fn message(&self) -> UnifiedMessage {
        let role = match &self.shows {
            Shows::User(_) | Shows::Begins(_) => MessageRole::User,
            _ => MessageRole::Assistant,
        };
        let content = match &self.shows {
            Shows::User(user) => user.blocks(),
            Shows::Begins(_) | Shows::Check(_) => Vec::new(),
            Shows::Text { text, .. } => vec![ContentBlock::Text { text: text.clone() }],
            Shows::Reasoning { text, .. } => vec![ContentBlock::Thinking { text: text.clone() }],
            Shows::Call(call) => call.blocks(),
            Shows::Compaction(compaction) => compaction.blocks(),
            Shows::Goal(goal) => goal.blocks(),
            Shows::Error(failure) => vec![ContentBlock::TurnError {
                message: failure.message.clone(),
            }],
        };
        UnifiedMessage {
            id: self.message_id.clone(),
            role,
            content,
            timestamp: self.at,
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
        }
    }
}

impl UserRow {
    fn blocks(&self) -> Vec<ContentBlock> {
        let text = (!self.text.trim().is_empty()).then(|| ContentBlock::Text {
            text: self.text.clone(),
        });
        let images = self.images.iter().map(|image| ContentBlock::Image {
            data: image.data.clone(),
            mime_type: image.mime_type.clone(),
            uri: None,
        });
        text.into_iter().chain(images).collect()
    }
}

impl CallRow {
    /// A call that failed with the output `said`, which history knows more of
    /// (`also`): one that the user refused or stopped is
    /// [cancelled](ItemStatus::Cancelled), and says nothing. ZCode tells live
    /// which it was, but keeps only the words the agent was given for it.
    pub fn failed(&mut self, said: &str, also: Option<&str>) {
        let refused = [Some(said), also].into_iter().flatten().any(|said| {
            let said = said.trim_start();
            said.starts_with("The user doesn't want to proceed with this tool use.")
                || said == "Permission request cancelled"
                || said == "Tool execution cancelled"
                || said.strip_prefix("Permission denied for ") == Some(self.name.as_str())
                || said.strip_prefix(self.name.as_str()).is_some_and(|rest| {
                    rest.starts_with(" was cancelled") || rest.starts_with(" was declined")
                })
        });
        // A plan that isn't approved fails with the user's own words, if any.
        if refused || self.name == PLAN_TOOL {
            self.status = ItemStatus::Cancelled;
            self.output = None;
        } else {
            self.status = ItemStatus::Failed;
            self.output = Some(said.to_owned());
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self.status, ItemStatus::Pending | ItemStatus::InProgress)
    }

    fn blocks(&self) -> Vec<ContentBlock> {
        let input = self.input.as_ref().filter(|input| !input.is_null());
        let call = ContentBlock::ToolUse {
            tool_use_id: Some(self.id.clone()),
            tool_name: self.name.clone(),
            input_preview: input.map(Value::to_string),
            status: Some(status_name(self.status).to_owned()),
            meta: None,
        };
        if self.is_open() && self.output.is_none() && self.agent.is_none() {
            return vec![call];
        }
        let output = self.output.as_deref().map(|output| match &self.agent {
            Some(_) => report_of(output),
            None => output.to_owned(),
        });
        let agent_stats = self.agent.as_ref().map(|child| AgentExecutionStats {
            status: Some(status_name(child.status).to_owned()),
            child_session_id: child.session.clone(),
            ..AgentExecutionStats::default()
        });
        let result = ContentBlock::ToolResult {
            tool_use_id: Some(self.id.clone()),
            output_preview: output,
            is_error: self.status == ItemStatus::Failed,
            agent_stats,
            images: Vec::new(),
            exit_code: None,
        };
        vec![call, result]
    }
}

/// The change `display` shows, the view ZCode has of a call's result. `None` when
/// it is of something else, or has only the beginning of a long change: the
/// call's input says all of that.
pub fn change_of(display: &Value) -> Option<FileChange> {
    if display["kind"] != "file_diff" || display["truncated"] == true {
        return None;
    }
    let hunks = display["structuredPatch"].as_array()?.iter().map(hunk_of);
    let hunks: Option<Vec<DiffHunk>> = hunks.collect();
    Some(FileChange {
        op: FileOp::Update,
        path: display["filePath"].as_str()?.to_owned(),
        from_path: None,
        old: None,
        new: None,
        hunks: hunks?,
        unified: None,
    })
}

fn hunk_of(hunk: &Value) -> Option<DiffHunk> {
    let number = |key: &str| u32::try_from(hunk[key].as_u64()?).ok();
    let lines = hunk["lines"].as_array()?.iter();
    let lines: Option<Vec<String>> = lines.map(|line| Some(line.as_str()?.to_owned())).collect();
    Some(DiffHunk {
        old_start: number("oldStart")?,
        old_lines: number("oldLines")?,
        new_start: number("newStart")?,
        new_lines: number("newLines")?,
        lines: lines?,
    })
}

/// What a sub-agent reported, without what ZCode puts around it for the model:
/// the same as Claude Code's.
fn report_of(output: &str) -> String {
    extract_tool_result_text(&json!({ "content": output })).unwrap_or_default()
}

impl CompactionRow {
    /// The card every agent's compaction has (`src/lib/context-compaction.ts`).
    fn blocks(&self) -> Vec<ContentBlock> {
        let mut marker = json!({
            "version": 1,
            "trigger": if self.manual { "manual" } else { "auto" },
        });
        let tokens = [("preTokens", self.tokens_before), ("postTokens", self.tokens_after)];
        for (key, tokens) in tokens {
            if let Some(tokens) = tokens {
                marker[key] = tokens.into();
            }
        }
        let call = ContentBlock::ToolUse {
            tool_use_id: Some(self.operation_id.clone()),
            tool_name: "context_compaction".to_owned(),
            input_preview: None,
            status: Some(status_name(self.status).to_owned()),
            meta: Some(json!({ COMPACTION_META_KEY: marker })),
        };
        if matches!(self.status, ItemStatus::Pending | ItemStatus::InProgress) {
            return vec![call];
        }
        vec![call, plain_result(&self.operation_id, None, self.status)]
    }
}

impl GoalCard {
    fn new(card: String, marker: CodexGoalMarker) -> Self {
        Self {
            card,
            tool_name: marker.tool_name,
            input: marker.input_json,
            output: marker.output_json,
        }
    }

    fn blocks(&self) -> Vec<ContentBlock> {
        let id = format!("zcode-goal-{}", self.card);
        let call = ContentBlock::ToolUse {
            tool_use_id: Some(id.clone()),
            tool_name: self.tool_name.to_owned(),
            input_preview: Some(self.input.clone()),
            status: None,
            meta: None,
        };
        let output = Some(self.output.clone());
        vec![call, plain_result(&id, output, ItemStatus::Completed)]
    }
}

fn plain_result(call: &str, output: Option<String>, status: ItemStatus) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: Some(call.to_owned()),
        output_preview: output,
        is_error: status == ItemStatus::Failed,
        agent_stats: None,
        images: Vec::new(),
        exit_code: None,
    }
}

fn status_name(status: ItemStatus) -> &'static str {
    match status {
        ItemStatus::Pending => "pending",
        ItemStatus::InProgress => "in_progress",
        ItemStatus::Failed => "failed",
        ItemStatus::Cancelled => "cancelled",
        ItemStatus::Completed | ItemStatus::Retracted => "completed",
    }
}

/// What a row holds of an output: all of it, or its two ends.
pub fn row_output(output: &str) -> Cow<'_, str> {
    const END: usize = 32 * 1024;
    let bytes = output.as_bytes();
    if bytes.len() <= 2 * END {
        return Cow::Borrowed(output);
    }
    let head = String::from_utf8_lossy(&bytes[..END]);
    let tail = String::from_utf8_lossy(&bytes[bytes.len() - END..]);
    Cow::Owned(format!("{head}\n…\n{tail}"))
}

/// The items of `row`, one of `session` and in the segment `segment`, but for
/// their turn.
pub fn items_of(segment: &str, session: &str, row: &Row) -> Vec<Item> {
    let events = events_of(
        segment,
        session,
        std::slice::from_ref(row),
        &TurnEnds::default(),
    );
    items_in(events)
        .map(|item| Item {
            turn_id: None,
            ..item
        })
        .collect()
}

/// The items `events` make.
pub fn items_in(events: Vec<AgentEvent>) -> impl Iterator<Item = Item> {
    events.into_iter().filter_map(|event| match event {
        AgentEvent::ItemUpsert { item } => Some(item),
        _ => None,
    })
}

/// The conversation `session`, whose rows are `rows`, as the segment `segment`.
pub fn events_of(segment: &str, session: &str, rows: &[Row], ends: &TurnEnds) -> Vec<AgentEvent> {
    let messages: Vec<UnifiedMessage> = rows.iter().map(Row::message).collect();
    let begins = |row: &&Row| matches!(row.shows, Shows::User(_) | Shows::Begins(_));
    let rows = RowItems {
        rows,
        beginnings: rows
            .iter()
            .filter(begins)
            .map(|row| (row.message_id.as_str(), &row.shows))
            .collect(),
        ends,
    };
    let events =
        events_from_messages(AgentType::ZCode, segment, session, &messages, &rows, &rows);
    let with_list = |event: AgentEvent| {
        let list = match &event {
            AgentEvent::ItemUpsert { item } => todo_list(item),
            _ => None,
        };
        std::iter::once(event).chain(list.map(|item| AgentEvent::ItemUpsert { item }))
    };
    events.into_iter().flat_map(with_list).collect()
}

/// What the call `item` made of the list of things to do.
fn todo_list(item: &Item) -> Option<Item> {
    let ItemBody::ToolCall(call) = &item.body else {
        return None;
    };
    if call.name != TODO_TOOL || item.status != ItemStatus::Completed {
        return None;
    }
    let entry = |todo: &Value| {
        Some(TodoEntry {
            content: todo["content"].as_str()?.to_owned(),
            status: match todo["status"].as_str() {
                Some("in_progress") => TodoStatus::InProgress,
                Some("completed") => TodoStatus::Completed,
                _ => TodoStatus::Pending,
            },
        })
    };
    let entries = call.input.as_ref()?["todos"].as_array()?;
    Some(Item {
        id: ItemId::new(format!("{}:todo", item.id)),
        turn_id: item.turn_id.clone(),
        parent_id: Some(item.id.clone()),
        status: ItemStatus::Completed,
        at: item.at,
        body: ItemBody::Todo {
            entries: entries.iter().filter_map(entry).collect(),
        },
    })
}

/// The ids and the hooks for [`events_of`]: message by message, one for each row.
struct RowItems<'a> {
    rows: &'a [Row],
    /// What the user said, and what began the other turns, by message.
    beginnings: HashMap<&'a str, &'a Shows>,
    ends: &'a TurnEnds,
}

impl ItemIdScheme for RowItems<'_> {
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
        self.rows
            .get(cx.message_index)?
            .item_id(cx.segment, cx.session)
    }

    /// The message that began it: ZCode's own id for it.
    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
        match cx.opener {
            Some(opener) => TurnId::new(opener.id.clone()),
            None => TurnId::new(format!("t{}", cx.turn_ordinal)),
        }
    }
}

impl ConvertHooks for RowItems<'_> {
    fn refine(&self, cx: &BlockCtx<'_>, mut item: Item) -> Option<Item> {
        let row = self.rows.get(cx.message_index)?;
        match (&row.shows, &mut item.body) {
            (Shows::User(user), ItemBody::UserMessage { source, .. }) if user.guided => {
                *source = UserMessageSource::Steer;
            }
            (Shows::Call(call), ItemBody::ToolCall(shown)) => {
                shown.changes = call.change.iter().cloned().collect();
            }
            // The link to a sub-agent, and all that is behind it, is its call's.
            (Shows::Call(_), ItemBody::Subagent { .. }) => {
                item.parent_id = row.item_id(cx.segment, cx.session);
            }
            (Shows::Error(failure), body) => {
                *body = ItemBody::Error {
                    failure: failure.clone(),
                };
            }
            _ => {}
        }
        Some(item)
    }

    fn turn_end(
        &self,
        cx: &TurnCtx<'_>,
        _messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        self.ends.get(cx.opener?.id.as_str()).cloned()
    }

    fn agent_turn(&self, message: &UnifiedMessage) -> bool {
        let begins = self.beginnings.get(message.id.as_str());
        matches!(begins, Some(Shows::Begins(Begins::Goal | Begins::Agent)))
    }

    fn prompt_turn(&self, message: &UnifiedMessage) -> bool {
        match self.beginnings.get(message.id.as_str()) {
            // All that it brought may be a file, which has no item.
            Some(Shows::User(user)) => !user.guided,
            begins => matches!(begins, Some(Shows::Begins(Begins::Compaction))),
        }
    }

    fn joins_turn(&self, message: &UnifiedMessage) -> bool {
        let said = self.beginnings.get(message.id.as_str());
        matches!(said, Some(Shows::User(user)) if user.guided)
    }
}

/// The status the card of a goal that `status` is the state of closes with:
/// `None` while the agent works on it.
pub fn closing_status(status: &str) -> Option<&'static str> {
    match status {
        "active" => None,
        "complete" => Some("complete"),
        // The budget is used up: it waits for the user like a paused one.
        _ => Some("paused"),
    }
}

/// `rows` with the cards of the conversation's goals. `over` is the status the
/// last goal ended with, when it isn't worked on any more; one that is gone is
/// `complete`.
///
/// Neither a pause nor a resumption is in the rows, but a round that no check led
/// to tells of both.
pub fn with_goal_cards(rows: Vec<Row>, over: Option<&str>) -> Vec<Row> {
    let mut cards = goal_cards(&rows, over).into_iter().peekable();
    let mut all = Vec::with_capacity(rows.len());
    for (index, row) in rows.into_iter().enumerate() {
        while let Some((_, card)) = cards.next_if(|(place, _)| *place <= index) {
            all.push(card);
        }
        all.push(row);
    }
    all.extend(cards.map(|(_, card)| card));
    all
}

/// The cards, each with the place in `rows` it comes before.
fn goal_cards(rows: &[Row], over: Option<&str>) -> Vec<(usize, Row)> {
    let mut goals = GoalCards::default();
    for (index, row) in rows.iter().enumerate() {
        let next = index + 1;
        match &row.shows {
            Shows::User(user) if user.goal => {
                goals.close("complete");
                goals.goal = Some((row.message_id.as_str(), objective(&user.text)));
                goals.add(next, row, row.message_id.clone(), "active", None);
                goals.run = Some(Run::of(row, true));
            }
            Shows::Begins(Begins::Goal) => {
                if goals.run.as_ref().is_some_and(|run| !run.goes_on) {
                    goals.close("paused");
                }
                if goals.run.is_none() {
                    goals.add(next, row, row.message_id.clone(), "active", None);
                }
                goals.run = Some(Run::of(row, false));
            }
            Shows::Check(check) => {
                let status = match check.outcome {
                    Outcome::Open => continue,
                    Outcome::Reached => "complete",
                    Outcome::NotYet => "active",
                    Outcome::Failed => "failed",
                    Outcome::Stopped => "paused",
                };
                goals.add(next, row, check.key.clone(), status, Some(check));
                goals.run = (check.outcome == Outcome::NotYet).then(|| Run::of(row, true));
            }
            _ => {}
        }
        if let Some(run) = goals.run.as_mut().filter(|run| run.last.turn == row.turn) {
            run.last = row;
            run.end = next;
        }
    }
    if let Some(status) = over {
        goals.close(status);
    }
    goals.cards
}

/// The goal that a message which set one asks for.
fn objective(text: &str) -> &str {
    let text = text.trim();
    let command = |name| text.strip_prefix(name).filter(|rest| rest.starts_with(' '));
    match command("/goal").or_else(|| command("/target")) {
        Some(rest) => {
            let rest = rest.trim_start();
            rest.strip_prefix("replace ").unwrap_or(rest).trim_start()
        }
        None => text,
    }
}

#[derive(Default)]
struct GoalCards<'a> {
    cards: Vec<(usize, Row)>,
    /// The message that set the goal, and what it said.
    goal: Option<(&'a str, &'a str)>,
    /// The rounds of the card that is open.
    run: Option<Run<'a>>,
}

struct Run<'a> {
    /// The last row of the last round, and the place behind it.
    last: &'a Row,
    end: usize,
    /// The next round is due: the goal was just set, or a check asked for it.
    goes_on: bool,
}

impl<'a> Run<'a> {
    fn of(row: &'a Row, goes_on: bool) -> Self {
        Self {
            last: row,
            end: 0,
            goes_on,
        }
    }
}

impl GoalCards<'_> {
    /// The card `card` of the goal, before `place` and next to `row`.
    fn add(&mut self, place: usize, row: &Row, card: String, status: &str, check: Option<&Check>) {
        let Some((id, objective)) = self.goal else {
            return;
        };
        let mut goal = json!({ "id": id, "objective": objective, "status": status });
        if let Some(check) = check {
            goal["iterations"] = check.iteration.into();
            // One that was stopped found nothing out.
            let reason = check.reason.as_deref();
            if let Some(reason) = reason.filter(|_| check.outcome != Outcome::Stopped) {
                goal["lastReason"] = reason.into();
            }
        }
        if let Some(marker) = goal_marker(&goal) {
            let card = Row {
                shows: Shows::Goal(GoalCard::new(card, marker)),
                ..row.clone()
            };
            self.cards.push((place, card));
        }
    }

    /// No more rounds come: the card that is open closes behind the last one.
    fn close(&mut self, status: &str) {
        if let Some(run) = self.run.take() {
            let card = format!("{}:end", run.last.turn);
            self.add(run.end, run.last, card, status, None);
        }
    }
}
