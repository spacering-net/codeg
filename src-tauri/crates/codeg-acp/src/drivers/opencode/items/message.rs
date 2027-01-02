//! opencode driver: `items::message`. An assistant message that is being
//! written, and its tool calls: their parts as OpenCode stores them, changed by
//! an event as OpenCode changes them (`core/src/session/message-updater.ts`).
//!
//! History makes the items of a stored message ([`v2_row_items`]). So that one
//! part's change costs only that part, each kind of part has a [row](Message::row)
//! of its own here: a message's texts, one of its reasoning parts, one call, its
//! error.
//!
//! [`v2_row_items`]: codeg_history::parsers::opencode::v2_row_items

use codeg_history::parsers::opencode::{v2_background_work, v2_launched_session};
use codeg_protocol::agent::{
    AgentEvent, Item, ItemBody, ItemId, ItemStatus, TextChannel, TurnId,
};
use serde_json::{json, Map, Value};

use super::super::types::{Millis, ModelRef, SessionError};

/// What a message's model wrote as prose: `session.text.*`, or
/// `session.reasoning.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prose {
    /// The message's one text item has all of them.
    Text,
    /// Each is an item.
    Reasoning,
}

/// One text or reasoning part.
#[derive(Debug, Default)]
struct Written {
    text: String,
    state: Writing,
    /// How many bytes of `text` its item has.
    shown: usize,
    /// How long that item's text is.
    told: usize,
    /// The deltas since it was read back ([`Writing::ReadBack`]).
    again: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Writing {
    #[default]
    Streams,
    /// `text` is as far as it was when it was read after a break. The events
    /// may go back to before that: deltas that are in it come again.
    ReadBack,
    /// Some of it was missed: its end has all of it.
    Broken,
    Ended,
}

impl Written {
    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Goes on with `delta` after it was read back. No delta says where it
    /// belongs, but `text` ends with a whole one: those that came since are in
    /// it until one isn't, and then only those that `text` ends with were. A
    /// text that repeats itself may be taken wrong; its end sets that right.
    fn go_on(&mut self, delta: &str) {
        self.again.push(delta.to_owned());
        if self.text.contains(&self.again.concat()) {
            return;
        }
        let mut counts = (0..self.again.len()).rev();
        let known = counts.find(|count| self.text.ends_with(&self.again[..*count].concat()));
        for new in self.again.drain(..).skip(known.unwrap_or_default()) {
            self.text.push_str(&new);
        }
        self.state = Writing::Streams;
    }
}

/// What of a message's prose changed.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    /// Its item has to be made.
    Item,
    /// Its item goes on, after `from` bytes.
    More { from: usize, text: String },
}

/// An assistant message that isn't finished.
#[derive(Debug)]
pub struct Message {
    pub session: String,
    pub id: String,
    pub turn_id: Option<TurnId>,
    /// What its items are timed by.
    pub created: Millis,
    /// What the step runs on.
    pub model: Option<ModelRef>,
    texts: Vec<Written>,
    reasoning: Vec<Written>,
}

impl Message {
    pub fn new(session: &str, id: &str, turn_id: Option<TurnId>, created: Millis) -> Self {
        Self {
            session: session.to_owned(),
            id: id.to_owned(),
            turn_id,
            created,
            model: None,
            texts: Vec::new(),
            reasoning: Vec::new(),
        }
    }

    /// The stored message, with nothing but `parts` in it.
    pub fn row(&self, parts: Vec<Value>) -> Value {
        row(self.created, parts)
    }

    /// The stored message, with nothing in it but why it failed.
    pub fn failed_row(&self, error: &SessionError) -> Value {
        let mut row = self.row(Vec::new());
        row["error"] = json!(error);
        row
    }

    /// The parts that make the item of the `ordinal`-th `prose` part. A
    /// reasoning part's item goes by its place, so those before it are there,
    /// empty.
    pub fn prose_parts(&self, prose: Prose, ordinal: usize) -> Vec<Value> {
        match prose {
            Prose::Text => self
                .texts
                .iter()
                .map(|part| json!({ "type": "text", "text": part.text }))
                .collect(),
            Prose::Reasoning => self
                .reasoning
                .iter()
                .take(ordinal + 1)
                .enumerate()
                .map(|(at, part)| {
                    let text = if at == ordinal { part.text.as_str() } else { "" };
                    json!({ "type": "reasoning", "text": text })
                })
                .collect(),
        }
    }

    /// Whether the item of the `ordinal`-th `prose` part is still written.
    pub fn is_streaming(&self, prose: Prose, ordinal: usize) -> bool {
        let open = |part: &Written| part.state != Writing::Ended && !part.is_blank();
        match prose {
            Prose::Text => self.texts.iter().any(open),
            Prose::Reasoning => self.reasoning.get(ordinal).is_some_and(open),
        }
    }

    /// A part starts. One that is there already was read back after a break, and
    /// what its start is told of again, so is all that follows.
    pub fn started(&mut self, prose: Prose, ordinal: usize) {
        let part = self.part(prose, ordinal);
        if part.state == Writing::Broken && part.text.is_empty() {
            part.state = Writing::Streams;
        }
    }

    /// A part goes on. History trims a part's text, so blanks at its end wait
    /// for what follows them.
    pub fn delta(&mut self, prose: Prose, ordinal: usize, delta: &str) -> Option<Change> {
        let part = self.part(prose, ordinal);
        match part.state {
            Writing::Streams => part.text.push_str(delta),
            Writing::ReadBack => part.go_on(delta),
            Writing::Broken | Writing::Ended => return None,
        }
        let end = part.text.trim_end().len();
        if end <= part.shown {
            return None;
        }
        if part.shown == 0 {
            return Some(Change::Item);
        }
        let text = part.text[part.shown..end].to_owned();
        let from = part.told;
        part.shown = end;
        part.told += text.len();
        Some(Change::More { from, text })
    }

    /// The part's item was told, `told` bytes long.
    pub fn shown(&mut self, prose: Prose, ordinal: usize, told: usize) {
        let part = self.part(prose, ordinal);
        part.shown = part.text.trim_end().len();
        part.told = told;
    }

    /// A part is done, and `text` is all of it, though more or something else was
    /// written before. Whether its item changes.
    pub fn ended(&mut self, prose: Prose, ordinal: usize, text: &str) -> bool {
        let part = self.part(prose, ordinal);
        if part.state == Writing::Ended {
            return false;
        }
        part.state = Writing::Ended;
        part.text = text.to_owned();
        if !part.is_blank() {
            return true;
        }
        // It is taken back. The item of the texts stays until no other can
        // follow ([`Self::finish`]): one that is gone doesn't come again.
        let was_shown = part.shown > 0;
        was_shown && (prose == Prose::Reasoning || !self.texts.iter().all(Written::is_blank))
    }

    /// A part as a message read has it, which is `over` or still written: a text
    /// is there as far as it is then, a reasoning only at its end. Whether its
    /// item changes.
    pub fn stored(&mut self, prose: Prose, ordinal: usize, text: &str, over: bool) -> bool {
        if over {
            return self.ended(prose, ordinal, text);
        }
        let part = self.part(prose, ordinal);
        let unbroken = part.state == Writing::Streams && !part.text.is_empty();
        if unbroken || part.state == Writing::Ended {
            return false;
        }
        if prose == Prose::Reasoning {
            part.state = Writing::Broken;
            return false;
        }
        part.state = Writing::ReadBack;
        if text.len() > part.text.len() {
            part.text = text.to_owned();
            part.again.clear();
        }
        part.text.trim_end().len() > part.shown
    }

    /// The stream broke: what is being written lacks what was missed.
    pub fn broke(&mut self) {
        for part in self.texts.iter_mut().chain(&mut self.reasoning) {
            if part.state != Writing::Ended {
                part.state = Writing::Broken;
                part.again.clear();
            }
        }
    }

    /// The message is done, and with it the parts that were never told to have
    /// ended, as far as they were written. Those whose items change; the texts
    /// are one item.
    pub fn finish(&mut self) -> Vec<(Prose, usize)> {
        let mut changed = Vec::new();
        for (prose, parts) in [
            (Prose::Text, &mut self.texts),
            (Prose::Reasoning, &mut self.reasoning),
        ] {
            for (ordinal, part) in parts.iter_mut().enumerate() {
                if part.state != Writing::Ended && !part.is_blank() {
                    changed.push((prose, ordinal));
                }
                part.state = Writing::Ended;
            }
        }
        let was_shown = self.texts.iter().any(|part| part.shown > 0);
        if was_shown && self.texts.iter().all(Written::is_blank) {
            changed.push((Prose::Text, 0));
        }
        changed
    }

    fn part(&mut self, prose: Prose, ordinal: usize) -> &mut Written {
        let parts = match prose {
            Prose::Text => &mut self.texts,
            Prose::Reasoning => &mut self.reasoning,
        };
        if parts.len() <= ordinal {
            parts.resize_with(ordinal + 1, Written::default);
        }
        &mut parts[ordinal]
    }
}

/// How much of a running command's output is kept: a long one loses its
/// beginning, until its end brings what OpenCode kept of it.
const LIVE_OUTPUT_MAX: usize = 64 * 1024;

/// A tool call: one part of an assistant message.
#[derive(Debug)]
pub struct Call {
    pub session: String,
    pub message_id: String,
    pub id: String,
    pub turn_id: Option<TurnId>,
    created: Millis,
    /// As stored, but for a running call's metadata, which OpenCode only tells.
    pub part: Value,
    /// Its place among the calls its launch shows, for a sub-agent's.
    pub index: Option<usize>,
    /// What it handed over ([`v2_background_work`]).
    pub work: Vec<String>,
    /// Some of its input was missed.
    broken: bool,
    /// Its session stopped before it ended.
    cut: bool,
    /// What a running command wrote so far, and up to which byte of its output
    /// that is: no event has it.
    output: String,
    pub cursor: u64,
    /// The items it made, as they were told.
    told: Vec<Item>,
}

impl Call {
    /// A call `message` makes; its input is still to come.
    pub fn new(message: &Message, id: &str, name: &str, at: Millis) -> Self {
        let part = json!({
            "type": "tool",
            "id": id,
            "name": name,
            "time": { "created": at },
            "state": { "status": "streaming", "input": "" },
        });
        let mut call = Self::stored(message, id, part);
        call.broken = false;
        call
    }

    /// A call the stored message has, read back after a break.
    pub fn stored(message: &Message, id: &str, part: Value) -> Self {
        let mut call = Self {
            session: message.session.clone(),
            message_id: message.id.clone(),
            id: id.to_owned(),
            turn_id: message.turn_id.clone(),
            created: message.created,
            part,
            index: None,
            work: Vec::new(),
            broken: false,
            cut: false,
            output: String::new(),
            cursor: 0,
            told: Vec::new(),
        };
        call.work = v2_background_work(&call.part);
        call.broken = call.is_streaming();
        call
    }

    fn status(&self) -> &str {
        let status = self.part.pointer("/state/status");
        status.and_then(Value::as_str).unwrap_or_default()
    }

    fn is_streaming(&self) -> bool {
        self.status() == "streaming"
    }

    pub fn is_running(&self) -> bool {
        self.status() == "running" && !self.cut
    }

    /// The status of its item while it hasn't ended.
    pub fn open_status(&self) -> Option<ItemStatus> {
        let open = match self.status() {
            "streaming" => ItemStatus::Pending,
            "running" => ItemStatus::InProgress,
            _ => return None,
        };
        Some(if self.cut { ItemStatus::Cancelled } else { open })
    }

    /// Whether it starts a sub-agent, by its name: its input says so only once
    /// it is complete.
    pub fn is_launch(&self) -> bool {
        let name = self.part.get("name").and_then(Value::as_str);
        matches!(name, Some("task" | "subagent"))
    }

    /// The session of the sub-agent it started.
    pub fn child(&self) -> Option<&str> {
        v2_launched_session(&self.part)
    }

    /// The item its sub-agent's `place`-th call is shown as.
    pub fn child_item(&self, place: usize) -> Option<&ItemId> {
        let mut nested = self.told.iter().filter(|item| item.parent_id.is_some());
        nested.nth(place).map(|item| &item.id)
    }

    /// The shell its command runs in.
    pub fn shell(&self) -> Option<&str> {
        self.part.pointer("/state/metadata/shellID")?.as_str()
    }

    /// Its start is told again: what follows is all of its input.
    pub fn started_again(&mut self) {
        if self.input_so_far().is_some_and(|input| input.is_empty()) {
            self.broken = false;
        }
    }

    /// Its input goes on. A sub-agent's call is shown once it is complete.
    pub fn input_delta(&mut self, delta: &str) -> Option<AgentEvent> {
        if self.broken {
            return None;
        }
        let input = self.input_so_far()?;
        let from = input.len() as u64;
        input.push_str(delta);
        let item = self.told.first_mut()?;
        if let ItemBody::ToolCall(call) = &mut item.body {
            call.input_streaming
                .get_or_insert_with(String::new)
                .push_str(delta);
        }
        Some(AgentEvent::ItemAppendText {
            item_id: item.id.clone(),
            channel: TextChannel::Input,
            from,
            text: delta.to_owned(),
        })
    }

    /// Its input is complete, as text. Whether that changes anything.
    pub fn input_ended(&mut self, text: &str) -> bool {
        self.broken = false;
        match self.input_so_far() {
            Some(input) if input != text => {
                *input = text.to_owned();
                true
            }
            _ => false,
        }
    }

    /// The input of a call that doesn't run yet.
    fn input_so_far(&mut self) -> Option<&mut String> {
        if !self.is_streaming() {
            return None;
        }
        match self.part.pointer_mut("/state/input")? {
            Value::String(input) => Some(input),
            _ => None,
        }
    }

    /// It runs. Whether that is news, as for the changes below.
    pub fn called(&mut self, input: &Map<String, Value>, at: Millis) -> bool {
        if !self.is_streaming() {
            return false;
        }
        self.time("ran", at);
        self.become_state(json!({ "status": "running", "input": input, "metadata": {} }));
        true
    }

    pub fn progress(&mut self, metadata: &Map<String, Value>) -> bool {
        if !self.is_running() {
            return false;
        }
        self.part["state"]["metadata"] = json!(metadata);
        self.work = v2_background_work(&self.part);
        true
    }

    pub fn succeeded(
        &mut self,
        content: &[Value],
        metadata: Option<&Map<String, Value>>,
        at: Millis,
    ) -> bool {
        if self.status() != "running" {
            return false;
        }
        let mut state = json!({
            "status": "completed",
            "input": self.part["state"]["input"],
            "content": content,
        });
        if let Some(metadata) = metadata {
            state["metadata"] = json!(metadata);
        }
        self.time("completed", at);
        self.become_state(state);
        true
    }

    pub fn failed(
        &mut self,
        error: &SessionError,
        content: Option<&[Value]>,
        metadata: Option<&Map<String, Value>>,
        at: Millis,
    ) -> bool {
        if !matches!(self.status(), "streaming" | "running") {
            return false;
        }
        let input = match &self.part["state"]["input"] {
            Value::Object(input) => json!(input),
            _ => json!({}),
        };
        let mut state = json!({ "status": "error", "error": error, "input": input });
        if let Some(content) = content {
            state["content"] = json!(content);
        }
        if let Some(metadata) = metadata {
            state["metadata"] = json!(metadata);
        }
        self.time("completed", at);
        self.become_state(state);
        true
    }

    /// It as a message read has it. Whether that is news.
    pub fn read_back(&mut self, part: &Value) -> bool {
        let rank = |status: &str| match status {
            "streaming" => 0,
            "running" => 1,
            _ => 2,
        };
        let status = part.pointer("/state/status").and_then(Value::as_str);
        let (now, known) = (rank(status.unwrap_or_default()), rank(self.status()));
        if now == known {
            // Of one that runs, what it told of itself since.
            let metadata = part.pointer("/state/metadata").and_then(Value::as_object);
            let known = self.part.pointer("/state/metadata").and_then(Value::as_object);
            return match metadata {
                Some(metadata) if !metadata.is_empty() && known != Some(metadata) => {
                    self.progress(metadata)
                }
                _ => false,
            };
        }
        if now < known {
            return false;
        }
        self.part = part.clone();
        self.work = v2_background_work(&self.part);
        true
    }

    /// The stream broke: input may be missing.
    pub fn broke(&mut self) {
        self.broken = self.is_streaming();
    }

    /// Its session stopped: whether it was still going on.
    pub fn stop(&mut self) -> bool {
        let open = self.open_status().is_some() && !self.cut;
        self.cut |= open;
        open
    }

    /// Its session didn't stop after all: whether it was taken for stopped.
    pub fn goes_on(&mut self) -> bool {
        std::mem::take(&mut self.cut)
    }

    fn time(&mut self, what: &str, at: Millis) {
        if let Some(time) = self.part.get_mut("time").and_then(Value::as_object_mut) {
            time.insert(what.to_owned(), json!(at));
        }
    }

    fn become_state(&mut self, state: Value) {
        self.part["state"] = state;
        self.work = v2_background_work(&self.part);
    }

    /// Its part, as history can read it: an input that is still coming is none.
    pub fn stored_part(&self) -> Value {
        let mut part = self.part.clone();
        if self.is_streaming() {
            part["state"]["input"] = json!({});
        }
        part
    }

    /// The stored message, with nothing but this call in it.
    pub fn row(&self) -> Value {
        row(self.created, vec![self.stored_part()])
    }

    /// The events that make its items `items`: history's, which take every call
    /// for a finished one, for one that may not be.
    pub fn tell(&mut self, mut items: Vec<Item>) -> Vec<AgentEvent> {
        for item in &mut items {
            item.turn_id.clone_from(&self.turn_id);
        }
        if let Some(status) = self.open_status() {
            let input = match self.part.pointer("/state/input") {
                Some(Value::String(input)) => Some(input.clone()),
                _ => None,
            };
            if let Some(item) = items.first_mut() {
                item.status = status;
                if let ItemBody::ToolCall(call) = &mut item.body {
                    if self.is_streaming() {
                        call.input = None;
                        call.input_streaming = input;
                        call.output = None;
                    } else if !self.output.is_empty() {
                        call.output = Some(self.output.clone());
                    }
                }
            }
            for item in &mut items {
                if self.cut && matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress) {
                    item.status = ItemStatus::Cancelled;
                }
            }
        }
        let events = items
            .iter()
            .filter(|item| !self.told.contains(item))
            .map(|item| AgentEvent::ItemUpsert { item: item.clone() })
            .collect();
        self.told = items;
        events
    }

    /// What its command wrote after [`Self::cursor`], up to byte `cursor`.
    pub fn wrote(&mut self, text: &str, cursor: u64) -> Option<AgentEvent> {
        self.cursor = cursor;
        if text.is_empty() || !self.is_running() {
            return None;
        }
        self.output.push_str(text);
        let replace = self.output.len() > LIVE_OUTPUT_MAX;
        if replace {
            let mut start = self.output.len() - LIVE_OUTPUT_MAX / 2;
            while !self.output.is_char_boundary(start) {
                start += 1;
            }
            self.output.drain(..start);
        }
        let item = self.told.first_mut()?;
        if let ItemBody::ToolCall(call) = &mut item.body {
            call.output = Some(self.output.clone());
        }
        let text = if replace { self.output.as_str() } else { text };
        Some(AgentEvent::ItemAppendOutput {
            item_id: item.id.clone(),
            text: text.to_owned(),
            replace,
        })
    }
}

fn row(created: Millis, parts: Vec<Value>) -> Value {
    json!({ "time": { "created": created }, "content": parts })
}
