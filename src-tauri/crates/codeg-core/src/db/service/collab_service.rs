//! Agents that start one another: who they are to each other
//! (`collab_session`), what each works on (`collab_run`) and what goes between
//! them (`collab_message`). The only writer of the three.
//!
//! Whatever has to hold together is one transaction here: a place among those
//! that run and the conversation that takes it; the end of a run and its
//! report; a stop and all it stops. What is live (connections, turns)
//! is `acp::collab`'s.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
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
        task: Set(None),
        options: Set(None),
        worktree_base: Set(None),
        worktree_branch: Set(None),
        paused_at: Set(None),
        stop_epoch: Set(0),
        deleting: Set(false),
        owner: Set(None),
        created_at: Set(Utc::now()),
    };
    Ok(row.insert(conn).await?)
}

/// Those of `ids` that take messages from anybody: what somebody talks in or
/// Codeg runs by itself. No agent's, which is reached through its tree, nor the
/// one a personal assistant talks in, whose messages its engine brings.
pub async fn open_to_all<C: ConnectionTrait>(
    conn: &C,
    ids: &[i32],
) -> Result<Vec<conversation::Model>, DbError> {
    Ok(conversation::Entity::find()
        .filter(conversation::Column::Id.is_in(ids.iter().copied()))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(
            conversation::Column::Kind
                .is_in([ConversationKind::Regular, ConversationKind::Chat]),
        )
        .all(conn)
        .await?)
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
    pub task: &'a str,
    pub options: Option<&'a str>,
    pub folder_id: i32,
    pub agent_type: AgentType,
    pub instance: Option<&'a AgentInstanceId>,
    /// What it is to do, in a few words. Kept: no title the agent finds for
    /// itself takes its place.
    pub title: Option<String>,
    /// The assistant it runs as.
    pub assistant: Option<AssistantLink>,
    /// It works in a worktree of its own, made as it is opened and called after
    /// this.
    pub worktree: Option<&'a str>,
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
    /// These run already.
    TooMany(Vec<i32>),
    /// Agents there may not start others.
    TooDeep,
    ParentGone,
    /// The parent was stopped since it asked.
    Stopped,
}

/// Most of the name an agent's worktree is given, in characters.
const WORKTREE_NAME_CHARS: usize = 40;

/// The branch of the worktree of `conversation_id`: a name nothing else has,
/// whatever `name` is, and that goes into a path on any system.
fn branch_of(name: &str, conversation_id: i32) -> String {
    let mut word = String::new();
    for c in name.chars() {
        match c.is_ascii_alphanumeric() {
            true => word.push(c.to_ascii_lowercase()),
            false if !word.is_empty() && !word.ends_with('-') => word.push('-'),
            false => {}
        }
    }
    word.truncate(WORKTREE_NAME_CHARS);
    match word.trim_end_matches('-') {
        "" => format!("agent/{conversation_id}"),
        word => format!("agent/{word}-{conversation_id}"),
    }
}

/// Take a place among those that run, and make the conversation with its first
/// run and its task: all of it, or nothing.
pub async fn reserve(conn: &DatabaseConnection, new: NewAgent<'_>) -> Result<Reserved, DbError> {
    let txn = begin_write(conn).await?;
    if !is_there(&txn, new.parent_id).await? {
        return Ok(Reserved::ParentGone);
    }
    let parent = ensure_session(&txn, new.parent_id).await?;
    if parent.stop_epoch != new.epoch {
        return Ok(Reserved::Stopped);
    }
    if parent.depth + 1 > new.depth_limit {
        return Ok(Reserved::TooDeep);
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
    conversation::Entity::update_many()
        .col_expr(conversation::Column::TitleLocked, Expr::value(true))
        .filter(conversation::Column::Id.eq(row.id))
        .exec(&txn)
        .await?;
    let now = Utc::now();
    session::ActiveModel {
        conversation_id: Set(row.id),
        root_id: Set(parent.root_id),
        parent_id: Set(Some(new.parent_id)),
        depth: Set(parent.depth + 1),
        task: Set(Some(task.clone())),
        options: Set(new.options.map(str::to_owned)),
        worktree_base: Set(new.worktree.map(|_| String::new())),
        worktree_branch: Set(new.worktree.map(|name| branch_of(name, row.id))),
        paused_at: Set(None),
        stop_epoch: Set(0),
        deleting: Set(false),
        owner: Set(None),
        created_at: Set(now),
    }
    .insert(&txn)
    .await?;
    let run_id =
        open_run(&txn, row.id, parent.root_id, RunState::Starting, &task, None).await?;
    put(
        &txn,
        NewMessage {
            run_id: Some(run_id.clone()),
            from_epoch: new.epoch,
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

/// Its own worktree is made, on `branch`: where it is, and where it began.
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

/// What `conversation_id` is called now, by whoever named it last.
pub async fn title_of<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<String>, DbError> {
    let row = conversation::Entity::find_by_id(conversation_id).one(conn).await?;
    Ok(row.and_then(|row| row.title).filter(|title| !title.trim().is_empty()))
}

/// Whether `conversation_id` is there: neither deleted nor just being deleted.
pub async fn is_there<C: ConnectionTrait>(conn: &C, conversation_id: i32) -> Result<bool, DbError> {
    if session(conn, conversation_id).await?.is_some_and(|own| own.deleting) {
        return Ok(false);
    }
    let there = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .count(conn)
        .await?;
    Ok(there > 0)
}

/// It goes on in `conversation_id`. Whether it was stopped till now. `epoch`:
/// unless it was stopped once more since that was read.
pub async fn resume<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    epoch: Option<i32>,
) -> Result<bool, DbError> {
    let mut going = session::Entity::update_many()
        .col_expr(
            session::Column::PausedAt,
            Expr::value(Option::<sea_orm::prelude::DateTimeUtc>::None),
        )
        .filter(session::Column::ConversationId.eq(conversation_id))
        .filter(session::Column::PausedAt.is_not_null());
    if let Some(epoch) = epoch {
        going = going.filter(session::Column::StopEpoch.eq(epoch));
    }
    let done = going.exec(conn).await?;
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
    asked_in: Option<String>,
) -> Result<String, DbError> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    run::ActiveModel {
        id: Set(id.clone()),
        conversation_id: Set(conversation_id),
        root_id: Set(root_id),
        state: Set(state),
        request: Set(request.to_owned()),
        asked_in: Set(asked_in),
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
    put_notice(&txn, run.conversation_id, None, text.to_owned()).await?;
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

/// End an open run and write its report to whoever started the agent, in one
/// step. `None` when it had ended already. Returns who got one.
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
    let id = row.conversation_id;
    let Some(parent) = session(txn, id).await?.and_then(|own| own.parent_id) else {
        return Ok(Some(Vec::new()));
    };
    if !is_there(txn, parent).await? {
        return Ok(Some(Vec::new()));
    }
    put(
        txn,
        NewMessage {
            run_id: Some(row.id),
            ..NewMessage::new(row.root_id, Some(id), parent, MessageKind::Report, body)
        },
    )
    .await?;
    Ok(Some(vec![parent]))
}

/// The agent never got its task: its conversation is gone, and the one that
/// asked for it is told why.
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
    end_as_stopped(&txn, &row.id, RunState::Failed, None, Some(why)).await?;
    let lost = drop_open(&txn, conversation_id).await?;
    let mut told: HashSet<i32> = own.parent_id.into_iter().collect();
    for message in lost.iter().filter(|m| m.kind == MessageKind::Message) {
        if let Some(from) = still_waits(&txn, message).await?.filter(|from| told.insert(*from)) {
            let body = "Your message was not delivered: it could not be started.";
            put_notice(&txn, from, Some(conversation_id), body.to_owned()).await?;
        }
    }
    if let Some(parent) = own.parent_id {
        let body = format!("It could not be started: {why}\nNothing was done, and it is gone.");
        put_notice(&txn, parent, Some(conversation_id), body).await?;
    }
    remove_conversation(&txn, conversation_id).await?;
    txn.commit().await?;
    Ok(true)
}

async fn remove_conversation<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<(), DbError> {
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
    from_epoch: i32,
    to_id: i32,
    kind: MessageKind,
    body: String,
    about_id: Option<i32>,
    asked_in: Option<String>,
    run_id: Option<String>,
    question_id: Option<String>,
    crossed: bool,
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
            from_epoch: 0,
            to_id,
            kind,
            body,
            about_id: None,
            asked_in: None,
            run_id: None,
            question_id: None,
            crossed: false,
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
        from_epoch: Set(new.from_epoch),
        about_id: Set(new.about_id),
        asked_in: Set(new.asked_in),
        run_id: Set(new.run_id),
        question_id: Set(new.question_id),
        state: Set(MessageState::Pending),
        dropped: Set(None),
        delivery_id: Set(None),
        lost_delivery_id: Set(None),
        channel: Set(None),
        epoch: Set(0),
        again: Set(false),
        crossed: Set(new.crossed),
        created_at: Set(Utc::now()),
        settled_at: Set(None),
        ..Default::default()
    };
    Ok(row.insert(conn).await?)
}

/// Codeg's own word to `to`, on what became of `about`; `None`: of itself.
async fn put_notice<C: ConnectionTrait>(
    conn: &C,
    to: i32,
    about: Option<i32>,
    body: String,
) -> Result<MessageRow, DbError> {
    let root_id = ensure_session(conn, to).await?.root_id;
    put(
        conn,
        NewMessage {
            about_id: about,
            ..NewMessage::new(root_id, None, to, MessageKind::Notice, body)
        },
    )
    .await
}

/// Whoever started `conversation_id`, which is at work, hears that it waits for
/// its usage limit, `how_long`: once in a run, however often the wait is written
/// anew. They are told not to look after it, and would know by nothing else.
/// Returns whom to wake.
pub async fn tell_it_waits<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    how_long: &str,
) -> Result<Option<i32>, DbError> {
    const WAITS: &str = "It has reached its usage limit";
    let own = session(conn, conversation_id).await?;
    let Some(parent) = own.and_then(|own| own.parent_id) else {
        return Ok(None);
    };
    let Some(run) = open_run_of(conn, conversation_id).await? else {
        return Ok(None);
    };
    let told = message::Entity::find()
        .filter(message::Column::ToId.eq(parent))
        .filter(message::Column::AboutId.eq(conversation_id))
        .filter(message::Column::Kind.eq(MessageKind::Notice))
        .filter(message::Column::Body.starts_with(WAITS))
        .filter(message::Column::CreatedAt.gte(run.created_at))
        .count(conn)
        .await?;
    if told > 0 || !is_there(conn, parent).await? {
        return Ok(None);
    }
    let body = format!("{WAITS}, which resets in {how_long}. It goes on by itself then.");
    put_notice(conn, parent, Some(conversation_id), body).await?;
    Ok(Some(parent))
}

/// The sender of `row`, when it asked for something and is still to hear what
/// became of that: not once it is gone, or was stopped since.
async fn still_waits<C: ConnectionTrait>(
    conn: &C,
    row: &MessageRow,
) -> Result<Option<i32>, DbError> {
    let Some(from) = row.from_id.filter(|_| !row.kind.only_tells()) else {
        return Ok(None);
    };
    let waits =
        stop_epoch(conn, from).await? == row.from_epoch && is_there(conn, from).await?;
    Ok(waits.then_some(from))
}

pub async fn message<C: ConnectionTrait>(
    conn: &C,
    id: i32,
) -> Result<Option<MessageRow>, DbError> {
    Ok(message::Entity::find_by_id(id).one(conn).await?)
}

/// The last message that `from` wrote to `to`, but for those that went nowhere.
pub async fn last_message<C: ConnectionTrait>(
    conn: &C,
    from: i32,
    to: i32,
) -> Result<Option<MessageRow>, DbError> {
    Ok(message::Entity::find()
        .filter(message::Column::ToId.eq(to))
        .filter(message::Column::FromId.eq(from))
        .filter(message::Column::Kind.eq(MessageKind::Message))
        .filter(message::Column::State.ne(MessageState::Dropped))
        .order_by_desc(message::Column::Id)
        .one(conn)
        .await?)
}

/// What the sessions of the tree of `root_id` wrote last to each one outside it
/// since `since`, where that hasn't written back: what it wrote before it had
/// read that is no answer. Nothing that went nowhere, or that was written before
/// its sender was stopped.
pub async fn unanswered<C: ConnectionTrait>(
    conn: &C,
    root_id: i32,
    since: DateTime<Utc>,
) -> Result<Vec<MessageRow>, DbError> {
    let members = members(conn, root_id).await?;
    let mut epochs: HashMap<i32, i32> =
        members.iter().map(|row| (row.conversation_id, row.stop_epoch)).collect();
    epochs.entry(root_id).or_default();
    let rows = message::Entity::find()
        .filter(message::Column::FromId.is_in(epochs.keys().copied()))
        .filter(message::Column::RootId.ne(root_id))
        .filter(message::Column::Kind.eq(MessageKind::Message))
        .filter(message::Column::State.ne(MessageState::Dropped))
        .filter(message::Column::CreatedAt.gte(since))
        .order_by_desc(message::Column::Id)
        .all(conn)
        .await?;
    let mut asked: Vec<MessageRow> = Vec::new();
    for row in rows {
        let Some(from) = row.from_id.filter(|from| epochs[from] == row.from_epoch) else {
            continue;
        };
        if asked.iter().any(|later| (later.from_id, later.to_id) == (row.from_id, row.to_id)) {
            continue;
        }
        let back = last_message(conn, row.to_id, from).await?;
        if back.is_none_or(|back| back.id < row.id || back.crossed) {
            asked.push(row);
        }
    }
    Ok(asked)
}

#[derive(Debug)]
pub enum Sent {
    Yes(Box<MessageRow>),
    /// The one it is for has finished, and there is no place for it to go on:
    /// these run.
    TooMany(Vec<i32>),
    /// The sender was stopped since it set out to.
    Stopped,
    /// The one it is for is deleted, or just being deleted.
    Gone,
    /// The user stopped the one it is for, which goes on for those of its own
    /// tree alone.
    Paused,
}

/// `from` writes to `to`, `epoch` being its own as it set out to. An agent the
/// user stopped goes on with it; a root they stopped doesn't. One that is
/// through with its work takes a place again, of the `places` there are; one
/// still at it has its own. `read`: the last message of `to` that `from` has
/// read, when that is the last there is ([`last_message`]).
pub async fn tell(
    conn: &DatabaseConnection,
    (from, epoch): (i32, i32),
    to: i32,
    text: &str,
    places: usize,
    read: Option<i32>,
) -> Result<Sent, DbError> {
    let txn = begin_write(conn).await?;
    if stop_epoch(&txn, from).await? != epoch {
        return Ok(Sent::Stopped);
    }
    if !is_there(&txn, to).await? {
        return Ok(Sent::Gone);
    }
    let row = ensure_session(&txn, to).await?;
    if row.paused_at.is_some() && root_of(&txn, from).await? != row.root_id {
        return Ok(Sent::Paused);
    }
    if row.parent_id.is_some() {
        if open_run_of(&txn, to).await?.is_none() {
            let running = running_in(&txn, row.root_id).await?;
            if running.len() >= places && !running.contains(&to) {
                return Ok(Sent::TooMany(running));
            }
        }
        resume(&txn, to, None).await?;
    }
    let asked_in = run_beside(&txn, &row, from).await?;
    let last = last_message(&txn, to, from).await?;
    let body = capped(text, BODY_CAP);
    let sent = put(
        &txn,
        NewMessage {
            from_epoch: epoch,
            asked_in,
            crossed: last.is_some_and(|last| Some(last.id) != read),
            ..NewMessage::new(row.root_id, Some(from), to, MessageKind::Message, body)
        },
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
    resume(conn, conversation_id, None).await?;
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
}

/// Claim `messages` (pending, all to one conversation) for one delivery:
/// nobody else sends them meanwhile. They go on with the run that is open, or
/// open one. `None` when one is no longer to be had, or the conversation was
/// stopped, deleted or went on since `epoch` was read.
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
    let there = is_there(&txn, to).await?;
    let own = session(&txn, to)
        .await?
        .filter(|own| there && own.stop_epoch == epoch && own.paused_at.is_none());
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
    if own.parent_id.is_none() {
        txn.commit().await?;
        return Ok(Some(Claimed {
            delivery_id,
            run_id: None,
            before: None,
        }));
    }

    let before = open_run_of(&txn, to).await?;
    let run_id = match &before {
        Some(open) => {
            if open.state != RunState::Running {
                move_run(&txn, &open.id, &RunState::OPEN, RunState::Running, None).await?;
            }
            open.id.clone()
        }
        None => {
            let mut asks = messages.iter().filter(|m| !m.kind.only_tells());
            let first = asks.next();
            let request = asks.next_back().or(first).or(messages.last());
            let request = request.map(|m| m.body.clone()).unwrap_or_default();
            // Through with it meanwhile, the sender waits for nothing of it.
            let asked_in = match first.and_then(|m| m.asked_in.as_deref()) {
                Some(run_id) => run(&txn, run_id).await?.filter(|run| run.state.is_open()),
                None => None,
            };
            let asked_in = asked_in.map(|run| run.id);
            open_run(&txn, to, own.root_id, RunState::Running, &request, asked_in).await?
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
    }))
}

/// What `id` works on, when it is an agent beside `own`. Of those alone one
/// waits for the other: whoever is above waits for all below already, and two
/// that waited for each other would for ever.
async fn run_beside<C: ConnectionTrait>(
    conn: &C,
    own: &SessionRow,
    id: i32,
) -> Result<Option<String>, DbError> {
    let other = session(conn, id).await?.and_then(|row| row.parent_id);
    if other.is_none() || other != own.parent_id {
        return Ok(None);
    }
    Ok(open_run_of(conn, id).await?.map(|run| run.id))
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
                    .filter(run::Column::Id.eq(run_id.clone()))
                    .filter(run::Column::State.is_in(RunState::OPEN))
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
/// twice: whoever sent it is told, unless the report of the run it began tells
/// them (`told_by_run`). What only tells goes out once more, and says so. Returns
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
        let Some(from) = still_waits(&txn, &row).await? else {
            continue;
        };
        if told_by_run {
            let parent = session(&txn, row.to_id).await?.and_then(|own| own.parent_id);
            if parent == Some(from) {
                continue;
            }
        }
        let body = "It is not known whether it got your message: Codeg lost touch with it as \
                    the message went out. It was not sent again.";
        put_notice(&txn, from, Some(row.to_id), body.to_owned()).await?;
        woken.insert(from);
    }
    txn.commit().await?;
    Ok(woken.into_iter().collect())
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
    let mut told = BTreeSet::new();
    for row in rows {
        drop_message(&txn, row.id, Dropped::NotDelivered).await?;
        if let Some(from) = still_waits(&txn, &row).await?.filter(|from| told.insert(*from)) {
            let body = format!("Your message was not delivered: {why}");
            put_notice(&txn, from, Some(to), body).await?;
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
        // The one beside it that asked, and waits for it.
        if let Some(asked_in) = open.and_then(|open| open.asked_in) {
            let asker = run(&txn, &asked_in).await?.filter(|run| run.state.is_open());
            if let Some(asker) = asker {
                tell.entry(asker.conversation_id).or_insert(None);
            }
        }
        for m in lost.iter().filter(|m| m.kind != MessageKind::Task) {
            if let Some(from) = still_waits(&txn, m).await? {
                let maybe = m.state == MessageState::Sending && !unwritten.contains(&id);
                let known = tell.entry(from).or_insert(None);
                *known = Some(known.unwrap_or(false) || maybe);
            }
        }
    }

    // Its parent hears of what the user does to its work, and knows what it did
    // itself.
    match (by, top.parent_id) {
        (StoppedBy::User, Some(parent)) if had_work => {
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
        if !is_there(&txn, to).await? {
            continue;
        }
        let mut body = match (by, deleting) {
            (StoppedBy::User, true) => "The user deleted it.",
            (StoppedBy::User, false) => "The user stopped it.",
            _ => "It was stopped by the session that started it.",
        }
        .to_owned();
        match lost {
            Some(false) => body.push_str(" Your message was not delivered."),
            Some(true) => body.push_str(" It may have begun on your message."),
            None => {}
        }
        if never_started.contains(&conversation_id) {
            body.push_str(" It had not begun, and is gone.");
        }
        put_notice(&txn, to, Some(conversation_id), body).await?;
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
        session::Entity::update_many()
            .col_expr(session::Column::Deleting, Expr::value(true))
            .filter(session::Column::ConversationId.eq(conversation_id))
            .exec(&txn)
            .await?;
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

/// What the run of an agent waits for once its turn has ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Waits {
    /// The agents it started that aren't through, each with all below it, and
    /// those beside it that a message of this run set going.
    pub agents: BTreeSet<i32>,
    /// What came of them, or an answer of the user's, hasn't reached it yet.
    pub mail: bool,
}

impl Waits {
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty() && !self.mail
    }
}

/// See [`Waits`].
pub async fn waits_of(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Waits, DbError> {
    // At one moment, as in [`left`].
    let conn = &conn.begin().await?;
    let below = subtree(conn, conversation_id).await?;
    let Some(own) = below.first() else {
        return Ok(Waits::default());
    };
    let own_run = open_run_of(conn, conversation_id).await?;
    // What its run set going, through with it or not.
    let asked = match &own_run {
        Some(run) => {
            run::Entity::find()
                .filter(run::Column::AskedIn.eq(run.id.clone()))
                .all(conn)
                .await?
        }
        None => Vec::new(),
    };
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
    let mail = told.iter().any(|row| match row.kind {
        MessageKind::Report | MessageKind::Notice | MessageKind::Answer => true,
        // What one of those it asked says to it. Anyone else's begins a run.
        MessageKind::Message => {
            asked.iter().any(|run| Some(run.conversation_id) == row.from_id)
        }
        MessageKind::Task => false,
    });

    let mut agents: BTreeSet<i32> = asked
        .iter()
        .filter(|run| run.state.is_open())
        .map(|run| run.conversation_id)
        .collect();
    // Its message is still to set them going.
    if let Some(run) = &own_run {
        let sent = message::Entity::find()
            .filter(message::Column::RootId.eq(own.root_id))
            .filter(message::Column::State.eq(MessageState::Pending))
            .filter(message::Column::AskedIn.eq(run.id.clone()))
            .all(conn)
            .await?;
        for to in sent.iter().map(|row| row.to_id) {
            let paused = session(conn, to).await?.is_none_or(|row| row.paused_at.is_some());
            if !paused && open_run_of(conn, to).await?.is_none() {
                agents.insert(to);
            }
        }
    }
    let parents: HashMap<i32, Option<i32>> =
        below.iter().skip(1).map(|row| (row.conversation_id, row.parent_id)).collect();
    if !parents.is_empty() {
        let open: Vec<i32> = run::Entity::find()
            .filter(run::Column::ConversationId.is_in(parents.keys().copied()))
            .filter(run::Column::State.is_in(RunState::OPEN))
            .select_only()
            .column(run::Column::ConversationId)
            .into_tuple()
            .all(conn)
            .await?;
        let going = below.iter().skip(1).filter(|row| row.paused_at.is_none());
        let mail: Vec<i32> = message::Entity::find()
            .filter(message::Column::ToId.is_in(going.map(|row| row.conversation_id)))
            .filter(message::Column::State.is_in(MessageState::OPEN))
            .select_only()
            .column(message::Column::ToId)
            .into_tuple()
            .all(conn)
            .await?;
        for mut at in open.into_iter().chain(mail) {
            // The one of its own that it is under.
            while let Some(Some(parent)) = parents.get(&at) {
                if *parent == conversation_id {
                    break;
                }
                at = *parent;
            }
            agents.insert(at);
        }
    }
    Ok(Waits { agents, mail })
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
