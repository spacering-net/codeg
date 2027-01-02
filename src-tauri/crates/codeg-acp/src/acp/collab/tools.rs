//! The four tools an agent has for others: `start_agent`, `tell_agent`,
//! `list_agents` and `stop_agent`.
//!
//! They say what is certain when they are called, and wait for nothing else:
//! an agent hears of the rest in a message. Three answer with a
//! `{session_id, message}`, by which the interface finds the agent (`view`);
//! the list is plain text, the same words in fewer tokens. What a refusal says
//! names the way on.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::acp::delegation::types::without_link;
use codeg_protocol::agent::{AgentInstanceId, PickReason};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

use super::sessions::Look;
use super::{how_long, log, one_line, Collab, CollabConfig};
use crate::acp::delegation::link::AssistantLink;
use crate::db::entities::collab_message::{Channel, Dropped, MessageKind, MessageState};
use crate::db::entities::collab_run::RunState;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::collab_service::{
    self as svc, MessageRow, NewAgent, Reserved, RunRow, Sent, SessionRow, StoppedBy,
};
use crate::db::service::{conversation_stop_service, folder_service};
use crate::models::agent::AgentType;
use codeg_core::commands::ext_workspace::{title_to_write, CommittedTitle};

/// The tools' names, as codeg-mcp serves them.
pub const START: &str = "start_agent";
pub const TELL: &str = "tell_agent";
pub const LIST: &str = "list_agents";
pub const STOP: &str = "stop_agent";

/// Most of a title an agent is given, in characters.
const TITLE_CHARS: usize = 200;
/// Most of a title in the list, in characters.
const LISTED_TITLE_CHARS: usize = 60;
/// Most of any other words in the list, in characters.
const LISTED_CHARS: usize = 120;
/// How many of those that are done the list shows at a time.
const LISTED_DONE: usize = 20;
/// An agent at work that did nothing for this long is said to be quiet.
const QUIET: chrono::Duration = chrono::Duration::minutes(10);

/// With an agent that starts. Told only that the report comes by itself, some
/// agents hold their turn and look whether it is there; told this, they give
/// the turn back.
const STARTING: &str = "Starting. Its report will wake you. Do not wait for it or check on it: \
go on with other work, and end your turn when there is none.";

/// Who calls.
#[derive(Debug, Clone)]
pub struct Caller {
    pub connection_id: String,
    pub conversation_id: i32,
    pub working_dir: PathBuf,
}

/// An agent about to be started, as its arguments and the settings have it.
#[derive(Debug, Clone)]
pub struct Launch {
    pub agent_type: AgentType,
    pub instance: AgentInstanceId,
    /// Why it runs on that source.
    pub reason: PickReason,
    pub assistant: Option<AssistantLink>,
    pub folder_id: i32,
}

/// What of starting an agent isn't the tree's business: which agent the
/// arguments name, what it runs on and where. An error is for the caller, in
/// words.
#[async_trait]
pub trait Starts: Send + Sync + 'static {
    async fn prepare(
        &self,
        caller: &Caller,
        args: &Value,
        config: &CollabConfig,
    ) -> Result<Launch, String>;

    /// The title an extension wants its conversation to have, in place of
    /// `title`.
    async fn title(
        &self,
        _caller: &Caller,
        _launch: &Launch,
        _title: String,
    ) -> Option<CommittedTitle> {
        None
    }

    /// Its conversation exists now.
    async fn made(&self, conversation_id: i32, launch: &Launch);

    /// A run of it came to its end: with this reply, or without being done.
    async fn ended(&self, _conversation_id: i32, _completed: Option<&str>) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub is_error: bool,
}

/// What to answer, or why not.
type Said = Result<String, String>;

impl From<Said> for Answer {
    fn from(said: Said) -> Self {
        let is_error = said.is_err();
        let (Ok(text) | Err(text)) = said;
        Self { text, is_error }
    }
}

fn failed(error: DbError) -> String {
    format!("Codeg could not do this: {error}")
}

fn text_of<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// What the copy of the repository is to be called that the agent works in;
/// `None`: it works in none of its own.
pub(super) fn copy_name(args: &Value) -> Result<Option<&str>, String> {
    match args.get("worktree") {
        None | Some(Value::Null | Value::Bool(false)) => Ok(None),
        // Blank is how some models leave a field out. Refused, they make up a
        // name, and with it a copy nobody asked for.
        Some(Value::String(name)) => Ok(Some(name.trim()).filter(|name| !name.is_empty())),
        // Never taken for no copy: it would work in the repository itself.
        Some(_) => {
            Err("`worktree` is a short English name for the copy, e.g. 'fix-login'.".to_owned())
        }
    }
}

/// The session the arguments name, by a number however it is written.
fn session_id_of(args: &Value) -> Result<i32, String> {
    let id = match args.get("session_id") {
        None | Some(Value::Null) => return Err("`session_id` is missing.".to_owned()),
        Some(Value::String(text)) => text.trim().trim_start_matches('#').parse().ok(),
        Some(number) => number.as_i64().and_then(|id| i32::try_from(id).ok()),
    };
    id.ok_or_else(|| "`session_id` is a number, as list_agents shows it.".to_owned())
}

/// Why nothing from outside gets to a session.
const STOPPED: &str = "the user stopped it.";

fn not_there(id: i32) -> String {
    format!("There is no session {id}. list_agents shows the ones you can message.")
}

/// What another session is to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    /// It started the caller.
    Parent,
    /// The caller started it.
    Child,
    /// The same one started both.
    Beside,
    Other,
}

/// What `row` is to `own`.
fn related(own: &SessionRow, row: &SessionRow) -> Relation {
    if Some(row.conversation_id) == own.parent_id {
        Relation::Parent
    } else if row.parent_id == Some(own.conversation_id) {
        Relation::Child
    } else if own.parent_id.is_some() && row.parent_id == own.parent_id {
        Relation::Beside
    } else {
        Relation::Other
    }
}

/// A session in the list.
struct Entry {
    id: i32,
    /// What is said of it behind its id, on a line and the ones under it.
    line: String,
    /// When its work ended; `None` while it is at it.
    ended: Option<DateTime<Utc>>,
}

/// What of the done is listed: those that ended before the cursor. What is none
/// of a list's counts as left out: some models can't leave a field out, and
/// refused, they try again with the same.
fn cursor_of(args: &Value) -> Option<(i64, i32)> {
    let (at, id) = text_of(args, "cursor")?.split_once('-')?;
    Some((at.parse().ok()?, id.parse().ok()?))
}

impl Collab {
    /// Answer a call of `tool`. Finishes once it began, whoever waits for it.
    pub async fn call(&self, caller: &Caller, tool: &str, args: &Value) -> Answer {
        let (this, caller) = (self.clone(), caller.clone());
        let (tool, args) = (tool.to_owned(), args.clone());
        let answer = tokio::spawn(async move { this.answer(&caller, &tool, &args).await });
        let answer = answer.await;
        answer
            .unwrap_or_else(|error| Err(format!("Codeg could not do this: {error}")))
            .into()
    }

    async fn answer(&self, caller: &Caller, tool: &str, args: &Value) -> Said {
        let root_id = svc::root_of(self.db(), caller.conversation_id).await.map_err(failed)?;
        if tool != LIST && !self.runs(root_id).await {
            let why = "Another Codeg on this computer runs these agents now: nothing was done.";
            return Err(why.to_owned());
        }
        let enabled = self.config().enabled;
        if !enabled && (tool == START || tool == TELL) {
            let why = "Multi-agent collaboration is turned off in Codeg's settings.";
            return Err(why.to_owned());
        }
        match tool {
            START => self.start(caller, args).await,
            TELL => self.tell(caller, args).await,
            LIST => self.list(caller, args).await,
            STOP => self.stop_named(caller, args).await,
            _ => Err(format!("There is no tool `{tool}`.")),
        }
    }

    async fn start(&self, caller: &Caller, args: &Value) -> Said {
        let args = without_link(args);
        let args = args.as_ref();
        let title = text_of(args, "title").ok_or("`title` is missing.")?;
        let task = text_of(args, "task").ok_or("`task` is missing.")?;
        let worktree = copy_name(args)?;
        let config = self.config();
        let _starting = self.is_starting(caller.conversation_id);
        let epoch = self.epoch_of(caller).await?;
        let launch = self.inner.starts.prepare(caller, args, &config).await?;
        let title = one_line(title, TITLE_CHARS);
        // Held until the row has it: an extension switched off meanwhile must
        // not have named it.
        let chosen = self.inner.starts.title(caller, &launch, title.clone()).await;
        let new = NewAgent {
            parent_id: caller.conversation_id,
            task,
            options: text_of(args, "options"),
            folder_id: launch.folder_id,
            agent_type: launch.agent_type,
            instance: Some(&launch.instance),
            title: title_to_write(chosen.as_ref(), Some(title)),
            assistant: launch.assistant.clone(),
            worktree,
            depth_limit: i32::try_from(config.depth_limit).unwrap_or(i32::MAX),
            parallel_limit: config.parallel_limit,
            epoch,
        };
        let reserved = svc::reserve(self.db(), new).await.map_err(failed)?;
        drop(chosen);
        let (id, root_id) = match reserved {
            Reserved::Yes {
                conversation,
                root_id,
                ..
            } => (conversation.id, root_id),
            Reserved::TooMany(running) => {
                let names = self.names_of(&running).await;
                let seen = self.reachable(caller).await.map_err(failed)?;
                let other = seen.iter().any(|(row, _)| running.contains(&row.conversation_id));
                let or_give = match other {
                    true => ", or give the work to one of them with tell_agent",
                    false => "",
                };
                return Err(format!(
                    "Not started: the limit of {} agents running at once is reached ({names}). \
                     Start it after one of them finishes{or_give}.",
                    config.parallel_limit
                ));
            }
            Reserved::TooDeep => {
                return Err("Agents at this level cannot start others.".to_owned());
            }
            Reserved::Stopped => return Err("This session was stopped.".to_owned()),
            Reserved::ParentGone => return Err("This session was deleted.".to_owned()),
        };
        self.inner.starts.made(id, &launch).await;
        // The root's row may be new: it is this runtime's from now on.
        self.runs(root_id).await;
        self.changed(root_id).await;
        self.sessions().tell_lists(&[id, caller.conversation_id]).await;
        self.wake(id);
        Ok(json!({ "session_id": id, "message": STARTING }).to_string())
    }

    /// `ids`, each with its title.
    async fn names_of(&self, ids: &[i32]) -> String {
        let mut names = Vec::with_capacity(ids.len());
        for id in ids {
            let title = svc::title_of(self.db(), *id).await.ok().flatten();
            names.push(match title {
                Some(title) => format!("{id} {}", one_line(&title, LISTED_TITLE_CHARS)),
                None => id.to_string(),
            });
        }
        names.join(", ")
    }

    /// The one that started `caller`, those that one started besides, and its
    /// own.
    async fn reachable(&self, caller: &Caller) -> Result<Vec<(SessionRow, Relation)>, DbError> {
        let me = caller.conversation_id;
        let Some(own) = svc::session(self.db(), me).await? else {
            return Ok(Vec::new());
        };
        let members = svc::members(self.db(), own.root_id).await?;
        let ids = members.iter().map(|row| row.conversation_id);
        let gone: HashSet<i32> = conversation::Entity::find()
            .filter(conversation::Column::Id.is_in(ids))
            .filter(conversation::Column::DeletedAt.is_not_null())
            .all(self.db())
            .await?
            .into_iter()
            .map(|row| row.id)
            .collect();
        Ok(members
            .into_iter()
            .filter(|row| row.conversation_id != me && !row.deleting)
            .filter(|row| !gone.contains(&row.conversation_id))
            .filter_map(|row| match related(&own, &row) {
                Relation::Other => None,
                how => Some((row, how)),
            })
            .collect())
    }

    /// The session the arguments name, as long as it is there.
    async fn named(&self, caller: &Caller, args: &Value) -> Result<(i32, Relation), String> {
        let id = session_id_of(args)?;
        if id == caller.conversation_id {
            return Err(format!("Session {id} is this one."));
        }
        if !self.is_there(id).await.map_err(failed)? {
            return Err(not_there(id));
        }
        let own = svc::session(self.db(), caller.conversation_id).await.map_err(failed)?;
        let row = svc::session(self.db(), id).await.map_err(failed)?;
        let how = match (&own, &row) {
            (Some(own), Some(row)) => related(own, row),
            _ => Relation::Other,
        };
        Ok((id, how))
    }

    /// Why a message from outside can't go to `id`, whatever it says. What it
    /// says is for `id` to judge.
    async fn out_of_reach(&self, id: i32) -> Result<Option<&'static str>, DbError> {
        let row = svc::session(self.db(), id).await?;
        let root_id = row.as_ref().map_or(id, |row| row.root_id);
        if svc::open_to_all(self.db(), &[root_id]).await?.is_empty() {
            return Ok(Some("it takes no messages from other sessions."));
        }
        if row.as_ref().is_some_and(|row| row.paused_at.is_some()) {
            return Ok(Some(STOPPED));
        }
        // An agent closes once it is through, and is opened again for the
        // answer to what it asked. What the user closed stays so, and so does
        // what there was in a tree that is over and closed.
        if self.sessions().connection_of(id).await.is_none() {
            let root_open = self.sessions().connection_of(root_id).await.is_some();
            if !root_open && (root_id == id || self.is_through(root_id).await) {
                return Ok(Some("it is not open."));
            }
        }
        if !self.runs(root_id).await {
            return Ok(Some("another Codeg on this computer runs it."));
        }
        Ok(None)
    }

    async fn tell(&self, caller: &Caller, args: &Value) -> Said {
        let text = text_of(args, "message").ok_or("`message` is missing.")?;
        let epoch = self.epoch_of(caller).await?;
        let (to, how) = self.named(caller, args).await?;
        if how == Relation::Other {
            if let Some(why) = self.out_of_reach(to).await.map_err(failed)? {
                return Err(format!("Not delivered: {why}"));
            }
        }
        let from = (caller.conversation_id, epoch);
        let places = self.config().parallel_limit;
        let read = self.last_read(caller.conversation_id, to).await.map_err(failed)?;
        let sent = svc::tell(self.db(), from, to, text, places, read).await.map_err(failed)?;
        let sent = match sent {
            Sent::Yes(sent) => sent,
            Sent::TooMany(running) => {
                let names = self.names_of(&running).await;
                return Err(format!(
                    "Not sent: {to} is not running, and the limit of {places} agents running at \
                     once is reached ({names}). Send it after one of them finishes."
                ));
            }
            Sent::Stopped => return Err("This session was stopped.".to_owned()),
            Sent::Gone => return Err(not_there(to)),
            Sent::Paused => return Err(format!("Not delivered: {STOPPED}")),
        };
        self.changed(sent.root_id).await;
        self.wake(to);
        let (state, dropped) = self.arrives(sent.id).await;
        let look = self.sessions().look(to).await;
        let paused = self.is_paused(to).await;
        let mut said = match state {
            MessageState::Delivered => "Delivered.",
            MessageState::Sending => "On its way.",
            MessageState::Dropped if dropped == Some(Dropped::NotDelivered) => {
                "Not delivered: a notice to you says why."
            }
            MessageState::Dropped => "It is not known whether it arrived.",
            MessageState::Pending => match look {
                _ if paused => {
                    "Queued: the user stopped it, and it gets the message once they write to it."
                }
                Look::Running(_) => {
                    "Queued: it is in the middle of a turn, and gets the message when that ends."
                }
                Look::Held => "Queued: it can't take a message just now.",
                Look::Idle { .. } | Look::Closed => "Queued: it is being opened.",
            },
        }
        .to_owned();
        if state != MessageState::Dropped {
            let open = look != Look::Closed;
            said.push_str(match how {
                Relation::Child => {
                    " When it is done, its report is sent to you automatically."
                }
                _ if open && !self.sessions().reaches_others(to).await => {
                    " It has no tool to answer with."
                }
                _ => {
                    " If it answers, its message will wake you: do not wait for it or check on it."
                }
            });
        }
        Ok(json!({ "session_id": to, "message_id": sent.id, "message": said }).to_string())
    }

    /// The last message of `from`, when `reader` has read it. In doubt it has:
    /// nobody is to wait for an answer that was given.
    async fn last_read(&self, reader: i32, from: i32) -> Result<Option<i32>, DbError> {
        let Some(last) = svc::last_message(self.db(), from, reader).await? else {
            return Ok(None);
        };
        let steered = last.delivery_id.as_ref().filter(|_| last.channel == Some(Channel::Steer));
        let said = match steered {
            Some(delivery_id) => self.sessions().has_read(reader, delivery_id).await,
            None => None,
        };
        let read = said.unwrap_or_else(|| {
            let since = last.settled_at.and_then(|at| (Utc::now() - at).to_std().ok());
            let just_now = steered.is_some() && since.unwrap_or_default() < self.inner.timing.reply;
            !self.still_out(&last) && !just_now
        });
        Ok(read.then_some(last.id))
    }

    /// Wait a moment for message `id` to arrive: how it stands then, and what is
    /// known of one that went nowhere.
    async fn arrives(&self, id: i32) -> (MessageState, Option<Dropped>) {
        let until = tokio::time::Instant::now() + self.inner.timing.tell;
        loop {
            // Before looking: what moves meanwhile is heard.
            let moved = self.inner.moved.notified();
            let (state, dropped) = match svc::message(self.db(), id).await {
                Ok(Some(row)) => (row.state, row.dropped),
                Ok(None) => return (MessageState::Dropped, None),
                Err(error) => {
                    log("a message was not found again", id, &error);
                    return (MessageState::Pending, None);
                }
            };
            let open = MessageState::OPEN.contains(&state);
            if !open || tokio::time::timeout_at(until, moved).await.is_err() {
                return (state, dropped);
            }
        }
    }

    /// The caller's epoch: what it asks for is off if that moved meanwhile.
    async fn epoch_of(&self, caller: &Caller) -> Result<i32, String> {
        svc::stop_epoch(self.db(), caller.conversation_id).await.map_err(failed)
    }

    /// `conversation_id` counts as starting an agent until the guard goes.
    fn is_starting(&self, conversation_id: i32) -> Starting<'_> {
        *self.state().starting.entry(conversation_id).or_default() += 1;
        Starting {
            engine: self,
            conversation_id,
        }
    }

    async fn stop_named(&self, caller: &Caller, args: &Value) -> Said {
        let (id, how) = self.named(caller, args).await?;
        if how != Relation::Child {
            return Err("You can only stop agents you started yourself.".to_owned());
        }
        let run = svc::open_run_of(self.db(), id).await.map_err(failed)?;
        let waiting = svc::inbox(self.db(), id).await.map_err(failed)?;
        let waits = svc::waits_of(self.db(), id).await.map_err(failed)?;
        let said = if run.is_none() && waiting.is_empty() && waits.is_empty() {
            "It was not working on anything."
        } else {
            let stopped = self.stop(id, StoppedBy::Parent, false).await.map_err(failed)?;
            if stopped.never_started.contains(&id) {
                "It had not begun, and is gone."
            } else if run.is_some() && !stopped.had_work {
                // As it was being stopped.
                "It had already finished."
            } else {
                "Stopped. It sends no report. A message sets it going again."
            }
        };
        Ok(json!({ "session_id": id, "message": said }).to_string())
    }

    // -----------------------------------------------------------------------
    // The list
    // -----------------------------------------------------------------------

    async fn list(&self, caller: &Caller, args: &Value) -> Said {
        self.listed(caller, cursor_of(args)).await.map_err(failed)
    }

    async fn listed(
        &self,
        caller: &Caller,
        before: Option<(i64, i32)>,
    ) -> Result<String, DbError> {
        let me = caller.conversation_id;
        let own = svc::session(self.db(), me).await?;
        let seen = self.reachable(caller).await?;
        let messages = match &own {
            Some(own) => svc::messages_in(self.db(), own.root_id).await?,
            None => Vec::new(),
        };
        let here = caller.working_dir.display().to_string();
        let ids: HashSet<i32> = seen.iter().map(|(row, _)| row.conversation_id).collect();
        let mut groups: BTreeMap<u8, Vec<Entry>> = BTreeMap::new();
        for (row, how) in &seen {
            let group = match how {
                Relation::Parent => 0,
                Relation::Beside => 1,
                Relation::Child | Relation::Other => 2,
            };
            let entry = self.entry(caller, &here, row, *how, &ids, &messages).await?;
            if let Some(entry) = entry {
                groups.entry(group).or_default().push(entry);
            }
        }

        // Of the done the latest, whoever's they are.
        let key = |entry: &Entry| entry.ended.map(|at| (at.timestamp_millis(), entry.id));
        let mut done: Vec<(i64, i32)> = groups.values().flatten().filter_map(key).collect();
        done.sort_unstable_by(|a, b| b.cmp(a));
        done.retain(|one| before.is_none_or(|before| *one < before));
        let more = done.len().saturating_sub(LISTED_DONE);
        done.truncate(LISTED_DONE);
        for entries in groups.values_mut() {
            entries.retain(|entry| match key(entry) {
                Some(one) => done.contains(&one),
                None => before.is_none(),
            });
            entries.sort_by_key(|entry| (key(entry).map(std::cmp::Reverse), entry.id));
        }
        if before.is_none() {
            groups.insert(3, self.others(own.as_ref(), me, &here).await?);
        }

        let copy = match &own {
            Some(own) => self.copy_of(own).await?,
            None => None,
        };
        let branch = copy.map(|copy| format!(", branch {}", copy.branch)).unwrap_or_default();
        let mut text = format!("You are session {me}, in {here}{branch}.\n");
        let titles = [
            "Started you:",
            "Started by the same session:",
            "Agents you started:",
            "Other sessions at work:",
        ];
        for (title, entries) in titles.iter().zip(0..).filter_map(|(title, group)| {
            groups.get(&group).filter(|entries| !entries.is_empty()).map(|entries| (title, entries))
        }) {
            text.push_str(&format!("\n{title}\n"));
            for entry in entries {
                text.push_str(&format!("  {} · {}\n", entry.id, entry.line));
            }
        }
        if groups.values().all(Vec::is_empty) {
            text.push_str(match before {
                Some(_) => "\nNo agent ended earlier.\n",
                None => "\nNobody else is at work.\n",
            });
        }
        if let Some((at, id)) = done.last().filter(|_| more > 0) {
            text.push_str(&format!(
                "\n{more} more ended earlier: call list_agents with cursor \"{at}-{id}\".\n"
            ));
        }
        Ok(text.trim_end().to_owned())
    }

    async fn entry(
        &self,
        caller: &Caller,
        here: &str,
        row: &SessionRow,
        how: Relation,
        seen: &HashSet<i32>,
        messages: &[MessageRow],
    ) -> Result<Option<Entry>, DbError> {
        let id = row.conversation_id;
        let there = conversation::Entity::find_by_id(id).one(self.db()).await?;
        let Some(there) = there else {
            return Ok(None);
        };
        let run = match row.parent_id {
            Some(_) => svc::last_run_of(self.db(), id).await?,
            None => None,
        };
        let state = match &run {
            Some(run) => self.stands(run, how, seen).await?,
            None => self.stands_outside(row).await,
        };
        let mut under = Vec::new();
        // What it is at by now, when its title says something older.
        let asked = messages.iter().rev().find(|m| {
            m.to_id == id && m.from_id == row.parent_id && m.kind == MessageKind::Message
        });
        if let (Some(asked), true) = (asked, row.parent_id.is_some()) {
            let first = asked.body.trim().lines().next().unwrap_or_default();
            under.push(format!("last asked: {}", one_line(first, LISTED_CHARS)));
        }
        if svc::wants_worktree(row) {
            under.push("its copy of the repository is being made".to_owned());
        } else {
            under.extend(self.place(row, there.folder_id, here).await?);
        }
        let mut open = messages.iter().filter(|m| self.still_out(m));
        if open.clone().any(|m| m.from_id == Some(caller.conversation_id) && m.to_id == id) {
            under.push("your message has not reached it yet".to_owned());
        }
        let last_run = run.as_ref().map(|run| &run.id);
        if open.any(|m| {
            m.to_id == caller.conversation_id
                && m.kind == MessageKind::Report
                && m.run_id.as_ref() == last_run
        }) {
            under.push("its report is on its way to you".to_owned());
        }
        Ok(Some(Entry {
            id,
            line: line_of(&there, &state, &under),
            // The one above is there whatever became of its last run.
            ended: run.and_then(|run| run.ended_at).filter(|_| how != Relation::Parent),
        }))
    }

    /// Whether `row` still has to get to its reader. One that a turn was begun
    /// with is with the agent, which may not confirm it before that turn ends.
    fn still_out(&self, row: &MessageRow) -> bool {
        let state = self.state();
        let written = state.flights.get(&row.to_id).is_some_and(|flight| {
            flight.attempted && row.delivery_id.as_ref() == Some(&flight.claimed.delivery_id)
        });
        MessageState::OPEN.contains(&row.state) && !written
    }

    /// Where the agent of `row` works, when that isn't `here`.
    async fn place(
        &self,
        row: &SessionRow,
        folder_id: i32,
        here: &str,
    ) -> Result<Option<String>, DbError> {
        if let Some(copy) = self.copy_of(row).await? {
            return Ok(Some(format!("in {}, branch {}", copy.directory, copy.branch)));
        }
        let folder = folder_service::get_folder_by_id(self.db(), folder_id).await?;
        Ok(folder.map(|folder| folder.path).filter(|dir| dir != here).map(|dir| format!("in {dir}")))
    }

    /// How the last run of an agent stands, in words.
    async fn stands(
        &self,
        run: &RunRow,
        how: Relation,
        seen: &HashSet<i32>,
    ) -> Result<String, DbError> {
        let (id, now) = (run.conversation_id, Utc::now());
        let since = how_long(run.state_at, now);
        Ok(match run.state {
            RunState::Starting => "starting".to_owned(),
            RunState::Running => {
                let step = self.sessions().last_step(id).await;
                if let Some(what) = step.as_ref().and_then(|step| step.waits_for_user.as_ref()) {
                    let since = step.as_ref().map_or(since, |step| how_long(step.at, now));
                    let what = one_line(what, LISTED_CHARS);
                    return Ok(format!("waiting {since} for the user: {what}"));
                }
                if let Some(stop) = conversation_stop_service::get(self.db(), id).await? {
                    return Ok(match stop.until {
                        Some(until) => format!(
                            "waiting for its usage limit, which resets in {}",
                            how_long(now, until)
                        ),
                        None => "waiting for the user".to_owned(),
                    });
                }
                let quiet = step.filter(|step| now - step.at > QUIET);
                let quiet = quiet.map(|step| format!(", quiet for {}", how_long(step.at, now)));
                format!("running for {since}{}", quiet.unwrap_or_default())
            }
            RunState::WaitingForAgents => {
                let agents = svc::waits_of(self.db(), id).await?.agents;
                let known: Vec<String> = agents
                    .iter()
                    .filter(|id| seen.contains(id))
                    .map(i32::to_string)
                    .collect();
                match known.is_empty() {
                    true => "waiting for its agents".to_owned(),
                    false => format!("waiting for {}", known.join(", ")),
                }
            }
            RunState::Completed => format!("completed {since} ago"),
            RunState::Failed => {
                let why = one_line(run.error.as_deref().unwrap_or_default(), LISTED_CHARS);
                match why.is_empty() {
                    true => format!("failed {since} ago"),
                    false => format!("failed {since} ago: {why}"),
                }
            }
            RunState::Stopped => {
                let by = match (StoppedBy::of(run), how) {
                    (Some(StoppedBy::User), _) => " by the user",
                    (Some(StoppedBy::Parent), Relation::Child) => " by you",
                    (Some(StoppedBy::Parent), _) => " by the session that started it",
                    _ => "",
                };
                format!("stopped {since} ago{by}")
            }
        })
    }

    /// How one stands that no agent started.
    async fn stands_outside(&self, row: &SessionRow) -> String {
        let id = row.conversation_id;
        let step = self.sessions().last_step(id).await;
        match (step.and_then(|step| step.waits_for_user), self.sessions().look(id).await) {
            (Some(what), _) => {
                format!("waiting for the user: {}", one_line(&what, LISTED_CHARS))
            }
            (None, Look::Running(_)) => "running".to_owned(),
            _ if row.paused_at.is_some() => "stopped by the user".to_owned(),
            _ => "idle".to_owned(),
        }
    }

    /// The sessions that are in a turn here, outside the tree of
    /// `own`: those in the same directory first, where what one does matters
    /// most to the other.
    async fn others(
        &self,
        own: Option<&SessionRow>,
        me: i32,
        here: &str,
    ) -> Result<Vec<Entry>, DbError> {
        let now = Utc::now();
        let root_id = own.map_or(me, |own| own.root_id);
        let turns: HashMap<i32, Option<DateTime<Utc>>> = self
            .sessions()
            .in_a_turn()
            .await
            .into_iter()
            .filter(|(id, _)| *id != me && *id != root_id)
            .collect();
        let ids: Vec<i32> = turns.keys().copied().collect();
        let mut out = Vec::new();
        for there in svc::open_to_all(self.db(), &ids).await? {
            let id = there.id;
            let folder = folder_service::get_folder_by_id(self.db(), there.folder_id).await?;
            let elsewhere = folder.map(|folder| folder.path).filter(|dir| dir != here);
            let step = self.sessions().last_step(id).await;
            let state = match step.and_then(|step| step.waits_for_user) {
                Some(what) => {
                    format!("waiting for the user: {}", one_line(&what, LISTED_CHARS))
                }
                None => match turns.get(&id).copied().flatten() {
                    Some(since) => format!("running for {}", how_long(since, now)),
                    None => "running".to_owned(),
                },
            };
            let under: Vec<String> =
                elsewhere.iter().map(|dir| format!("in {dir}")).collect();
            let entry = Entry {
                id,
                line: line_of(&there, &state, &under),
                ended: None,
            };
            out.push((elsewhere.is_some(), entry));
        }
        out.sort_by_key(|(elsewhere, entry)| (*elsewhere, entry.id));
        Ok(out.into_iter().map(|(_, entry)| entry).collect())
    }
}

/// The line of the session `there` behind its id, and what stands under it.
fn line_of(there: &conversation::Model, state: &str, under: &[String]) -> String {
    let title = one_line(there.title.as_deref().unwrap_or_default(), LISTED_TITLE_CHARS);
    let title = match title.as_str() {
        "" => "untitled",
        title => title,
    };
    let mut line = format!("{title} · {} · {state}", there.agent_type);
    for more in under {
        line.push_str(&format!("\n      {more}"));
    }
    line
}

/// See [`Collab::is_starting`].
struct Starting<'a> {
    engine: &'a Collab,
    conversation_id: i32,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        let mut state = self.engine.state();
        if let Some(count) = state.starting.get_mut(&self.conversation_id) {
            *count -= 1;
            if *count == 0 {
                state.starting.remove(&self.conversation_id);
            }
        }
    }
}

/// [`Starts`] for an engine that only runs what is there.
pub struct StartsNothing;

#[async_trait]
impl Starts for StartsNothing {
    async fn prepare(
        &self,
        _caller: &Caller,
        _args: &Value,
        _config: &CollabConfig,
    ) -> Result<Launch, String> {
        Err("Codeg can't start agents here.".to_owned())
    }

    async fn made(&self, _conversation_id: i32, _launch: &Launch) {}
}

/// Shared, as the engine keeps it.
pub fn starts_nothing() -> Arc<dyn Starts> {
    Arc::new(StartsNothing)
}
