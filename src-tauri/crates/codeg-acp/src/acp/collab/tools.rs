//! The four tools an agent has for others: `start_agent`, `tell_agent`,
//! `list_agents` and `stop_agent`.
//!
//! They say what is certain when they are called, and wait for nothing else:
//! an agent hears of the rest in a message. An answer is JSON; the interface
//! finds the run or the message it names (`view`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{AgentInstanceId, PickReason};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Map, Value};

use super::names::{self, PARENT};
use super::sessions::Look;
use super::view::{status_of, AgentStatus};
use super::{how_long, log, Collab, CollabConfig};
use crate::acp::delegation::link::AssistantLink;
use codeg_core::commands::ext_workspace::{title_to_write, CommittedTitle};
use crate::db::entities::collab_message::{MessageKind, MessageState};
use crate::db::entities::collab_run::RunState;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::collab_service::{
    self as svc, NewAgent, Reserved, Sent, SessionRow, StoppedBy,
};
use crate::db::service::{conversation_stop_service, folder_service};
use crate::models::agent::AgentType;

/// The tools' names, as codeg-mcp serves them.
pub const START: &str = "start_agent";
pub const TELL: &str = "tell_agent";
pub const LIST: &str = "list_agents";
pub const STOP: &str = "stop_agent";

/// Most of a text in the list, in characters.
const LISTED_CHARS: usize = 200;
/// Of those that are done, the latest this many are listed in full.
const LISTED_DONE: usize = 20;

const REPORT_COMES: &str = "Its report comes to you as a new message. If you have nothing else \
to do, end your turn; do not poll.";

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

type Said = Result<Value, String>;

impl From<Said> for Answer {
    fn from(said: Said) -> Self {
        match said {
            Ok(value) => Self {
                text: value.to_string(),
                is_error: false,
            },
            Err(text) => Self {
                text,
                is_error: true,
            },
        }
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

fn listed(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(LISTED_CHARS) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

impl Collab {
    /// Answer a call of `tool`. Finishes once it began, whoever waits for it.
    pub async fn call(&self, caller: &Caller, tool: &str, args: &Value) -> Answer {
        let (this, caller) = (self.clone(), caller.clone());
        let (tool, args) = (tool.to_owned(), args.clone());
        let answer = tokio::spawn(async move { this.answer(&caller, &tool, &args).await });
        let answer = answer.await;
        answer.unwrap_or_else(|error| Err(format!("Codeg could not do this: {error}")).into())
    }

    async fn answer(&self, caller: &Caller, tool: &str, args: &Value) -> Answer {
        let root_id = match svc::root_of(self.db(), caller.conversation_id).await {
            Ok(root_id) => root_id,
            Err(error) => return Err(failed(error)).into(),
        };
        if tool != LIST && !self.runs(root_id).await {
            let why = "These agents are run by another Codeg on this computer now. Go on there.";
            return Err(why.to_owned()).into();
        }
        let enabled = self.config().enabled;
        if !enabled && (tool == START || tool == TELL) {
            let why = "Multi-agent collaboration is turned off in Codeg's settings.";
            return Err(why.to_owned()).into();
        }
        match tool {
            START => self.start(caller, args).await,
            TELL => self.tell(caller, args).await,
            LIST => self.list(caller).await,
            STOP => self.stop_named(caller, args).await,
            _ => Err(format!("There is no tool `{tool}`.")),
        }
        .into()
    }

    async fn start(&self, caller: &Caller, args: &Value) -> Said {
        let name = text_of(args, "name").ok_or("`name` is missing.")?;
        if let Some(why) = names::refusal(name) {
            return Err(why);
        }
        let task = text_of(args, "task").ok_or("`task` is missing.")?;
        let worktree = match text_of(args, "isolation") {
            None => false,
            Some("worktree") => true,
            Some(_) => return Err("`isolation` can only be `worktree`.".to_owned()),
        };
        let config = self.config();
        let _starting = self.is_starting(caller.conversation_id);
        let epoch = self.epoch_of(caller).await?;
        let launch = self.inner.starts.prepare(caller, args, &config).await?;
        let label = text_of(args, "title").map(listed);
        let title = label.clone().unwrap_or_else(|| listed(task));
        // Held until the row has it: an extension switched off meanwhile must
        // not have named it.
        let chosen = self.inner.starts.title(caller, &launch, title.clone()).await;
        let key = names::key_of(name);
        let new = NewAgent {
            parent_id: caller.conversation_id,
            name,
            name_key: &key,
            task,
            options: text_of(args, "options"),
            folder_id: launch.folder_id,
            agent_type: launch.agent_type,
            instance: Some(&launch.instance),
            label,
            title: title_to_write(chosen.as_ref(), Some(title)),
            assistant: launch.assistant.clone(),
            worktree,
            depth_limit: i32::try_from(config.depth_limit).unwrap_or(i32::MAX),
            parallel_limit: config.parallel_limit,
            epoch,
        };
        let reserved = svc::reserve(self.db(), new).await.map_err(failed)?;
        drop(chosen);
        let (id, run_id, root_id) = match reserved {
            Reserved::Yes {
                conversation,
                run_id,
                root_id,
            } => (conversation.id, run_id, root_id),
            Reserved::NameTaken(holder) => return Err(self.taken(caller, name, holder).await),
            Reserved::TooMany(running) => {
                let names = self.names_of(&running).await;
                return Err(format!(
                    "Not started: the limit of {} agents running at once is reached ({names}). \
                     Start it after one of them finishes, or give the work to one of them with \
                     `tell_agent`. Do not retry before then.",
                    config.parallel_limit
                ));
            }
            Reserved::TooDeep => {
                return Err("You may not start agents yourself: do the work, or say in your reply \
                            what should be handed to another agent."
                    .to_owned())
            }
            Reserved::Stopped => return Err("This conversation was stopped.".to_owned()),
            Reserved::ParentGone => return Err("This conversation was deleted.".to_owned()),
        };
        self.inner.starts.made(id, &launch).await;
        // The root's row may be new: it is this runtime's from now on.
        self.runs(root_id).await;
        self.changed(root_id).await;
        self.sessions().tell_lists(&[id, caller.conversation_id]).await;
        self.wake(id);
        let mut said = json!({
            "name": name,
            "status": "started",
            "run_id": run_id,
        });
        let mut note = REPORT_COMES.to_owned();
        if worktree {
            note.push_str(
                " It works on a copy of the last commit: changes you have not committed are not \
                 in it.",
            );
        }
        said["note"] = note.into();
        Ok(said)
    }

    async fn taken(&self, caller: &Caller, name: &str, holder: i32) -> String {
        let seen = self.reachable(caller).await.unwrap_or_default();
        let Some(row) = seen.iter().find(|(row, _)| row.conversation_id == holder) else {
            return format!("The name `{name}` is taken in this group of agents. Choose another.");
        };
        let status = match self.status(&row.0).await {
            Ok((status, _)) => json!(status).as_str().unwrap_or_default().to_owned(),
            Err(_) => "there".to_owned(),
        };
        format!(
            "There is an agent `{name}` already ({status}). Go on with it with `tell_agent`, or \
             choose another name."
        )
    }

    async fn names_of(&self, ids: &[i32]) -> String {
        let mut names = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(name) = svc::name_of(self.db(), *id).await {
                names.push(format!("`{name}`"));
            }
        }
        names.join(", ")
    }

    /// Everyone `caller` may write to, and how they are related: the one that
    /// started it, those that one started besides, and its own.
    async fn reachable(
        &self,
        caller: &Caller,
    ) -> Result<Vec<(SessionRow, &'static str)>, DbError> {
        let me = caller.conversation_id;
        let Some(own) = svc::session(self.db(), me).await? else {
            return Ok(Vec::new());
        };
        let members = svc::members(self.db(), own.root_id).await?;
        let ids = members.iter().map(|row| row.conversation_id);
        let gone: Vec<i32> = conversation::Entity::find()
            .filter(conversation::Column::Id.is_in(ids))
            .filter(conversation::Column::DeletedAt.is_not_null())
            .all(self.db())
            .await?
            .into_iter()
            .map(|row| row.id)
            .collect();
        let related = |row: &SessionRow| {
            if row.conversation_id == me || gone.contains(&row.conversation_id) {
                None
            } else if Some(row.conversation_id) == own.parent_id {
                Some("parent")
            } else if row.parent_id == Some(me) {
                Some("child")
            } else if own.parent_id.is_some() && row.parent_id == own.parent_id {
                Some("sibling")
            } else {
                None
            }
        };
        Ok(members
            .into_iter()
            .filter_map(|row| related(&row).map(|how| (row, how)))
            .collect())
    }

    async fn find(
        &self,
        caller: &Caller,
        args: &Value,
    ) -> Result<(SessionRow, &'static str), String> {
        let name = text_of(args, "name").ok_or("`name` is missing.")?;
        let key = names::key_of(name);
        let seen = self.reachable(caller).await.map_err(failed)?;
        let called = |row: &SessionRow, how: &str| match how {
            "parent" => PARENT.to_owned(),
            _ => row.name_key.clone().unwrap_or_default(),
        };
        if let Some(found) = seen.iter().find(|(row, how)| called(row, how) == key) {
            return Ok(found.clone());
        }
        if seen.is_empty() {
            return Err(format!(
                "There is no agent `{name}`: you have started none. `start_agent` starts one."
            ));
        }
        let names: Vec<String> = seen
            .iter()
            .map(|(row, how)| match *how {
                "parent" => format!("`{PARENT}`"),
                _ => format!("`{}`", row.name.as_deref().unwrap_or_default()),
            })
            .collect();
        Err(format!(
            "There is no agent `{name}` you can reach. There are: {}.",
            names.join(", ")
        ))
    }

    async fn tell(&self, caller: &Caller, args: &Value) -> Said {
        let text = text_of(args, "message").ok_or("`message` is missing.")?;
        let epoch = self.epoch_of(caller).await?;
        let (row, how) = self.find(caller, args).await?;
        let to = row.conversation_id;
        let from = (caller.conversation_id, epoch);
        let places = self.config().parallel_limit;
        let sent = match svc::tell(self.db(), from, to, text, places).await.map_err(failed)? {
            Sent::Yes(sent) => sent,
            Sent::TooMany(running) => {
                let names = self.names_of(&running).await;
                return Err(format!(
                    "Not sent: `{}` has finished, and the limit of {places} agents running at \
                     once is reached ({names}). Send it after one of them finishes. Do not retry \
                     before then.",
                    row.name.as_deref().unwrap_or_default()
                ));
            }
            Sent::Stopped => return Err("This conversation was stopped.".to_owned()),
        };
        self.changed(row.root_id).await;
        self.wake(to);
        let state = self.arrives(sent.id).await;
        let name = match how {
            "parent" => PARENT.to_owned(),
            _ => row.name.unwrap_or_default(),
        };
        let mut said = json!({
            "name": name,
            "status": if state == MessageState::Delivered { "delivered" } else { "accepted" },
            "message_id": sent.id,
        });
        let mut note = String::new();
        match state {
            MessageState::Delivered => {}
            MessageState::Sending => note.push_str("It is being handed over now."),
            // A notice says why.
            MessageState::Dropped => note.push_str("It could not be delivered."),
            MessageState::Pending => note.push_str(match self.sessions().look(to).await {
                _ if how == "parent" && row.paused_at.is_some() => {
                    "The user stopped it: your message arrives once they write to it."
                }
                Look::Running(_) => "It arrives once its present turn is over.",
                Look::Held => "It arrives as soon as it can take it.",
                _ => "It arrives as soon as it is open.",
            }),
        }
        if how != "parent" && state != MessageState::Dropped {
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(REPORT_COMES);
        }
        if !note.is_empty() {
            said["note"] = note.into();
        }
        Ok(said)
    }

    /// Wait a moment for message `id` to arrive.
    async fn arrives(&self, id: i32) -> MessageState {
        let until = tokio::time::Instant::now() + self.inner.timing.tell;
        loop {
            // Before looking: what moves meanwhile is heard.
            let moved = self.inner.moved.notified();
            let state = match svc::message(self.db(), id).await {
                Ok(Some(row)) => row.state,
                Ok(None) => return MessageState::Dropped,
                Err(error) => {
                    log("a message was not found again", id, &error);
                    return MessageState::Pending;
                }
            };
            let open = MessageState::OPEN.contains(&state);
            if !open || tokio::time::timeout_at(until, moved).await.is_err() {
                return state;
            }
        }
    }

    /// The caller's epoch: what it asks for is off if that moved meanwhile.
    async fn epoch_of(&self, caller: &Caller) -> Result<i32, String> {
        let own = svc::session(self.db(), caller.conversation_id).await.map_err(failed)?;
        Ok(own.map_or(0, |own| own.stop_epoch))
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
        let (row, how) = self.find(caller, args).await?;
        let name = row.name.clone().unwrap_or_default();
        if how != "child" {
            return Err("You can only stop agents you started yourself.".to_owned());
        }
        let run = svc::open_run_of(self.db(), row.conversation_id)
            .await
            .map_err(failed)?;
        let waiting = svc::inbox(self.db(), row.conversation_id)
            .await
            .map_err(failed)?;
        let below = svc::waits_for_agents(self.db(), row.conversation_id)
            .await
            .map_err(failed)?;
        if run.is_none() && waiting.is_empty() && !below {
            return Ok(json!({
                "name": name,
                "status": "idle",
                "note": "It was not working on anything.",
            }));
        }
        let stopped = self
            .stop(row.conversation_id, StoppedBy::Parent, false)
            .await
            .map_err(failed)?;
        let note = match stopped.never_started.contains(&row.conversation_id) {
            true => "It had not begun: it is gone, and its name is free.",
            false => "It keeps what it knows: a message sets it going again.",
        };
        Ok(json!({ "name": name, "status": "stopped", "note": note }))
    }

    /// How the agent of `row` stands, and since when.
    async fn status(
        &self,
        row: &SessionRow,
    ) -> Result<(AgentStatus, Option<svc::RunRow>), DbError> {
        let id = row.conversation_id;
        let run = svc::last_run_of(self.db(), id).await?;
        let open = run.as_ref().is_some_and(|run| run.state.is_open());
        let limit = open && conversation_stop_service::get(self.db(), id).await?.is_some();
        let user = match open {
            true => self
                .sessions()
                .last_step(id)
                .await
                .is_some_and(|step| step.waits_for_user.is_some()),
            false => false,
        };
        Ok((status_of(run.as_ref().map(|run| run.state), limit, user), run))
    }

    async fn list(&self, caller: &Caller) -> Said {
        let seen = self.reachable(caller).await.map_err(failed)?;
        let messages = match seen.first() {
            Some((row, _)) => svc::messages_in(self.db(), row.root_id).await.map_err(failed)?,
            None => Vec::new(),
        };
        let ids: Vec<i32> = seen.iter().map(|(row, _)| row.conversation_id).collect();
        let rows: HashMap<i32, conversation::Model> = conversation::Entity::find()
            .filter(conversation::Column::Id.is_in(ids))
            .all(self.db())
            .await
            .map_err(|error| failed(error.into()))?
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        let mut agents: Vec<(bool, chrono::DateTime<Utc>, Value)> = Vec::new();
        let mut works = false;
        for (row, how) in &seen {
            let Some(there) = rows.get(&row.conversation_id) else {
                continue;
            };
            let (done, at, entry) = self
                .listed(caller, row, how, there, &messages)
                .await
                .map_err(failed)?;
            works |= *how == "child" && !done;
            agents.push((done, at, entry));
        }
        // The latest first among the done, to say which are told in full.
        let mut done: Vec<chrono::DateTime<Utc>> =
            agents.iter().filter(|(done, ..)| *done).map(|(_, at, _)| *at).collect();
        done.sort_unstable_by(|a, b| b.cmp(a));
        let oldest = done.get(LISTED_DONE - 1).copied();
        let entries: Vec<Value> = agents
            .into_iter()
            .map(|(done, at, entry)| match oldest {
                Some(oldest) if done && at < oldest => {
                    let keep = ["name", "relation", "agent_type", "status", "title", "task"];
                    let mut entry = entry;
                    if let Some(entry) = entry.as_object_mut() {
                        entry.retain(|key, _| keep.contains(&key.as_str()));
                    }
                    entry
                }
                _ => entry,
            })
            .collect();
        let mut said = Map::new();
        if let Some(own) = svc::session(self.db(), caller.conversation_id)
            .await
            .map_err(failed)?
            .filter(|own| own.parent_id.is_some())
        {
            let there = conversation::Entity::find_by_id(own.conversation_id)
                .one(self.db())
                .await
                .map_err(|error| failed(error.into()))?;
            said.insert(
                "you".to_owned(),
                json!({
                    "name": own.name,
                    "agent_type": there.map(|row| row.agent_type),
                }),
            );
        }
        let none = entries.is_empty();
        said.insert("agents".to_owned(), entries.into());
        if works {
            let note = "Their reports come to you as new messages. If you have nothing else to \
                        do, end your turn; do not poll.";
            said.insert("note".to_owned(), note.into());
        } else if none {
            let note = "You have started no agents. `start_agent` starts one.";
            said.insert("note".to_owned(), note.into());
        }
        Ok(said.into())
    }

    async fn listed(
        &self,
        caller: &Caller,
        row: &SessionRow,
        how: &str,
        there: &conversation::Model,
        messages: &[svc::MessageRow],
    ) -> Result<(bool, chrono::DateTime<Utc>, Value), DbError> {
        let id = row.conversation_id;
        let now = Utc::now();
        let mut entry = Map::new();
        let unread = messages.iter().any(|m| {
            m.from_id == Some(caller.conversation_id)
                && m.to_id == id
                && m.kind == MessageKind::Message
                && MessageState::OPEN.contains(&m.state)
        });
        if how == "parent" {
            let step = self.sessions().last_step(id).await;
            let status = match (&step, self.sessions().look(id).await) {
                (Some(step), _) if step.waits_for_user.is_some() => "waiting_for_user",
                (_, Look::Running(_)) => "running",
                _ => "idle",
            };
            entry.insert("name".into(), PARENT.into());
            entry.insert("relation".into(), "parent".into());
            entry.insert("agent_type".into(), there.agent_type.clone().into());
            entry.insert("status".into(), status.into());
            if let Some(step) = step {
                entry.insert("status_for".into(), how_long(step.at, now).into());
            }
            if unread {
                entry.insert("your_message".into(), "It has not seen it yet.".into());
            }
            return Ok((false, now, entry.into()));
        }

        let (status, run) = self.status(row).await?;
        let since = run.as_ref().map_or(row.created_at, |run| run.state_at);
        let done = run.as_ref().is_none_or(|run| !run.state.is_open());
        entry.insert("name".into(), row.name.clone().into());
        entry.insert("relation".into(), how.into());
        entry.insert("agent_type".into(), there.agent_type.clone().into());
        entry.insert("status".into(), json!(status));
        entry.insert("status_for".into(), how_long(since, now).into());
        match (&row.title, &row.task) {
            (Some(title), _) => entry.insert("title".into(), title.clone().into()),
            (None, Some(task)) => entry.insert("task".into(), listed(task).into()),
            (None, None) => None,
        };
        if how == "child" {
            self.listed_child(caller, row, status, run.as_ref(), messages, &mut entry)
                .await?;
        }
        if let Some(folder) = folder_service::get_folder_by_id(self.db(), there.folder_id).await? {
            entry.insert("working_dir".into(), folder.path.into());
            if row.worktree_base.is_some() {
                if let Some(branch) = there.git_branch.clone().or(folder.git_branch) {
                    entry.insert("branch".into(), branch.into());
                }
            }
        }
        if unread {
            entry.insert("your_message".into(), "It has not seen it yet.".into());
        }
        Ok((done, since, entry.into()))
    }

    /// What only the one that started it is told.
    async fn listed_child(
        &self,
        caller: &Caller,
        row: &SessionRow,
        status: AgentStatus,
        run: Option<&svc::RunRow>,
        messages: &[svc::MessageRow],
        entry: &mut Map<String, Value>,
    ) -> Result<(), DbError> {
        let id = row.conversation_id;
        let latest = messages
            .iter()
            .rev()
            .find(|m| m.to_id == id && m.kind == MessageKind::Message);
        if let Some(latest) = latest {
            entry.insert("latest_request".into(), listed(&latest.body).into());
        }
        let Some(run) = run else {
            return Ok(());
        };
        if run.state.is_open() {
            if let Some(step) = self.sessions().last_step(id).await {
                let ago = how_long(step.at, Utc::now());
                if let Some(waits) = step.waits_for_user {
                    entry.insert("waiting_for".into(), listed(&waits).into());
                } else if let Some(what) = step.what {
                    let what = format!("{}, {ago} ago", listed(&what));
                    entry.insert("last_activity".into(), what.into());
                } else {
                    entry.insert("last_activity".into(), format!("{ago} ago").into());
                }
            }
            if status == AgentStatus::WaitingForLimit {
                let until = conversation_stop_service::get(self.db(), id)
                    .await?
                    .and_then(|stop| stop.until);
                let what = match until {
                    Some(until) => format!(
                        "its usage limit to reset, in {}",
                        how_long(Utc::now(), until)
                    ),
                    None => "a connection it can use".to_owned(),
                };
                entry.insert("waiting_for".into(), what.into());
            }
            return Ok(());
        }
        if let (RunState::Failed, Some(error)) = (run.state, &run.error) {
            entry.insert("error".into(), listed(error).into());
        }
        if let Some(by) = StoppedBy::of(run) {
            entry.insert("stopped_by".into(), by.as_str().into());
        }
        let on_its_way = messages.iter().any(|m| {
            m.kind == MessageKind::Report
                && m.run_id.as_deref() == Some(&run.id)
                && m.to_id == caller.conversation_id
                && MessageState::OPEN.contains(&m.state)
        });
        if on_its_way {
            entry.insert("report".into(), "It is on its way to you.".into());
        }
        Ok(())
    }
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
