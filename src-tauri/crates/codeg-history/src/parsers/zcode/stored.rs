//! The [rows](super::rows) of a conversation, made of the messages ZCode's
//! database has of it, as ZCode makes them when it opens an old one.
//!
//! - **Turns.** A message of the user's begins one, but for one that was sent into
//!   a turn that ran (`turnSteerDelivery` = `guide`). So does what the program
//!   tells the agent when background work ended or a goal goes on, which isn't
//!   shown. The database has no row for a turn: how it ended is said by its
//!   replies (an `error`, or no end at all) and by the reminder a stop leaves.
//! - **Hidden messages.** `semantics` says who a message is of and who sees it.
//!   Messages of older versions have none; their `visibility`, `synthetic` and
//!   `source`, or how their text begins, say as much.
//! - **Background work.** The call that started it is told how it ended by a
//!   message of a later turn (`<task-notification>`).
//! - **The output limit.** A reply it cut off in the middle of a text goes on in
//!   the next one, and both are one text, the later message's.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone, Utc};
use codeg_protocol::agent::{Failure, FailureClass, ItemStatus, StopReason};
use serde_json::{json, Value};

use super::errors::ErrorNames;
use super::rows::{
    change_of, row_output, Begins, CallRow, Check, ChildRow, CompactionRow, Outcome, PictureRow,
    Row, Shows, TurnEnds, UserRow,
};
use crate::models::TurnUsage;

/// The name of the error of a reply that broke off, and that the model was asked
/// for again.
const DISCARDED: &str = "StreamRecoveryDiscarded";

/// A message of the database, with its parts in order.
#[derive(Debug, Clone)]
pub struct Message {
    pub id: String,
    pub created_ms: i64,
    pub data: Value,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone)]
pub struct Part {
    pub id: String,
    pub data: Value,
}

/// What a model request brought.
#[derive(Debug, Clone)]
pub struct Reply {
    pub message_id: String,
    pub at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub model: Option<String>,
    pub usage: Option<TurnUsage>,
    /// A fork has it from the conversation it is of, which paid for it.
    pub copied: bool,
}

/// A conversation as its messages have it.
#[derive(Debug, Default)]
pub struct Conversation {
    pub rows: Vec<Row>,
    pub ends: TurnEnds,
}

/// Reads `messages`, those of the conversation that are still part of it.
/// `checks` are what `session_entry` has of its goals' checks, in order; `file`
/// reads what ZCode keeps under a `zcode-artifact:` address.
pub fn read(
    messages: &[Message],
    checks: &[Value],
    file: &dyn Fn(&str) -> Option<String>,
) -> Conversation {
    let mut reader = Reader {
        read: Conversation::default(),
        turn: String::new(),
        now: DateTime::default(),
        failure: None,
        stopped: false,
        discarded: false,
        calls: HashMap::new(),
        compactions: HashMap::new(),
        checked: HashSet::new(),
        cut_off: None,
        file,
    };
    let checks = latest_checks(checks);
    for (index, message) in messages.iter().enumerate() {
        reader.now = at(message.created_ms);
        match reads_as(message, messages.get(index + 1)) {
            Reads::Nothing => {}
            Reads::Stop => reader.stopped = true,
            Reads::User => reader.user(message),
            Reads::Wake { begins } => {
                if let Some(begins) = begins {
                    reader.begin(&message.id, begins);
                }
                reader.notified(message);
            }
            Reads::Reply => reader.reply(message),
        }
        let anchored = |check: &&StoredCheck| check.anchor == Some(message.id.as_str());
        for check in checks.iter().filter(anchored) {
            reader.check(message, check);
        }
    }
    if let Some(last) = messages.last() {
        for check in &checks {
            reader.check(last, check);
        }
    }
    reader.end_turn();
    reader.read
}

/// Those of a session's `messages` that a rewind left, `revert` being what the
/// session has of the last one. ZCode keeps the others.
pub fn active(messages: Vec<Message>, revert: &Value) -> Vec<Message> {
    let Some(target) = revert["targetMessageID"].as_str() else {
        return messages;
    };
    let places = messages.iter().map(|message| message.id.as_str()).zip(0..);
    let places: HashMap<&str, usize> = places.collect();
    let place = |id: &str| places.get(id).copied();
    let kept: Vec<usize> = match revert["keptMessageIDs"].as_array() {
        Some(kept) => {
            let kept = kept.iter().filter_map(Value::as_str);
            kept.filter_map(place).collect()
        }
        None => match place(target) {
            Some(target) => (0..target).collect(),
            None => return messages,
        },
    };
    // What was said after it.
    let after = match revert["branchCutAfterMessageID"].as_str() {
        Some(last) => place(last).map(|last| last + 1),
        None => revert["createdMessageID"].as_str().and_then(place),
    };
    let after = after.unwrap_or(messages.len())..messages.len();
    let left: Vec<usize> = kept.into_iter().chain(after).collect();
    let mut messages: Vec<Option<Message>> = messages.into_iter().map(Some).collect();
    left.into_iter()
        .filter_map(|place| messages[place].take())
        .collect()
}

/// `ms` since 1970, as the time it is.
pub fn at(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms).single().unwrap_or_default()
}

enum Reads {
    Nothing,
    /// The user stopped the turn.
    Stop,
    User,
    /// The program tells the agent something, which begins a turn when there is
    /// none that goes on.
    Wake { begins: Option<Begins> },
    Reply,
}

/// What `message`, which comes before `next`, is to who reads the conversation.
fn reads_as(message: &Message, next: Option<&Message>) -> Reads {
    let data = &message.data;
    let semantics = &data["semantics"];
    let is_user = data["role"] == "user";
    if semantics["kind"] == "compact_summary" || !data["summary"].is_null() {
        return Reads::Nothing;
    }
    let is_launch =
        data["source"] == "workflow_launch" && data["metadata"]["workflowLaunch"].is_object();
    if is_user && is_launch {
        return Reads::User;
    }
    let text = message.text();
    let text = text.trim_start();
    let model_only = data["visibility"] == "model-only";
    let notifies = ["<task-notification>", "<subagent-notification>"]
        .iter()
        .any(|tag| text.starts_with(tag));
    let shown = if semantics.is_object() {
        let by_user = semantics["origin"] == "real_user" && data["synthetic"] != true;
        !model_only && (by_user || !is_user && semantics["uiVisibility"] != "hidden")
    } else {
        let is_synthetic = |part: &Part| {
            part.data["synthetic"] == true || part.data["metadata"]["visibility"] == "model-only"
        };
        let reminds = text.starts_with("<system-reminder source=\"goal-continuation\">");
        let synthetic = data["synthetic"] == true || message.parts.iter().any(is_synthetic);
        !(model_only || synthetic || notifies || reminds)
    };
    match (shown, is_user) {
        (true, false) => return Reads::Reply,
        (false, false) => return Reads::Nothing,
        (true, true) if is_old_compact_command(message, text, next) => return Reads::Nothing,
        (true, true) => return Reads::User,
        (false, true) => {}
    }
    if semantics["source"] == "interrupt_marker" {
        return Reads::Stop;
    }
    let of_parts = |key: &str| {
        let mut parts = message.parts.iter();
        parts.find_map(|part| part.data["metadata"][key].as_str())
    };
    let source = data["source"]
        .as_str()
        .or_else(|| data["metadata"]["source"].as_str())
        .or_else(|| semantics["source"].as_str())
        .or_else(|| of_parts("source"));
    let begins = match source {
        Some("goal-continuation" | "target_continuation") => Begins::Goal,
        Some("background_task" | "task_notification" | "subagent" | "subagent_message") => {
            Begins::Agent
        }
        _ if notifies => Begins::Agent,
        _ => return Reads::Nothing,
    };
    let presentation = data["metadata"]["inputPresentation"].as_str();
    let presentation = presentation.or_else(|| of_parts("inputPresentation"));
    let joins = matches!(
        presentation,
        Some("task_notification_steer" | "subagent_reply_steer")
    );
    Reads::Wake {
        begins: (!joins).then_some(begins),
    }
}

/// Old versions stored `/compact` as a message of the user's, before the
/// compaction it brought.
fn is_old_compact_command(message: &Message, text: &str, next: Option<&Message>) -> bool {
    let data = &message.data;
    let text = text.trim_end();
    data["semantics"].is_null()
        && data["visibility"].is_null()
        && (text == "/compact" || text.starts_with("/compact "))
        && next.is_some_and(|next| next.parts.iter().any(|part| compaction_of(part).is_some()))
}

impl Message {
    /// Whether it is one of those the user sees.
    pub fn is_shown(&self) -> bool {
        self.data["semantics"]["uiVisibility"] != "hidden"
            && self.data["visibility"] != "model-only"
    }

    /// All that it says.
    fn text(&self) -> String {
        let texts = self.parts.iter().filter_map(Part::text);
        texts.collect()
    }
}

impl Part {
    fn is(&self, kind: &str) -> bool {
        self.data["type"] == kind
    }

    pub fn text(&self) -> Option<&str> {
        let is_shown = self.is("text") && self.data["ignored"] != true;
        is_shown.then(|| self.data["text"].as_str())?
    }
}

struct Reader<'a> {
    read: Conversation,
    /// The turn that goes on, by the message that began it.
    turn: String,
    now: DateTime<Utc>,
    failure: Option<Failure>,
    stopped: bool,
    /// The last reply was given up for another one, which didn't come yet.
    discarded: bool,
    /// Where the calls and the compactions are, by their ids.
    calls: HashMap<String, usize>,
    compactions: HashMap<String, usize>,
    /// The goals' checks that are shown.
    checked: HashSet<String>,
    /// The text the output limit cut off last.
    cut_off: Option<usize>,
    file: &'a dyn Fn(&str) -> Option<String>,
}

impl Reader<'_> {
    fn push(&mut self, message_id: &str, shows: Shows) -> usize {
        self.read.rows.push(Row {
            turn: self.turn.clone(),
            message_id: message_id.to_owned(),
            at: self.now,
            shows,
        });
        self.read.rows.len() - 1
    }

    /// The message `message_id` begins a turn.
    fn begin(&mut self, message_id: &str, begins: Begins) {
        self.end_turn();
        self.turn = message_id.to_owned();
        self.push(message_id, Shows::Begins(begins));
    }

    fn end_turn(&mut self) {
        let stopped = std::mem::take(&mut self.stopped) | std::mem::take(&mut self.discarded);
        let end = match self.failure.take() {
            Some(failure) => {
                let turn = self.turn.clone();
                self.push(&turn, Shows::Error(failure.clone()));
                (StopReason::Error, Some(failure))
            }
            None if stopped => (StopReason::Cancelled, None),
            None => return,
        };
        self.read.ends.insert(self.turn.clone(), end);
    }

    fn user(&mut self, message: &Message) {
        let metadata = &message.data["metadata"];
        let guided = metadata["turnSteerDelivery"] == "guide" && !self.turn.is_empty();
        if !guided {
            self.end_turn();
            self.turn = message.id.clone();
        }
        let intent = match &metadata["conversationInputIntent"] {
            Value::Null => &metadata["inputIntent"],
            intent => intent,
        };
        // With these, the message holds what they stand for as well.
        let is_short = ["conversationQuotes", "botGroupSource"]
            .iter()
            .any(|key| !intent[*key].is_null());
        let short = intent["text"].as_str().filter(|_| is_short);
        let user = UserRow {
            text: short.map_or_else(|| message.text(), str::to_owned),
            images: message
                .parts
                .iter()
                .filter_map(|part| self.picture(part))
                .collect(),
            guided,
            goal: intent["kind"] == "sendGoalCommand",
        };
        self.push(&message.id, Shows::User(user));
    }

    /// The picture that `part` is, if it is one that can still be read.
    fn picture(&self, part: &Part) -> Option<PictureRow> {
        let mime = part.data["mime"].as_str()?;
        if !part.is("file") || !mime.starts_with("image/") {
            return None;
        }
        let url = part.data["url"].as_str()?;
        let kept;
        let url = if url.starts_with("zcode-artifact:") {
            kept = (self.file)(url)?;
            kept.trim()
        } else {
            url
        };
        let (kind, data) = url.strip_prefix("data:")?.split_once(',')?;
        Some(PictureRow {
            mime_type: kind.strip_suffix(";base64")?.to_owned(),
            data: data.to_owned(),
        })
    }

    fn reply(&mut self, message: &Message) {
        let is_note = |part: &Part| {
            part.is("timeline") && compaction_of(part).is_none() && check_of(&part.data).is_none()
        };
        // The model was changed, or the conversation is a fork.
        if message.parts.iter().any(is_note) {
            return;
        }
        let data = &message.data;
        let standalone = |part: &Part| {
            compaction_of(part).is_some() && part.data["phase"] == "standalone_turn"
        };
        if message.parts.iter().any(standalone) {
            self.begin(&message.id, Begins::Compaction);
        } else if self.turn.is_empty() {
            self.begin(&message.id, Begins::Agent);
        }
        // A check is made between two rounds: neither ends with it.
        if !message.parts.iter().any(|part| check_of(&part.data).is_some()) {
            // The model was asked again, so the turn didn't end with what went wrong
            // before. A compaction alone doesn't say that.
            let mut parts = message.parts.iter();
            if !parts.any(|part| compaction_of(part).is_some()) {
                self.failure = None;
            }
            self.outcome(data);
        }

        let goes_on = self.cut_off.take();
        let (mut texts, mut reasonings, mut calls) = (0, 0, 0);
        for part in &message.parts {
            if let Some(text) = part.text().filter(|text| !text.is_empty()) {
                let nth = texts;
                texts += 1;
                // Nothing came in between.
                match goes_on.filter(|cut_off| *cut_off + 1 == self.read.rows.len()) {
                    Some(cut_off) if nth == 0 => self.go_on(cut_off, &message.id, text),
                    _ => {
                        let text = text.to_owned();
                        self.push(&message.id, Shows::Text { nth, text });
                    }
                }
            } else if part.is("reasoning") {
                let text = part.data["text"].as_str().unwrap_or_default();
                if !text.is_empty() {
                    let (nth, text) = (reasonings, text.to_owned());
                    reasonings += 1;
                    self.push(&message.id, Shows::Reasoning { nth, text });
                }
            } else if part.is("tool") {
                calls += 1;
                self.call(message, part);
            } else if let Some(compaction) = compaction_of(part) {
                self.compaction(message, compaction);
            } else if let Some(check) = check_of(&part.data) {
                self.check(message, &check);
            }
        }

        let hit_limit = data["finish"]
            .as_str()
            .is_some_and(|finish| finish.eq_ignore_ascii_case("length"));
        if hit_limit && calls == 0 {
            let is_its_text = |row: &Row| {
                row.message_id == message.id && matches!(row.shows, Shows::Text { .. })
            };
            let is_last = self.read.rows.last().is_some_and(is_its_text);
            self.cut_off = is_last.then(|| self.read.rows.len() - 1);
        }
    }

    /// The text at `cut_off` goes on in the message `message_id`.
    fn go_on(&mut self, cut_off: usize, message_id: &str, more: &str) {
        let row = &mut self.read.rows[cut_off];
        if let Shows::Text { nth, text } = &mut row.shows {
            message_id.clone_into(&mut row.message_id);
            *nth = 0;
            text.push_str(more);
        }
    }

    /// What a reply says of how its turn ended.
    fn outcome(&mut self, data: &Value) {
        let error = &data["error"];
        self.discarded = error["name"] == DISCARDED;
        if error.is_object() && !self.discarded {
            match failure_of(error) {
                Some(failure) => self.failure = Some(failure),
                None => self.stopped = true,
            }
        } else if data["time"]["completed"].is_null() {
            // The program went before it was whole.
            self.stopped = true;
        }
    }

    fn call(&mut self, message: &Message, part: &Part) {
        let state = &part.data["state"];
        let (Some(id), Some(name)) = (part.data["callID"].as_str(), part.data["tool"].as_str())
        else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        let mut call = CallRow {
            id: id.to_owned(),
            name: name.to_owned(),
            input: Some(state["input"].clone()),
            status: ItemStatus::Completed,
            output: None,
            change: change_of(&state["metadata"]["display"]),
            agent: None,
        };
        match state["status"].as_str() {
            Some("completed") => {
                let output = state["output"].as_str().unwrap_or_default();
                call.output = Some(row_output(output).into_owned());
            }
            Some("error") => {
                let error = state["error"].as_str().unwrap_or_default();
                call.failed(&row_output(error), state["metadata"]["modelContent"].as_str());
            }
            // The program went while it ran.
            _ => {
                call.status = ItemStatus::Cancelled;
                self.stopped = true;
            }
        }
        if matches!(name, "Agent" | "Task" | "subagent") {
            call.agent = launched_session(part).map(|session| ChildRow {
                session: Some(session),
                status: call.status,
            });
        }
        let row = self.push(&message.id, Shows::Call(Box::new(call)));
        self.calls.insert(id.to_owned(), row);
    }

    /// `message` says how background work ended: the calls that started it say so.
    fn notified(&mut self, message: &Message) {
        for text in message.parts.iter().filter_map(Part::text) {
            for block in text.split("<task-notification>").skip(1) {
                let block = block.split("</task-notification>").next().unwrap_or(block);
                let row = tag(block, "tool-use-id").and_then(|call| self.calls.get(&call));
                let Some(row) = row.and_then(|row| self.read.rows.get_mut(*row)) else {
                    continue;
                };
                let Shows::Call(call) = &mut row.shows else {
                    continue;
                };
                let status = tag(block, "status");
                call.status = match status.as_deref() {
                    Some("failed" | "lost") => ItemStatus::Failed,
                    Some("stopped" | "killed") => ItemStatus::Cancelled,
                    _ => ItemStatus::Completed,
                };
                if let Some(child) = &mut call.agent {
                    child.status = call.status;
                }
                // A sub-agent that failed left half a report, for the model alone.
                let is_partial =
                    status.as_deref() == Some("failed") && tag(block, "note").is_some();
                let said = tag(block, "result")
                    .filter(|_| !is_partial)
                    .or_else(|| tag(block, "summary"))
                    .or_else(|| tag(block, "error"));
                if let Some(said) = said {
                    call.output = Some(row_output(&said).into_owned());
                }
            }
        }
    }

    /// A compaction is told of more than once: as it stands last.
    fn compaction(&mut self, message: &Message, compaction: CompactionRow) {
        let known = self.compactions.get(&compaction.operation_id).copied();
        match known.and_then(|known| self.read.rows.get_mut(known)) {
            Some(row) => row.shows = Shows::Compaction(compaction),
            None => {
                let operation_id = compaction.operation_id.clone();
                let row = self.push(&message.id, Shows::Compaction(compaction));
                self.compactions.insert(operation_id, row);
            }
        }
    }

    /// A check is stored twice: as an entry, and as a message of its own.
    fn check(&mut self, message: &Message, stored: &StoredCheck<'_>) {
        if self.checked.insert(stored.check.key.clone()) {
            self.push(&message.id, Shows::Check(stored.check.clone()));
        }
    }
}

/// The session the sub-agent that `part` launched works in.
fn launched_session(part: &Part) -> Option<String> {
    let metadata = &part.data["metadata"];
    if let Some(session) = metadata["childSessionId"].as_str() {
        return Some(session.to_owned());
    }
    // Older ones say so only in the words for the agent.
    let output = part.data["state"]["output"].as_str().unwrap_or_default();
    let agent = metadata["agentId"].as_str().or_else(|| {
        let mut lines = output.lines();
        let said = lines.find_map(|line| line.strip_prefix("agentId:"))?;
        said.trim_start().split([' ', '(']).next()
    })?;
    (!agent.is_empty()).then(|| format!("sess_subagent_{agent}"))
}

/// The compaction that `part` tells of; `None` as well for one that had nothing
/// to compact.
fn compaction_of(part: &Part) -> Option<CompactionRow> {
    let data = &part.data;
    let status = if data["timelineType"] == "context_compaction" {
        data["status"].as_str()?
    } else if part.is("compaction") {
        data["timelineStatus"].as_str()?
    } else {
        return None;
    };
    let status = match status {
        "completed" => ItemStatus::Completed,
        "failed" => ItemStatus::Failed,
        // `started` and `retrying` as well: whoever was at it is gone.
        "started" | "retrying" | "interrupted" | "cancelled" => ItemStatus::Cancelled,
        _ => return None,
    };
    let operation = data["operationId"].as_str();
    let operation = operation.or_else(|| data["boundaryId"].as_str());
    let trigger = data["trigger"].as_str();
    let tokens_after = data["truePostCompactTokenCount"].as_u64();
    Some(CompactionRow {
        operation_id: operation.map_or_else(
            || format!("legacy-compact-{}", part.id),
            str::to_owned,
        ),
        manual: trigger.map_or(data["auto"] != true, |trigger| trigger == "manual"),
        status,
        tokens_before: data["preCompactTokenCount"].as_u64(),
        tokens_after: tokens_after.or_else(|| data["postCompactTokenCount"].as_u64()),
    })
}

struct StoredCheck<'a> {
    /// The reply it was made after.
    anchor: Option<&'a str>,
    check: Check,
}

/// The check that `data`, a part or an entry's `payload`, tells of.
fn check_of(data: &Value) -> Option<StoredCheck<'_>> {
    let is_part = data["type"] == "timeline";
    if is_part && data["timelineType"] != "goal_verification" {
        return None;
    }
    let verification = &data["verification"];
    let iteration = data["goalIteration"].as_u64();
    let outcome = match data["status"].as_str() {
        Some("completed") if verification["passed"] == true => Outcome::Reached,
        Some("completed") => Outcome::NotYet,
        Some("failed" | "failed_closed") => Outcome::Failed,
        Some("cancelled") => Outcome::Stopped,
        _ => Outcome::Open,
    };
    let anchor = if is_part {
        &data["anchorMessageId"]
    } else {
        &data["anchorAssistantMessageId"]
    };
    Some(StoredCheck {
        anchor: anchor.as_str(),
        check: Check {
            key: match iteration {
                Some(iteration) => format!("{}_{iteration}", data["targetId"].as_str()?),
                None => data["verificationId"].as_str()?.to_owned(),
            },
            iteration: iteration.unwrap_or(1),
            outcome,
            reason: verification["reason"].as_str().map(str::to_owned),
        },
    })
}

/// The checks that `payloads` tell of: each as it stands last, where it was
/// first.
fn latest_checks(payloads: &[Value]) -> Vec<StoredCheck<'_>> {
    let mut checks: Vec<StoredCheck> = Vec::new();
    for told in payloads.iter().filter_map(check_of) {
        match checks.iter_mut().find(|known| known.check.key == told.check.key) {
            Some(known) => {
                known.anchor = known.anchor.or(told.anchor);
                known.check = told.check;
            }
            None => checks.push(told),
        }
    }
    checks
}

/// What the XML element `name` in `text` says.
fn tag(text: &str, name: &str) -> Option<String> {
    let (_, rest) = text.split_once(&format!("<{name}>"))?;
    let (said, _) = rest.split_once(&format!("</{name}>"))?;
    let said = said.trim();
    (!said.is_empty()).then(|| {
        said.replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    })
}

/// The failure that a reply's `error` is; `None` when the reply was stopped.
fn failure_of(error: &Value) -> Option<Failure> {
    let data = &error["data"];
    let name = error["name"].as_str().unwrap_or("Error");
    let code = data["code"].as_str();
    let said = data["message"].as_str().filter(|said| !said.is_empty());
    let is_stop = data["turnResult"] == "cancelled"
        || data["resultType"] == "cancelled"
        || name == "AbortError"
        || matches!(
            code,
            Some(
                "turn_cancelled"
                    | "model_request_cancelled"
                    | "MODEL_REQUEST_CANCELLED"
                    | "ABORT_ERR"
            )
        )
        // Older versions kept no code.
        || code.is_none()
            && matches!(
                said,
                Some("ZCode Protocol session stopped" | "Model request was cancelled.")
            );
    if is_stop {
        return None;
    }
    let attribution = &data["attribution"];
    let status_code = attribution["statusCode"].as_u64();
    let names = ErrorNames {
        code: code.unwrap_or(name),
        reason: attribution["reason"].as_str(),
        status_code: status_code.and_then(|status| u16::try_from(status).ok()),
        provider_code: attribution["providerErrorCode"].as_str(),
    };
    // The provider's own words aren't kept: what `model_usage` has as the
    // `error_message` is this one, too.
    let mut failure = Failure::new(names.class(), said.unwrap_or(names.code));
    failure.native_code = Some(names.code.to_owned());
    failure.retryable = matches!(
        failure.class,
        FailureClass::RateLimited | FailureClass::Overloaded | FailureClass::Transport
    );
    Some(failure)
}

/// What the turn `turn` failed with, as the last of its replies among `messages`
/// that went wrong has it: its `code`, `message` and `attribution`, by the names
/// they have in ZCode's protocol.
pub fn error_of_turn(messages: &[Message], turn: &str) -> Option<Value> {
    let is_its = |message: &&Message| message.data["parentID"] == turn;
    let its = messages.iter().rev().filter(is_its);
    let errors = its.map(|message| &message.data["error"]);
    let mut errors = errors.filter(|error| error.is_object() && error["name"] != DISCARDED);
    errors.find_map(|error| {
        let failure = failure_of(error)?;
        Some(json!({
            "code": failure.native_code,
            "message": failure.message,
            "attribution": error["data"]["attribution"],
        }))
    })
}

/// The replies among `messages`, whether the user sees them or not.
pub fn replies(messages: &[Message]) -> impl Iterator<Item = Reply> + '_ {
    let replies = messages.iter().filter(|m| m.data["role"] == "assistant");
    replies.map(|message| {
        let data = &message.data;
        Reply {
            message_id: message.id.clone(),
            at: at(message.created_ms),
            completed_at: data["time"]["completed"].as_i64().map(at),
            model: data["modelId"].as_str().map(str::to_owned),
            usage: usage_of(&data["tokens"]),
            copied: !data["forkOrigin"].is_null(),
        }
    })
}

/// `tokens` as Codeg counts them: its `input` includes what the cache had and
/// was given, its `output` the reasoning.
fn usage_of(tokens: &Value) -> Option<TurnUsage> {
    let count = |tokens: &Value| tokens.as_u64().unwrap_or_default();
    let read = count(&tokens["cache"]["read"]);
    let write = count(&tokens["cache"]["write"]);
    let usage = TurnUsage {
        input_tokens: count(&tokens["input"]).saturating_sub(read.saturating_add(write)),
        output_tokens: count(&tokens["output"]),
        cache_creation_input_tokens: write,
        cache_read_input_tokens: read,
    };
    let counts = [usage.input_tokens, usage.output_tokens, read, write];
    counts.iter().any(|count| *count > 0).then_some(usage)
}
