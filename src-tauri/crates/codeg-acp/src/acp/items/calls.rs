//! Tool calls and what hangs off them: sub-agents, background tasks,
//! delegations.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use codeg_history::canonical::{canonical_tool, tool_kind};
use codeg_history::history_events::{
    events_from_messages, NativeIds, NoHooks, NATIVE_CALL_ID_KEY,
};
use codeg_history::item_ids::opencode;
use codeg_protocol::agent::{
    AgentEvent, BackgroundTaskKind, Image, Item, ItemBody, ItemId, ItemStatus, Location,
    NoticeSeverity, SubagentProgress, ToolApproval, ToolCall, ToolCanonical, TurnId,
    UNMODELLED_PAYLOAD_CAP,
};
use serde_json::{Map, Value};

use crate::acp::types::{
    async_task_kind, AsyncTaskDelta, AsyncTaskRecord, BackgroundOutstandingTask,
    BackgroundSettledInfo, BackgroundTaskKind as OutstandingKind, DelegationResultSummary,
    ToolCallImageInfo,
};
use crate::models::message::{MessageRole, MessageTurn, TurnRole, UnifiedMessage};
use crate::parsers::claude::BACKGROUND_TASK_MARKER;

use super::names::{self, COMPACTION_FRAME};
use super::recent::Recent;
use super::{close, some_text, ItemMapper};

/// What one frame says about a call; `None` keeps what was said before.
pub(super) struct CallFrame<'a> {
    /// The call's opening frame, not an update.
    pub opening: bool,
    pub title: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub status: Option<&'a str>,
    pub content: Option<&'a str>,
    pub raw_input: Option<&'a str>,
    pub raw_output: Option<&'a str>,
    /// `raw_output` continues the output instead of replacing it.
    pub append: bool,
    pub locations: Option<&'a Value>,
    pub meta: Option<&'a Value>,
    pub images: Option<&'a [ToolCallImageInfo]>,
}

impl CallFrame<'_> {
    /// Whether it says that a call ended, and not which call that was.
    fn only_ends(&self) -> bool {
        let ended = self.status.and_then(call_status).is_some_and(|status| !is_open(status));
        let is_named = self.title.is_some() || self.raw_input.is_some() || self.meta.is_some();
        ended && !self.opening && !is_named
    }
}

/// Everything said about one tool call.
pub(super) struct Call {
    item_id: ItemId,
    turn_id: Option<TurnId>,
    at: DateTime<Utc>,
    title: Option<String>,
    kind: Option<String>,
    /// The status the agent reported.
    reported: ItemStatus,
    /// What the end of its turn made of it, while the agent has not said.
    left: Option<ItemStatus>,
    /// Its turn is over.
    past: bool,
    /// A later turn began while its background work ran.
    kept: bool,
    canonical: ToolCanonical,
    input: Option<Value>,
    /// The input as sent; empty once it parsed.
    input_text: String,
    content: Option<String>,
    raw_output: Option<String>,
    /// What a sub-agent's launch shows once its background run reported.
    lifecycle: Option<String>,
    /// The status of the background work it started.
    task: Option<ItemStatus>,
    locations: Vec<Location>,
    images: Vec<Image>,
    meta: Option<Value>,
    child_session: Option<String>,
    /// How far its sub-agent said it is.
    progress: Option<SubagentProgress>,
    /// Its sign-in notice is up ([`ItemMapper::show_sign_in`]).
    sign_in: bool,
    /// The items as last sent.
    shown: Option<Item>,
    subagent: Option<Item>,
}

impl Call {
    fn new(item_id: ItemId, turn_id: Option<TurnId>, at: DateTime<Utc>) -> Self {
        Self {
            item_id,
            turn_id,
            at,
            title: None,
            kind: None,
            reported: ItemStatus::Pending,
            left: None,
            past: false,
            kept: false,
            canonical: ToolCanonical::Other,
            input: None,
            input_text: String::new(),
            content: None,
            raw_output: None,
            lifecycle: None,
            task: None,
            locations: Vec::new(),
            images: Vec::new(),
            meta: None,
            child_session: None,
            progress: None,
            sign_in: false,
            shown: None,
            subagent: None,
        }
    }

    fn status(&self) -> ItemStatus {
        if is_open(self.reported) {
            self.left.unwrap_or(self.reported)
        } else {
            self.reported
        }
    }

    fn take(&mut self, frame: &CallFrame<'_>) {
        if let Some(title) = frame.title {
            self.title = some_text(title);
        }
        if let Some(kind) = frame.kind {
            self.kind = some_text(kind);
        }
        if let Some(status) = frame.status.and_then(call_status) {
            // The reducer closed the calls of a finished turn: a late frame
            // can say how one ended, not that it runs again.
            if !self.past || !is_open(status) {
                self.reported = status;
            }
        }
        if let Some(content) = frame.content {
            self.content = Some(content.to_owned());
        }
        if let Some(chunk) = frame.raw_input {
            self.take_input(chunk);
        }
        if let Some(output) = frame.raw_output {
            match self.raw_output.as_mut().filter(|_| frame.append) {
                Some(sofar) => sofar.push_str(output),
                None => self.raw_output = Some(output.to_owned()),
            }
        }
        if let Some(locations) = frame.locations {
            self.locations = locations_of(locations);
        }
        if let Some(meta) = frame.meta {
            self.meta = Some(meta.clone());
            self.take_child(meta);
        }
        if let Some(images) = frame.images {
            self.images = images.iter().map(image_of).collect();
        }
    }

    /// The input comes whole, or as pieces of one JSON text.
    fn take_input(&mut self, chunk: &str) {
        if let Some(input) = parse_input(chunk) {
            self.input = Some(input);
            self.input_text.clear();
            return;
        }
        self.input_text.push_str(chunk);
        if let Some(input) = parse_input(&self.input_text) {
            self.input = Some(input);
            self.input_text.clear();
        }
    }

    /// What a frame says of the sub-agent the call launched.
    fn take_child(&mut self, meta: &Value) {
        if let Some(child) = names::child_session(Some(meta)) {
            self.child_session = Some(child.to_owned());
        }
        if let Some(progress) = names::subagent_progress(Some(meta)) {
            self.progress = Some(progress);
        }
    }

    fn output(&self) -> Option<&String> {
        self.lifecycle
            .as_ref()
            .or(self.raw_output.as_ref())
            .or(self.content.as_ref())
    }

    fn input_field(&self, key: &str) -> Option<String> {
        some_text(self.input.as_ref()?.get(key)?.as_str()?)
    }

    /// Take its sign-in notice down.
    fn end_sign_in(&mut self, out: &mut Vec<AgentEvent>) {
        if std::mem::take(&mut self.sign_in) {
            close(&sign_in_id(&self.item_id), ItemStatus::Retracted, out);
        }
    }

    fn into_past(self) -> PastCall {
        PastCall {
            status: self.status(),
            settled: !is_open(self.reported) || self.lifecycle.is_some(),
            raw: self.raw_output.is_some(),
            launch: self.canonical == ToolCanonical::Subagent,
            subagent: self.subagent.map(|item| item.status),
            item_id: self.item_id,
        }
    }
}

/// A call of an earlier turn with nothing running any more: what a late word
/// on it needs.
pub(super) struct PastCall {
    item_id: ItemId,
    status: ItemStatus,
    /// The agent said how it ended, so another update is a repeat.
    settled: bool,
    /// Its output is the raw one, which wins over the content.
    raw: bool,
    /// It started a sub-agent.
    launch: bool,
    /// The status of its sub-agent's item.
    subagent: Option<ItemStatus>,
}

impl PastCall {
    /// An update of a call the agent never settled: its output, and how it
    /// ended.
    fn take_late(&mut self, frame: &CallFrame<'_>, out: &mut Vec<AgentEvent>) {
        if self.settled {
            return;
        }
        let output = match (frame.raw_output, frame.content) {
            (Some(raw), _) => Some((raw, !(frame.append && self.raw))),
            (None, Some(content)) if !self.raw => Some((content, true)),
            _ => None,
        };
        self.raw |= frame.raw_output.is_some();
        if let Some((text, replace)) = output {
            self.show_output(text, replace, out);
        }
        let ended = frame.status.and_then(call_status);
        if let Some(status) = ended.filter(|status| !is_open(*status)) {
            self.settled = true;
            if self.status != status {
                self.status = status;
                close(&self.item_id, status, out);
            }
            self.end_subagent(status, out);
        }
    }

    fn show_output(&self, text: &str, replace: bool, out: &mut Vec<AgentEvent>) {
        out.push(AgentEvent::ItemAppendOutput {
            item_id: self.item_id.clone(),
            text: text.to_owned(),
            replace,
        });
    }

    fn end_subagent(&mut self, status: ItemStatus, out: &mut Vec<AgentEvent>) {
        let changed = self.subagent.is_some_and(|was| was != status);
        if changed && !is_open(status) {
            self.subagent = Some(status);
            close(&subagent_id(&self.item_id), status, out);
        }
    }
}

/// One running background task.
pub(super) struct Task {
    /// What an agent that announces its tasks said of it; `None` for one only
    /// an outstanding list named.
    record: Option<AsyncTaskRecord>,
    /// The native id of the call that started it.
    call: Option<String>,
    item: Item,
}

/// One that ended.
pub(super) struct PastTask {
    item_id: ItemId,
    turn_id: Option<TurnId>,
    at: Option<DateTime<Utc>>,
    status: ItemStatus,
    call: Option<String>,
}

impl ItemMapper {
    /// The item id of the call the agent knows as `native`, before or after
    /// its first frame: what a request about the call names.
    pub fn tool_call_item_id(&self, native: &str) -> ItemId {
        if let Some(call) = self.calls.get(native) {
            return call.item_id.clone();
        }
        match self.past_calls.get(native) {
            Some(call) if !call.settled => call.item_id.clone(),
            past => self.new_call_id(native, past.is_some()),
        }
    }

    /// `again`: an earlier turn had a call of this id.
    fn new_call_id(&self, native: &str, again: bool) -> ItemId {
        let id = if self.has_id_scheme() {
            // A child session's call names that session.
            let session = native
                .split_once(':')
                .map(|(session, _)| session)
                .filter(|session| session.starts_with("ses_"))
                .unwrap_or(&self.session);
            opencode::live_id(
                &self.segment,
                session,
                opencode::LiveRef::ToolCall {
                    tool_call_id: native,
                },
            )
        } else {
            self.id(&format!("tool:{native}"))
        };
        // Where ids aren't unique by themselves, one that isn't known may be
        // one that was let go.
        let again = again || (self.past_calls.forgot() && !self.has_unique_calls());
        if again && self.turn.is_some() {
            ItemId::new(format!("{id}@{}", self.turns))
        } else {
            id
        }
    }

    // --- Frames -----------------------------------------------------------

    pub(super) fn tool_frame(
        &mut self,
        native: &str,
        frame: &CallFrame<'_>,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        if !frame.opening && !self.calls.contains_key(native) {
            if let Some(past) = self.past_calls.get_mut(native) {
                past.take_late(frame, out);
                return;
            }
        }
        let turn_id = self.turn_id();
        let known = self.calls.get(native);
        // An id opened again in a later turn is another call.
        let again = turn_id.is_some()
            && frame.opening
            && (self.past_calls.contains(native)
                || known.is_some_and(|call| call.turn_id != turn_id));
        let new = known.is_none() || again;
        if new {
            // Nothing new starts outside a turn, nor with the bare end of an
            // earlier turn's call, let go of since.
            if turn_id.is_none() || (self.past_calls.let_go(native) && frame.only_ends()) {
                return;
            }
            let id = self.new_call_id(native, again);
            self.past_calls.remove(native);
            self.calls
                .insert(native.to_owned(), Call::new(id, turn_id, now));
        } else if self.append_output(native, frame, out)
            || self.show_sign_in(native, frame, now, out)
        {
            return;
        }
        if let Some(call) = self.calls.get_mut(native) {
            call.take(frame);
        }
        if new {
            let parent = self
                .calls
                .get(native)
                .and_then(|call| self.parent_of(native, call));
            let thread = parent.map(|(call, _)| call.to_owned());
            self.break_run(&thread, out);
            if thread.is_none() {
                let id = self.tool_call_item_id(native);
                self.arrived(&id);
            }
        }
        self.show_call(native, out);
        if let Some(call) = self.calls.get_mut(native) {
            if !is_open(call.status()) {
                call.end_sign_in(out);
            }
        }
        // A sub-agent's answer ends with its launch.
        let over = self.calls.get(native).is_some_and(|call| {
            call.canonical == ToolCanonical::Subagent && !is_open(call.status())
        });
        if over {
            self.break_run(&Some(native.to_owned()), out);
        }
    }

    /// A frame that only continues the output, the bulk of a command's
    /// frames, goes out as it came. Returns whether it was one.
    fn append_output(
        &mut self,
        native: &str,
        frame: &CallFrame<'_>,
        out: &mut Vec<AgentEvent>,
    ) -> bool {
        let Some(more) = frame.raw_output.filter(|_| frame.append) else {
            return false;
        };
        let more_said = frame.title.is_some()
            || frame.status.is_some()
            || frame.content.is_some()
            || frame.raw_input.is_some()
            || frame.locations.is_some()
            || frame.meta.is_some()
            || frame.images.is_some();
        if more_said {
            return false;
        }
        let Some(call) = self
            .calls
            .get_mut(native)
            .filter(|call| call.lifecycle.is_none())
        else {
            return false;
        };
        let (Some(sofar), Some(shown)) = (call.raw_output.as_mut(), call.shown.as_mut()) else {
            return false;
        };
        let ItemBody::ToolCall(body) = &mut shown.body else {
            return false;
        };
        let Some(output) = body.output.as_mut() else {
            return false;
        };
        if !more.is_empty() {
            sofar.push_str(more);
            output.push_str(more);
            out.push(AgentEvent::ItemAppendOutput {
                item_id: shown.id.clone(),
                text: more.to_owned(),
                replace: false,
            });
        }
        true
    }

    /// While an MCP server's sign-in tool runs, a new title and nothing else is
    /// what the user has to do (Kimi: the link to open, then "Authorized"). It
    /// is a notice under the call, up while the call runs; the call keeps its
    /// name. Returns whether the frame was one.
    fn show_sign_in(
        &mut self,
        native: &str,
        frame: &CallFrame<'_>,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) -> bool {
        let more_said = frame.opening
            || frame.kind.is_some()
            || frame.status.is_some()
            || frame.content.is_some()
            || frame.raw_input.is_some()
            || frame.raw_output.is_some()
            || frame.locations.is_some()
            || frame.meta.is_some()
            || frame.images.is_some();
        let said = frame
            .title
            .filter(|title| !more_said && !names::is_mcp_sign_in(title));
        let (Some(said), Some(call)) = (said, self.calls.get_mut(native)) else {
            return false;
        };
        if !call.title.as_deref().is_some_and(names::is_mcp_sign_in) {
            return false;
        }
        if let Some(text) = some_text(said).filter(|_| is_open(call.status())) {
            call.sign_in = true;
            out.push(AgentEvent::ItemUpsert {
                item: Item {
                    id: sign_in_id(&call.item_id),
                    turn_id: call.turn_id.clone(),
                    parent_id: Some(call.item_id.clone()),
                    status: ItemStatus::Completed,
                    at: Some(now),
                    body: ItemBody::Notice {
                        severity: NoticeSeverity::Info,
                        text,
                        detail: None,
                        code: None,
                        params: BTreeMap::new(),
                    },
                },
            });
        }
        true
    }

    /// The sub-agent launch `call` ran under, and its item.
    fn parent_of<'a>(&'a self, native: &str, call: &'a Call) -> Option<(&'a str, &'a ItemId)> {
        let parent = names::parent_call(call.meta.as_ref()).filter(|parent| *parent != native)?;
        if let Some(launch) = self.calls.get(parent) {
            return (launch.canonical == ToolCanonical::Subagent)
                .then_some((parent, &launch.item_id));
        }
        let launch = self.past_calls.get(parent)?;
        launch.launch.then_some((parent, &launch.item_id))
    }

    /// The call `native` was answered with `approval`: the call as it shows,
    /// with that on it; one that doesn't show yet will have it from the start.
    /// Between turns no call begins, so none is waited for.
    pub(super) fn approved(
        &mut self,
        native: &str,
        approval: ToolApproval,
        out: &mut Vec<AgentEvent>,
    ) {
        let shown = self.calls.get(native).and_then(|call| call.shown.clone());
        match shown {
            Some(item) => out.push(AgentEvent::ItemUpsert {
                item: with_approval(item, Some(approval)),
            }),
            None if self.turn.is_none() => self.tell_approval(approval, out),
            None => {
                self.approvals.insert(native.to_owned(), approval);
            }
        }
    }

    /// Send what changed about the call since it was last sent.
    fn show_call(&mut self, native: &str, out: &mut Vec<AgentEvent>) {
        let Some(item) = self.calls.get(native).map(|call| self.call_item(native, call)) else {
            return;
        };
        let Some(call) = self.calls.get_mut(native) else {
            return;
        };
        if let ItemBody::ToolCall(body) = &item.body {
            call.canonical = body.canonical;
        }
        match call.shown.as_ref() {
            Some(shown) => changes(shown, &item, out),
            None => out.push(AgentEvent::ItemUpsert {
                item: with_approval(item.clone(), self.approvals.remove(native)),
            }),
        }
        call.shown = Some(item);
        self.show_subagent(native, out);
    }

    fn call_item(&self, native: &str, call: &Call) -> Item {
        let status = call.status();
        let meta = call.meta.as_ref();
        let body = if names::is_compaction(meta) {
            compaction(call)
        } else {
            let name = names::tool_name(&names::Signals {
                kind: self.kind,
                title: call.title.as_deref(),
                acp_kind: call.kind.as_deref(),
                input: call.input.as_ref(),
                input_text: &call.input_text,
                meta,
            });
            // Input that never became JSON is the input all the same once the
            // call is done.
            let (input, input_streaming) = if call.input_text.is_empty() {
                (call.input.clone(), None)
            } else if is_open(status) {
                (call.input.clone(), Some(call.input_text.clone()))
            } else {
                (Some(Value::String(call.input_text.clone())), None)
            };
            let canonical = canonical_tool(self.kind, &name, input.as_ref());
            let output = call.output().cloned();
            let exit_code = names::exit_code(meta).or_else(|| {
                (canonical == ToolCanonical::Shell && !is_open(status))
                    .then(|| envelope_exit_code(output.as_deref()?))
                    .flatten()
            });
            ItemBody::ToolCall(Box::new(ToolCall {
                name,
                canonical,
                title: call.title.clone(),
                kind: call.kind.as_deref().and_then(tool_kind),
                input,
                input_streaming,
                output,
                images: call.images.clone(),
                exit_code,
                // A diff reaches the call as its input (`old_string` /
                // `new_string`, `content`, `changes`), as in history.
                changes: Vec::new(),
                terminal_ref: None,
                locations: call.locations.clone(),
                approval: None,
                subagent_ref: (canonical == ToolCanonical::Subagent
                    && call.child_session.is_some())
                .then(|| subagent_id(&call.item_id)),
                extra: Some(extra(meta, native)),
            }))
        };
        Item {
            id: call.item_id.clone(),
            turn_id: call.turn_id.clone(),
            parent_id: self.parent_of(native, call).map(|(_, id)| id.clone()),
            status,
            at: Some(call.at),
            body,
        }
    }

    /// The session of its own a sub-agent runs in.
    fn show_subagent(&mut self, native: &str, out: &mut Vec<AgentEvent>) {
        let Some(call) = self
            .calls
            .get_mut(native)
            .filter(|call| call.canonical == ToolCanonical::Subagent)
        else {
            return;
        };
        let Some(child) = call.child_session.clone() else {
            return;
        };
        // A launch can settle while its child runs on.
        let status = call.task.unwrap_or_else(|| call.status());
        let item = Item {
            id: subagent_id(&call.item_id),
            turn_id: call.turn_id.clone(),
            parent_id: None,
            status,
            at: Some(call.at),
            body: ItemBody::Subagent {
                child_session_id: Some(child),
                title: call.input_field("description"),
                agent: call
                    .input_field("subagent_type")
                    .or_else(|| call.input_field("agent_type")),
                duration_ms: None,
                progress: call.progress.clone().filter(|_| is_open(status)),
            },
        };
        if call.subagent.as_ref() != Some(&item) {
            out.push(AgentEvent::ItemUpsert { item: item.clone() });
            call.subagent = Some(item);
        }
    }

    // --- The turn's end ---------------------------------------------------

    /// The turn is over: the reducer settles its open calls, so what is kept
    /// of them follows. A sub-agent outlives the turn only as background
    /// work.
    pub(super) fn settle_calls(
        &mut self,
        turn: &TurnId,
        cancelled: bool,
        out: &mut Vec<AgentEvent>,
    ) {
        let mut subagents = Vec::new();
        let mut sign_ins = Vec::new();
        for (native, call) in &mut self.calls {
            if call.past || call.turn_id.as_ref() != Some(turn) {
                continue;
            }
            call.past = true;
            if !is_open(call.reported) {
                continue;
            }
            let left = if cancelled {
                ItemStatus::Cancelled
            } else {
                ItemStatus::Completed
            };
            call.left = Some(left);
            if let Some(shown) = call.shown.as_mut() {
                shown.status = left;
            }
            if call.subagent.is_some() {
                subagents.push(native.clone());
            }
            if call.sign_in {
                sign_ins.push(native.clone());
            }
        }
        sign_ins.sort_unstable();
        for native in sign_ins {
            if let Some(call) = self.calls.get_mut(&native) {
                call.end_sign_in(out);
            }
        }
        subagents.sort_unstable();
        for native in subagents {
            self.show_subagent(&native, out);
        }
    }

    /// A new turn begins: of the earlier calls only those whose background
    /// work still runs stay as they are, until it ends
    /// ([`Self::retire_kept`]).
    pub(super) fn retire_calls(&mut self) {
        let mut over: Vec<(DateTime<Utc>, String)> = self
            .calls
            .iter()
            .filter(|(_, call)| !call.task.is_some_and(is_open))
            .map(|(native, call)| (call.at, native.clone()))
            .collect();
        over.sort_unstable();
        for (_, native) in over {
            self.retire_call(&native);
        }
        for call in self.calls.values_mut() {
            call.kept = true;
        }
    }

    /// The call of an earlier turn is over once its background work is.
    fn retire_kept(&mut self, native: &str) {
        let over = self
            .calls
            .get(native)
            .is_some_and(|call| call.kept && !call.task.is_some_and(is_open));
        if over {
            self.retire_call(native);
        }
    }

    fn retire_call(&mut self, native: &str) {
        if let Some(call) = self.calls.remove(native) {
            self.past_calls.insert(native.to_owned(), call.into_past());
        }
    }

    /// The connection goes to another session. Nothing settles here any more
    /// what this one had running, and its ids mean other things in the next.
    pub(super) fn leave_session(&mut self, out: &mut Vec<AgentEvent>) {
        self.stop_tasks(out);
        self.past_tasks = Recent::new();
        self.past_calls = Recent::new();
        let turn = self.turn_id();
        self.calls.retain(|_, call| call.turn_id == turn);
    }

    // --- Background work --------------------------------------------------

    pub(super) fn async_task(
        &mut self,
        delta: &AsyncTaskDelta,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        let record = match self
            .tasks
            .get(&delta.task_id)
            .and_then(|task| task.record.clone())
        {
            Some(mut record) => {
                delta.apply_to(&mut record);
                record
            }
            None if delta.spawned => delta.to_record(),
            None => {
                // One that ended can still be said to have ended otherwise;
                // of one not announced nothing says what it is.
                let status = delta.state.as_deref().map(task_status);
                if let Some(status) = status.filter(|status| !is_open(*status)) {
                    self.correct_task(&delta.task_id, status, out);
                }
                return;
            }
        };
        let status = task_status(&record.state);
        let text = |value: &Option<String>| value.as_deref().and_then(some_text);
        let call = text(&record.tool_call_id);
        let body = ItemBody::BackgroundTask {
            task_id: record.task_id.clone(),
            kind: async_task_kind(&record.task_type),
            name: record.name.clone(),
            description: some_text(&record.description),
            can_stop: record.can_stop,
            summary: text(&record.summary),
            output_path: text(&record.output_file_path),
            tool_call: self.known_call(call.as_deref()),
            phase: text(&record.phase),
            current_agent: text(&record.current_agent),
            last_tool: text(&record.last_tool_name),
        };
        self.show_task(&delta.task_id, call, Some(record), status, body, now, out);
    }

    /// What the agent (or the watcher of its store) counts as still running,
    /// and what of it finished.
    pub(super) fn background_tasks(
        &mut self,
        outstanding: u32,
        tasks: &[BackgroundOutstandingTask],
        settled: &[BackgroundSettledInfo],
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        for task in tasks {
            // A finished task stays listed until the agent has read its end.
            if self.tasks.contains_key(&task.task_id) || self.past_tasks.contains(&task.task_id) {
                continue;
            }
            let description = task.description.as_deref().and_then(some_text);
            let call = task.tool_use_id.clone();
            let body = ItemBody::BackgroundTask {
                task_id: task.task_id.clone(),
                kind: match task.kind {
                    OutstandingKind::Shell => BackgroundTaskKind::Shell,
                    OutstandingKind::Agent => BackgroundTaskKind::Agent,
                },
                name: description.unwrap_or_else(|| task.task_id.clone()),
                description: None,
                can_stop: false,
                summary: None,
                output_path: None,
                tool_call: self.known_call(call.as_deref()),
                phase: None,
                current_agent: None,
                last_tool: None,
            };
            let at = DateTime::from_timestamp_millis(task.started_at_ms).unwrap_or(now);
            self.show_task(
                &task.task_id,
                call,
                None,
                ItemStatus::InProgress,
                body,
                at,
                out,
            );
        }
        for end in settled {
            self.task_settled(end, out);
        }
        // Listed before and gone now, with no word of how it ended.
        if outstanding as usize == tasks.len() {
            let mut gone: Vec<String> = self
                .tasks
                .iter()
                .filter(|(id, task)| {
                    task.record.is_none()
                        && !tasks.iter().any(|still| still.task_id == **id)
                })
                .map(|(id, _)| id.clone())
                .collect();
            gone.sort_unstable();
            for id in gone {
                self.close_task(&id, ItemStatus::Completed, None, out);
            }
        }
    }

    fn task_settled(&mut self, end: &BackgroundSettledInfo, out: &mut Vec<AgentEvent>) {
        let status = match end.status.as_str() {
            "failed" | "error" => ItemStatus::Failed,
            "killed" | "stopped" | "cancelled" | "canceled" => ItemStatus::Cancelled,
            _ => ItemStatus::Completed,
        };
        // An interim report is not the end.
        if !end.interim {
            self.close_task(&end.task_id, status, end.summary.as_deref(), out);
        }
        let Some(native) = end.tool_use_id.as_deref() else {
            return;
        };
        // The launch's card reads the report off its output, in the form the
        // history parsers write it.
        let mut payload = serde_json::json!({
            "task_id": end.task_id,
            "status": end.status,
            "summary": end.summary,
            "result": end.result,
        });
        if end.interim {
            payload["interim"] = Value::Bool(true);
        }
        let report = format!("{BACKGROUND_TASK_MARKER}{payload}");
        if let Some(call) = self.calls.get_mut(native) {
            if call.canonical != ToolCanonical::Subagent {
                return;
            }
            if !end.interim {
                call.task = Some(status);
            }
            call.lifecycle = Some(report);
            self.show_call(native, out);
            self.retire_kept(native);
        } else if let Some(past) = self.past_calls.get_mut(native).filter(|call| call.launch) {
            past.settled = true;
            past.show_output(&report, true, out);
            if !end.interim {
                past.end_subagent(status, out);
            }
        }
    }

    /// The session or the connection is gone, and its running tasks with it.
    pub(super) fn stop_tasks(&mut self, out: &mut Vec<AgentEvent>) {
        let mut open: Vec<String> = self.tasks.keys().cloned().collect();
        open.sort_unstable();
        for id in open {
            self.close_task(&id, ItemStatus::Cancelled, None, out);
        }
    }

    /// A background sub-agent's tick: which session it runs in, and how far
    /// it is.
    pub(super) fn background_progress(
        &mut self,
        native: &str,
        meta: &Value,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(call) = self.calls.get_mut(native) else {
            return;
        };
        call.take_child(meta);
        self.show_call(native, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn show_task(
        &mut self,
        task_id: &str,
        call: Option<String>,
        record: Option<AsyncTaskRecord>,
        status: ItemStatus,
        body: ItemBody,
        at: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        let last = self.tasks.remove(task_id).map(|task| task.item);
        let past = self.past_tasks.remove(task_id);
        let (id, turn_id, at) = match (&last, past) {
            (Some(item), _) => (item.id.clone(), item.turn_id.clone(), item.at),
            (None, Some(past)) => (past.item_id, past.turn_id, past.at),
            (None, None) => (self.new_task_id(task_id), self.turn_id(), Some(at)),
        };
        let item = Item {
            id,
            turn_id,
            parent_id: self.known_call(call.as_deref()),
            status,
            at,
            body,
        };
        if last.as_ref() != Some(&item) {
            out.push(AgentEvent::ItemUpsert { item: item.clone() });
        }
        if let Some(native) = call.as_deref() {
            self.call_task(native, status, out);
        }
        let task = Task { record, call, item };
        if is_open(status) {
            self.tasks.insert(task_id.to_owned(), task);
        } else {
            self.retire_task(task_id, task);
        }
    }

    fn new_task_id(&mut self, task_id: &str) -> ItemId {
        let id = self.id(&format!("task:{task_id}"));
        if !self.past_tasks.forgot() {
            return id;
        }
        // It may be the id of one that was let go.
        self.ordinal += 1;
        ItemId::new(format!("{id}@{}", self.ordinal))
    }

    fn retire_task(&mut self, task_id: &str, task: Task) {
        self.past_tasks.insert(
            task_id.to_owned(),
            PastTask {
                item_id: task.item.id,
                turn_id: task.item.turn_id,
                at: task.item.at,
                status: task.item.status,
                call: task.call,
            },
        );
    }

    /// The task ended as `status`.
    fn close_task(
        &mut self,
        task_id: &str,
        status: ItemStatus,
        summary: Option<&str>,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(mut task) = self.tasks.remove(task_id) else {
            self.correct_task(task_id, status, out);
            return;
        };
        task.item.status = status;
        let mut said = false;
        if let ItemBody::BackgroundTask { summary: kept, .. } = &mut task.item.body {
            let summary = summary.and_then(some_text);
            if summary.is_some() && *kept != summary {
                *kept = summary;
                said = true;
            }
        }
        if said {
            out.push(AgentEvent::ItemUpsert {
                item: task.item.clone(),
            });
        } else {
            close(&task.item.id, status, out);
        }
        if let Some(native) = task.call.as_deref() {
            self.call_task(native, status, out);
        }
        self.retire_task(task_id, task);
    }

    /// Another word on how a task that is over ended.
    fn correct_task(&mut self, task_id: &str, status: ItemStatus, out: &mut Vec<AgentEvent>) {
        let Some(past) = self.past_tasks.get_mut(task_id) else {
            return;
        };
        if past.status == status {
            return;
        }
        past.status = status;
        close(&past.item_id, status, out);
        if let Some(native) = past.call.clone() {
            self.call_task(&native, status, out);
        }
    }

    /// The work the call started in the background is `status`.
    fn call_task(&mut self, native: &str, status: ItemStatus, out: &mut Vec<AgentEvent>) {
        if let Some(call) = self.calls.get_mut(native) {
            call.task = Some(status);
            self.show_subagent(native, out);
            self.retire_kept(native);
        } else if let Some(past) = self.past_calls.get_mut(native) {
            past.end_subagent(status, out);
        }
    }

    pub(super) fn known_call(&self, native: Option<&str>) -> Option<ItemId> {
        let native = native?;
        match self.calls.get(native) {
            Some(call) => Some(call.item_id.clone()),
            None => Some(self.past_calls.get(native)?.item_id.clone()),
        }
    }

    /// Turns the agent ran by itself, read off its own store because no frame
    /// carried them: history's items for them, in place after what is shown.
    pub(super) fn background_turns(&self, turns: &[MessageTurn], out: &mut Vec<AgentEvent>) {
        if turns.is_empty() {
            return;
        }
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
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: turn.completed_at,
                agent_message_id: None,
            })
            .collect();
        let events = events_from_messages(
            self.kind,
            &self.segment,
            &self.session,
            &messages,
            &NativeIds { kind: self.kind },
            &NoHooks,
        );
        for event in events {
            // Its turn ids are positions in a history this is not.
            if let AgentEvent::ItemUpsert { mut item } = event {
                item.turn_id = None;
                out.push(AgentEvent::ItemUpsert { item });
            }
        }
    }

    // --- Delegations ------------------------------------------------------

    /// `body` is the delegation the call `native` made.
    pub(super) fn delegation_started(
        &mut self,
        native: &str,
        body: ItemBody,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        let item = Item {
            id: ItemId::new(format!("{}:delegation", self.tool_call_item_id(native))),
            turn_id: self.turn_id(),
            parent_id: self.known_call(Some(native)),
            status: ItemStatus::InProgress,
            at: Some(now),
            body,
        };
        out.push(AgentEvent::ItemUpsert { item: item.clone() });
        self.delegations.insert(native.to_owned(), item);
    }

    pub(super) fn delegation_completed(
        &mut self,
        native: &str,
        result: &DelegationResultSummary,
        out: &mut Vec<AgentEvent>,
    ) {
        // A completion names no task: without its start there is no item.
        let Some(item) = self.delegations.remove(native) else {
            return;
        };
        close(&item.id, super::delegation_status(result), out);
    }
}

/// `item` with `approval`, when it is a call. Not what is kept as shown: an
/// upsert without an approval leaves the one there is.
fn with_approval(mut item: Item, approval: Option<ToolApproval>) -> Item {
    if let (Some(approval), ItemBody::ToolCall(call)) = (approval, &mut item.body) {
        call.approval = Some(approval);
    }
    item
}

fn is_open(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
}

/// The status words of an `AcpEvent`: ACP's, and the lower-cased variant names
/// the connection writes (`inprogress`).
fn call_status(status: &str) -> Option<ItemStatus> {
    Some(match status {
        "pending" => ItemStatus::Pending,
        "in_progress" | "inprogress" | "running" => ItemStatus::InProgress,
        "completed" => ItemStatus::Completed,
        "failed" => ItemStatus::Failed,
        "cancelled" | "canceled" => ItemStatus::Cancelled,
        _ => return None,
    })
}

/// The state words of an announced task.
fn task_status(state: &str) -> ItemStatus {
    match state {
        "completed" => ItemStatus::Completed,
        "failed" => ItemStatus::Failed,
        "stopped" => ItemStatus::Cancelled,
        _ => ItemStatus::InProgress,
    }
}

/// The events that turn the call `shown` into `item`.
fn changes(shown: &Item, item: &Item, out: &mut Vec<AgentEvent>) {
    if shown == item {
        return;
    }
    let (ItemBody::ToolCall(before), ItemBody::ToolCall(after)) = (&shown.body, &item.body) else {
        out.push(AgentEvent::ItemUpsert { item: item.clone() });
        return;
    };
    // A close says one thing, how it ended.
    let closed = shown.status != item.status;
    let same_rest = shown.parent_id == item.parent_id
        && !(closed && is_open(item.status))
        && ToolCall {
            output: None,
            ..(**before).clone()
        } == ToolCall {
            output: None,
            ..(**after).clone()
        };
    let output = match (same_rest, &before.output, &after.output) {
        (true, before, after) if before == after => None,
        (true, before, Some(after)) => Some((before.as_deref().unwrap_or_default(), after)),
        _ => {
            out.push(AgentEvent::ItemUpsert { item: item.clone() });
            return;
        }
    };
    if let Some((before, after)) = output {
        let more = after.strip_prefix(before).filter(|_| !before.is_empty());
        out.push(AgentEvent::ItemAppendOutput {
            item_id: item.id.clone(),
            text: more.unwrap_or(after).to_owned(),
            replace: more.is_none(),
        });
    }
    if closed {
        close(&item.id, item.status, out);
    }
}

/// A compaction is no tool call; the UI knows it by its frame. Over the cap
/// the payload goes, as the contract says.
fn compaction(call: &Call) -> ItemBody {
    let mut payload = Map::new();
    if let Some(input) = &call.input {
        payload.insert("input".to_owned(), input.clone());
    }
    if let Some(meta) = &call.meta {
        payload.insert("meta".to_owned(), meta.clone());
    }
    if let Some(output) = call.output() {
        payload.insert("output".to_owned(), Value::String(output.clone()));
    }
    let payload = Value::Object(payload);
    let truncated = payload.to_string().len() > UNMODELLED_PAYLOAD_CAP;
    ItemBody::Unmodelled {
        frame: COMPACTION_FRAME.to_owned(),
        payload: (!truncated).then_some(payload),
        truncated,
    }
}

/// The sign-in notice of the call shown as `call`.
fn sign_in_id(call: &ItemId) -> ItemId {
    ItemId::new(format!("{call}:sign-in"))
}

fn subagent_id(call: &ItemId) -> ItemId {
    ItemId::new(format!("{call}:subagent"))
}

/// The call's `extra`, as history writes it: its meta and its native id.
fn extra(meta: Option<&Value>, native: &str) -> Value {
    let mut extra = match meta {
        Some(Value::Object(meta)) => meta.clone(),
        _ => Map::new(),
    };
    // The `subagent` item has it: a tick doesn't send the whole call again.
    extra.remove(names::SUBAGENT_PROGRESS_META_KEY);
    extra.insert(
        NATIVE_CALL_ID_KEY.to_owned(),
        Value::String(native.to_owned()),
    );
    Value::Object(extra)
}

/// A tool's arguments; a bare number or string can be a piece of them.
fn parse_input(text: &str) -> Option<Value> {
    serde_json::from_str(text)
        .ok()
        .filter(|input: &Value| input.is_object() || input.is_array())
}

/// The exit code in a command's result object (`{"output", "exit_code"}`).
fn envelope_exit_code(output: &str) -> Option<i32> {
    if !output.trim_start().starts_with('{') {
        return None;
    }
    let envelope: Value = serde_json::from_str(output).ok()?;
    i32::try_from(envelope.get("exit_code")?.as_i64()?).ok()
}

/// ACP's `[{path, line}]`.
fn locations_of(locations: &Value) -> Vec<Location> {
    locations
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|location| {
            Some(Location {
                path: some_text(location.get("path")?.as_str()?)?,
                line: location
                    .get("line")
                    .and_then(Value::as_u64)
                    .and_then(|line| u32::try_from(line).ok()),
            })
        })
        .collect()
}

fn image_of(image: &ToolCallImageInfo) -> Image {
    Image {
        mime_type: image.mime_type.clone(),
        data: some_text(&image.data),
        uri: image.uri.clone(),
    }
}
