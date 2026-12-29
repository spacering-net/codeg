//! opencode driver: `items`. A session's events as the items, requests and
//! background work of its conversation.
//!
//! [`Projector`] keeps the parts of every open message as OpenCode stores them,
//! applies the events to them as OpenCode does ([`message`]), and makes its items
//! with the functions history makes them with. So a live item has the id and
//! the body the same row gives in history
//! ([`codeg_history::item_ids::opencode`]): from its first event on, since
//! each names its message, and a prompt's row has the id Codeg gave it.
//!
//! What it makes nothing of, the driver reads for itself: titles, options,
//! commands, context usage, retries, the goal, a staged rewind, and where turns
//! start and end.
//!
//! # How the driver uses it
//!
//! For each event the driver:
//!
//! 1. looks at it first. Its turn may start here ([`Projector::set_turn`]), and
//!    a message in it may be the driver's own ([`Projector::claim`]);
//! 2. calls [`Projector::apply`];
//! 3. delivers every [`Out`], in order;
//! 4. only then ends the turn, if the event did.
//!
//! None of it waits for anything, so it runs under the session's lock; the
//! `Out`s are delivered after that is released.
//!
//! No event has what a running command writes. While there are
//! [`Projector::running_shells`], the driver asks for it now and then
//! ([`OpenCodeApi::shell_output`]) and passes it on
//! ([`Projector::shell_output`]).
//!
//! After each event, and once it has caught up, it also reads all messages of
//! the [`Projector::unread_sub_agents`], if there are any, and passes them on
//! ([`Projector::sub_agent_messages`]); when that fails, with a later event.
//!
//! # Sub-agents
//!
//! The events of sub-agents' sessions go through the same projector, which
//! knows them by their `session.created`, the call that launched them, or their
//! job; so do those of sessions it doesn't know, and it makes nothing of them but
//! declines what they ask: another conversation's automation may run in this
//! server, and would wait for good.
//! A sub-agent's calls are shown under the call that launched it, as history has
//! them; what it says is in its own session, which the launch's `subagent` item
//! names. Its requests belong to the call that asks, and outlive the turn that
//! launched it. A sub-agent of a sub-agent isn't shown, but its requests are, on
//! the outermost launch.
//!
//! The item of a sub-agent's call goes by its place among all that the sub-agent
//! made. One that was at work before this connection heard of it, and is
//! continued, made some that no event told of: its calls are shown once its
//! messages were read.
//!
//! [`OpenCodeApi::shell_output`]: super::client::OpenCodeApi::shell_output

mod message;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use codeg_history::item_ids::opencode::{
    history_id, job_item_id, row_refs, HistoryRef, StoredRow,
};
use codeg_history::models::AgentToolCall;
use codeg_history::parsers::opencode::{v2_child_call, v2_row_items, V2RowNotes};
use codeg_protocol::agent::{
    AgentEvent, CancelCause, CredentialBinding, Item, ItemBody, ItemId, ItemStatus, Request,
    RequestAnswer, RequestId, TextChannel, TurnId, UserMessageSource,
};
use serde::Deserialize;
use serde_json::{json, Value};

use self::message::{Call, Change, Message, Prose};
use super::background::{ended_as, is_same_run, Background, JobCx};
use super::client::ApiError;
use super::events::Standing;
use super::limits::{classify, FailureCx};
use super::requests::{
    title_of, unattended_form, unattended_permission, NotTaken, Reply, RequestCx, Requests,
};
use super::types::{
    row_id_of, Event, EventBody, FormInfo, InboxItem, InboxKind, JobInfo, JobKind, JobStatus,
    LocationRef, Millis, ModelRef, PermissionRequest, SessionError, SessionMessage, ShellOutput,
    StepStarted, ToolInputStarted, GLOBAL_SESSION,
};

/// What the driver has to do for an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// Publish it.
    Event(AgentEvent),
    /// Open it at the broker, whose answer comes back through
    /// [`Projector::answer`].
    Open(Request),
    /// Withdraw it at the broker.
    Withdraw {
        request_id: RequestId,
        cause: CancelCause,
    },
    /// Send it to OpenCode ([`Reply::send`]). One that [`Projector::answer`]
    /// made is `respond`'s to wait for, and to tell [`Projector::undelivered`]
    /// of when it fails. Any other answers what Codeg can't ask the user, and
    /// nobody waits for it.
    Reply(Reply),
    /// Codeg couldn't ask the user what OpenCode calls `name`, and the
    /// [`Self::Reply`] next to this declines it: say so in the conversation.
    Declined { name: String },
    /// The first time `session`, which isn't shown here, asked for something,
    /// `what`. The [`Self::Reply`] next to this declines it: say so in the
    /// conversation.
    Unattended { session: String, what: String },
}

/// What a [`Projector`] is for.
#[derive(Debug, Clone)]
pub struct ProjectorCx {
    /// The transcript segment its items are keyed under.
    pub segment: String,
    /// The conversation's own session.
    pub session: String,
    /// The folder it works in.
    pub directory: PathBuf,
    /// What a usage limit in it is a limit of.
    pub binding: CredentialBinding,
}

/// A user message the driver sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub op_id: String,
    /// [`UserMessageSource::Prompt`] or [`UserMessageSource::Steer`].
    pub source: UserMessageSource,
}

/// Turns the events of one connection's session into items (module docs).
pub struct Projector {
    cx: ProjectorCx,
    turn_id: Option<TurnId>,
    /// By message id, until its message is delivered.
    claims: HashMap<String, Claim>,
    requests: Requests,
    background: Background,
    /// What waits in the inbox, by the id of the message it becomes.
    inbox: HashMap<String, InboxItem>,
    /// Every message there was, in order. One that isn't open any more is
    /// done: what is told of it again changes nothing.
    seen: Vec<String>,
    /// The assistant messages that are being written.
    messages: Vec<Message>,
    /// The messages that are one item and go on, with their turns: a
    /// compaction, commands the user ran.
    rows: Vec<(SessionMessage, Option<TurnId>)>,
    /// The calls of open messages, and those whose work isn't over.
    calls: Vec<Call>,
    /// The sub-agents' sessions, each with how its work ended.
    children: HashMap<String, Option<ItemStatus>>,
    /// Those of them that may have made calls nobody told of. The calls they
    /// make are kept until they have their places.
    uncounted: HashSet<String>,
    /// The sessions that aren't shown here and asked for something.
    strangers: HashSet<String>,
    /// The places of the sub-agents' calls among all that their sub-agent made
    /// ([`V2RowNotes::child_calls`]), by message id and call id. A call keeps its
    /// place, however often it is told of or read.
    places: HashMap<(String, String), usize>,
    notes: V2RowNotes,
    /// The items that are open, the oldest first.
    open: Vec<ItemId>,
}

impl Projector {
    /// For a session that opens or is resumed. A fork is another session: it
    /// gets a projector of its own, once the old one was [settled](Self::settle).
    pub fn new(cx: ProjectorCx) -> Self {
        Self {
            cx,
            turn_id: None,
            claims: HashMap::new(),
            requests: Requests::default(),
            background: Background::default(),
            inbox: HashMap::new(),
            seen: Vec::new(),
            messages: Vec::new(),
            rows: Vec::new(),
            calls: Vec::new(),
            children: HashMap::new(),
            uncounted: HashSet::new(),
            strangers: HashSet::new(),
            places: HashMap::new(),
            notes: V2RowNotes::default(),
            open: Vec::new(),
        }
    }

    pub fn cx(&self) -> &ProjectorCx {
        &self.cx
    }

    /// What comes now belongs to the turn `turn_id`, or to none.
    pub fn set_turn(&mut self, turn_id: Option<TurnId>) {
        self.turn_id = turn_id;
    }

    /// The message `message_id` is the driver's own. Any time before its
    /// `session.inbox.delivered` is applied: when it is sent, or, for what a
    /// command sends, when it is enqueued. A user message nobody claimed is
    /// shown as another client's.
    pub fn claim(&mut self, message_id: &str, claim: Claim) {
        self.claims.insert(message_id.to_owned(), claim);
    }

    /// What to do for `event`: one of the stream, or one the driver made
    /// ([`Event::told`]). After a break it may be one whose outcome
    /// [`Self::caught_up`] has shown already: applying it again changes nothing.
    pub fn apply(&mut self, event: &Event) -> Vec<Out> {
        let mut outs = Vec::new();
        match &event.body {
            EventBody::PermissionReplied(replied) => {
                outs.extend(self.requests.settled(&replied.request_id));
            }
            EventBody::FormReplied(form) | EventBody::FormCancelled(form) => {
                outs.extend(self.requests.settled(&form.id));
            }
            EventBody::FormCreated(created) => {
                let folder = self.cx.directory.to_string_lossy();
                let at = event.location.clone();
                let at = at.unwrap_or_else(|| LocationRef::new(folder));
                let form = &created.form;
                if self.shows_forms_of(&form.session_id) {
                    self.ask_form(&at, form, &mut outs);
                } else {
                    let reply = unattended_form(&at, form);
                    self.decline(&form.session_id, form.title.clone(), reply, &mut outs);
                }
            }
            EventBody::PermissionAsked(asked) if !self.follows(&asked.session_id) => {
                let reply = unattended_permission(asked);
                self.decline(&asked.session_id, title_of(asked), reply, &mut outs);
            }
            EventBody::PermissionAsked(asked) => self.ask_permission(asked, &mut outs),
            EventBody::ShellCreated(created) => self.background.shell(&created.info),
            EventBody::ShellExited(exited) => self.background.shell_exited(&exited.id),
            EventBody::Created(created) => {
                let parent = created.parent_id.as_deref();
                if let Some(parent) = parent.filter(|parent| self.follows(parent)) {
                    let child = event.session.as_deref().unwrap_or_default();
                    self.learn(child, parent);
                    // All it does is still to come, unless it was read back.
                    if !self.calls.iter().any(|call| call.session == child) {
                        self.uncounted.remove(child);
                    }
                }
            }
            _ => match event.session.as_deref() {
                Some(session) if self.follows(session) => self.follow(session, event, &mut outs),
                _ => {}
            },
        }
        outs
    }

    /// How things stand after the session opened, or after a break in the
    /// stream: learns of the sub-agents that were started meanwhile, however
    /// deep, brings the items up to the messages it has, opens the requests
    /// that aren't open and withdraws those that aren't there any more, brings
    /// the background work up to date ([`Background`] says when a job that is
    /// missing is over), learns what waits in the inbox, and closes what was
    /// still open of a session that is idle.
    pub fn caught_up(&mut self, standing: &Standing) -> Vec<Out> {
        let mut outs = Vec::new();
        self.broke();
        for waiting in &standing.inbox {
            self.inbox.insert(waiting.id.clone(), waiting.item.clone());
        }

        for job in standing.jobs.iter().flatten() {
            if let JobKind::Subagent {
                child_session_id, ..
            } = &job.kind
            {
                self.learn(child_session_id, &job.session_id);
            }
        }
        // The conversation's own first. Those of any session may name a
        // sub-agent it started.
        let mut unread: Vec<_> = standing.messages.iter().collect();
        unread.sort_by_key(|(session, _)| *session != self.cx.session);
        while let Some(at) = unread.iter().position(|(session, _)| self.follows(session)) {
            let (session, rows) = unread.remove(at);
            for row in rows {
                self.read_back(session, row, &mut outs);
            }
        }

        let permissions = standing.permissions.iter().map(|asked| asked.id.as_str());
        let forms = standing.forms.iter().map(|placed| placed.form.id.as_str());
        let waiting: Vec<&str> = permissions.chain(forms).collect();
        outs.extend(self.requests.still_waiting(&waiting));
        for asked in &standing.permissions {
            self.ask_permission(asked, &mut outs);
        }
        for placed in &standing.forms {
            self.ask_form(&placed.at, &placed.form, &mut outs);
        }

        let mut idle: Vec<String> = self.children.keys().cloned().collect();
        idle.sort_unstable();
        idle.push(self.cx.session.clone());
        // One that waits for a permission runs, though it did not yet when the
        // running ones were asked for.
        let asks = |session: &String| {
            let mut asked = standing.permissions.iter();
            asked.any(|asked| asked.session_id == *session)
        };
        idle.retain(|session| !standing.running.contains(session) && !asks(session));
        for session in &idle {
            // The same goes for a message that was begun since: its events are
            // still to come, all of them, and begin it anew.
            let begun = self.unfinished(session);
            self.seen.retain(|id| !begun.contains(id));
            self.stopped(session, None, &mut outs);
        }

        if let Some(jobs) = &standing.jobs {
            for job in jobs {
                self.job(job, &mut outs);
            }
            let over: Vec<JobInfo> = self
                .background
                .running()
                .filter(|known| !jobs.iter().any(|job| is_same_run(job, known)))
                .cloned()
                .collect();
            for mut job in over {
                job.status = JobStatus::Completed;
                self.job(&job, &mut outs);
            }
        }
        outs
    }

    /// The messages `rows` of the conversation, as they are stored after a break
    /// in the stream: those of one execution, in its turn
    /// ([`Self::set_turn`]). [`Self::caught_up`] comes after the last one, with
    /// all of them once more.
    pub fn missed(&mut self, rows: &[SessionMessage]) -> Vec<Out> {
        let mut outs = Vec::new();
        self.broke();
        let session = self.cx.session.clone();
        for row in rows {
            self.read_back(&session, row, &mut outs);
        }
        outs
    }

    /// The stream broke: what isn't done lacks what was missed.
    fn broke(&mut self) {
        for message in &mut self.messages {
            message.broke();
        }
        for call in &mut self.calls {
            call.broke();
        }
    }

    /// The broker's answer to the request `id`: an [`Out::Reply`], or an
    /// [`Out::Open`] of the next part of a form. One that doesn't fit, or that
    /// nobody waits for, is `respond`'s to fail with, once it did what comes with
    /// the error.
    pub fn answer(&mut self, id: &RequestId, answer: &RequestAnswer) -> Result<Vec<Out>, NotTaken> {
        self.requests.answer(id, answer)
    }

    /// The reply to the request `id` failed with `error`. A request that still
    /// waits, since OpenCode didn't take the answer or never got it, is opened
    /// again under another id: the broker withdraws the first.
    pub fn undelivered(&mut self, id: &RequestId, error: &ApiError) -> Vec<Out> {
        self.requests.undelivered(id, error)
    }

    /// The session says nothing more, closed or gone: whatever is still open
    /// ends as `status`, background work too, and every request is withdrawn.
    pub fn settle(&mut self, status: ItemStatus) -> Vec<Out> {
        let mut outs = self.requests.withdraw_all(CancelCause::SessionEnded);
        self.drop_compaction(&mut outs);
        for item_id in std::mem::take(&mut self.open) {
            outs.push(Out::Event(AgentEvent::ItemClose { item_id, status }));
        }
        self.messages.clear();
        self.rows.clear();
        self.calls.clear();
        self.background = Background::default();
        outs
    }

    /// The background work, for what is stopped and what is waited for.
    pub fn background(&self) -> &Background {
        &self.background
    }

    /// The shells of the commands that run in the foreground, each with the byte
    /// its output is to be read from ([module docs](self)).
    pub fn running_shells(&self) -> Vec<(String, u64)> {
        self.calls
            .iter()
            .filter(|call| call.session == self.cx.session && call.is_running())
            .filter_map(|call| Some((call.shell()?.to_owned(), call.cursor)))
            .collect()
    }

    /// The next page of what `shell` wrote.
    pub fn shell_output(&mut self, shell: &str, page: &ShellOutput) -> Vec<Out> {
        let mut calls = self.calls.iter_mut();
        let call = calls.find(|call| call.is_running() && call.shell() == Some(shell));
        let written = call.and_then(|call| call.wrote(&page.output, page.cursor));
        written.map(Out::Event).into_iter().collect()
    }

    /// The sub-agents whose messages are needed for the places of their calls
    /// ([module docs](self)).
    pub fn unread_sub_agents(&self) -> Vec<String> {
        let has_calls = |child: &&String| self.calls.iter().any(|call| call.session == **child);
        self.uncounted.iter().filter(has_calls).cloned().collect()
    }

    /// All messages of the sub-agent in `child`, the oldest first.
    pub fn sub_agent_messages(&mut self, child: &str, rows: &[SessionMessage]) -> Vec<Out> {
        let mut outs = Vec::new();
        if !self.uncounted.remove(child) {
            return outs;
        }
        // The calls are here from the first one on that is known, or that has one
        // here and is yet to begin anew.
        let known = rows.iter().position(|row| {
            let mut calls = self.calls.iter();
            self.seen.contains(&row.id) || calls.any(|call| call.message_id == row.id)
        });
        let earlier = &rows[..known.unwrap_or(rows.len())];
        let notes = earlier.iter().filter(|row| row.kind == "synthetic");
        let notices: Vec<String> = notes
            .filter_map(|row| self.notes.take_notice(&row.data))
            .collect();
        for row in earlier.iter().filter(|row| row.kind == "assistant") {
            let parts = row.data.get("content").and_then(Value::as_array);
            for part in parts.into_iter().flatten() {
                if let Some(call) = v2_child_call(part, &self.notes) {
                    let id = part.get("id").and_then(Value::as_str).unwrap_or_default();
                    self.count(child, &row.id, id, call);
                }
            }
        }
        for notice in &notices {
            self.notes.forget_notice(notice);
        }
        // They are done, and came before all that is known.
        let ids = earlier.iter().map(|row| row.id.clone());
        self.seen.splice(0..0, ids);

        for index in 0..self.calls.len() {
            if self.calls[index].session == child {
                self.show(index, &mut outs);
            }
        }
        // Those that only waited for that are done with.
        let messages = &self.messages;
        self.calls.retain(|call| {
            call.session != child
                || call.open_status().is_some()
                || !call.work.is_empty()
                || messages.iter().any(|open| open.id == call.message_id)
        });
        outs
    }

    // -- events ------------------------------------------------------------

    fn follows(&self, session: &str) -> bool {
        session == self.cx.session || self.children.contains_key(session)
    }

    /// The session `child` is a sub-agent's, which the followed one `parent`
    /// started. Only the conversation's own sub-agents are shown.
    fn learn(&mut self, child: &str, parent: &str) {
        if !self.children.contains_key(child) {
            self.children.insert(child.to_owned(), None);
            if parent == self.cx.session {
                self.uncounted.insert(child.to_owned());
            }
        }
    }

    /// Whether the message `id` is new.
    fn is_new(&mut self, id: &str) -> bool {
        // Most of what is told of again is recent.
        if self.seen.iter().rev().any(|seen| seen == id) {
            return false;
        }
        self.seen.push(id.to_owned());
        true
    }

    /// An event of the conversation's session, or of one of its sub-agents'.
    fn follow(&mut self, session: &str, event: &Event, outs: &mut Vec<Out>) {
        let at = event.created.unwrap_or_default();
        match &event.body {
            EventBody::InboxEnqueued(enqueued) => {
                self.inbox
                    .insert(enqueued.inbox_id.clone(), enqueued.item.clone());
            }
            EventBody::InboxCancelled(cancelled) => {
                self.inbox.remove(&cancelled.inbox_id);
                self.claims.remove(&cancelled.inbox_id);
            }
            EventBody::InboxDelivered(delivered) => {
                if let Some(item) = self.inbox.remove(&delivered.inbox_id) {
                    self.delivered(session, &delivered.inbox_id, item, at, outs);
                }
            }
            EventBody::Synthetic(note) => {
                let data = json!({
                    "text": note.text,
                    "description": note.description,
                    "metadata": note.metadata,
                    "time": { "created": at },
                });
                self.notice(&row_id_of(&event.id), &data, outs);
            }
            EventBody::StepStarted(step) => self.step_started(session, step, outs),
            EventBody::StepEnded(step) => self.finish(&step.message_id, outs),
            EventBody::StepFailed(step) => {
                self.fail(&step.message_id, &step.error, outs);
                self.finish(&step.message_id, outs);
            }
            EventBody::ToolInputStarted(started) => self.call_started(session, started, at, outs),
            EventBody::ToolInputDelta(delta) => {
                if let Some(index) = self.call(session, &delta.message_id, &delta.id) {
                    let event = self.calls[index].input_delta(&delta.delta);
                    outs.extend(event.map(Out::Event));
                }
            }
            EventBody::ToolInputEnded(ended) => {
                self.change(session, &ended.message_id, &ended.id, outs, |call| {
                    call.input_ended(&ended.text)
                });
            }
            EventBody::ToolCalled(called) => {
                self.change(session, &called.message_id, &called.id, outs, |call| {
                    call.called(&called.input, at)
                });
            }
            EventBody::ToolProgress(progress) => {
                self.change(session, &progress.message_id, &progress.id, outs, |call| {
                    call.progress(&progress.metadata)
                });
            }
            EventBody::ToolSuccess(success) => {
                self.change(session, &success.message_id, &success.id, outs, |call| {
                    call.succeeded(&success.content, success.metadata.as_ref(), at)
                });
            }
            EventBody::ToolFailed(failed) => {
                self.change(session, &failed.message_id, &failed.id, outs, |call| {
                    let content = failed.content.as_deref();
                    call.failed(&failed.error, content, failed.metadata.as_ref(), at)
                });
            }
            EventBody::MessageContentUpdated(updated) => {
                self.read_parts(session, &updated.message_id, &updated.content, false, outs);
            }
            EventBody::JobUpdated(updated) => self.job(&updated.info, outs),
            EventBody::ExecutionSucceeded
            | EventBody::ExecutionFailed(_)
            | EventBody::ExecutionInterrupted(_) => self.execution_ended(session, event, at, outs),
            EventBody::Deleted => self.stopped(session, None, outs),
            _ if session == self.cx.session => self.follow_own(event, at, outs),
            _ => {}
        }
    }

    /// What of a sub-agent isn't shown.
    fn follow_own(&mut self, event: &Event, at: Millis, outs: &mut Vec<Out>) {
        let own_id = || row_id_of(&event.id);
        match &event.body {
            EventBody::TextStarted(part) => {
                self.write(&part.message_id, Prose::Text, part.ordinal, outs, |message| {
                    message.started(Prose::Text, part.ordinal);
                    None
                });
            }
            EventBody::TextDelta(part) => {
                self.write(&part.message_id, Prose::Text, part.ordinal, outs, |message| {
                    message.delta(Prose::Text, part.ordinal, &part.delta)
                });
            }
            EventBody::TextEnded(part) => {
                self.write(&part.message_id, Prose::Text, part.ordinal, outs, |message| {
                    let news = message.ended(Prose::Text, part.ordinal, &part.text);
                    news.then_some(Change::Item)
                });
            }
            EventBody::ReasoningStarted(part) => {
                let (id, ordinal) = (&part.message_id, part.ordinal);
                self.write(id, Prose::Reasoning, ordinal, outs, |message| {
                    message.started(Prose::Reasoning, ordinal);
                    None
                });
            }
            EventBody::ReasoningDelta(part) => {
                let (id, ordinal) = (&part.message_id, part.ordinal);
                self.write(id, Prose::Reasoning, ordinal, outs, |message| {
                    message.delta(Prose::Reasoning, ordinal, &part.delta)
                });
            }
            EventBody::ReasoningEnded(part) => {
                let (id, ordinal) = (&part.message_id, part.ordinal);
                self.write(id, Prose::Reasoning, ordinal, outs, |message| {
                    let news = message.ended(Prose::Reasoning, ordinal, &part.text);
                    news.then_some(Change::Item)
                });
            }
            EventBody::CompactionStarted(started) => {
                let id = started.input_id.clone().unwrap_or_else(own_id);
                let data = json!({
                    "status": "running",
                    "reason": started.reason,
                    "summary": "",
                    "time": { "created": at },
                });
                self.show_row(row(id, "compaction", data), true, outs);
            }
            EventBody::CompactionEnded(ended) => {
                // Without one that runs, its end was read back already.
                if let Some(mut row) = self.running_compaction() {
                    row.data["status"] = json!("completed");
                    row.data["reason"] = json!(ended.reason);
                    row.data["summary"] = json!(ended.text);
                    self.show_row(row, false, outs);
                }
            }
            EventBody::CompactionFailed(failed) => {
                // One that has nothing to compact fails without a start.
                let mut row = self.running_compaction().unwrap_or_else(|| {
                    let id = failed.input_id.clone().unwrap_or_else(own_id);
                    row(id, "compaction", json!({ "time": { "created": at } }))
                });
                row.data["status"] = json!("failed");
                row.data["reason"] = json!(failed.reason);
                row.data["error"] = json!(failed.error);
                self.show_row(row, false, outs);
            }
            EventBody::SessionShellStarted(started) => {
                let shell = &started.shell;
                let data = json!({
                    "shellID": shell.id,
                    "command": shell.command,
                    "status": shell.status,
                    "metadata": shell.metadata,
                    "time": { "created": at },
                });
                self.show_row(row(own_id(), "shell", data), true, outs);
            }
            EventBody::SessionShellEnded(ended) => {
                let shell = &ended.shell;
                let started = self.rows.iter().find(|(row, _)| {
                    row.data.get("shellID").and_then(Value::as_str) == Some(shell.id.as_str())
                });
                if let Some(mut row) = started.map(|(row, _)| row.clone()) {
                    row.data["status"] = json!(shell.status);
                    if let Some(exit) = &shell.exit {
                        row.data["exit"] = json!(exit);
                    }
                    row.data["output"] = json!(ended.output);
                    self.show_row(row, false, outs);
                }
            }
            EventBody::RevertCommitted(reverted) => self.forget(&reverted.to),
            _ => {}
        }
    }

    /// An item of the inbox became the message `id`.
    fn delivered(
        &mut self,
        session: &str,
        id: &str,
        item: InboxItem,
        at: Millis,
        outs: &mut Vec<Out>,
    ) {
        let mut data = item.payload;
        data.insert("time".to_owned(), json!({ "created": at }));
        let data = Value::Object(data);
        match item.kind {
            InboxKind::User if session == self.cx.session => {
                self.prompt(&row(id.to_owned(), "user", data), outs);
            }
            InboxKind::Synthetic => self.notice(id, &data, outs),
            _ => {}
        }
    }

    /// The execution of `session` is over, which is a message, too. When more
    /// followed that one, it was read after a break, or is told twice, and what
    /// runs now is another execution.
    fn execution_ended(&mut self, session: &str, event: &Event, at: Millis, outs: &mut Vec<Out>) {
        let id = row_id_of(&event.id);
        let known = self.seen.iter().rposition(|seen| *seen == id);
        if known.is_some_and(|place| place + 1 < self.seen.len()) {
            return;
        }
        // One that Codeg made has no id.
        let is_new = known.is_none() && !id.is_empty();
        if is_new {
            self.seen.push(id.clone());
        }
        let EventBody::ExecutionFailed(failed) = &event.body else {
            return self.stopped(session, None, outs);
        };
        self.stopped(session, Some(&failed.error), outs);
        if is_new && session == self.cx.session {
            let data = json!({
                "outcome": "failed",
                "error": failed.error,
                "time": { "created": at },
            });
            self.outcome(&row(id, "idle", data), outs);
        }
    }

    /// The execution of `session` is over, with `error` when it failed. What is
    /// still open of it has no end of its own any more.
    fn stopped(&mut self, session: &str, error: Option<&SessionError>, outs: &mut Vec<Out>) {
        for id in self.unfinished(session) {
            if let Some(error) = error {
                self.fail(&id, error, outs);
            }
            self.finish(&id, outs);
        }
        for index in 0..self.calls.len() {
            if self.calls[index].session == session && self.calls[index].stop() {
                self.show(index, outs);
            }
        }
        let uncounted = self.uncounted.contains(session);
        self.calls
            .retain(|call| call.session != session || call.open_status().is_none() || uncounted);
        if session == self.cx.session {
            self.drop_compaction(outs);
        }
        outs.extend(self.requests.stopped(session));
    }

    /// The message `to` and all that followed are gone, and the driver says so.
    fn forget(&mut self, to: &str) {
        // One from before this connection takes all of it along.
        let from = self.seen.iter().position(|id| id == to);
        let gone = self.seen.split_off(from.unwrap_or_default());
        let own = &self.cx.session;
        self.messages
            .retain(|message| message.session != *own || !gone.contains(&message.id));
        self.calls
            .retain(|call| call.session != *own || !gone.contains(&call.message_id));
        self.rows.retain(|(row, _)| !gone.contains(&row.id));
    }

    // -- messages ----------------------------------------------------------

    /// The items a message of the conversation makes in history.
    fn items_of(&self, id: &str, kind: &str, data: &Value) -> Vec<Item> {
        let row = StoredRow {
            id,
            seq: 0,
            kind,
            data,
        };
        v2_row_items(&self.cx.segment, &self.cx.session, &row, &self.notes)
    }

    fn item_id(&self, reference: HistoryRef<'_>) -> ItemId {
        history_id(&self.cx.segment, &self.cx.session, reference)
    }

    /// The assistant messages of `session` that are being written.
    fn unfinished(&self, session: &str) -> Vec<String> {
        let open = self.messages.iter().filter(|open| open.session == session);
        open.map(|message| message.id.clone()).collect()
    }

    /// The agent has a user's message.
    fn prompt(&mut self, row: &SessionMessage, outs: &mut Vec<Out>) {
        if !self.is_new(&row.id) {
            return;
        }
        let claim = self.claims.remove(&row.id);
        for mut item in self.items_of(&row.id, &row.kind, &row.data) {
            item.turn_id.clone_from(&self.turn_id);
            if let (ItemBody::UserMessage { source, op_id, .. }, Some(claim)) =
                (&mut item.body, &claim)
            {
                *source = claim.source;
                *op_id = Some(claim.op_id.clone());
            }
            self.publish(AgentEvent::ItemUpsert { item }, outs);
        }
    }

    /// The message `id` is a note of OpenCode's to an agent: the calls whose work
    /// it is about report it.
    fn notice(&mut self, id: &str, data: &Value, outs: &mut Vec<Out>) {
        if !self.is_new(id) {
            return;
        }
        let Some(work) = self.notes.take_notice(data) else {
            return;
        };
        for index in 0..self.calls.len() {
            if self.calls[index].work.contains(&work) {
                self.show(index, outs);
            }
        }
        let known = self.calls.iter().any(|call| call.work.contains(&work));
        // A sub-agent may be continued, and works for its first launch too then.
        let uncounted = &self.uncounted;
        self.calls.retain(|call| {
            call.is_launch()
                || call.open_status().is_some()
                || call.work.as_slice() != std::slice::from_ref(&work)
                || uncounted.contains(&call.session)
        });
        if known && !self.calls.iter().any(|call| call.work.contains(&work)) {
            self.notes.forget_notice(&work);
        }
    }

    /// A message that is one item: a compaction, or a command the user ran.
    fn show_row(&mut self, row: SessionMessage, goes_on: bool, outs: &mut Vec<Out>) {
        let open = self.rows.iter().position(|(open, _)| open.id == row.id);
        let turn_id = match open {
            Some(_) if goes_on => return,
            Some(at) => self.rows.remove(at).1,
            None if self.is_new(&row.id) => self.turn_id.clone(),
            None => return,
        };
        let mut data = row.data.clone();
        if goes_on && row.kind == "compaction" {
            // History has only those that ended.
            data["status"] = json!("completed");
        }
        for mut item in self.items_of(&row.id, &row.kind, &data) {
            item.turn_id.clone_from(&turn_id);
            if goes_on {
                item.status = ItemStatus::InProgress;
            }
            self.publish(AgentEvent::ItemUpsert { item }, outs);
        }
        if goes_on {
            self.rows.push((row, turn_id));
        }
    }

    fn running_compaction(&self) -> Option<SessionMessage> {
        let mut rows = self.rows.iter().map(|(row, _)| row);
        rows.find(|row| row.kind == "compaction").cloned()
    }

    /// History has nothing of a compaction that never ended.
    fn drop_compaction(&mut self, outs: &mut Vec<Out>) {
        let Some(row) = self.running_compaction() else {
            return;
        };
        self.rows.retain(|(open, _)| open.id != row.id);
        let item_id = self.item_id(HistoryRef::Message {
            message_id: &row.id,
        });
        let status = ItemStatus::Retracted;
        self.publish(AgentEvent::ItemClose { item_id, status }, outs);
    }

    /// How an execution ended, when that is an item of its own: the replies
    /// kept hitting the model's output limit.
    fn outcome(&mut self, row: &SessionMessage, outs: &mut Vec<Out>) {
        let items = self.items_of(&row.id, &row.kind, &row.data);
        if let Some(error) = error_of(&row.data) {
            self.tell_failure(items, &error, None, self.turn_id.clone(), outs);
        }
    }

    fn step_started(&mut self, session: &str, step: &StepStarted, outs: &mut Vec<Out>) {
        let mut messages = self.messages.iter_mut();
        if let Some(message) = messages.find(|message| message.id == step.message_id) {
            // It is tried again.
            message.created = step.started;
            message.model = Some(step.model.clone());
        } else if self.is_new(&step.message_id) {
            let model = Some(step.model.clone());
            self.begin(session, &step.message_id, step.started, model, outs);
        }
    }

    /// A new assistant message, which ends the one before.
    fn begin(
        &mut self,
        session: &str,
        id: &str,
        created: Millis,
        model: Option<ModelRef>,
        outs: &mut Vec<Out>,
    ) {
        for before in self.unfinished(session) {
            self.finish(&before, outs);
        }
        let mut message = Message::new(session, id, self.turn_id.clone(), created);
        message.model = model;
        self.messages.push(message);
        // One that begins anew was taken for stopped, and its calls with it.
        for index in 0..self.calls.len() {
            if self.calls[index].message_id == id && self.calls[index].goes_on() {
                self.show(index, outs);
            }
        }
    }

    /// The assistant message `id` failed: an item, unless it was stopped.
    fn fail(&mut self, id: &str, error: &SessionError, outs: &mut Vec<Out>) {
        let own = &self.cx.session;
        let mut messages = self.messages.iter();
        let Some(message) = messages.find(|open| open.id == id && open.session == *own) else {
            return;
        };
        let items = self.items_of(id, "assistant", &message.failed_row(error));
        let (model, turn_id) = (message.model.clone(), message.turn_id.clone());
        self.tell_failure(items, error, model.as_ref(), turn_id, outs);
    }

    /// `items` are history's for a message that failed with `error`.
    fn tell_failure(
        &mut self,
        items: Vec<Item>,
        error: &SessionError,
        model: Option<&ModelRef>,
        turn_id: Option<TurnId>,
        outs: &mut Vec<Out>,
    ) {
        for mut item in items {
            if let ItemBody::Error { failure } = &mut item.body {
                let cx = FailureCx {
                    model,
                    binding: &self.cx.binding,
                };
                let said = std::mem::take(&mut failure.message);
                *failure = classify(error, &cx);
                failure.message = said;
            }
            item.turn_id.clone_from(&turn_id);
            self.publish(AgentEvent::ItemUpsert { item }, outs);
        }
    }

    /// The assistant message `id` is done.
    fn finish(&mut self, id: &str, outs: &mut Vec<Out>) {
        let Some(at) = self.messages.iter().position(|open| open.id == id) else {
            return;
        };
        let mut message = self.messages.remove(at);
        for (prose, ordinal) in message.finish() {
            self.show_prose(&mut message, prose, ordinal, outs);
        }
        let uncounted = self.uncounted.contains(&message.session);
        self.calls.retain(|call| {
            call.message_id != id
                || call.open_status().is_some()
                || !call.work.is_empty()
                || uncounted
        });
    }

    /// Changes what the model wrote in the message `id`, and tells what came of
    /// it.
    fn write(
        &mut self,
        id: &str,
        prose: Prose,
        ordinal: usize,
        outs: &mut Vec<Out>,
        change: impl FnOnce(&mut Message) -> Option<Change>,
    ) {
        let Some(at) = self.messages.iter().position(|open| open.id == id) else {
            return;
        };
        match change(&mut self.messages[at]) {
            None => {}
            Some(Change::Item) => {
                let mut message = self.messages.remove(at);
                self.show_prose(&mut message, prose, ordinal, outs);
                self.messages.insert(at, message);
            }
            Some(Change::More { from, text }) => {
                let item_id = self.prose_id(id, prose, ordinal);
                outs.push(Out::Event(AgentEvent::ItemAppendText {
                    item_id,
                    channel: TextChannel::Text,
                    from: from as u64,
                    text,
                }));
            }
        }
    }

    /// The id of the item that has the `ordinal`-th `prose` part of `message_id`.
    fn prose_id(&self, message_id: &str, prose: Prose, ordinal: usize) -> ItemId {
        self.item_id(match prose {
            Prose::Text => HistoryRef::AssistantText { message_id },
            Prose::Reasoning => HistoryRef::Reasoning {
                message_id,
                ordinal,
            },
        })
    }

    fn show_prose(
        &mut self,
        message: &mut Message,
        prose: Prose,
        ordinal: usize,
        outs: &mut Vec<Out>,
    ) {
        let data = message.row(message.prose_parts(prose, ordinal));
        let items = self.items_of(&message.id, "assistant", &data);
        if items.is_empty() {
            // All of it was taken back.
            let item_id = self.prose_id(&message.id, prose, ordinal);
            let status = ItemStatus::Retracted;
            self.publish(AgentEvent::ItemClose { item_id, status }, outs);
        }
        for mut item in items {
            if let ItemBody::AssistantText { text } | ItemBody::Reasoning { text } = &item.body {
                message.shown(prose, ordinal, text.len());
            }
            if message.is_streaming(prose, ordinal) {
                item.status = ItemStatus::InProgress;
            }
            item.turn_id.clone_from(&message.turn_id);
            self.publish(AgentEvent::ItemUpsert { item }, outs);
        }
    }

    // -- after a break -----------------------------------------------------

    /// A message as it is stored now.
    fn read_back(&mut self, session: &str, row: &SessionMessage, outs: &mut Vec<Out>) {
        let status = row.data.get("status").and_then(Value::as_str);
        match row.kind.as_str() {
            "assistant" => self.read_reply(session, row, outs),
            "synthetic" => self.notice(&row.id, &row.data, outs),
            "idle" => {
                if self.is_new(&row.id) && session == self.cx.session {
                    self.outcome(row, outs);
                }
            }
            _ if session != self.cx.session => {}
            "user" => {
                self.inbox.remove(&row.id);
                self.prompt(row, outs);
            }
            "compaction" | "shell" => self.show_row(row.clone(), status == Some("running"), outs),
            _ => {}
        }
    }

    fn read_reply(&mut self, session: &str, row: &SessionMessage, outs: &mut Vec<Out>) {
        if !self.messages.iter().any(|open| open.id == row.id) {
            if !self.is_new(&row.id) {
                return;
            }
            let model = row.data.get("model");
            let model = model.and_then(|model| ModelRef::deserialize(model).ok());
            let created = row.created().unwrap_or_default();
            self.begin(session, &row.id, created, model, outs);
        }
        let over = row.data.pointer("/time/completed").is_some();
        // The model is done before the calls it made are.
        let written = over || row.data.pointer("/time/streamed").is_some();
        let parts = row.data.get("content").and_then(Value::as_array);
        let parts = parts.map(Vec::as_slice).unwrap_or_default();
        self.read_parts(session, &row.id, parts, written, outs);
        if let Some(error) = error_of(&row.data) {
            self.fail(&row.id, &error, outs);
        }
        if over {
            self.finish(&row.id, outs);
        }
    }

    /// The parts a read of the open message `id` has. Once it is all `written`,
    /// its texts are whole, whatever its calls do.
    fn read_parts(
        &mut self,
        session: &str,
        id: &str,
        parts: &[Value],
        written: bool,
        outs: &mut Vec<Out>,
    ) {
        let own = session == self.cx.session;
        // Only the last text can still be written; one before it that is empty
        // may be one whose end is still to come.
        let is_text = |part: &Value| part.get("type").and_then(Value::as_str) == Some("text");
        let texts = parts.iter().filter(|part| is_text(part)).count();
        let mut count = [0, 0];
        for part in parts {
            let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
            let (prose, ordinal, over) = match part.get("type").and_then(Value::as_str) {
                Some("text") if own => {
                    let over = written || (count[0] + 1 < texts && !text.is_empty());
                    (Prose::Text, &mut count[0], over)
                }
                Some("reasoning") if own => {
                    let over = written || part.pointer("/time/completed").is_some();
                    (Prose::Reasoning, &mut count[1], over)
                }
                Some("tool") => {
                    self.read_call(session, id, part, outs);
                    continue;
                }
                _ => continue,
            };
            let nth = *ordinal;
            *ordinal += 1;
            self.write(id, prose, nth, outs, |message| {
                let news = message.stored(prose, nth, text, over);
                news.then_some(Change::Item)
            });
        }
        self.tell_jobs(outs);
    }

    fn read_call(&mut self, session: &str, message_id: &str, part: &Value, outs: &mut Vec<Out>) {
        let Some(id) = part.get("id").and_then(Value::as_str) else {
            return;
        };
        if let Some(index) = self.call(session, message_id, id) {
            if self.calls[index].read_back(part) {
                self.show(index, outs);
            }
            return;
        }
        let mut messages = self.messages.iter();
        if let Some(message) = messages.find(|open| open.id == message_id) {
            let call = Call::stored(message, id, part.clone());
            self.add_call(call, outs);
        }
    }

    // -- calls -------------------------------------------------------------

    fn call(&self, session: &str, message_id: &str, id: &str) -> Option<usize> {
        self.calls.iter().rposition(|call| {
            call.id == id && call.message_id == message_id && call.session == session
        })
    }

    fn call_started(
        &mut self,
        session: &str,
        started: &ToolInputStarted,
        at: Millis,
        outs: &mut Vec<Out>,
    ) {
        if let Some(index) = self.call(session, &started.message_id, &started.id) {
            self.calls[index].started_again();
            return;
        }
        let mut messages = self.messages.iter();
        if let Some(message) = messages.find(|open| open.id == started.message_id) {
            let call = Call::new(message, &started.id, &started.name, at);
            self.add_call(call, outs);
        }
    }

    fn add_call(&mut self, call: Call, outs: &mut Vec<Out>) {
        self.calls.push(call);
        self.show(self.calls.len() - 1, outs);
    }

    /// Changes a call, and tells what came of it.
    fn change(
        &mut self,
        session: &str,
        message_id: &str,
        id: &str,
        outs: &mut Vec<Out>,
        change: impl FnOnce(&mut Call) -> bool,
    ) {
        let Some(index) = self.call(session, message_id, id) else {
            return;
        };
        if change(&mut self.calls[index]) {
            self.show(index, outs);
            self.tell_jobs(outs);
        }
    }

    /// Tells what is new about the call `index`.
    fn show(&mut self, index: usize, outs: &mut Vec<Out>) {
        let call = &self.calls[index];
        let child = call.child().map(str::to_owned);
        if let Some(child) = &child {
            let parent = call.session.clone();
            self.learn(child, &parent);
        }
        if self.calls[index].session != self.cx.session {
            self.show_in_launch(index, outs);
            return;
        }
        let call = &self.calls[index];
        let mut items = self.items_of(&call.message_id, "assistant", &call.row());
        if let Some(child) = &child {
            self.place_sub_agent(child, &mut items);
        }
        for event in self.calls[index].tell(items) {
            self.publish(event, outs);
        }
    }

    /// The call `index` is a sub-agent's: its launch has it among the
    /// sub-agent's calls.
    fn show_in_launch(&mut self, index: usize, outs: &mut Vec<Out>) {
        let call = &self.calls[index];
        if self.uncounted.contains(&call.session) {
            return;
        }
        if call.index.is_none() && call.is_launch() && call.open_status().is_some() {
            // Only its complete input tells whether it starts a sub-agent, and
            // such a call isn't shown here.
            return;
        }
        let Some(shown) = v2_child_call(&call.stored_part(), &self.notes) else {
            return;
        };
        let child = call.session.clone();
        let (message_id, id) = (call.message_id.clone(), call.id.clone());
        let place = self.count(&child, &message_id, &id, shown);
        self.calls[index].index = Some(place);
        if let Some(launch) = self.launch_of(&child) {
            self.show(launch, outs);
        }
    }

    /// Puts `call`, the call `id` of the message `message_id`, in its place among
    /// those of the sub-agent `child`: after all others, unless it has one.
    fn count(&mut self, child: &str, message_id: &str, id: &str, call: AgentToolCall) -> usize {
        let calls = self.notes.child_calls(child);
        let key = (message_id.to_owned(), id.to_owned());
        let place = *self.places.entry(key).or_insert(calls.len());
        match calls.get_mut(place) {
            Some(known) => *known = call,
            None => calls.push(call),
        }
        place
    }

    /// `items` are a launch's: history has every call of its sub-agent as
    /// ended, and doesn't say which session is its.
    fn place_sub_agent(&self, child: &str, items: &mut [Item]) {
        let over = self.children.get(child).copied().flatten();
        let calls = self.calls.iter().filter(|call| call.session == child);
        let open: HashMap<usize, ItemStatus> = calls
            .filter_map(|call| Some((call.index?, call.open_status()?)))
            .collect();
        let mut place = 0;
        for item in items {
            if let ItemBody::Subagent {
                child_session_id, ..
            } = &mut item.body
            {
                *child_session_id = Some(child.to_owned());
                if item.status == ItemStatus::InProgress {
                    // Its note may still wait to be delivered, or never come.
                    item.status = over.unwrap_or(ItemStatus::InProgress);
                }
            } else if item.parent_id.is_some() {
                if let Some(status) = open.get(&place) {
                    item.status = *status;
                }
                place += 1;
            }
        }
    }

    /// The call that launched the sub-agent in `session`, or continued it last.
    fn launch_of(&self, session: &str) -> Option<usize> {
        let launched = |call: &Call| call.session != session && call.child() == Some(session);
        self.calls.iter().rposition(launched)
    }

    /// The item that stands for the call `index`, and its turn: for a
    /// sub-agent's call the one under its launch, for one further down the
    /// outermost launch.
    fn shown_as(&self, index: usize) -> Option<(ItemId, Option<TurnId>)> {
        let mut call = &self.calls[index];
        let mut place = None;
        // Sub-agents don't nest this deep.
        for _ in 0..16 {
            if call.session == self.cx.session {
                let nested = place.and_then(|place| call.child_item(place)).cloned();
                let own = || self.item_id(HistoryRef::ToolCall { call_id: &call.id });
                return Some((nested.unwrap_or_else(own), call.turn_id.clone()));
            }
            place = call.index;
            call = &self.calls[self.launch_of(&call.session)?];
        }
        None
    }

    // -- background work ---------------------------------------------------

    fn job(&mut self, job: &JobInfo, outs: &mut Vec<Out>) {
        let known = self.background.started(&job.id);
        if known.is_some_and(|started| started > job.time.started) {
            // Late news of a run another has taken the place of, which may have
            // ended since.
            return;
        }
        if let JobKind::Subagent {
            child_session_id: child,
            ..
        } = &job.kind
        {
            let over = ended_as(job.status);
            let before = self.children.insert(child.clone(), over).flatten();
            // The end of the run before may have been missed.
            let again = known.is_some_and(|started| started < job.time.started);
            if over.is_none() && (before.is_some() || again) {
                self.notes.forget_answer(child);
            }
            if over != before || again {
                if let Some(launch) = self.launch_of(child) {
                    self.show(launch, outs);
                }
            }
        }
        self.tell_job(job, outs);
    }

    /// Which call started a job may be known only after it runs.
    fn tell_jobs(&mut self, outs: &mut Vec<Out>) {
        let running: Vec<JobInfo> = self.background.running().cloned().collect();
        for job in &running {
            self.tell_job(job, outs);
        }
    }

    fn tell_job(&mut self, job: &JobInfo, outs: &mut Vec<Out>) {
        // A job goes by the id of its shell or its sub-agent, and so does the
        // work of the call.
        let started = self.calls.iter().rposition(|call| {
            let mut work = call.work.iter().filter_map(|work| work.split_once(':'));
            call.shell() == Some(job.id.as_str()) || work.any(|(_, id)| id == job.id)
        });
        let shown = started.and_then(|index| self.shown_as(index));
        let (tool_call, turn_id) = match shown {
            Some((item, turn_id)) => (Some(item), turn_id),
            None => (None, self.turn_id.clone()),
        };
        let (segment, session) = (&self.cx.segment, &self.cx.session);
        let cx = JobCx {
            item_id: job_item_id(segment, session, &job.id, job.time.started.0),
            turn_id,
            tool_call,
        };
        for event in self.background.job(job, cx) {
            self.publish(event, outs);
        }
    }

    // -- requests ----------------------------------------------------------

    fn ask_permission(&mut self, asked: &PermissionRequest, outs: &mut Vec<Out>) {
        if self.follows(&asked.session_id) {
            let source = asked.source.as_ref();
            let call = source.map(|source| (source.message_id.as_str(), source.id.as_str()));
            let cx = self.request_cx(&asked.session_id, call);
            outs.extend(self.requests.permission(asked, &cx));
        }
    }

    fn ask_form(&mut self, at: &LocationRef, form: &FormInfo, outs: &mut Vec<Out>) {
        if self.shows_forms_of(&form.session_id) {
            let tool = |key: &str| form.metadata.get("tool")?.get(key)?.as_str();
            let cx = self.request_cx(&form.session_id, tool("messageID").zip(tool("id")));
            outs.extend(self.requests.form(at, form, &cx));
        }
    }

    fn shows_forms_of(&self, session: &str) -> bool {
        session == GLOBAL_SESSION || self.follows(session)
    }

    /// `session`, which isn't shown here, asks for `what`, and `reply` declines
    /// it. Told of once: an automation asks each time it runs.
    fn decline(&mut self, session: &str, what: String, reply: Reply, outs: &mut Vec<Out>) {
        outs.push(Out::Reply(reply));
        if self.strangers.insert(session.to_owned()) {
            let session = session.to_owned();
            outs.push(Out::Unattended { session, what });
        }
    }

    /// Where a request of `session` belongs; `call` is the message and the id of
    /// the call that asks.
    fn request_cx(&self, session: &str, call: Option<(&str, &str)>) -> RequestCx {
        let call = call.and_then(|(message, id)| self.call(session, message, id));
        let shown = call.or_else(|| self.launch_of(session));
        let (item_id, turn_id) = shown.and_then(|index| self.shown_as(index)).unzip();
        // A sub-agent goes on when the turn is over, and nothing says which of
        // them all an MCP server asks for.
        let own = session == self.cx.session;
        let turn_id = if own {
            self.turn_id.clone()
        } else {
            turn_id.flatten()
        };
        RequestCx {
            outlives_turn: !own || turn_id.is_none(),
            turn_id,
            item_id,
        }
    }

    /// Adds `event`, and keeps which items are open.
    fn publish(&mut self, event: AgentEvent, outs: &mut Vec<Out>) {
        let (id, open) = match &event {
            AgentEvent::ItemUpsert { item } => (
                &item.id,
                matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress),
            ),
            AgentEvent::ItemClose { item_id, .. } => (item_id, false),
            _ => {
                outs.push(Out::Event(event));
                return;
            }
        };
        match self.open.iter().position(|known| known == id) {
            Some(at) if !open => {
                self.open.remove(at);
            }
            None if open => self.open.push(id.clone()),
            _ => {}
        }
        outs.push(Out::Event(event));
    }
}

fn row(id: String, kind: &str, data: Value) -> SessionMessage {
    SessionMessage {
        id,
        kind: kind.to_owned(),
        data,
    }
}

/// Why a stored message failed.
fn error_of(data: &Value) -> Option<SessionError> {
    SessionError::deserialize(data.get("error")?).ok()
}

/// The row of `rows`, messages of `session`, that `item` is made of, by its
/// place among them. `None` for an item of another session, or of none of them.
pub fn row_of(
    rows: &[SessionMessage],
    segment: &str,
    session: &str,
    item: &ItemId,
) -> Option<usize> {
    rows.iter().position(|row| {
        row_refs(&row.stored(0))
            .into_iter()
            .any(|reference| history_id(segment, session, reference) == *item)
    })
}

#[cfg(test)]
mod tests;
