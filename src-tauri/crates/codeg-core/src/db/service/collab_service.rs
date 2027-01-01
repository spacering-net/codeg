//! Agents that start one another: who they are to each other
//! (`collab_session`), what each works on (`collab_run`) and what goes between
//! them (`collab_message`). The only writer of the three.
//!
//! Whatever has to hold together is one transaction here: a name, a place
//! among those that run and the conversation that takes them; the end of a run
//! and its reports; a stop and all it stops. What is live (connections, turns)
//! is `acp::collab`'s.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::Utc;
use codeg_protocol::agent::AgentInstanceId;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    ExprTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use serde::{Deserialize, Serialize};

use super::{conversation_service, conversation_stop_service};
use crate::acp::delegation::link::AssistantLink;
use crate::db::begin_write;
use crate::db::entities::collab_message::{
    self as message, Channel, Dropped, MessageKind, MessageState,
};
use crate::db::entities::collab_run::{self as run, RunState};
use crate::db::entities::collab_session as session;
use crate::db::entities::conversation::{self, ConversationKind};
use crate::db::entities::pending_question::{self, QuestionState};
use crate::db::error::DbError;
use crate::models::agent::AgentType;

pub use message::Model as MessageRow;
pub use run::Model as RunRow;
pub use session::Model as SessionRow;

/// Most of a reply or a message that is kept and passed on, in bytes.
pub const BODY_CAP: usize = 64 * 1024;

/// Who stopped a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoppedBy {
    /// The user, in its conversation or by deleting it.
    User,
    /// The agent that started it, or one above.
    Parent,
    /// The work as a whole was over: its result was handed in, it was called
    /// off, or its conversation was deleted.
    Settled,
}

impl StoppedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Parent => "parent",
            Self::Settled => "settled",
        }
    }

    pub fn of(row: &RunRow) -> Option<Self> {
        match row.stopped_by.as_deref()? {
            "user" => Some(Self::User),
            "parent" => Some(Self::Parent),
            "settled" => Some(Self::Settled),
            _ => None,
        }
    }
}

/// Keep the beginning of `text`, whole characters within `cap` bytes, and say
/// that the rest is missing.
pub fn capped(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_owned();
    }
    const MARK: &str = "\n[… cut here: it was too long to pass on whole]";
    let mut end = cap.saturating_sub(MARK.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MARK}", &text[..end])
}

fn ids_of(raw: &str) -> Vec<i32> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn ids_json(ids: &[i32]) -> String {
    serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned())
}

/// Who hears how `row` came out.
pub fn recipients_of(row: &RunRow) -> Vec<i32> {
    ids_of(&row.recipients)
}

/// What nobody approved while `row` ran.
pub fn denied_of(row: &RunRow) -> Vec<String> {
    row.denied
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

pub async fn session<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<SessionRow>, DbError> {
    Ok(session::Entity::find_by_id(conversation_id).one(conn).await?)
}

/// The root of the tree `conversation_id` is in; itself when it is in none.
pub async fn root_of<C: ConnectionTrait>(conn: &C, conversation_id: i32) -> Result<i32, DbError> {
    let row = session(conn, conversation_id).await?;
    Ok(row.map_or(conversation_id, |row| row.root_id))
}

/// [`root_of`], for something about to be kept of the tree: its row is there
/// after this, so that a runtime can have the tree.
pub async fn ensure_root(conn: &DatabaseConnection, conversation_id: i32) -> Result<i32, DbError> {
    if let Some(row) = session(conn, conversation_id).await? {
        return Ok(row.root_id);
    }
    let txn = begin_write(conn).await?;
    let row = ensure_session(&txn, conversation_id).await?;
    txn.commit().await?;
    Ok(row.root_id)
}

/// How many conversations started `conversation_id`, one the other, before
/// trees were kept.
async fn depth_of<C: ConnectionTrait>(conn: &C, conversation_id: i32) -> Result<i32, DbError> {
    let mut depth = 0;
    let mut at = conversation_id;
    let mut seen = HashSet::new();
    while seen.insert(at) {
        let row = conversation::Entity::find_by_id(at).one(conn).await?;
        match row {
            Some(row) if row.kind == ConversationKind::Delegate => match row.parent_id {
                Some(parent) => {
                    depth += 1;
                    at = parent;
                }
                None => break,
            },
            _ => break,
        }
    }
    Ok(depth)
}

/// The row of `conversation_id`, made the root of a tree of its own when it
/// is in none.
async fn ensure_session<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<SessionRow, DbError> {
    if let Some(row) = session(conn, conversation_id).await? {
        return Ok(row);
    }
    let depth = depth_of(conn, conversation_id).await?;
    let row = session::ActiveModel {
        conversation_id: Set(conversation_id),
        root_id: Set(conversation_id),
        parent_id: Set(None),
        depth: Set(depth),
        name: Set(None),
        name_key: Set(None),
        title: Set(None),
        task: Set(None),
        options: Set(None),
        worktree_base: Set(None),
        worktree_branch: Set(None),
        paused_at: Set(None),
        stop_epoch: Set(0),
        owner: Set(None),
        created_at: Set(Utc::now()),
    };
    Ok(row.insert(conn).await?)
}

/// Every conversation of the tree of `root_id`, the root included, the oldest
/// first. Deleted ones are in it too.
pub async fn members<C: ConnectionTrait>(
    conn: &C,
    root_id: i32,
) -> Result<Vec<SessionRow>, DbError> {
    Ok(session::Entity::find()
        .filter(session::Column::RootId.eq(root_id))
        .order_by_asc(session::Column::ConversationId)
        .all(conn)
        .await?)
}

/// `conversation_id` and all below it, itself first.
async fn subtree<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Vec<SessionRow>, DbError> {
    let Some(top) = session(conn, conversation_id).await? else {
        return Ok(Vec::new());
    };
    let mut by_parent: HashMap<i32, Vec<SessionRow>> = HashMap::new();
    for row in members(conn, top.root_id).await? {
        if let Some(parent) = row.parent_id {
            by_parent.entry(parent).or_default().push(row);
        }
    }
    let mut out = vec![top];
    let mut at = 0;
    while at < out.len() {
        let below = by_parent.remove(&out[at].conversation_id).unwrap_or_default();
        out.extend(below);
        at += 1;
    }
    Ok(out)
}

/// An agent about to be started.
pub struct NewAgent<'a> {
    pub parent_id: i32,
    pub name: &'a str,
    pub name_key: &'a str,
    pub task: &'a str,
    pub options: Option<&'a str>,
    pub folder_id: i32,
    pub agent_type: AgentType,
    pub instance: Option<&'a AgentInstanceId>,
    /// What it is for in a few words, as the one that starts it puts it.
    pub label: Option<String>,
    /// Its conversation's.
    pub title: Option<String>,
    /// The assistant it runs as.
    pub assistant: Option<AssistantLink>,
    /// It works in a worktree of its own, made as it is opened.
    pub worktree: bool,
    pub depth_limit: i32,
    /// How many of the tree may run at once.
    pub parallel_limit: usize,
    /// The parent's epoch as it was asked for: a stop since then keeps it from
    /// being started.
    pub epoch: i32,
}

#[derive(Debug)]
pub enum Reserved {
    Yes {
        conversation: Box<conversation::Model>,
        run_id: String,
        root_id: i32,
    },
    /// By this conversation.
    NameTaken(i32),
    /// These run already.
    TooMany(Vec<i32>),
    /// Agents there may not start others.
    TooDeep,
    ParentGone,
    /// The parent was stopped since it asked.
    Stopped,
}

/// Take the name and a place among those that run, and make the conversation
/// with its first run and its task: all of it, or nothing.
pub async fn reserve(conn: &DatabaseConnection, new: NewAgent<'_>) -> Result<Reserved, DbError> {
    let txn = begin_write(conn).await?;
    let parent = conversation::Entity::find_by_id(new.parent_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(&txn)
        .await?;
    if parent.is_none() {
        return Ok(Reserved::ParentGone);
    }
    let parent = ensure_session(&txn, new.parent_id).await?;
    if parent.stop_epoch != new.epoch {
        return Ok(Reserved::Stopped);
    }
    if parent.depth + 1 > new.depth_limit {
        return Ok(Reserved::TooDeep);
    }
    let holder = session::Entity::find()
        .filter(session::Column::RootId.eq(parent.root_id))
        .filter(session::Column::NameKey.eq(new.name_key))
        .one(&txn)
        .await?;
    if let Some(holder) = holder {
        return Ok(Reserved::NameTaken(holder.conversation_id));
    }
    let running = running_in(&txn, parent.root_id).await?;
    if running.len() >= new.parallel_limit {
        return Ok(Reserved::TooMany(running));
    }

    let task = capped(new.task, BODY_CAP);
    let row = conversation_service::create_child(
        &txn,
        new.parent_id,
        new.folder_id,
        new.agent_type,
        new.instance,
        new.title,
        new.assistant,
    )
    .await?;
    if new.label.is_some() {
        // Given on purpose: no title the agent finds for itself takes its place.
        conversation::Entity::update_many()
            .col_expr(conversation::Column::TitleLocked, Expr::value(true))
            .filter(conversation::Column::Id.eq(row.id))
            .exec(&txn)
            .await?;
    }
    let now = Utc::now();
    session::ActiveModel {
        conversation_id: Set(row.id),
        root_id: Set(parent.root_id),
        parent_id: Set(Some(new.parent_id)),
        depth: Set(parent.depth + 1),
        name: Set(Some(new.name.to_owned())),
        name_key: Set(Some(new.name_key.to_owned())),
        title: Set(new.label.clone()),
        task: Set(Some(task.clone())),
        options: Set(new.options.map(str::to_owned)),
        worktree_base: Set(new.worktree.then(String::new)),
        worktree_branch: Set(None),
        paused_at: Set(None),
        stop_epoch: Set(0),
        owner: Set(None),
        created_at: Set(now),
    }
    .insert(&txn)
    .await?;
    let run_id = open_run(
        &txn,
        row.id,
        parent.root_id,
        RunState::Starting,
        &task,
        &[new.parent_id],
    )
    .await?;
    put(
        &txn,
        NewMessage {
            run_id: Some(run_id.clone()),
            ..NewMessage::new(parent.root_id, Some(new.parent_id), row.id, MessageKind::Task, task)
        },
    )
    .await?;
    txn.commit().await?;
    Ok(Reserved::Yes {
        conversation: Box::new(row),
        run_id,
        root_id: parent.root_id,
    })
}

/// Whether the worktree `row` works in is still to be made.
pub fn wants_worktree(row: &SessionRow) -> bool {
    row.worktree_base.as_deref() == Some("")
}

/// Where its own worktree began, once it is made.
pub async fn set_worktree(
    conn: &DatabaseConnection,
    conversation_id: i32,
    folder_id: i32,
    base: &str,
    branch: &str,
) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    session::Entity::update_many()
        .col_expr(session::Column::WorktreeBase, Expr::value(base))
        .col_expr(session::Column::WorktreeBranch, Expr::value(branch))
        .filter(session::Column::ConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;
    conversation::Entity::update_many()
        .col_expr(conversation::Column::FolderId, Expr::value(folder_id))
        .col_expr(conversation::Column::GitBranch, Expr::value(branch))
        .filter(conversation::Column::Id.eq(conversation_id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

/// Its name is free again. For one whose conversation is deleted.
async fn free_name<C: ConnectionTrait>(conn: &C, conversation_id: i32) -> Result<(), DbError> {
    session::Entity::update_many()
        .col_expr(session::Column::NameKey, Expr::value(Option::<String>::None))
        .filter(session::Column::ConversationId.eq(conversation_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// The user goes on in `conversation_id`. Whether it was stopped till now.
pub async fn resume_by_user<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<bool, DbError> {
    let done = session::Entity::update_many()
        .col_expr(
            session::Column::PausedAt,
            Expr::value(Option::<sea_orm::prelude::DateTimeUtc>::None),
        )
        .filter(session::Column::ConversationId.eq(conversation_id))
        .filter(session::Column::PausedAt.is_not_null())
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// How often `conversation_id` was stopped: what was begun under another number
/// is called off.
pub async fn stop_epoch<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<i32, DbError> {
    let row = session(conn, conversation_id).await?;
    Ok(row.map_or(0, |row| row.stop_epoch))
}

/// The user stopped `conversation_id`, which is in no tree: its questions are
/// closed, one that is just being asked isn't kept, and whoever waits for its
/// work to end sees that they did.
pub async fn stop_alone(conn: &DatabaseConnection, conversation_id: i32) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    ensure_session(&txn, conversation_id).await?;
    pause_root(&txn, conversation_id).await?;
    close_questions(&txn, conversation_id).await?;
    txn.commit().await?;
    Ok(())
}

/// The user stopped the root of a tree: nothing starts a turn there until they
/// write to it. The agents under it go on.
pub async fn pause_root<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<bool, DbError> {
    let done = session::Entity::update_many()
        .col_expr(session::Column::PausedAt, Expr::value(Utc::now()))
        .col_expr(
            session::Column::StopEpoch,
            Expr::col(session::Column::StopEpoch).add(1),
        )
        .filter(session::Column::ConversationId.eq(conversation_id))
        .filter(session::Column::ParentId.is_null())
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

async fn open_run<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    root_id: i32,
    state: RunState,
    request: &str,
    recipients: &[i32],
) -> Result<String, DbError> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    run::ActiveModel {
        id: Set(id.clone()),
        conversation_id: Set(conversation_id),
        root_id: Set(root_id),
        state: Set(state),
        request: Set(request.to_owned()),
        recipients: Set(ids_json(recipients)),
        user_spoke: Set(false),
        nudged: Set(false),
        steps: Set(0),
        reply: Set(None),
        error: Set(None),
        stopped_by: Set(None),
        denied: Set(None),
        created_at: Set(now),
        state_at: Set(now),
        ended_at: Set(None),
    }
    .insert(conn)
    .await?;
    Ok(id)
}

pub async fn run<C: ConnectionTrait>(conn: &C, run_id: &str) -> Result<Option<RunRow>, DbError> {
    Ok(run::Entity::find_by_id(run_id).one(conn).await?)
}

/// What `conversation_id` works on now.
pub async fn open_run_of<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<RunRow>, DbError> {
    Ok(run::Entity::find()
        .filter(run::Column::ConversationId.eq(conversation_id))
        .filter(run::Column::State.is_in(RunState::OPEN))
        .one(conn)
        .await?)
}

/// What `conversation_id` worked on last, or works on now.
pub async fn last_run_of<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<RunRow>, DbError> {
    Ok(run::Entity::find()
        .filter(run::Column::ConversationId.eq(conversation_id))
        .order_by_desc(run::Column::CreatedAt)
        .one(conn)
        .await?)
}

/// Every run of the tree of `root_id`, the oldest first.
pub async fn runs_in<C: ConnectionTrait>(conn: &C, root_id: i32) -> Result<Vec<RunRow>, DbError> {
    Ok(run::Entity::find()
        .filter(run::Column::RootId.eq(root_id))
        .order_by_asc(run::Column::CreatedAt)
        .all(conn)
        .await?)
}

/// Every open run of the trees a runtime runs, for its start.
pub async fn open_runs<C: ConnectionTrait>(conn: &C) -> Result<Vec<RunRow>, DbError> {
    Ok(run::Entity::find()
        .filter(run::Column::State.is_in(RunState::OPEN))
        .all(conn)
        .await?)
}

/// The agents of the tree that take one of the places: those that run, and
/// those a message is about to set going.
async fn running_in<C: ConnectionTrait>(conn: &C, root_id: i32) -> Result<Vec<i32>, DbError> {
    let mut taken: BTreeSet<i32> = run::Entity::find()
        .filter(run::Column::RootId.eq(root_id))
        .filter(run::Column::State.is_in([RunState::Starting, RunState::Running]))
        .select_only()
        .column(run::Column::ConversationId)
        .into_tuple::<i32>()
        .all(conn)
        .await?
        .into_iter()
        .collect();
    let woken = message::Entity::find()
        .filter(message::Column::RootId.eq(root_id))
        .filter(message::Column::ToId.ne(root_id))
        .filter(message::Column::Kind.eq(MessageKind::Message))
        .filter(message::Column::State.eq(MessageState::Pending))
        .select_only()
        .column(message::Column::ToId)
        .into_tuple::<i32>()
        .all(conn)
        .await?;
    taken.extend(woken);
    Ok(taken.into_iter().collect())
}

/// Move an open run from one of `from` to `to`, keeping what its turn said.
pub async fn move_run<C: ConnectionTrait>(
    conn: &C,
    run_id: &str,
    from: &[RunState],
    to: RunState,
    reply: Option<&str>,
) -> Result<bool, DbError> {
    let mut update = run::Entity::update_many()
        .col_expr(run::Column::State, Expr::value(to))
        .col_expr(run::Column::StateAt, Expr::value(Utc::now()))
        .filter(run::Column::Id.eq(run_id))
        .filter(run::Column::State.is_in(from.iter().copied()));
    if let Some(reply) = reply {
        update = update.col_expr(run::Column::Reply, Expr::value(capped(reply, BODY_CAP)));
    }
    Ok(update.exec(conn).await?.rows_affected > 0)
}

/// A turn of the run ended that finished `steps` tool calls.
pub async fn add_steps<C: ConnectionTrait>(
    conn: &C,
    run_id: &str,
    steps: usize,
) -> Result<(), DbError> {
    if steps == 0 {
        return Ok(());
    }
    let steps = i32::try_from(steps).unwrap_or(i32::MAX);
    run::Entity::update_many()
        .col_expr(run::Column::Steps, Expr::col(run::Column::Steps).add(steps))
        .filter(run::Column::Id.eq(run_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// The user wrote to the agent while it worked.
pub async fn note_user_spoke<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<(), DbError> {
    run::Entity::update_many()
        .col_expr(run::Column::UserSpoke, Expr::value(true))
        .filter(run::Column::ConversationId.eq(conversation_id))
        .filter(run::Column::State.is_in(RunState::OPEN))
        .exec(conn)
        .await?;
    Ok(())
}

/// Nobody approved `what` in time.
pub async fn note_denied(
    conn: &DatabaseConnection,
    conversation_id: i32,
    what: &str,
) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    if let Some(row) = open_run_of(&txn, conversation_id).await? {
        let mut denied = denied_of(&row);
        denied.push(capped(what, 500));
        let denied = serde_json::to_string(&denied)
            .map_err(|e| DbError::Validation(format!("denied: {e}")))?;
        run::Entity::update_many()
            .col_expr(run::Column::Denied, Expr::value(denied))
            .filter(run::Column::Id.eq(row.id))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Tell the run once to go on: whether this is that once.
pub async fn nudge(conn: &DatabaseConnection, run: &RunRow, text: &str) -> Result<bool, DbError> {
    let txn = begin_write(conn).await?;
    let done = run::Entity::update_many()
        .col_expr(run::Column::Nudged, Expr::value(true))
        .col_expr(run::Column::State, Expr::value(RunState::WaitingForAgents))
        .col_expr(run::Column::StateAt, Expr::value(Utc::now()))
        .filter(run::Column::Id.eq(run.id.clone()))
        .filter(run::Column::Nudged.eq(false))
        .filter(run::Column::State.eq(RunState::Running))
        .exec(&txn)
        .await?;
    if done.rows_affected == 0 {
        return Ok(false);
    }
    let to = run.conversation_id;
    let about = session(&txn, to).await?.and_then(|row| row.name);
    put(
        &txn,
        NewMessage {
            about,
            ..NewMessage::new(run.root_id, None, to, MessageKind::Notice, text.to_owned())
        },
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// How a run came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    Completed(String),
    /// Why, and what the agent had said.
    Failed {
        error: String,
        reply: Option<String>,
    },
}

/// End an open run and write the report to each who hears of it, in one step.
/// `None` when it had ended already. Returns who got one.
pub async fn finish_run(
    conn: &DatabaseConnection,
    run_id: &str,
    end: RunEnd,
) -> Result<Option<Vec<i32>>, DbError> {
    finish_run_from(conn, run_id, &RunState::OPEN, end).await
}

/// [`finish_run`], for one that is in one of `states`.
pub async fn finish_run_from(
    conn: &DatabaseConnection,
    run_id: &str,
    states: &[RunState],
    end: RunEnd,
) -> Result<Option<Vec<i32>>, DbError> {
    let txn = begin_write(conn).await?;
    let told = finish_run_in(&txn, run_id, states, end).await?;
    txn.commit().await?;
    Ok(told)
}

async fn finish_run_in<C: ConnectionTrait>(
    txn: &C,
    run_id: &str,
    states: &[RunState],
    end: RunEnd,
) -> Result<Option<Vec<i32>>, DbError> {
    let Some(row) = run(txn, run_id).await?.filter(|row| states.contains(&row.state)) else {
        return Ok(None);
    };
    let (state, reply, error) = match end {
        RunEnd::Completed(reply) => (RunState::Completed, Some(reply), None),
        RunEnd::Failed { error, reply } => {
            let reply = reply.or_else(|| row.reply.clone());
            (RunState::Failed, reply, Some(error))
        }
    };
    let reply = reply.map(|text| capped(&text, BODY_CAP));
    let error = error.map(|text| capped(&text, BODY_CAP));
    let body = match (&error, &reply) {
        (Some(error), Some(reply)) if !reply.trim().is_empty() => {
            capped(&format!("{error}\n\nIts last words:\n{reply}"), BODY_CAP)
        }
        (Some(error), _) => error.clone(),
        (None, reply) => reply.clone().unwrap_or_default(),
    };
    let now = Utc::now();
    run::Entity::update_many()
        .col_expr(run::Column::State, Expr::value(state))
        .col_expr(run::Column::Reply, Expr::value(reply))
        .col_expr(run::Column::Error, Expr::value(error))
        .col_expr(run::Column::StateAt, Expr::value(now))
        .col_expr(run::Column::EndedAt, Expr::value(now))
        .filter(run::Column::Id.eq(run_id))
        .exec(txn)
        .await?;
    let to = heard_by(txn, row.conversation_id, recipients_of(&row)).await?;
    for id in &to {
        put(
            txn,
            NewMessage {
                run_id: Some(row.id.clone()),
                ..NewMessage::new(
                    row.root_id,
                    Some(row.conversation_id),
                    *id,
                    MessageKind::Report,
                    body.clone(),
                )
            },
        )
        .await?;
    }
    Ok(Some(to))
}

/// `recipients` that are still there; whose are not, the parent of
/// `conversation_id` stands in for.
async fn heard_by<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    recipients: Vec<i32>,
) -> Result<Vec<i32>, DbError> {
    let there = |id: i32| async move {
        // One without its name is just being deleted.
        let own = session(conn, id).await?;
        if own.is_some_and(|own| own.parent_id.is_some() && own.name_key.is_none()) {
            return Ok(false);
        }
        Ok::<_, DbError>(
            conversation::Entity::find_by_id(id)
                .filter(conversation::Column::DeletedAt.is_null())
                .count(conn)
                .await?
                > 0,
        )
    };
    let parent = session(conn, conversation_id).await?.and_then(|row| row.parent_id);
    let mut out = BTreeSet::new();
    for id in recipients {
        if there(id).await? {
            out.insert(id);
        } else if let Some(parent) = parent {
            if there(parent).await? {
                out.insert(parent);
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// The agent never got its task: its conversation is gone and its name free,
/// and the one that asked for it is told why.
pub async fn fail_start(
    conn: &DatabaseConnection,
    conversation_id: i32,
    why: &str,
) -> Result<bool, DbError> {
    let txn = begin_write(conn).await?;
    let Some(row) = open_run_of(&txn, conversation_id).await? else {
        return Ok(false);
    };
    let Some(own) = session(&txn, conversation_id).await? else {
        return Ok(false);
    };
    let name = own.name.unwrap_or_default();
    end_as_stopped(&txn, &row.id, RunState::Failed, None, Some(why)).await?;
    let lost = drop_open(&txn, conversation_id).await?;
    let others: BTreeSet<i32> = lost
        .iter()
        .filter(|m| m.kind == MessageKind::Message)
        .filter_map(|m| m.from_id)
        .filter(|from| Some(*from) != own.parent_id)
        .collect();
    for other in others {
        put(
            &txn,
            NewMessage {
                about: Some(name.clone()),
                ..NewMessage::new(
                    row.root_id,
                    None,
                    other,
                    MessageKind::Notice,
                    format!(
                        "Your message to `{name}` was not delivered: it could not be started."
                    ),
                )
            },
        )
        .await?;
    }
    if let Some(parent) = own.parent_id {
        put(
            &txn,
            NewMessage {
                about: Some(name.clone()),
                ..NewMessage::new(
                    row.root_id,
                    None,
                    parent,
                    MessageKind::Notice,
                    format!(
                        "`{name}` could not be started: {why}\nNothing was done, and the name is \
                         free."
                    ),
                )
            },
        )
        .await?;
    }
    remove_conversation(&txn, conversation_id).await?;
    txn.commit().await?;
    Ok(true)
}

async fn remove_conversation<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<(), DbError> {
    free_name(conn, conversation_id).await?;
    conversation::Entity::update_many()
        .col_expr(conversation::Column::DeletedAt, Expr::value(Utc::now()))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(())
}

async fn end_as_stopped<C: ConnectionTrait>(
    conn: &C,
    run_id: &str,
    state: RunState,
    by: Option<StoppedBy>,
    error: Option<&str>,
) -> Result<(), DbError> {
    let now = Utc::now();
    run::Entity::update_many()
        .col_expr(run::Column::State, Expr::value(state))
        .col_expr(run::Column::StoppedBy, Expr::value(by.map(StoppedBy::as_str)))
        .col_expr(run::Column::Error, Expr::value(error))
        .col_expr(run::Column::StateAt, Expr::value(now))
        .col_expr(run::Column::EndedAt, Expr::value(now))
        .filter(run::Column::Id.eq(run_id))
        .filter(run::Column::State.is_in(RunState::OPEN))
        .exec(conn)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

struct NewMessage {
    root_id: i32,
    from_id: Option<i32>,
    to_id: i32,
    kind: MessageKind,
    body: String,
    about: Option<String>,
    run_id: Option<String>,
    question_id: Option<String>,
}

impl NewMessage {
    fn new(
        root_id: i32,
        from_id: Option<i32>,
        to_id: i32,
        kind: MessageKind,
        body: String,
    ) -> Self {
        Self {
            root_id,
            from_id,
            to_id,
            kind,
            body,
            about: None,
            run_id: None,
            question_id: None,
        }
    }
}

async fn put<C: ConnectionTrait>(conn: &C, new: NewMessage) -> Result<MessageRow, DbError> {
    let row = message::ActiveModel {
        root_id: Set(new.root_id),
        from_id: Set(new.from_id),
        to_id: Set(new.to_id),
        kind: Set(new.kind),
        body: Set(new.body),
        about: Set(new.about),
        run_id: Set(new.run_id),
        question_id: Set(new.question_id),
        state: Set(MessageState::Pending),
        dropped: Set(None),
        delivery_id: Set(None),
        lost_delivery_id: Set(None),
        channel: Set(None),
        epoch: Set(0),
        again: Set(false),
        created_at: Set(Utc::now()),
        settled_at: Set(None),
        ..Default::default()
    };
    Ok(row.insert(conn).await?)
}

pub async fn message<C: ConnectionTrait>(
    conn: &C,
    id: i32,
) -> Result<Option<MessageRow>, DbError> {
    Ok(message::Entity::find_by_id(id).one(conn).await?)
}

#[derive(Debug)]
pub enum Sent {
    Yes(Box<MessageRow>),
    /// The one it is for has finished, and there is no place for it to go on:
    /// these run.
    TooMany(Vec<i32>),
    /// The sender was stopped since it set out to.
    Stopped,
}

/// `from` writes to `to`, `epoch` being its own as it set out to. An agent the
/// user stopped goes on with it; a root they stopped doesn't. One that is
/// through with its work takes a place again, of the `places` there are; one
/// still at it has its own.
pub async fn tell(
    conn: &DatabaseConnection,
    (from, epoch): (i32, i32),
    to: i32,
    text: &str,
    places: usize,
) -> Result<Sent, DbError> {
    let txn = begin_write(conn).await?;
    if session(&txn, from).await?.map_or(0, |own| own.stop_epoch) != epoch {
        return Ok(Sent::Stopped);
    }
    let row = session(&txn, to)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("agent {to}")))?;
    if row.parent_id.is_some() {
        if open_run_of(&txn, to).await?.is_none() {
            let running = running_in(&txn, row.root_id).await?;
            if running.len() >= places && !running.contains(&to) {
                return Ok(Sent::TooMany(running));
            }
        }
        resume_by_user(&txn, to).await?;
    }
    let body = capped(text, BODY_CAP);
    let sent = put(
        &txn,
        NewMessage::new(row.root_id, Some(from), to, MessageKind::Message, body),
    )
    .await?;
    txn.commit().await?;
    Ok(Sent::Yes(Box::new(sent)))
}

/// The deliveries that `run` began or went on with: what it was asked for, and
/// what came to it since.
pub async fn deliveries_of<C: ConnectionTrait>(
    conn: &C,
    run: &RunRow,
) -> Result<Vec<String>, DbError> {
    let asks = message::Column::RunId
        .eq(run.id.clone())
        .and(message::Column::Kind.is_in([MessageKind::Task, MessageKind::Message]));
    let rows = message::Entity::find()
        .filter(message::Column::ToId.eq(run.conversation_id))
        .filter(
            Condition::any()
                .add(asks)
                .add(message::Column::SettledAt.gte(run.created_at)),
        )
        .all(conn)
        .await?;
    Ok(rows.into_iter().filter_map(|row| row.delivery_id).collect())
}

/// Whether `delivery_id` is still on its way: neither there nor called off.
pub async fn is_under_way<C: ConnectionTrait>(
    conn: &C,
    delivery_id: &str,
) -> Result<bool, DbError> {
    let open = message::Entity::find()
        .filter(message::Column::DeliveryId.eq(delivery_id))
        .filter(message::Column::State.eq(MessageState::Sending))
        .count(conn)
        .await?;
    Ok(open > 0)
}

/// The user's answer to `question_id`, for the agent that asked. `returning`:
/// the call that asked still waits, and gets it as its result, the delivery's
/// id with it.
pub async fn put_answer<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    question_id: &str,
    body: String,
    returning: bool,
) -> Result<MessageRow, DbError> {
    let root_id = ensure_session(conn, conversation_id).await?.root_id;
    // The user's word, wherever it is said.
    resume_by_user(conn, conversation_id).await?;
    let row = put(
        conn,
        NewMessage {
            question_id: Some(question_id.to_owned()),
            ..NewMessage::new(root_id, None, conversation_id, MessageKind::Answer, body)
        },
    )
    .await?;
    if !returning {
        return Ok(row);
    }
    let mut going: message::ActiveModel = row.into();
    going.state = Set(MessageState::Sending);
    going.channel = Set(Some(Channel::ToolResult));
    going.delivery_id = Set(Some(new_delivery_id()));
    Ok(going.update(conn).await?)
}

/// The message that takes the answer to `question_id` to the agent.
pub async fn answer_to<C: ConnectionTrait>(
    conn: &C,
    question_id: &str,
) -> Result<Option<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::QuestionId.eq(question_id))
        .one(conn)
        .await?)
}

/// Letters, digits and `-` alone, so it reads back as it is from any record of
/// the message it goes out in.
pub fn new_delivery_id() -> String {
    format!("cd-{}", uuid::Uuid::new_v4().simple())
}

/// What waits to go to `to`, in order.
pub async fn inbox<C: ConnectionTrait>(conn: &C, to: i32) -> Result<Vec<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::ToId.eq(to))
        .filter(message::Column::State.eq(MessageState::Pending))
        .order_by_asc(message::Column::Id)
        .all(conn)
        .await?)
}

/// What is on its way to `to`.
pub async fn outgoing<C: ConnectionTrait>(conn: &C, to: i32) -> Result<Vec<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::ToId.eq(to))
        .filter(message::Column::State.eq(MessageState::Sending))
        .order_by_asc(message::Column::Id)
        .all(conn)
        .await?)
}

/// Who has something waiting for them, or on its way.
pub async fn with_mail<C: ConnectionTrait>(conn: &C) -> Result<Vec<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .order_by_asc(message::Column::Id)
        .all(conn)
        .await?)
}

/// The messages of the tree of `root_id`, the oldest first.
pub async fn messages_in<C: ConnectionTrait>(
    conn: &C,
    root_id: i32,
) -> Result<Vec<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::RootId.eq(root_id))
        .order_by_asc(message::Column::Id)
        .all(conn)
        .await?)
}

/// The ones of [`messages_in`] that wait or are on their way.
pub async fn open_messages_in<C: ConnectionTrait>(
    conn: &C,
    root_id: i32,
) -> Result<Vec<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::RootId.eq(root_id))
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .order_by_asc(message::Column::Id)
        .all(conn)
        .await?)
}

/// Which of `delivery_ids`, read in a history, were ever made. To whom doesn't
/// matter: a conversation that is forked leaves its history to another one.
pub async fn known_deliveries<C: ConnectionTrait>(
    conn: &C,
    delivery_ids: &[String],
) -> Result<HashSet<String>, DbError> {
    if delivery_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let ids = || delivery_ids.iter().cloned();
    let rows: Vec<(Option<String>, Option<String>)> = message::Entity::find()
        .filter(
            Condition::any()
                .add(message::Column::DeliveryId.is_in(ids()))
                .add(message::Column::LostDeliveryId.is_in(ids())),
        )
        .select_only()
        .column(message::Column::DeliveryId)
        .column(message::Column::LostDeliveryId)
        .into_tuple()
        .all(conn)
        .await?;
    let made = rows.into_iter().flat_map(|(now, lost)| [now, lost]);
    let made: HashSet<String> = made.flatten().collect();
    Ok(ids().filter(|id| made.contains(id)).collect())
}

// ---------------------------------------------------------------------------
// Deliveries
// ---------------------------------------------------------------------------

/// A delivery that was claimed, with what it takes to undo it.
#[derive(Debug, Clone)]
pub struct Claimed {
    pub delivery_id: String,
    /// The run the delivery is work of; `None` for the root.
    pub run_id: Option<String>,
    /// The run as it was; `None` when this delivery opened it.
    before: Option<Box<RunRow>>,
    /// Who hears of the run only since.
    joined: Vec<i32>,
}

/// Claim `messages` (pending, all to one conversation) for one delivery:
/// nobody else sends them meanwhile. The run they are work of is opened, or
/// joined by those who sent them. `None` when one is no longer to be had, or
/// the conversation was stopped, deleted or went on since `epoch` was read.
pub async fn claim(
    conn: &DatabaseConnection,
    messages: &[MessageRow],
    channel: Channel,
    epoch: i32,
) -> Result<Option<Claimed>, DbError> {
    let Some(first) = messages.first() else {
        return Ok(None);
    };
    let to = first.to_id;
    let txn = begin_write(conn).await?;
    let there = conversation::Entity::find_by_id(to)
        .filter(conversation::Column::DeletedAt.is_null())
        .count(&txn)
        .await?;
    let own = session(&txn, to)
        .await?
        .filter(|own| there > 0 && own.stop_epoch == epoch && own.paused_at.is_none());
    let Some(own) = own else {
        return Ok(None);
    };
    let delivery_id = new_delivery_id();
    let ids: Vec<i32> = messages.iter().map(|m| m.id).collect();
    let taken = message::Entity::update_many()
        .col_expr(message::Column::State, Expr::value(MessageState::Sending))
        .col_expr(message::Column::DeliveryId, Expr::value(delivery_id.clone()))
        .col_expr(message::Column::Channel, Expr::value(channel))
        .col_expr(message::Column::Epoch, Expr::value(epoch))
        .filter(message::Column::Id.is_in(ids.iter().copied()))
        .filter(message::Column::State.eq(MessageState::Pending))
        .exec(&txn)
        .await?;
    if taken.rows_affected as usize != ids.len() {
        return Ok(None);
    }
    let Some(parent) = own.parent_id else {
        txn.commit().await?;
        return Ok(Some(Claimed {
            delivery_id,
            run_id: None,
            before: None,
            joined: Vec::new(),
        }));
    };

    let asks: Vec<&MessageRow> = messages.iter().filter(|m| !m.kind.only_tells()).collect();
    // One of its own agents that writes to it is owed no report.
    let of_its_own: HashSet<i32> = session::Entity::find()
        .filter(session::Column::ParentId.eq(to))
        .select_only()
        .column(session::Column::ConversationId)
        .into_tuple()
        .all(&txn)
        .await?
        .into_iter()
        .collect();
    let mut askers: BTreeSet<i32> = asks
        .iter()
        .filter_map(|m| m.from_id)
        .filter(|from| !of_its_own.contains(from))
        .collect();
    let before = open_run_of(&txn, to).await?;
    let mut joined_by = Vec::new();
    let run_id = match &before {
        Some(open) => {
            let mut recipients = recipients_of(open);
            joined_by.extend(askers.iter().copied().filter(|id| !recipients.contains(id)));
            recipients.extend(&joined_by);
            let mut joined = run::Entity::update_many()
                .col_expr(run::Column::Recipients, Expr::value(ids_json(&recipients)))
                .filter(run::Column::Id.eq(open.id.clone()));
            if open.state != RunState::Running {
                joined = joined
                    .col_expr(run::Column::State, Expr::value(RunState::Running))
                    .col_expr(run::Column::StateAt, Expr::value(Utc::now()));
            }
            joined.exec(&txn).await?;
            open.id.clone()
        }
        None => {
            // What came back to it with nothing left of its own is the
            // parent's work.
            if askers.is_empty() {
                askers.insert(parent);
            }
            let request = asks
                .last()
                .or(messages.last().as_ref())
                .map(|m| m.body.clone())
                .unwrap_or_default();
            let recipients: Vec<i32> = askers.into_iter().collect();
            open_run(&txn, to, own.root_id, RunState::Running, &request, &recipients).await?
        }
    };
    message::Entity::update_many()
        .col_expr(message::Column::RunId, Expr::value(run_id.clone()))
        .filter(message::Column::Id.is_in(ids))
        .filter(message::Column::Kind.is_in([MessageKind::Task, MessageKind::Message]))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(Some(Claimed {
        delivery_id,
        run_id: Some(run_id),
        before: before.map(Box::new),
        joined: joined_by,
    }))
}

/// The delivery certainly never went out: its messages wait again, and the run
/// is as it was. Those of one stopped meanwhile stay as the stop left them.
pub async fn unclaim(conn: &DatabaseConnection, claimed: &Claimed) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    let back: Vec<i32> = message::Entity::find()
        .filter(message::Column::DeliveryId.eq(claimed.delivery_id.clone()))
        .filter(message::Column::State.eq(MessageState::Sending))
        .select_only()
        .column(message::Column::Id)
        .into_tuple()
        .all(&txn)
        .await?;
    message::Entity::update_many()
        .col_expr(message::Column::State, Expr::value(MessageState::Pending))
        .col_expr(message::Column::DeliveryId, Expr::value(Option::<String>::None))
        .col_expr(message::Column::Channel, Expr::value(Option::<Channel>::None))
        .filter(message::Column::Id.is_in(back.iter().copied()))
        .exec(&txn)
        .await?;
    if let (Some(run_id), false) = (&claimed.run_id, back.is_empty()) {
        match &claimed.before {
            Some(before) => {
                run::Entity::update_many()
                    .col_expr(run::Column::State, Expr::value(before.state))
                    .col_expr(run::Column::StateAt, Expr::value(before.state_at))
                    .col_expr(
                        run::Column::Recipients,
                        Expr::value(before.recipients.clone()),
                    )
                    .filter(run::Column::Id.eq(run_id.clone()))
                    .filter(run::Column::State.is_in(RunState::OPEN))
                    .exec(&txn)
                    .await?;
                // It came to its end meanwhile, without what they asked.
                message::Entity::delete_many()
                    .filter(message::Column::RunId.eq(run_id.clone()))
                    .filter(message::Column::Kind.eq(MessageKind::Report))
                    .filter(message::Column::State.eq(MessageState::Pending))
                    .filter(message::Column::ToId.is_in(claimed.joined.iter().copied()))
                    .exec(&txn)
                    .await?;
                message::Entity::update_many()
                    .col_expr(message::Column::RunId, Expr::value(Option::<String>::None))
                    .filter(message::Column::Id.is_in(back))
                    .filter(message::Column::Kind.eq(MessageKind::Message))
                    .exec(&txn)
                    .await?;
            }
            None => {
                message::Entity::update_many()
                    .col_expr(message::Column::RunId, Expr::value(Option::<String>::None))
                    .filter(message::Column::RunId.eq(run_id.clone()))
                    .exec(&txn)
                    .await?;
                run::Entity::delete_by_id(run_id.clone())
                    .filter(run::Column::State.is_in(RunState::OPEN))
                    .exec(&txn)
                    .await?;
            }
        }
    }
    txn.commit().await?;
    Ok(())
}

/// The agent has it. Whether anything was still on its way.
pub async fn confirm<C: ConnectionTrait>(conn: &C, delivery_id: &str) -> Result<bool, DbError> {
    let done = message::Entity::update_many()
        .col_expr(message::Column::State, Expr::value(MessageState::Delivered))
        .col_expr(message::Column::SettledAt, Expr::value(Utc::now()))
        .filter(message::Column::DeliveryId.eq(delivery_id))
        .filter(message::Column::State.eq(MessageState::Sending))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// Nobody can tell whether the agent got it. What asks for work isn't sent
/// twice: whoever sent it is told, unless the run it began tells them
/// (`told_by_run`). What only tells goes out once more, and says so. Returns
/// who has something new waiting.
pub async fn lose(
    conn: &DatabaseConnection,
    delivery_id: &str,
    told_by_run: bool,
) -> Result<Vec<i32>, DbError> {
    let txn = begin_write(conn).await?;
    let rows = message::Entity::find()
        .filter(message::Column::DeliveryId.eq(delivery_id))
        .filter(message::Column::State.eq(MessageState::Sending))
        .all(&txn)
        .await?;
    let mut woken = BTreeSet::new();
    for row in rows {
        if row.kind.only_tells() && !row.again {
            message::Entity::update_many()
                .col_expr(message::Column::State, Expr::value(MessageState::Pending))
                .col_expr(message::Column::Again, Expr::value(true))
                .col_expr(message::Column::LostDeliveryId, Expr::value(delivery_id))
                .col_expr(message::Column::Channel, Expr::value(Option::<Channel>::None))
                .col_expr(message::Column::DeliveryId, Expr::value(Option::<String>::None))
                .filter(message::Column::Id.eq(row.id))
                .exec(&txn)
                .await?;
            woken.insert(row.to_id);
            continue;
        }
        drop_message(&txn, row.id, Dropped::Unknown).await?;
        if row.kind.only_tells() {
            continue;
        }
        if told_by_run {
            // Only those its report goes to.
            let run = match &row.run_id {
                Some(run_id) => run(&txn, run_id).await?,
                None => None,
            };
            let hears = run.map_or_else(Vec::new, |run| recipients_of(&run));
            if row.from_id.is_none_or(|from| hears.contains(&from)) {
                continue;
            }
        }
        if let Some(from) = row.from_id {
            let name = name_of(&txn, row.to_id).await?;
            put(
                &txn,
                NewMessage {
                    about: Some(name.clone()),
                    ..NewMessage::new(
                        row.root_id,
                        None,
                        from,
                        MessageKind::Notice,
                        format!(
                            "It is not known whether `{name}` got your message: Codeg lost touch \
                             with it as the message went out. It was not sent again."
                        ),
                    )
                },
            )
            .await?;
            woken.insert(from);
        }
    }
    txn.commit().await?;
    Ok(woken.into_iter().collect())
}

/// What `conversation_id` is called in messages to others.
pub async fn name_of<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<String, DbError> {
    let row = session(conn, conversation_id).await?;
    Ok(row.and_then(|row| row.name).unwrap_or_else(|| "parent".to_owned()))
}

async fn drop_message<C: ConnectionTrait>(
    conn: &C,
    id: i32,
    why: Dropped,
) -> Result<(), DbError> {
    message::Entity::update_many()
        .col_expr(message::Column::State, Expr::value(MessageState::Dropped))
        .col_expr(message::Column::Dropped, Expr::value(why))
        .col_expr(message::Column::SettledAt, Expr::value(Utc::now()))
        .filter(message::Column::Id.eq(id))
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .exec(conn)
        .await?;
    Ok(())
}

/// Let go of all that is still to reach `to`. Returns what was let go, as it
/// was: still waiting, it never got there; on its way, nobody can tell.
async fn drop_open<C: ConnectionTrait>(conn: &C, to: i32) -> Result<Vec<MessageRow>, DbError> {
    drop_open_but(conn, to, None).await
}

/// [`drop_open`], leaving those of the kind `kept`.
async fn drop_open_but<C: ConnectionTrait>(
    conn: &C,
    to: i32,
    kept: Option<MessageKind>,
) -> Result<Vec<MessageRow>, DbError> {
    let mut rows = message::Entity::find()
        .filter(message::Column::ToId.eq(to))
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .all(conn)
        .await?;
    rows.retain(|row| Some(row.kind) != kept);
    for row in &rows {
        let why = match row.state {
            MessageState::Sending => Dropped::Unknown,
            _ => Dropped::NotDelivered,
        };
        drop_message(conn, row.id, why).await?;
    }
    Ok(rows)
}

/// What waits for `to` goes nowhere, or `only` these of it, and whoever sent it
/// is told why. Returns who.
pub async fn undeliverable(
    conn: &DatabaseConnection,
    to: i32,
    only: Option<&[i32]>,
    why: &str,
) -> Result<Vec<i32>, DbError> {
    let txn = begin_write(conn).await?;
    let mut rows = inbox(&txn, to).await?;
    rows.retain(|row| only.is_none_or(|only| only.contains(&row.id)));
    let name = name_of(&txn, to).await?;
    let mut told = BTreeSet::new();
    for row in rows {
        drop_message(&txn, row.id, Dropped::NotDelivered).await?;
        let Some(from) = row.from_id.filter(|_| !row.kind.only_tells()) else {
            continue;
        };
        if told.insert(from) {
            put(
                &txn,
                NewMessage {
                    about: Some(name.clone()),
                    ..NewMessage::new(
                        row.root_id,
                        None,
                        from,
                        MessageKind::Notice,
                        format!("Your message to `{name}` was not delivered: {why}"),
                    )
                },
            )
            .await?;
        }
    }
    txn.commit().await?;
    Ok(told.into_iter().collect())
}

// ---------------------------------------------------------------------------
// Stopping
// ---------------------------------------------------------------------------

/// What a stop did.
#[derive(Debug, Clone, Default)]
pub struct Stopped {
    /// The conversations whose work ended with it, the one named first.
    pub conversations: Vec<i32>,
    /// Who was told.
    pub told: Vec<i32>,
    /// Those of them that were stopped before they got their task, and are
    /// gone: going on, they would know nothing of it.
    pub never_started: Vec<i32>,
    /// The one named worked on something, or was to.
    pub had_work: bool,
}

/// Stop what `conversation_id` works on, and everything under it, in one step:
/// before any connection is touched, so nothing starts again meanwhile.
/// `deleting`: its conversation is deleted with it. `unwritten`: those a
/// message is on its way to that certainly isn't written yet.
pub async fn stop(
    conn: &DatabaseConnection,
    conversation_id: i32,
    by: StoppedBy,
    deleting: bool,
    unwritten: &HashSet<i32>,
) -> Result<Stopped, DbError> {
    stop_in(conn, conversation_id, by, deleting, unwritten, false).await
}

/// [`stop`] for the work of `conversation_id` that a restart cut off. What the
/// user was asked stays open, and what they answered still reaches whoever
/// asked, as a message.
pub async fn cut_off(conn: &DatabaseConnection, conversation_id: i32) -> Result<Stopped, DbError> {
    stop_in(conn, conversation_id, StoppedBy::Settled, false, &HashSet::new(), true).await
}

async fn stop_in(
    conn: &DatabaseConnection,
    conversation_id: i32,
    by: StoppedBy,
    deleting: bool,
    unwritten: &HashSet<i32>,
    keeps_questions: bool,
) -> Result<Stopped, DbError> {
    let txn = begin_write(conn).await?;
    let below = subtree(&txn, conversation_id).await?;
    let Some(top) = below.first().cloned() else {
        return Ok(Stopped::default());
    };
    let ids: HashSet<i32> = below.iter().map(|row| row.conversation_id).collect();
    let name = top.name.clone().unwrap_or_default();
    // Who hears of it, and whether of a message that was lost: `Some(true)`
    // when it may have got there.
    let mut tell: HashMap<i32, Option<bool>> = HashMap::new();
    let mut never_started = Vec::new();
    let mut had_work = false;

    for row in &below {
        let id = row.conversation_id;
        session::Entity::update_many()
            .col_expr(
                session::Column::StopEpoch,
                Expr::col(session::Column::StopEpoch).add(1),
            )
            .filter(session::Column::ConversationId.eq(id))
            .exec(&txn)
            .await?;
        let open = open_run_of(&txn, id).await?;
        let kept = keeps_questions.then_some(MessageKind::Answer);
        let lost = drop_open_but(&txn, id, kept).await?;
        if let Some(open) = &open {
            end_as_stopped(&txn, &open.id, RunState::Stopped, Some(by), None).await?;
        }
        if !keeps_questions {
            close_questions(&txn, id).await?;
        }
        // Nor does it go on when its limit resets. What the user's own waits
        // for is theirs.
        if row.parent_id.is_some() {
            conversation_stop_service::clear(&txn, id, None).await?;
        }
        let new = open.as_ref().is_some_and(|run| run.state == RunState::Starting)
            || (unwritten.contains(&id) && lost.iter().any(|m| m.kind == MessageKind::Task));
        if new && !(deleting && id == conversation_id) {
            remove_conversation(&txn, id).await?;
            never_started.push(id);
        }
        if id != conversation_id {
            continue;
        }
        had_work = open.is_some() || lost.iter().any(|m| !m.kind.only_tells());
        for recipient in open.iter().flat_map(recipients_of) {
            tell.entry(recipient).or_insert(None);
        }
        for m in lost.iter().filter(|m| !m.kind.only_tells() && m.kind != MessageKind::Task) {
            if let Some(from) = m.from_id {
                let maybe = m.state == MessageState::Sending && !unwritten.contains(&id);
                let known = tell.entry(from).or_insert(None);
                *known = Some(known.unwrap_or(false) || maybe);
            }
        }
    }

    // Its parent hears of what the user does to it, and knows what it did
    // itself.
    match (by, top.parent_id) {
        (StoppedBy::User, Some(parent)) if had_work || deleting => {
            tell.entry(parent).or_insert(None);
        }
        (StoppedBy::Parent, Some(parent)) => {
            tell.remove(&parent);
        }
        _ => {}
    }
    if by == StoppedBy::Settled {
        tell.clear();
    }
    tell.retain(|id, _| !ids.contains(id));
    let mut told = Vec::new();
    for (to, lost) in tell {
        if heard_by(&txn, conversation_id, vec![to]).await? != [to] {
            continue;
        }
        let mut body = match (by, deleting) {
            (StoppedBy::User, true) => format!("The user deleted `{name}`."),
            (StoppedBy::User, false) => format!("The user stopped `{name}`."),
            _ => format!("`{name}` was stopped by the agent that started it."),
        };
        match lost {
            Some(false) => body.push_str(" Your message was not delivered."),
            Some(true) => body.push_str(" It may have begun on your message."),
            None => {}
        }
        if never_started.contains(&conversation_id) {
            body.push_str(" It had not begun: it is gone, and its name is free.");
        }
        put(
            &txn,
            NewMessage {
                about: Some(name.clone()),
                ..NewMessage::new(top.root_id, None, to, MessageKind::Notice, body)
            },
        )
        .await?;
        told.push(to);
    }

    if by == StoppedBy::User && top.parent_id.is_some() {
        session::Entity::update_many()
            .col_expr(session::Column::PausedAt, Expr::value(Utc::now()))
            .filter(session::Column::ConversationId.eq(conversation_id))
            .exec(&txn)
            .await?;
    }
    if deleting && top.parent_id.is_some() {
        free_name(&txn, conversation_id).await?;
    }
    txn.commit().await?;
    let mut conversations = vec![conversation_id];
    conversations.extend(ids.into_iter().filter(|id| *id != conversation_id));
    Ok(Stopped {
        conversations,
        told,
        never_started,
        had_work,
    })
}

async fn close_questions<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<(), DbError> {
    pending_question::Entity::update_many()
        .col_expr(
            pending_question::Column::State,
            Expr::value(QuestionState::Closed),
        )
        .col_expr(pending_question::Column::SettledAt, Expr::value(Utc::now()))
        .filter(pending_question::Column::ConversationId.eq(conversation_id))
        .filter(pending_question::Column::State.is_in(QuestionState::OPEN))
        .exec(conn)
        .await?;
    Ok(())
}

/// For a database put back from a backup: what was under way in it then is
/// not under way now, and wakes nobody.
pub async fn settle_restored<C: ConnectionTrait>(conn: &C) -> Result<(), DbError> {
    let now = Utc::now();
    message::Entity::update_many()
        .col_expr(message::Column::State, Expr::value(MessageState::Dropped))
        .col_expr(message::Column::Dropped, Expr::value(Dropped::NotDelivered))
        .col_expr(message::Column::SettledAt, Expr::value(now))
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .exec(conn)
        .await?;
    run::Entity::update_many()
        .col_expr(run::Column::State, Expr::value(RunState::Failed))
        .col_expr(
            run::Column::Error,
            Expr::value("It was under way when the backup was made."),
        )
        .col_expr(run::Column::StateAt, Expr::value(now))
        .col_expr(run::Column::EndedAt, Expr::value(now))
        .filter(run::Column::State.is_in(RunState::OPEN))
        .exec(conn)
        .await?;
    pending_question::Entity::update_many()
        .col_expr(
            pending_question::Column::State,
            Expr::value(QuestionState::Closed),
        )
        .col_expr(pending_question::Column::SettledAt, Expr::value(now))
        .filter(pending_question::Column::State.is_in(QuestionState::OPEN))
        .exec(conn)
        .await?;
    session::Entity::update_many()
        .col_expr(session::Column::Owner, Expr::value(Option::<String>::None))
        .exec(conn)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Whether there is anything left to do
// ---------------------------------------------------------------------------

/// What is left in a tree, by conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Left {
    /// They work on something.
    pub at_work: HashSet<i32>,
    /// A message is still to reach them. Not one the user stopped.
    pub mail: HashSet<i32>,
    /// The user hasn't answered a question of theirs.
    pub asking: HashSet<i32>,
}

impl Left {
    pub fn is_empty(&self) -> bool {
        self.at_work.is_empty() && self.mail.is_empty() && self.asking.is_empty()
    }

    pub fn all(&self) -> HashSet<i32> {
        let more = self.mail.iter().chain(&self.asking);
        self.at_work.iter().chain(more).copied().collect()
    }
}

/// What is left to do in the tree of `root_id`, at one moment: work goes from
/// runs to messages and on, and read one after the other each could be missed.
pub async fn left(conn: &DatabaseConnection, root_id: i32) -> Result<Left, DbError> {
    left_in(&conn.begin().await?, root_id).await
}

async fn left_in<C: ConnectionTrait>(conn: &C, root_id: i32) -> Result<Left, DbError> {
    let tree = members(conn, root_id).await?;
    let mut ids: Vec<i32> = tree.iter().map(|row| row.conversation_id).collect();
    if !ids.contains(&root_id) {
        ids.push(root_id);
    }
    let paused: HashSet<i32> = tree
        .iter()
        .filter(|row| row.paused_at.is_some())
        .map(|row| row.conversation_id)
        .collect();
    let at_work: Vec<i32> = run::Entity::find()
        .filter(run::Column::RootId.eq(root_id))
        .filter(run::Column::State.is_in(RunState::OPEN))
        .select_only()
        .column(run::Column::ConversationId)
        .into_tuple()
        .all(conn)
        .await?;
    let mail: Vec<i32> = message::Entity::find()
        .filter(message::Column::RootId.eq(root_id))
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .select_only()
        .column(message::Column::ToId)
        .into_tuple()
        .all(conn)
        .await?;
    let asking: Vec<i32> = pending_question::Entity::find()
        .filter(pending_question::Column::ConversationId.is_in(ids))
        .filter(pending_question::Column::State.is_in(QuestionState::OPEN))
        .select_only()
        .column(pending_question::Column::ConversationId)
        .into_tuple()
        .all(conn)
        .await?;
    Ok(Left {
        at_work: at_work.into_iter().collect(),
        mail: mail.into_iter().filter(|to| !paused.contains(to)).collect(),
        asking: asking.into_iter().collect(),
    })
}

/// Whether agents `conversation_id` started, or ones they started, have work
/// left, or something of theirs hasn't reached it: what its own run waits for.
/// A report from beside it is no part of that run, and begins another.
pub async fn waits_for_agents(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<bool, DbError> {
    // At one moment, as in [`left`].
    let conn = &conn.begin().await?;
    let below = subtree(conn, conversation_id).await?;
    let ids: HashSet<i32> = below.iter().skip(1).map(|row| row.conversation_id).collect();
    let told = message::Entity::find()
        .filter(message::Column::ToId.eq(conversation_id))
        .filter(
            Condition::any()
                .add(message::Column::State.eq(MessageState::Pending))
                .add(
                    message::Column::State
                        .eq(MessageState::Sending)
                        .and(message::Column::Channel.ne(Channel::Turn)),
                ),
        )
        .all(conn)
        .await?;
    let of_theirs = |row: &MessageRow| match row.kind {
        MessageKind::Report => row.from_id.is_some_and(|from| ids.contains(&from)),
        // About one of them, or about its own run.
        MessageKind::Notice => below.iter().any(|one| one.name == row.about),
        MessageKind::Answer => true,
        MessageKind::Task | MessageKind::Message => false,
    };
    if told.iter().any(of_theirs) {
        return Ok(true);
    }
    if ids.is_empty() {
        return Ok(false);
    }
    let open = run::Entity::find()
        .filter(run::Column::ConversationId.is_in(ids.iter().copied()))
        .filter(run::Column::State.is_in(RunState::OPEN))
        .count(conn)
        .await?;
    let going = below.iter().skip(1).filter(|row| row.paused_at.is_none());
    let mail = message::Entity::find()
        .filter(message::Column::ToId.is_in(going.map(|row| row.conversation_id)))
        .filter(message::Column::State.is_in(MessageState::OPEN))
        .count(conn)
        .await?;
    Ok(open > 0 || mail > 0)
}

// ---------------------------------------------------------------------------
// Which runtime runs a tree
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeClaim {
    /// It already was this one's.
    Ours,
    /// It is now; `after_other`: from a runtime that is gone, which may have
    /// left work in it.
    Taken { after_other: bool },
    /// Another runtime runs it.
    Theirs,
}

/// Have runtime `me` run the tree of `root_id`: unless another does, that is
/// alive and has work left in it. A tree nobody ever needed a row for has
/// none, and is everyone's.
pub async fn claim_tree(
    conn: &DatabaseConnection,
    root_id: i32,
    me: &str,
    is_alive: impl Fn(&str) -> bool,
) -> Result<TreeClaim, DbError> {
    let owner = match session(conn, root_id).await? {
        Some(row) => row.owner,
        None => return Ok(TreeClaim::Ours),
    };
    if owner.as_deref() == Some(me) {
        return Ok(TreeClaim::Ours);
    }
    // Asked before the write lock: it looks at the file system.
    let gone = owner.as_deref().is_none_or(|owner| !is_alive(owner));
    let txn = begin_write(conn).await?;
    let now = session(&txn, root_id).await?.and_then(|row| row.owner);
    if now != owner {
        return Ok(match now.as_deref() == Some(me) {
            true => TreeClaim::Ours,
            false => TreeClaim::Theirs,
        });
    }
    if !gone && !left_in(&txn, root_id).await?.is_empty() {
        return Ok(TreeClaim::Theirs);
    }
    session::Entity::update_many()
        .col_expr(session::Column::Owner, Expr::value(me))
        .filter(session::Column::ConversationId.eq(root_id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(TreeClaim::Taken {
        after_other: gone && owner.is_some(),
    })
}

/// The runtime that runs the tree of `root_id`.
pub async fn owner_of<C: ConnectionTrait>(
    conn: &C,
    root_id: i32,
) -> Result<Option<String>, DbError> {
    Ok(session(conn, root_id).await?.and_then(|row| row.owner))
}

#[cfg(test)]
#[path = "collab_service_tests.rs"]
mod tests;
