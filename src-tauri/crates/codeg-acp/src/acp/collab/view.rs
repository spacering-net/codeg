//! What the interface shows of a tree of agents. The same for a conversation
//! that is open and one read from its history: a card names the run or the
//! message its call came back with, and finds it here.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Serialize;

use super::Collab;
use crate::db::entities::collab_message::{Channel, Dropped, MessageKind, MessageState};
use crate::db::entities::collab_run::RunState;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::collab_service::{self as svc, StoppedBy};
use crate::db::service::conversation_stop_service;
use crate::db::service::pending_question_service;

/// The channel a change to a tree goes out on, as [`CollabChanged`].
pub const COLLAB_CHANGED_EVENT: &str = "collab://changed";

/// The tree of `root_id` changed: whoever shows it reads it again.
#[derive(Debug, Clone, Serialize)]
pub struct CollabChanged {
    pub root_id: i32,
}

/// Most of a text that goes into a view, in bytes. All of it is in the
/// agent's own conversation.
const TEXT_CAP: usize = 4 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct CollabTree {
    pub root_id: i32,
    /// The user stopped the root, and its agents' reports wait.
    pub root_paused: bool,
    pub agents: Vec<AgentView>,
    pub runs: Vec<RunView>,
    pub messages: Vec<MessageView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    WaitingForUser,
    WaitingForLimit,
    WaitingForAgents,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentView {
    pub conversation_id: i32,
    pub parent_id: i32,
    pub name: String,
    pub agent_type: String,
    pub bot_uid: Option<String>,
    /// What it is for in a few words, where that was given.
    pub title: Option<String>,
    pub task: String,
    pub options: Option<String>,
    pub status: AgentStatus,
    pub since: DateTime<Utc>,
    pub deleted: bool,
    pub run_id: Option<String>,
    /// The connection it is open on, for its live view and its cards.
    pub connection_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunView {
    pub id: String,
    pub conversation_id: i32,
    pub state: RunState,
    pub request: String,
    /// The tool calls its turns so far have finished.
    pub steps: i32,
    pub reply: Option<String>,
    pub error: Option<String>,
    pub stopped_by: Option<StoppedBy>,
    pub denied: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageView {
    pub id: i32,
    pub from_id: Option<i32>,
    pub to_id: i32,
    pub kind: MessageKind,
    pub run_id: Option<String>,
    pub state: MessageState,
    pub dropped: Option<Dropped>,
    pub channel: Option<Channel>,
    pub delivery_id: Option<String>,
}

fn short(text: &str) -> String {
    svc::capped(text, TEXT_CAP)
}

/// How an agent stands, from what is kept: its last run, and what holds it up.
pub(super) fn status_of(
    run: Option<RunState>,
    waits_for_limit: bool,
    waits_for_user: bool,
) -> AgentStatus {
    match run {
        Some(RunState::Starting | RunState::Running) if waits_for_user => {
            AgentStatus::WaitingForUser
        }
        Some(RunState::Starting | RunState::Running) if waits_for_limit => {
            AgentStatus::WaitingForLimit
        }
        Some(RunState::Starting | RunState::Running) => AgentStatus::Running,
        Some(RunState::WaitingForAgents) => AgentStatus::WaitingForAgents,
        Some(RunState::Failed) => AgentStatus::Failed,
        Some(RunState::Stopped) => AgentStatus::Stopped,
        Some(RunState::Completed) | None => AgentStatus::Completed,
    }
}

impl Collab {
    /// The tree `conversation_id` is in; `None` when it is in none.
    #[codeg_macros::boxed_async]
    pub async fn tree(&self, conversation_id: i32) -> Result<Option<CollabTree>, DbError> {
        let Some(own) = svc::session(self.db(), conversation_id).await? else {
            return Ok(None);
        };
        let root_id = own.root_id;
        let members = svc::members(self.db(), root_id).await?;
        // A question to the user has a row for the root as well.
        if members.iter().all(|row| row.parent_id.is_none()) {
            return Ok(None);
        }
        let runs = svc::runs_in(self.db(), root_id).await?;
        let messages = svc::messages_in(self.db(), root_id).await?;
        let ids: Vec<i32> = members.iter().map(|row| row.conversation_id).collect();
        let rows: HashMap<i32, conversation::Model> = conversation::Entity::find()
            .filter(conversation::Column::Id.is_in(ids))
            .all(self.db())
            .await?
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        let last: HashMap<i32, &svc::RunRow> =
            runs.iter().map(|run| (run.conversation_id, run)).collect();

        let mut agents = Vec::new();
        for row in &members {
            let id = row.conversation_id;
            let (Some(parent_id), Some(there)) = (row.parent_id, rows.get(&id)) else {
                continue;
            };
            let run = last.get(&id).copied();
            let open = run.is_some_and(|run| run.state.is_open());
            let step = match open {
                true => self.sessions().last_step(id).await,
                false => None,
            };
            let limit = open && conversation_stop_service::get(self.db(), id).await?.is_some();
            let user = step.is_some_and(|step| step.waits_for_user.is_some());
            agents.push(AgentView {
                conversation_id: id,
                parent_id,
                name: row.name.clone().unwrap_or_default(),
                agent_type: there.agent_type.clone(),
                bot_uid: there.bot_uid.clone(),
                title: row.title.clone(),
                task: short(row.task.as_deref().unwrap_or_default()),
                options: row.options.clone(),
                status: status_of(run.map(|run| run.state), limit, user),
                since: run.map_or(row.created_at, |run| run.state_at),
                deleted: there.deleted_at.is_some(),
                run_id: run.map(|run| run.id.clone()),
                connection_id: self.sessions().connection_of(id).await,
            });
        }
        let root = members.iter().find(|row| row.conversation_id == root_id);
        Ok(Some(CollabTree {
            root_id,
            root_paused: root.is_some_and(|row| row.paused_at.is_some()),
            agents,
            runs: runs
                .iter()
                .map(|run| RunView {
                    id: run.id.clone(),
                    conversation_id: run.conversation_id,
                    state: run.state,
                    request: short(&run.request),
                    steps: run.steps,
                    reply: run.reply.as_deref().map(short),
                    error: run.error.as_deref().map(short),
                    stopped_by: StoppedBy::of(run),
                    denied: svc::denied_of(run),
                    created_at: run.created_at,
                    ended_at: run.ended_at,
                })
                .collect(),
            messages: messages
                .into_iter()
                .map(|row| MessageView {
                    id: row.id,
                    from_id: row.from_id,
                    to_id: row.to_id,
                    kind: row.kind,
                    run_id: row.run_id,
                    state: row.state,
                    dropped: row.dropped,
                    channel: row.channel,
                    delivery_id: row.delivery_id,
                })
                .collect(),
        }))
    }

    /// How many agents have work left.
    #[codeg_macros::boxed_async]
    pub async fn running(&self) -> usize {
        svc::open_runs(self.db()).await.map_or(0, |runs| runs.len())
    }

    /// Which conversations of the user's have work left with their agents, and
    /// which of them wait for the user's answer to a question.
    #[codeg_macros::boxed_async]
    pub async fn at_work(&self) -> Result<AtWork, DbError> {
        let runs = svc::open_runs(self.db()).await?;
        let asking = pending_question_service::all_open(self.db()).await?;
        Ok(AtWork {
            roots: runs.iter().map(|run| run.root_id).collect(),
            asking: asking.iter().map(|row| row.conversation_id).collect(),
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AtWork {
    pub roots: HashSet<i32>,
    pub asking: HashSet<i32>,
}
