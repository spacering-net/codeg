use std::collections::HashMap;

use chrono::Utc;
use codeg_protocol::agent::AgentInstanceId;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::acp::delegation::link::{AssistantLink, DelegationLink};
use crate::db::entities::conversation::ConversationKind;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::entities::{automation_run, conversation, conversation_stop, folder, work_task};
use crate::db::error::DbError;
use crate::db::service::{conversation_search_service, conversation_tag_service};
use crate::db::service::import_service::ImportRules;
use crate::models::inbox::UnreadFinishedCounts;
use crate::models::{
    AgentType, AssistantRunSnapshot, BackgroundWork, ConversationSelection, CutOff,
    DbConversationSummary,
};

#[codeg_macros::boxed_async]
pub async fn create(
    conn: &DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    title: Option<String>,
    git_branch: Option<String>,
) -> Result<conversation::Model, DbError> {
    create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        git_branch,
        None,
        ConversationKind::Regular,
        None,
    )
    .await
}

/// Mirror of [`create`] for folderless chat-mode conversations: identical row
/// shape but `kind = 'chat'`, so the sidebar routes the row to its flat "Chat"
/// section. Callers must pair it with the hidden chat folder created in the
/// same flow (`create_chat_conversation_core`). Written on the account
/// `agent_instance` (as [`create_on_instance`]).
pub async fn create_chat(
    conn: &DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    git_branch: Option<String>,
) -> Result<conversation::Model, DbError> {
    create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        git_branch,
        None,
        ConversationKind::Chat,
        agent_instance,
    )
    .await
}

/// Create the conversation a check of a message ("is this right?") runs in:
/// a `kind = 'check'` row whose `parent_id` is the conversation the message is
/// in, so the sidebar nests it under that conversation and its Session Details
/// lists it, the way an ask is. Linked in the insert itself, so no read of the
/// list ever sees it as a root row. Always linked: a check of a conversation
/// that is deleted — before it starts or after — is hidden with it, as the
/// conversation's asks are (deleting a conversation leaves its children be).
/// Written on the account `agent_instance` (as [`create_on_instance`]).
pub async fn create_check(
    conn: &DatabaseConnection,
    checked_conversation_id: i32,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    git_branch: Option<String>,
) -> Result<conversation::Model, DbError> {
    create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        git_branch,
        Some(Under::conversation(checked_conversation_id)),
        ConversationKind::Check,
        agent_instance,
    )
    .await
}

/// Mirror of [`create`] for one session segment of the personal agent:
/// `kind = 'personal'`, so it stays out of the sidebar's lists — the agent has
/// its own page, and its prompts are written by codeg's engine. Written on
/// the account `agent_instance` its connection runs on (as
/// [`create_on_instance`]).
pub async fn create_personal(
    conn: &DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
) -> Result<conversation::Model, DbError> {
    create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        None,
        None,
        ConversationKind::Personal,
        agent_instance,
    )
    .await
}

/// Stamp a conversation an assistant dispatched: the assistant whose work it
/// is (what the sidebar draws its avatar and name from), what the work ran
/// on, and [`conversation::SOURCE_PERSONAL_AGENT`]. Written once, right after
/// the row is created and before it is first broadcast.
pub async fn set_dispatch_provenance(
    conn: &DatabaseConnection,
    conversation_id: i32,
    bot_uid: Option<&str>,
    snapshot: &AssistantRunSnapshot,
) -> Result<(), DbError> {
    use sea_orm::sea_query::Expr;
    let snapshot = serde_json::to_string(snapshot)
        .map_err(|e| DbError::Validation(format!("assistant snapshot: {e}")))?;
    conversation::Entity::update_many()
        .col_expr(conversation::Column::BotUid, Expr::value(bot_uid))
        .col_expr(conversation::Column::AssistantSnapshot, Expr::value(snapshot))
        .col_expr(
            conversation::Column::Source,
            Expr::value(conversation::SOURCE_PERSONAL_AGENT),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Mirror of [`create`] plus optional delegation linkage: with one, a child as
/// they were before agents had names (`create_child` makes those of today).
/// `kind` follows the invariant `delegate ⟺ parent_id set`.
pub async fn create_with_delegation(
    conn: &DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    title: Option<String>,
    git_branch: Option<String>,
    delegation: Option<crate::acp::delegation::link::DelegationLink>,
) -> Result<conversation::Model, DbError> {
    create_on_instance(
        conn, folder_id, agent_type, None, title, git_branch, delegation,
    )
    .await
}

/// [`create_with_delegation`] for a conversation started on a known account:
/// `agent_instance`, one of `agent_type`'s, is written in the insert itself,
/// so no reader ever sees the row without its account. The default one, like
/// `None`, is the NULL column. It wins over the delegation link's. An
/// account of another agent is refused.
pub async fn create_on_instance(
    conn: &DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    git_branch: Option<String>,
    delegation: Option<crate::acp::delegation::link::DelegationLink>,
) -> Result<conversation::Model, DbError> {
    let kind = if delegation.is_some() {
        ConversationKind::Delegate
    } else {
        ConversationKind::Regular
    };
    create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        git_branch,
        delegation.map(Under::from),
        kind,
        agent_instance,
    )
    .await
}

/// The conversation of an agent that `parent_id` starts, in the transaction
/// that takes its name (`collab_service::reserve`).
pub(super) async fn create_child<C: ConnectionTrait>(
    conn: &C,
    parent_id: i32,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    assistant: Option<AssistantLink>,
) -> Result<conversation::Model, DbError> {
    let under = Under {
        parent_id,
        calls: None,
        assistant,
        agent_instance: None,
    };
    let kind = ConversationKind::Delegate;
    create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        None,
        Some(under),
        kind,
        agent_instance,
    )
    .await
}

/// Create an ask conversation in `folder_id`: a `kind = 'ask'` row whose
/// `parent_id` is the conversation it was asked from, so the sidebar nests it
/// under that conversation (as it does a delegation child) and the
/// conversation's Session Details lists it.
///
/// `folder_id` is the folder the caller's agent is ALREADY running in (the
/// main conversation's, when the ask was composed), not re-read off the parent:
/// the main conversation can move to another project while the ask's agent is
/// starting, and a row filed elsewhere would send its first prompt to a session
/// running in the wrong directory.
///
/// Asking from inside an ask conversation links the new one to that
/// conversation's own main conversation, so a conversation's asks are all one
/// level under it — unless that main conversation is gone, in which case the
/// ask hangs off the ask it was asked from, the one conversation the user can
/// still see it under.
///
/// A retired hidden chat folder is revived rather than refused (see
/// [`prepare_ask`]).
#[codeg_macros::boxed_async]
pub async fn create_ask(
    conn: &DatabaseConnection,
    parent_conversation_id: i32,
    folder_id: i32,
    agent_type: AgentType,
    title: Option<String>,
    git_branch: Option<String>,
) -> Result<conversation::Model, DbError> {
    let placement = prepare_ask(conn, parent_conversation_id, folder_id).await?;
    insert_ask(conn, placement, agent_type, None, title, git_branch).await
}

/// Where an ask conversation goes, as [`create_ask`] settles it before the
/// insert: [`prepare_ask`] then [`insert_ask`], for a caller with something
/// to settle right before the row is written (extensions' title, read at
/// the insert).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AskPlacement {
    folder_id: i32,
    // The conversation the ask hangs off.
    root_id: i32,
    in_chat_folder: bool,
}

/// The first half of [`create_ask`]: checks the parent and the folder,
/// picks the conversation the ask hangs off, and revives a retired hidden
/// chat folder. Writes no conversation row.
#[codeg_macros::boxed_async]
pub async fn prepare_ask(
    conn: &DatabaseConnection,
    parent_conversation_id: i32,
    folder_id: i32,
) -> Result<AskPlacement, DbError> {
    let parent = conversation::Entity::find_by_id(parent_conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await?
        .ok_or_else(|| {
            DbError::Migration(format!("Conversation not found: {parent_conversation_id}"))
        })?;
    let mut root_id = parent.id;
    if parent.kind == ConversationKind::Ask {
        if let Some(main_id) = parent.parent_id {
            let main_live = conversation::Entity::find_by_id(main_id)
                .filter(conversation::Column::DeletedAt.is_null())
                .one(conn)
                .await?
                .is_some();
            if main_live {
                root_id = main_id;
            }
        }
    }
    let folder = folder::Entity::find_by_id(folder_id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Folder not found: {folder_id}")))?;
    let in_chat_folder = folder.kind == crate::db::entities::folder::FolderKind::Chat;
    // A hidden chat folder is retired when its last conversation leaves it —
    // e.g. the main conversation being moved into a project while this ask's
    // agent was starting in its scratch directory. The agent is still running
    // there, so the folder comes back rather than the ask failing.
    if folder.deleted_at.is_some() {
        if !in_chat_folder {
            return Err(DbError::Migration(format!("Folder not found: {folder_id}")));
        }
        crate::db::service::folder_service::revive_chat_folder(conn, folder_id).await?;
    }
    Ok(AskPlacement {
        folder_id,
        root_id,
        in_chat_folder,
    })
}

/// The second half of [`create_ask`]: writes the ask row where
/// [`prepare_ask`] placed it, on the account `agent_instance` (as
/// [`create_on_instance`]). The row's first statement is the insert.
#[codeg_macros::boxed_async]
pub async fn insert_ask(
    conn: &DatabaseConnection,
    placement: AskPlacement,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    git_branch: Option<String>,
) -> Result<conversation::Model, DbError> {
    let AskPlacement {
        folder_id,
        root_id,
        in_chat_folder,
    } = placement;
    let row = create_inner(
        conn,
        folder_id,
        agent_type,
        title,
        git_branch,
        Some(Under::conversation(root_id)),
        ConversationKind::Ask,
        agent_instance,
    )
    .await?;
    // The same race against the chat folder's retirement: a retirement that
    // ran between the revive in `prepare_ask` and the insert found the folder
    // empty. One that runs after the insert sees this row and leaves the
    // folder alone (`retire_folder_if_unused` is a single conditional
    // statement), so one more revive settles it.
    if in_chat_folder {
        crate::db::service::folder_service::revive_chat_folder(conn, folder_id).await?;
    }
    Ok(row)
}

/// The source of a conversation that has no session yet: its first one starts
/// there.
pub async fn set_first_instance(
    conn: &DatabaseConnection,
    id: i32,
    instance: &AgentInstanceId,
) -> Result<(), DbError> {
    use sea_orm::sea_query::Expr;
    let named = (!instance.is_default()).then(|| instance.to_string());
    conversation::Entity::update_many()
        .col_expr(conversation::Column::AgentInstance, Expr::value(named))
        .filter(conversation::Column::Id.eq(id))
        .filter(conversation::Column::ExternalId.is_null())
        .exec(conn)
        .await?;
    Ok(())
}

/// What a new conversation hangs off.
struct Under {
    parent_id: i32,
    /// The parent's tool call and the delegation's id, of a child from before
    /// agents had names (`collab_session`).
    calls: Option<(String, String)>,
    assistant: Option<AssistantLink>,
    agent_instance: Option<AgentInstanceId>,
}

impl Under {
    fn conversation(parent_id: i32) -> Self {
        Self {
            parent_id,
            calls: None,
            assistant: None,
            agent_instance: None,
        }
    }
}

impl From<DelegationLink> for Under {
    fn from(link: DelegationLink) -> Self {
        Self {
            parent_id: link.parent_conversation_id,
            calls: Some((link.parent_tool_use_id, link.delegation_call_id)),
            assistant: link.assistant,
            agent_instance: link.agent_instance,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn create_inner<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
    agent_type: AgentType,
    title: Option<String>,
    git_branch: Option<String>,
    under: Option<Under>,
    kind: ConversationKind,
    // The account the row runs on, written with it; `None` takes the
    // delegation link's, else the default one.
    agent_instance: Option<&AgentInstanceId>,
) -> Result<conversation::Model, DbError> {
    if let Some(instance) = agent_instance {
        if instance.kind() != agent_type {
            return Err(DbError::Validation(format!(
                "{instance} is not an instance of {agent_type}"
            )));
        }
    }
    let at_str = serde_json::to_value(agent_type)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    let now = Utc::now();
    let (parent_id, calls, assistant, link_instance) = match under {
        Some(under) => (
            Some(under.parent_id),
            under.calls,
            under.assistant,
            under.agent_instance,
        ),
        None => (None, None, None, None),
    };
    let (parent_tool_use_id, delegation_call_id) = calls.unzip();
    // The added instance of this agent the row runs on; NULL is the default
    // one.
    let agent_instance = agent_instance
        .cloned()
        .or(link_instance)
        .filter(|id| id.kind() == agent_type && !id.is_default())
        .map(|id| id.to_string());
    let (assistant_id, bot_uid, assistant_snapshot) = match assistant {
        Some(a) => (
            a.id,
            a.bot_uid,
            Some(
                serde_json::to_string(&a.snapshot)
                    .map_err(|e| DbError::Migration(format!("assistant snapshot: {e}")))?,
            ),
        ),
        None => (None, None, None),
    };
    let model = conversation::ActiveModel {
        id: NotSet,
        folder_id: Set(folder_id),
        title: Set(title),
        title_locked: Set(false),
        agent_type: Set(at_str),
        status: Set(conversation::ConversationStatus::InProgress),
        kind: Set(kind),
        model: Set(None),
        git_branch: Set(git_branch),
        external_id: Set(None),
        parent_id: Set(parent_id),
        parent_tool_use_id: Set(parent_tool_use_id),
        delegation_call_id: Set(delegation_call_id),
        message_count: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
        pinned_at: Set(None),
        origin_cwd: Set(None),
        assistant_id: Set(assistant_id),
        assistant_snapshot: Set(assistant_snapshot),
        bot_uid: Set(bot_uid),
        source: Set(None),
        selector_state: Set(None),
        turn_ended_at: Set(None),
        read_through_at: Set(None),
        agent_instance: Set(agent_instance),
        instance_pinned: Set(false),
        cut_off_at: Set(None),
        background_work: Set(None),
        turn_failed: Set(false),
    };
    Ok(model.insert(conn).await?)
}

pub async fn update_status(
    conn: &DatabaseConnection,
    conversation_id: i32,
    status: conversation::ConversationStatus,
) -> Result<(), DbError> {
    let conv = conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Conversation not found: {conversation_id}")))?;
    let before = conv.turn_ended_at;
    let may_end_turn = is_turn_end_status(&status);
    let mut active: conversation::ActiveModel = conv.into();
    // `cancelled` once more says nothing new of a turn that failed.
    if status != conversation::ConversationStatus::Cancelled {
        active.turn_failed = Set(false);
    }
    active.status = Set(status);
    active.updated_at = Set(Utc::now());
    active.update(conn).await?;
    // The row read above may be stale by now, so whether the
    // `conversation_turn_ended` trigger fired is read back, not inferred.
    if may_end_turn && turn_ended_at(conn, conversation_id).await? != before {
        notify_turn_ended(conversation_id);
    }
    Ok(())
}

/// Conditional status transition (CAS): write `new_status` only if the row's
/// current `status` equals `expected`. Returns `true` when the row was
/// updated. Used by the lifecycle subscriber on disconnect/error so a
/// concurrent user-driven `completed` (or a prior `pending_review` from
/// `TurnComplete`) cannot be silently overwritten.
pub async fn update_status_if(
    conn: &DatabaseConnection,
    conversation_id: i32,
    expected: conversation::ConversationStatus,
    new_status: conversation::ConversationStatus,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let ends_turn = expected == conversation::ConversationStatus::InProgress
        && is_turn_end_status(&new_status);
    let mut update = conversation::Entity::update_many();
    if new_status != conversation::ConversationStatus::Cancelled {
        update = update.col_expr(conversation::Column::TurnFailed, Expr::value(false));
    }
    let result = update
        .col_expr(conversation::Column::Status, Expr::value(new_status))
        .col_expr(conversation::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::Status.eq(expected))
        .exec(conn)
        .await?;
    let written = result.rows_affected > 0;
    // Written only from `expected`, so the trigger fired exactly when this is
    // a turn's end.
    if written && ends_turn {
        notify_turn_ended(conversation_id);
    }
    Ok(written)
}

/// [`update_status`] for a turn that failed: `cancelled`, and `turn_failed`
/// tells it from one the user stopped. A row that already says how its turn was
/// ended early keeps that: the user stopped it (`cancelled` is written with the
/// click, before the agent answers), or codeg is going away (`cut_off_at`).
/// What the agent makes of either is no failure.
#[codeg_macros::boxed_async]
pub async fn fail_turn(conn: &DatabaseConnection, conversation_id: i32) -> Result<(), DbError> {
    let before = turn_ended_at(conn, conversation_id).await?;
    let row = conversation::Column::Id.eq(conversation_id);
    if !write_turn_failed(conn, Condition::all().add(row)).await? {
        return Err(DbError::Migration(format!("Conversation not found: {conversation_id}")));
    }
    if turn_ended_at(conn, conversation_id).await? != before {
        notify_turn_ended(conversation_id);
    }
    Ok(())
}

/// [`fail_turn`] only over a row still `in_progress`. `true`: it was.
#[codeg_macros::boxed_async]
pub async fn fail_running_turn(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<bool, DbError> {
    let row = Condition::all()
        .add(conversation::Column::Id.eq(conversation_id))
        .add(conversation::Column::Status.eq(conversation::ConversationStatus::InProgress));
    let written = write_turn_failed(conn, row).await?;
    if written {
        notify_turn_ended(conversation_id);
    }
    Ok(written)
}

/// A turn the agent had begun by itself, stopped by the user: `cancelled`, and
/// no longer failed if the turn before was. No prompt set the row `in_progress`
/// for it, so any status may be there. One a quit cut off keeps its mark, and
/// what it says. `true`: written.
#[codeg_macros::boxed_async]
pub async fn stop_own_turn(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let result = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::Status,
            Expr::value(conversation::ConversationStatus::Cancelled),
        )
        .col_expr(conversation::Column::TurnFailed, Expr::value(false))
        .col_expr(conversation::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::CutOffAt.is_null())
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

async fn write_turn_failed(conn: &DatabaseConnection, rows: Condition) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let running = Condition::all()
        .add(conversation::Column::Status.eq(conversation::ConversationStatus::InProgress))
        .add(conversation::Column::CutOffAt.is_null());
    // Read off the row as it was before this write.
    let failed = Condition::any()
        .add(running)
        .add(conversation::Column::Status.is_in([
            conversation::ConversationStatus::PendingReview,
            conversation::ConversationStatus::Completed,
        ]))
        .add(conversation::Column::TurnFailed.eq(true));
    let result = conversation::Entity::update_many()
        .col_expr(conversation::Column::TurnFailed, Expr::from(failed))
        .col_expr(
            conversation::Column::Status,
            Expr::value(conversation::ConversationStatus::Cancelled),
        )
        .col_expr(conversation::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(rows)
        .exec(conn)
        .await?;
    Ok(result.rows_affected > 0)
}

/// The rows whose turn the user did not stop: a stopped one is `cancelled`
/// without [`fail_turn`]'s flag.
fn not_stopped() -> Condition {
    Condition::any()
        .add(conversation::Column::Status.ne(conversation::ConversationStatus::Cancelled))
        .add(conversation::Column::TurnFailed.eq(true))
}

/// Settle what a runtime that is gone left behind (a crash, a `kill -9`), in
/// rows last written before `started`: an `in_progress` one becomes
/// `cancelled`, and what ran behind one ([`set_background_work`]) is lost.
/// Returns the rows it changed. Only sound when no other runtime was alive at
/// `started` (`runtime_lock::alone_since`). The user's own conversations active
/// in the last [`CUT_OFF_OFFER`] are marked cut off ([`may_be_continued`]), at
/// the time they were last active: a mark is always from the run that ended with
/// it. A turn of another one failed, as nobody stopped it.
///
/// No turn ended just now, so nothing says one did: the [`TurnEndSink`] isn't
/// told, `updated_at` stays, and the `turn_ended_at` the trigger stamps is put
/// back, or the conversation would turn unread.
#[codeg_macros::boxed_async]
pub async fn cancel_left_running(
    conn: &DatabaseConnection,
    started: chrono::DateTime<Utc>,
) -> Result<Vec<i32>, DbError> {
    use sea_orm::sea_query::Expr;
    use sea_orm::{ExprTrait, TransactionTrait};

    let left_running = Condition::all()
        .add(conversation::Column::Status.eq(conversation::ConversationStatus::InProgress))
        .add(conversation::Column::UpdatedAt.lt(started))
        .add(conversation::Column::DeletedAt.is_null());
    let work_lost = Condition::all()
        .add(conversation::Column::BackgroundWork.is_not_null())
        .add(conversation::Column::CutOffAt.is_null())
        .add(conversation::Column::UpdatedAt.lt(started))
        .add(conversation::Column::DeletedAt.is_null());
    let left_behind = Condition::any()
        .add(left_running.clone())
        .add(work_lost.clone());
    let txn = conn.begin().await?;
    // A write that changes nothing comes first, to read under the write lock:
    // SQLite refuses the lock to a transaction that read before another wrote.
    let found = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::UpdatedAt,
            Expr::col(conversation::Column::UpdatedAt),
        )
        .filter(left_behind.clone())
        .exec(&txn)
        .await?;
    if found.rows_affected == 0 {
        txn.rollback().await?;
        return Ok(Vec::new());
    }
    let rows: Vec<(i32, Option<i64>)> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::Id)
        .column(conversation::Column::TurnEndedAt)
        .filter(left_behind.clone())
        .into_tuple()
        .all(&txn)
        .await?;
    // The quit that ended the run may have got to it, and says when that was.
    let not_marked_since = Condition::any()
        .add(conversation::Column::CutOffAt.is_null())
        .add(
            Expr::col(conversation::Column::CutOffAt)
                .lt(Expr::col(conversation::Column::UpdatedAt)),
        );
    conversation::Entity::update_many()
        .col_expr(
            conversation::Column::CutOffAt,
            Expr::col(conversation::Column::UpdatedAt),
        )
        .filter(left_behind)
        .filter(not_marked_since)
        // A turn the user stopped isn't taken up again for what ran behind it.
        .filter(not_stopped())
        .filter(conversation::Column::UpdatedAt.gte(started - CUT_OFF_OFFER))
        .filter(may_be_continued())
        .exec(&txn)
        .await?;
    // What is offered keeps the list, to name what was lost.
    conversation::Entity::update_many()
        .col_expr(
            conversation::Column::BackgroundWork,
            Expr::value(None::<String>),
        )
        .filter(work_lost)
        .exec(&txn)
        .await?;
    conversation::Entity::update_many()
        .col_expr(
            conversation::Column::Status,
            Expr::value(conversation::ConversationStatus::Cancelled),
        )
        .col_expr(
            conversation::Column::TurnFailed,
            conversation::Column::CutOffAt.is_null(),
        )
        .filter(left_running)
        .exec(&txn)
        .await?;
    for (id, turn_ended_at) in &rows {
        conversation::Entity::update_many()
            .col_expr(
                conversation::Column::TurnEndedAt,
                Expr::value(*turn_ended_at),
            )
            .filter(conversation::Column::Id.eq(*id))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(rows.into_iter().map(|(id, _)| id).collect())
}

/// How long after its last activity a conversation a crash cut off is still
/// offered for continuing.
const CUT_OFF_OFFER: chrono::Duration = chrono::Duration::days(7);

/// The conversations whose cut-off turn is the user's to continue. An
/// assistant's, a delegated child, a `codeg-cli` run, a work-board task's and
/// an automation's have their own way back, or none. So does one that stopped
/// because its source can't be used: it waits for that, or asks what to do.
fn may_be_continued() -> Condition {
    use sea_orm::sea_query::Query;
    let tasks = Query::select()
        .column(work_task::Column::ConversationId)
        .from(work_task::Entity)
        .and_where(work_task::Column::ConversationId.is_not_null())
        .to_owned();
    let automations = Query::select()
        .column(automation_run::Column::ConversationId)
        .from(automation_run::Entity)
        .and_where(automation_run::Column::ConversationId.is_not_null())
        .to_owned();
    let stops = Query::select()
        .column(conversation_stop::Column::ConversationId)
        .from(conversation_stop::Entity)
        .to_owned();
    Condition::all()
        .add(conversation::Column::DeletedAt.is_null())
        .add(conversation::Column::Kind.is_in([
            ConversationKind::Regular,
            ConversationKind::Chat,
            ConversationKind::Ask,
        ]))
        .add(conversation::Column::Source.is_null())
        .add(conversation::Column::Id.not_in_subquery(tasks))
        .add(conversation::Column::Id.not_in_subquery(automations))
        .add(conversation::Column::Id.not_in_subquery(stops))
}

/// Keep what runs behind a conversation once its turn has ended. `false`: the
/// row said so already, or a quit cut the conversation off, and the list stays
/// as what was lost with it. `updated_at` stays.
pub async fn set_background_work(
    conn: &DatabaseConnection,
    conversation_id: i32,
    work: &[BackgroundWork],
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let list = BackgroundWork::to_json(work);
    let column = conversation::Column::BackgroundWork;
    let differs = match &list {
        Some(list) => Condition::any()
            .add(column.is_null())
            .add(column.ne(list.as_str())),
        None => Condition::all().add(column.is_not_null()),
    };
    let written = conversation::Entity::update_many()
        .col_expr(column, Expr::value(list))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::CutOffAt.is_null())
        .filter(differs)
        .exec(conn)
        .await?;
    Ok(written.rows_affected > 0)
}

/// Mark a conversation a quit is about to cut off, in its turn or in what runs
/// behind it, if it is one to offer for continuing ([`may_be_continued`]). A
/// turn the user stopped isn't cut off: the stop wrote `cancelled` at once,
/// before the agent answers. `updated_at` stays.
pub async fn mark_cut_off(
    conn: &DatabaseConnection,
    conversation_id: i32,
    at: chrono::DateTime<Utc>,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let written = conversation::Entity::update_many()
        .col_expr(conversation::Column::CutOffAt, Expr::value(at))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(not_stopped())
        .filter(may_be_continued())
        .exec(conn)
        .await?;
    Ok(written.rows_affected > 0)
}

/// Take the cut-off mark of a conversation a message is about to go to, and
/// with it what was lost: without the mark the list says what runs. `None`: it
/// had none, or another message took it first. `updated_at` stays.
pub async fn take_cut_off(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<CutOff>, DbError> {
    use sea_orm::sea_query::Expr;
    let mark: Option<(Option<chrono::DateTime<Utc>>, Option<String>)> =
        conversation::Entity::find_by_id(conversation_id)
            .select_only()
            .column(conversation::Column::CutOffAt)
            .column(conversation::Column::BackgroundWork)
            .into_tuple()
            .one(conn)
            .await?;
    let Some((Some(at), lost)) = mark else {
        return Ok(None);
    };
    let lost = BackgroundWork::parse(lost.as_deref());
    let taken = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::CutOffAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(
            conversation::Column::BackgroundWork,
            Expr::value(None::<String>),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::CutOffAt.is_not_null())
        .exec(conn)
        .await?;
    Ok((taken.rows_affected > 0).then_some(CutOff { at, lost }))
}

/// Put back what [`take_cut_off`] took for a message that never reached the
/// agent, unless the conversation was marked again since: what was lost is
/// named again.
pub async fn put_back_cut_off(
    conn: &DatabaseConnection,
    conversation_id: i32,
    cut_off: &CutOff,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let written = conversation::Entity::update_many()
        .col_expr(conversation::Column::CutOffAt, Expr::value(cut_off.at))
        .col_expr(
            conversation::Column::BackgroundWork,
            Expr::value(BackgroundWork::to_json(&cut_off.lost)),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::CutOffAt.is_null())
        .exec(conn)
        .await?;
    Ok(written.rows_affected > 0)
}

/// [`put_back_cut_off`] for a mark that was held for a while: not once a
/// message has gone out since `turn_ended_at` was read
/// ([`is_untouched_since`]).
pub async fn return_cut_off(
    conn: &DatabaseConnection,
    conversation_id: i32,
    cut_off: &CutOff,
    turn_ended_at: Option<i64>,
) -> Result<bool, DbError> {
    if !is_untouched_since(conn, conversation_id, turn_ended_at).await? {
        return Ok(false);
    }
    put_back_cut_off(conn, conversation_id, cut_off).await
}

/// Whether nobody has sent the conversation a message since its `turn_ended_at`
/// was read: no turn runs, and none has ended. A turn the agent began by itself
/// is no message, and leaves both as they are.
pub async fn is_untouched_since(
    conn: &DatabaseConnection,
    conversation_id: i32,
    turn_ended_at: Option<i64>,
) -> Result<bool, DbError> {
    let row = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await?;
    Ok(row.is_some_and(|row| {
        row.status != conversation::ConversationStatus::InProgress
            && row.turn_ended_at == turn_ended_at
    }))
}

/// A turn ended well in a conversation that is marked cut off, and nothing it
/// left running was lost: there is nothing to continue any more. Not in one
/// whose turn was cut off itself, which reads `cancelled`: a turn the agent
/// begins on its own doesn't finish that one. `updated_at` stays.
pub async fn drop_cut_off(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let dropped = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::CutOffAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(
            conversation::Column::BackgroundWork,
            Expr::value(None::<String>),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::CutOffAt.is_not_null())
        .filter(not_stopped())
        .exec(conn)
        .await?;
    Ok(dropped.rows_affected > 0)
}

/// The conversations marked cut off at `since` or later that are the user's to
/// continue ([`may_be_continued`]), the one that was active last first; `only`
/// this one if it is among them.
pub async fn cut_off_since(
    conn: &DatabaseConnection,
    since: chrono::DateTime<Utc>,
    only: Option<i32>,
) -> Result<Vec<conversation::Model>, DbError> {
    use sea_orm::QueryTrait;
    Ok(conversation::Entity::find()
        .filter(conversation::Column::CutOffAt.gte(since))
        .filter(may_be_continued())
        .apply_if(only, |found, id| found.filter(conversation::Column::Id.eq(id)))
        .order_by_desc(conversation::Column::UpdatedAt)
        .order_by_desc(conversation::Column::Id)
        .all(conn)
        .await?)
}

/// Observer of a turn's end: told the id of a conversation whose
/// `turn_ended_at` the `conversation_turn_ended` trigger just stamped through
/// [`update_status`], [`update_status_if`], [`fail_turn`] or
/// [`fail_running_turn`]. Installed once by the root package at startup
/// (desktop and server), which broadcasts the row so every client sees it turn
/// unread — some callers of those write the status and send nothing. Not
/// installed (tests, a lower layer alone): nothing is told. A write that
/// bypasses them (an entity saved directly) is not seen here; those callers
/// already broadcast the row themselves.
pub type TurnEndSink = std::sync::Arc<dyn Fn(i32) + Send + Sync>;

static TURN_END_SINK: std::sync::OnceLock<TurnEndSink> = std::sync::OnceLock::new();

/// Install the [`TurnEndSink`]. Only the first install takes.
pub fn install_turn_end_sink(sink: TurnEndSink) {
    let _ = TURN_END_SINK.set(sink);
}

fn notify_turn_ended(conversation_id: i32) {
    if let Some(sink) = TURN_END_SINK.get() {
        sink(conversation_id);
    }
}

/// The statuses whose arrival from `in_progress` ends a turn — the
/// `conversation_turn_ended` trigger's `WHEN`.
fn is_turn_end_status(status: &conversation::ConversationStatus) -> bool {
    matches!(
        status,
        conversation::ConversationStatus::PendingReview
            | conversation::ConversationStatus::Cancelled
    )
}

async fn turn_ended_at(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<i64>, DbError> {
    let row: Option<Option<i64>> = conversation::Entity::find_by_id(conversation_id)
        .select_only()
        .column(conversation::Column::TurnEndedAt)
        .into_tuple()
        .one(conn)
        .await?;
    Ok(row.flatten())
}

/// Move the read watermark up to `seen` — the `turn_ended_at` of the turn
/// the user actually saw, as the client last had it. Clamped to the row's
/// own `turn_ended_at`, so a value from the future never marks later turns
/// read; never moves back, so a late, repeated or reordered report is a
/// no-op. Returns the new watermark when it moved, `None` when nothing was
/// written (already read that far, no turn ended yet, no such row).
pub async fn mark_read(
    conn: &DatabaseConnection,
    conversation_id: i32,
    seen: i64,
) -> Result<Option<i64>, DbError> {
    use sea_orm::sea_query::Expr;
    let result = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::ReadThroughAt,
            Expr::cust_with_values("MIN(?, \"turn_ended_at\")", [seen]),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::TurnEndedAt.is_not_null())
        .filter(
            sea_orm::Condition::any()
                .add(conversation::Column::ReadThroughAt.is_null())
                .add(Expr::cust_with_values(
                    "\"read_through_at\" < MIN(?, \"turn_ended_at\")",
                    [seen],
                )),
        )
        .exec(conn)
        .await?;
    if result.rows_affected == 0 {
        return Ok(None);
    }
    let row: Option<Option<i64>> = conversation::Entity::find_by_id(conversation_id)
        .select_only()
        .column(conversation::Column::ReadThroughAt)
        .into_tuple()
        .one(conn)
        .await?;
    Ok(row.flatten())
}

/// Manual rename: set the title AND lock it. Once locked, the per-turn
/// auto-title backfill ([`refresh_auto_title`]) leaves this row alone, so the
/// user's hand-picked name survives every subsequent session-file parse.
pub async fn update_title(
    conn: &DatabaseConnection,
    conversation_id: i32,
    title: String,
) -> Result<(), DbError> {
    let conv = conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Conversation not found: {conversation_id}")))?;
    let mut active: conversation::ActiveModel = conv.into();
    active.title = Set(Some(title));
    active.title_locked = Set(true);
    active.updated_at = Set(Utc::now());
    active.update(conn).await?;
    Ok(())
}

/// Auto-derive counterpart to [`update_title`]: write `title` ONLY when the row
/// is not user-locked and the value actually changed. Never sets `title_locked`
/// (the title stays eligible for future auto-refreshes, e.g. when an agent like
/// OpenCode regenerates its own session title) and deliberately does NOT bump
/// `updated_at` — a title backfill is metadata, not user activity, so it must
/// not float the row to the top of a recency-sorted sidebar. Returns `true`
/// when a row was written so the caller can broadcast a sidebar upsert.
///
/// Implemented as a single conditional UPDATE (`... WHERE id = ? AND
/// title_locked = false AND (title IS NULL OR title <> ?)`) so the lock/equality
/// checks and the write are atomic: a manual rename ([`update_title`], which
/// sets `title_locked = true`) that lands between a would-be read and the write
/// can never be clobbered, because the lock predicate is re-evaluated at write
/// time by the database. A non-existent row simply matches nothing (`false`).
///
/// So does one that went on in another session ([`opening_moves`]), or is about
/// to: an agent names that session after what it was handed over, and from
/// there on the title is the user's alone to change.
pub async fn refresh_auto_title(
    conn: &DatabaseConnection,
    conversation_id: i32,
    title: String,
) -> Result<bool, DbError> {
    let row = Condition::all()
        .add(conversation::Column::Id.eq(conversation_id))
        .add(conversation::Column::DeletedAt.is_null());
    Ok(write_auto_title(conn, conversation_id, row, &title).await?.is_some())
}

/// [`refresh_auto_title`] with the title a reader found in the session it read.
/// Returns what was written, when anything was.
pub async fn refresh_read_title(
    conn: &DatabaseConnection,
    read: &ReadFrom,
    title: &str,
) -> Result<Option<String>, DbError> {
    write_auto_title(conn, read.conversation_id, read.still_on_it(), title).await
}

/// A title an agent gave a session, as the row takes it on.
struct AutoTitle {
    words: String,
    /// It has a reference link in it: that is the first message itself, as it
    /// was sent and maybe cut short. The row was named after that already, and
    /// may have more of it.
    is_first_message: bool,
}

impl AutoTitle {
    fn of(given: &str) -> Option<Self> {
        let given = given.trim();
        let words = crate::parsers::title_in_words(given).trim().to_owned();
        (!words.is_empty()).then(|| Self {
            is_first_message: words != given,
            words,
        })
    }
}

/// The UPDATE of [`refresh_auto_title`], on `row`, a condition that names
/// `conversation_id`. Returns what it wrote, when it did.
async fn write_auto_title(
    conn: &DatabaseConnection,
    conversation_id: i32,
    row: Condition,
    title: &str,
) -> Result<Option<String>, DbError> {
    use sea_orm::sea_query::Expr;
    let Some(title) = AutoTitle::of(title) else {
        return Ok(None);
    };
    let other = match title.is_first_message {
        false => conversation::Column::Title.ne(title.words.as_str()),
        true => Expr::cust_with_values(
            "substr(title, 1, ?) <> ?",
            [
                sea_orm::Value::from(title.words.chars().count() as i64),
                sea_orm::Value::from(title.words.as_str()),
            ],
        ),
    };
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::Title, Expr::value(title.words.as_str()))
        .filter(row)
        .filter(conversation::Column::TitleLocked.eq(false))
        .filter(never_left_its_first_session(conversation_id))
        .filter(
            sea_orm::Condition::any()
                .add(conversation::Column::Title.is_null())
                .add(other),
        )
        .exec(conn)
        .await?;
    Ok((res.rows_affected > 0).then_some(title.words))
}

/// First-prompt seed: write `title` ONLY when the row is unlocked AND still
/// empty. Unlike [`refresh_auto_title`], this will not replace an existing
/// name — a later user prompt must not overwrite the first one, and an
/// agent-generated ACP title that already landed must not be clobbered by
/// the next send. Returns `true` when a row was written so the caller can
/// broadcast a sidebar upsert. Does not bump `updated_at` or set the lock.
pub async fn seed_auto_title_if_empty(
    conn: &DatabaseConnection,
    conversation_id: i32,
    title: String,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let title = title.trim();
    if title.is_empty() {
        return Ok(false);
    }
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::Title, Expr::value(title))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::TitleLocked.eq(false))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(
            sea_orm::Condition::any()
                .add(conversation::Column::Title.is_null())
                .add(conversation::Column::Title.eq("")),
        )
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Write the session's `model` ONLY when the row still has none. The sibling
/// of [`seed_auto_title_if_empty`], and for the same reason: a conversation
/// row is inserted before the agent has named a model, so the column is NULL
/// for every session started in-app and only the transcript knows the answer.
/// Without this the sidebar — which reads the row, not the transcript — could
/// only show a model for imported sessions.
///
/// First value wins. The detail view re-reads the transcript on every open and
/// stays exact, so the stored value is a cheap projection for the list rather
/// than a second source of truth; re-writing it on every model switch would
/// buy a row write per switch for a chip nobody reads mid-turn.
///
/// Returns `true` when a row was written so the caller can broadcast a sidebar
/// upsert: never once the conversation is on another session than the one the
/// model was read in. Does not bump `updated_at` — the sidebar sorts on it, and
/// merely opening a conversation must not float it to the top of Recent (same
/// reasoning as [`update_pin`]).
pub async fn seed_model_if_empty(
    conn: &DatabaseConnection,
    read: &ReadFrom,
    model: &str,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let model = model.trim();
    if model.is_empty() {
        return Ok(false);
    }
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::Model, Expr::value(model))
        .filter(read.still_on_it())
        .filter(
            sea_orm::Condition::any()
                .add(conversation::Column::Model.is_null())
                .add(conversation::Column::Model.eq("")),
        )
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Lock a row's title WITHOUT rewriting it. For a conversation whose name was
/// typed by the user somewhere else — a work task's title, an automation's name
/// — the seed passed to [`create`] already IS the name; all that's missing is
/// the promise that [`refresh_auto_title`] will keep its hands off it, exactly
/// as it does after a manual rename ([`update_title`]).
///
/// Without this, a task-launched session drifts to whatever the agent's session
/// file parses to — for agents with no title of their own, the first line of the
/// composed prompt — and the board's own name for the work is lost (issue #495).
///
/// Deliberately does NOT touch `title` or bump `updated_at`: like
/// [`refresh_auto_title`], flipping this flag is metadata, not user activity,
/// and must not float the row to the top of a recency-sorted sidebar. A
/// non-existent row simply matches nothing.
///
/// Callers must lock BEFORE broadcasting the row's first sidebar upsert: the
/// conversation id is not knowable to any client until that broadcast, so
/// locking first makes an auto-title backfill on this row impossible rather
/// than merely unlikely.
/// Record where conversation `conversation_id` was started from (see
/// `conversation::Model::source`). Written once, right after the row is
/// created and before it is announced, so the first upsert carries it.
pub async fn set_source(
    conn: &DatabaseConnection,
    conversation_id: i32,
    source: &str,
) -> Result<(), DbError> {
    use sea_orm::sea_query::Expr;
    conversation::Entity::update_many()
        .col_expr(conversation::Column::Source, Expr::value(source))
        .filter(conversation::Column::Id.eq(conversation_id))
        .exec(conn)
        .await?;
    Ok(())
}

pub async fn lock_title(conn: &DatabaseConnection, conversation_id: i32) -> Result<(), DbError> {
    use sea_orm::sea_query::Expr;
    conversation::Entity::update_many()
        .col_expr(conversation::Column::TitleLocked, Expr::value(true))
        .filter(conversation::Column::Id.eq(conversation_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Rename a locked title when its OWNER was renamed: write `new_title` only if
/// the row still carries `expected`. Used when a work task is retitled — the
/// session it produced should follow the card it came from, but only while the
/// two are still in sync.
///
/// The equality guard is the whole point. Both a task-derived title and a hand
/// picked one leave `title_locked = true`, so the flag alone cannot tell them
/// apart; `expected` (the task's PREVIOUS title) can. If the user renamed the
/// conversation themselves, nothing matches and not a byte is written. Same
/// optimistic shape as [`refresh_auto_title`]: one conditional UPDATE, so the
/// comparison happens at write time in the database and a rename landing in
/// between can never be clobbered. Returns `true` when a row was written.
///
/// Leaves `title_locked` alone (already true for every row this can match) and,
/// like its siblings, does not bump `updated_at`.
pub async fn retitle_if_unchanged(
    conn: &DatabaseConnection,
    conversation_id: i32,
    expected: &str,
    new_title: &str,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let new_title = new_title.trim();
    if new_title.is_empty() || new_title == expected {
        return Ok(false);
    }
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::Title, Expr::value(new_title))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::Title.eq(expected))
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Conditionally adopt one title discovered from Codex's session index.
///
/// Every field used to select the candidate is re-checked in the UPDATE, plus
/// the title observed by the candidate read. This prevents a delayed refresh
/// from writing an index title after the row was re-pointed, deleted, manually
/// renamed, moved into a deleted folder, or refreshed by another task. As
/// [`refresh_auto_title`], it leaves a row alone that went on in another
/// session.
///
/// `kind` is deliberately absent: it is written once at insert and never
/// updated, so the candidate query's filter cannot go stale between the two.
async fn refresh_codex_auto_title_candidate(
    conn: &DatabaseConnection,
    candidate: &conversation::Model,
    title: &str,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;

    let (Some(title), Some(external_id)) =
        (AutoTitle::of(title), candidate.external_id.as_deref())
    else {
        return Ok(false);
    };
    let has_it = candidate.title.as_deref().is_some_and(|old| match title.is_first_message {
        true => old.starts_with(&title.words),
        false => old == title.words,
    });
    if has_it {
        return Ok(false);
    }

    let old_title = match candidate.title.as_deref() {
        Some(old_title) => conversation::Column::Title.eq(old_title),
        None => conversation::Column::Title.is_null(),
    };
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::Title, Expr::value(title.words))
        .filter(conversation::Column::Id.eq(candidate.id))
        .filter(conversation::Column::AgentType.eq(AgentType::Codex.as_wire().into_owned()))
        .filter(conversation::Column::ExternalId.eq(external_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::TitleLocked.eq(false))
        .filter(
            conversation::Column::FolderId.in_subquery(
                sea_orm::sea_query::Query::select()
                    .column(folder::Column::Id)
                    .from(folder::Entity)
                    .and_where(folder::Column::DeletedAt.is_null())
                    .to_owned(),
            ),
        )
        .filter(never_left_its_first_session(candidate.id))
        .filter(old_title)
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Refresh every live, unlocked Codex conversation whose external session id
/// has a title in `titles`. Candidate selection is limited to indexed session
/// ids and chunked below SQLite's bound-variable limit. Each UPDATE atomically
/// re-checks the complete candidate identity via
/// [`refresh_codex_auto_title_candidate`]. Converged rows issue no UPDATE and
/// title refreshes never bump `updated_at`. This is a best-effort reconciliation:
/// a failed chunk or row is logged and skipped while successful row ids are
/// retained for downstream notifications.
///
/// Candidate scope mirrors [`list_all`]'s own visibility rules — a live folder
/// and `kind != 'loop'` — because every refreshed id is broadcast as a sidebar
/// upsert. Refreshing a row this query would never return would push a row the
/// list deliberately hides into every client's sidebar until its next refetch.
///
/// `titles` are the default Codex home's, so a conversation on an account that
/// reads another one keeps its own title, as an import leaves it alone.
///
/// Each candidate keeps its OWN autocommit UPDATE rather than sharing one
/// transaction per chunk: the guarantee callers rely on is that a row that
/// failed (or lost its CAS) never holds back the rows that succeeded, and a
/// chunk-wide transaction would roll those back together.
#[codeg_macros::boxed_async]
pub async fn refresh_codex_auto_titles(
    conn: &DatabaseConnection,
    titles: &HashMap<String, String>,
) -> Vec<i32> {
    if titles.is_empty() {
        return Vec::new();
    }

    const SQLITE_TITLE_QUERY_CHUNK_SIZE: usize = 500;
    let external_ids: Vec<String> = titles
        .iter()
        .filter(|(_, title)| !title.trim().is_empty())
        .map(|(external_id, _)| external_id.clone())
        .collect();
    let mut refreshed = Vec::new();
    // Read once a candidate on an added account needs them.
    let mut rules: Option<ImportRules> = None;

    for external_id_chunk in external_ids.chunks(SQLITE_TITLE_QUERY_CHUNK_SIZE) {
        let candidates = match conversation::Entity::find()
            .filter(conversation::Column::AgentType.eq(AgentType::Codex.as_wire().into_owned()))
            .filter(conversation::Column::ExternalId.is_in(external_id_chunk.iter().cloned()))
            .filter(conversation::Column::DeletedAt.is_null())
            .filter(conversation::Column::TitleLocked.eq(false))
            .filter(conversation::Column::Kind.ne(ConversationKind::Loop))
            .filter(
                conversation::Column::FolderId.in_subquery(
                    sea_orm::sea_query::Query::select()
                        .column(folder::Column::Id)
                        .from(folder::Entity)
                        .and_where(folder::Column::DeletedAt.is_null())
                        .to_owned(),
                ),
            )
            .order_by_asc(conversation::Column::Id)
            .all(conn)
            .await
        {
            Ok(candidates) => candidates,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::db::service::conversation_service", 
                    error = %error,
                    session_count = external_id_chunk.len(),
                    "failed to select Codex title refresh candidates; skipping chunk"
                );
                continue;
            }
        };

        if rules.is_none() && candidates.iter().any(|row| row.agent_instance.is_some()) {
            rules = Some(ImportRules::load_or_default(conn).await);
        }
        for candidate in candidates {
            if rules
                .as_ref()
                .is_some_and(|rules| !rules.may_refresh(&candidate))
            {
                continue;
            }
            let Some(external_id) = candidate.external_id.as_deref() else {
                continue;
            };
            let Some(title) = titles.get(external_id) else {
                continue;
            };
            match refresh_codex_auto_title_candidate(conn, &candidate, title).await {
                Ok(true) => refreshed.push(candidate.id),
                Ok(false) => {}
                Err(error) => tracing::warn!(target: "codeg_lib::db::service::conversation_service", 
                    error = %error,
                    conversation_id = candidate.id,
                    external_id,
                    "failed to refresh Codex title candidate; skipping row"
                ),
            }
        }
    }

    refreshed
}

/// Adopt an imported conversation's newest activity from its agent-side
/// transcript: stamp `updated_at` with the session file's own last-activity
/// time (never `now()` — the scan is not the activity) and re-sync
/// `message_count`. Returns `true` when a row was written, so the caller can
/// broadcast a sidebar upsert.
///
/// This is the counterpart to [`refresh_auto_title`] for the OTHER half of a
/// re-import: a session the user kept working on in the agent's own CLI after
/// importing it into codeg. Its title may be unchanged while its activity is
/// hours newer, and `updated_at` is what the sidebar's "recently updated"
/// ordering (and the relative timestamp on each row) reads.
///
/// One conditional UPDATE, guarded so it can never do harm:
/// * `updated_at < activity_at` — strictly forward. A re-import can never move
///   a conversation backwards or re-order an unchanged one, re-running is a
///   no-op, and a turn running live in codeg (which stamps `updated_at =
///   now()`) wins over a transcript tail parsed moments earlier.
/// * `deleted_at IS NULL` — a soft-deleted conversation stays deleted; agent
///   activity must not half-resurrect an invisible row.
/// * `parent_id IS NULL` — delegation children are not sidebar rows and are
///   maintained by the delegation flow.
///
/// Everything else the user owns is left alone: `created_at`, `title` (and its
/// lock), `pinned_at`, `status`, and folder placement.
pub async fn refresh_external_activity(
    conn: &DatabaseConnection,
    conversation_id: i32,
    activity_at: chrono::DateTime<Utc>,
    message_count: u32,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::UpdatedAt, Expr::value(activity_at))
        .col_expr(
            conversation::Column::MessageCount,
            Expr::value(message_count as i32),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::ParentId.is_null())
        .filter(conversation::Column::UpdatedAt.lt(activity_at))
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Pin or unpin a conversation. Sets `pinned_at = now()` when pinning, `NULL`
/// when unpinning. Only the `pinned_at` column is written — `updated_at` is
/// deliberately left untouched (SeaORM updates only the `Set` field), because
/// pinning is a view preference, not conversation activity, and must not float
/// the row to the top of a recency-sorted sidebar (same reasoning as
/// [`refresh_auto_title`]). The sidebar's "Pinned" section orders by `pinned_at`
/// descending, so a freshly pinned conversation jumps to the top.
pub async fn update_pin(
    conn: &DatabaseConnection,
    conversation_id: i32,
    pinned: bool,
) -> Result<(), DbError> {
    let conv = conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Conversation not found: {conversation_id}")))?;
    let mut active: conversation::ActiveModel = conv.into();
    active.pinned_at = Set(pinned.then(Utc::now));
    active.update(conn).await?;
    Ok(())
}

/// Bind an agent session id (`external_id`) to a conversation row WITHOUT ever
/// orphaning the session it was previously bound to.
///
/// Returns `Some(preserved_row_id)` when the previous session had to be moved
/// onto a freshly inserted row to keep it reachable, `None` when the write was
/// an ordinary (re)binding that created nothing.
///
/// Either `Ok` is a promise the caller builds on: **the row is now bound to
/// `external_id`**. `send_prompt_linked` flips the row to `InProgress` and
/// dispatches the prompt on exactly that basis. When the id cannot be taken
/// because another row holds it, this returns [`DbError::Conflict`] rather than
/// a quiet `Ok(None)` — see the conflict guard in the body for why reporting a
/// refusal as success would misfile the user's turn.
///
/// # The invariant
///
/// **After this commits, the previous session's history is still reachable.**
///
/// Stated as a post-condition on purpose. The tempting phrasing ("before
/// re-pointing, some other row must already hold S1") reads as an ordering
/// requirement and leads straight into the unique index below.
///
/// Note "history is reachable", not "some row holds the id". `continues` is
/// what separates the two: it lists the sessions the INCOMING id carries
/// forward (see [`crate::acp::continued_session_ids`]). When the outgoing id
/// is one of them, this is the same conversation moving to a new agent
/// session — its turns are still readable through the new id, so the row just
/// advances and nothing is split off. Passing an empty slice is always safe
/// in the sense that it never loses data; it only risks splitting a
/// continuation into a duplicate conversation.
///
/// Why it matters: the conversation list is built purely from DB rows
/// (`list_all`) — nothing scans the agent's own transcript store. So a session
/// id that no row references is invisible in the UI even though its transcript
/// is intact on disk, and the user reasonably reads that as "my conversation
/// was deleted". That is codeg#500: a connection spawned with `session_id =
/// None` mints a fresh session, then a prompt carrying an existing
/// `conversation_id` adopts that row and the fresh id lands on top of the id
/// the row's whole history hangs off.
///
/// # Why the writes are ordered the way they are
///
/// `idx_conversation_external_agent` is UNIQUE over the session, the agent
/// type and the account (see `m20261222_000001_agent_instances`), and the
/// preserving row stays on the current row's account. So it can only be
/// inserted AFTER the current row has released S1 — insert-first fails the
/// constraint every time. Both statements share one transaction, so
/// the "S1 released but nobody holds it" window can never be observed by
/// another connection and never commits. (SQLite treats NULLs as distinct, so
/// any number of rows may sit at `external_id IS NULL`.)
///
/// The claim write that opens the transaction is a SELF-ASSIGNMENT
/// (`updated_at = updated_at`). It exists for the same reason as the one in
/// `persist_fork_outcome` — lead with a write so SQLite takes the writer lock
/// immediately instead of a deferred read snapshot it may fail to promote
/// (`SQLITE_BUSY_SNAPSHOT`, surfaced as a bogus "database is locked") — but it
/// must not CHANGE `updated_at`, because the row is read straight afterwards
/// and the preserving row copies that pre-transition timestamp to hold its
/// place in the sidebar's activity ordering. A self-assigning UPDATE still
/// matches the row and still claims the lock.
///
/// The `deleted_at IS NULL` guard is inherited from the previous
/// `update_external_id`: `SessionStarted` writes are not serialized against
/// deletes (deleting only soft-marks the row; the agent stays connected and
/// bound), so a late event must not half-resurrect an invisible row.
#[codeg_macros::boxed_async]
pub async fn bind_external_id(
    conn: &DatabaseConnection,
    conversation_id: i32,
    external_id: &str,
    continues: &[String],
) -> Result<Option<i32>, DbError> {
    use sea_orm::sea_query::Expr;
    use sea_orm::TransactionTrait;

    let external_id = external_id.to_string();
    let continues: Vec<String> = continues.to_vec();
    // The closure below MOVES `external_id`; keep a copy for the conflict
    // message, which is built after the transaction has returned.
    let requested_id = external_id.clone();
    let outcome = conn
        .transaction::<_, BindTxOutcome, sea_orm::DbErr>(|txn| {
            Box::pin(async move {
                let now = Utc::now();

                // Claim the writer lock without disturbing any value.
                let claimed = conversation::Entity::update_many()
                    .col_expr(
                        conversation::Column::UpdatedAt,
                        Expr::col(conversation::Column::UpdatedAt),
                    )
                    .filter(conversation::Column::Id.eq(conversation_id))
                    .filter(conversation::Column::DeletedAt.is_null())
                    .exec(txn)
                    .await?;
                if claimed.rows_affected == 0 {
                    // Gone or soft-deleted. Every caller treats "no live row" as
                    // nothing to do, so this stays Ok — same contract the old
                    // `update_external_id` had.
                    return Ok(BindTxOutcome::Bound(None));
                }

                // Read under the write lock: pristine values, and no other
                // writer can interpose before this transaction finishes.
                let current = conversation::Entity::find_by_id(conversation_id)
                    .one(txn)
                    .await?
                    .ok_or_else(|| {
                        sea_orm::DbErr::Custom(format!("conversation {conversation_id} not found"))
                    })?;

                let previous = current.external_id.clone();
                let repoints_away = matches!(
                    previous.as_deref(),
                    Some(prev) if prev != external_id && !continues.iter().any(|c| c == prev)
                );

                // Conflict guard, covering BOTH write branches below.
                //
                // `idx_conversation_external_agent` is UNIQUE per account (see
                // `holds_session_on`; another account's copy of the session is
                // its own conversation) and — unlike every read in this
                // module — carries no `deleted_at` predicate, so a soft-deleted
                // row still occupies its id. Claiming an id another row holds
                // therefore fails the constraint outright, rolls the whole
                // transaction back, and surfaces a raw "UNIQUE constraint
                // failed" out of `send_prompt_linked`: the user's prompt just
                // errors. Both branches are exposed — the plain bind (a fresh
                // row whose connection resumed a session codeg already has a
                // row for) as much as the split's release.
                //
                // Refuse instead, and change nothing. The invariant still
                // holds, from both ends: this row keeps the session it had, and
                // the incoming session is already reachable through the row
                // that holds it. Taking the id would orphan THAT row's history
                // — the very failure this function exists to prevent — so there
                // is no better move available here, only a louder one.
                //
                // A soft-deleted holder is refused on the same terms rather
                // than having its id taken, matching how the rest of this
                // module treats rows the sidebar never shows (`import_one` and
                // `refresh_existing` return `Skipped` for one instead of
                // rewriting it). Conversations have no restore path, so such a
                // row is inert — but it is inert with the id, and the index
                // counts it.
                //
                // Skipped when this row already holds the id: it is then the
                // holder, so by the same index no other row can be.
                //
                // Surfaced as `DbError::Conflict`, NOT as a quiet `Ok(None)`.
                // The distinction is load-bearing: `Ok` here means "this row is
                // bound to `external_id`", and `send_prompt_linked` goes on to
                // flip the row to `InProgress` and dispatch the prompt on that
                // basis. A refusal reported as success would send the turn into
                // a session the row does not own — it would land in the HOLDER
                // row's transcript while every event named the refused row, so
                // the user's message would move conversations on reload. An
                // `Err` returns before either step, exactly as the raw unique
                // violation used to, and the retry in
                // `lifecycle::handle_event_with_retry` gives up after three
                // attempts.
                if previous.as_deref() != Some(external_id.as_str()) {
                    let holder = conversation::Entity::find()
                        .filter(holds_session_on(
                            &external_id,
                            &current.agent_type,
                            current.agent_instance.as_deref(),
                        ))
                        .filter(conversation::Column::Id.ne(conversation_id))
                        .one(txn)
                        .await?;
                    if let Some(holder) = holder {
                        // Logged here rather than left to the caller: these
                        // fields are what post-hoc diagnosis needs, and the
                        // error string that reaches the user must stay short.
                        tracing::warn!(target: "codeg_lib::db::service::conversation_service", 
                            conversation_id,
                            holder_row_id = holder.id,
                            holder_deleted = holder.deleted_at.is_some(),
                            from_session = previous.as_deref().unwrap_or("<none>"),
                            to_session = %external_id,
                            agent_type = %current.agent_type,
                            "[conversation] refused to bind a session another row \
                             already holds; both histories left where they are"
                        );
                        return Ok(BindTxOutcome::Refused {
                            holder_row_id: holder.id,
                        });
                    }
                }

                // A row that already holds this id, or holds none yet, is an
                // ordinary bind: first bind, resume, or a duplicate
                // SessionStarted. A row whose id the INCOMING session carries
                // forward is one too — same conversation, new agent session,
                // with the earlier turns still readable through the new id (see
                // `continues`). Splitting that would clone the conversation in
                // the sidebar every time a memory-only custom agent restarts.
                // Nothing to preserve in any of these.
                if !repoints_away {
                    let mut active: conversation::ActiveModel = current.into();
                    active.external_id = Set(Some(external_id));
                    active.updated_at = Set(now);
                    active.update(txn).await?;
                    return Ok(BindTxOutcome::Bound(None));
                }

                let previous = previous.expect("repoints_away implies a previous id");

                // Does another live row already carry the outgoing session?
                //
                // Under today's schema it cannot: this row holds `previous`,
                // and the unique index admits exactly one holder per account.
                // The cases that look like they
                // produce it do not. Fork writes its sibling INSERT and its
                // re-point in ONE transaction, so `previous` is observable only
                // on this row (before) or on the sibling with this row already
                // advanced (after — and then `repoints_away` is false and we
                // never reach here). A replayed `SessionStarted` is likewise
                // the idempotent branch above.
                //
                // Kept as a guard rather than an assert because the cost is one
                // indexed lookup and the failure it covers is silent data loss:
                // if the index is ever narrowed (a partial `WHERE deleted_at IS
                // NULL` would do it), two rows COULD hold `previous`, and
                // preserving it a second time would then insert a duplicate
                // conversation for history that already has a home.
                let already_preserved = conversation::Entity::find()
                    .filter(holds_session_on(
                        &previous,
                        &current.agent_type,
                        current.agent_instance.as_deref(),
                    ))
                    .filter(conversation::Column::Id.ne(conversation_id))
                    .filter(conversation::Column::DeletedAt.is_null())
                    .one(txn)
                    .await?
                    .is_some();

                // Snapshot what the preserving row inherits BEFORE the re-point
                // consumes `current`.
                let carried = CarriedOverRow::from(&current);

                // Release S1 first — the unique index leaves no other order.
                let mut active: conversation::ActiveModel = current.into();
                active.external_id = Set(Some(external_id.clone()));
                // The model described the session being released, and `carried`
                // has already taken it for the row that keeps S1's history. Left
                // in place it would name S1's model on a row that is now S2 —
                // and `seed_model_if_empty` only fills an EMPTY column, so
                // nothing would ever correct it. Cleared, S2 seeds itself on its
                // next open.
                active.model = Set(None);
                // Nor was a turn of the new session cut off, and nothing runs
                // behind it yet.
                active.cut_off_at = Set(None);
                active.background_work = Set(None);
                active.updated_at = Set(now);
                active.update(txn).await?;

                if already_preserved {
                    tracing::info!(target: "codeg_lib::db::service::conversation_service", 
                        conversation_id,
                        from_session = %previous,
                        to_session = %external_id,
                        "[conversation] re-pointed a conversation to a new session; the \
                         previous session is already held by another row"
                    );
                    return Ok(BindTxOutcome::Bound(None));
                }

                let agent_type = carried.agent_type.clone();
                let preserved = carried.into_active_model(previous.clone()).insert(txn).await?;
                // The preserving row IS the old conversation as far as the user
                // can tell, so it keeps the tags they put on it.
                conversation_tag_service::copy_conversation_tags(txn, conversation_id, preserved.id)
                    .await?;
                // Its text is found where its history now is.
                conversation_search_service::move_text(txn, conversation_id, preserved.id).await?;
                // The one signal that this happened at all. Deliberately WARN:
                // every occurrence means a connection bound to a row while
                // holding a session unrelated to that row's history, which is
                // never intentional — the split keeps it from destroying data,
                // but the cause is still worth finding. These five fields are
                // what post-hoc diagnosis actually needs (codeg#500 was
                // reconstructed by hand from WAL dumps for want of them).
                tracing::warn!(target: "codeg_lib::db::service::conversation_service", 
                    conversation_id,
                    preserved_row_id = preserved.id,
                    from_session = %previous,
                    to_session = %external_id,
                    agent_type = %agent_type,
                    "[conversation] session changed under a bound conversation; \
                     preserved the previous session's history on a new row"
                );
                Ok(BindTxOutcome::Bound(Some(preserved.id)))
            })
        })
        .await
        .map_err(|e| match e {
            sea_orm::TransactionError::Connection(e)
            | sea_orm::TransactionError::Transaction(e) => DbError::Database(e),
        })?;
    match outcome {
        BindTxOutcome::Bound(preserved) => Ok(preserved),
        // Raised AFTER the transaction commits rather than by rolling it back:
        // the only statement it ran is the self-assigning claim, which changes
        // no value, so commit and rollback are indistinguishable on disk and
        // committing keeps the writer lock held for the shortest time.
        //
        // The message is what reaches the user through
        // `AcpError::protocol(e.to_string())`, so it names the conflict in
        // terms the sidebar can be read against; the WARN inside the
        // transaction carries the full diagnostic tuple.
        BindTxOutcome::Refused { holder_row_id } => Err(DbError::Conflict(format!(
            "agent session {requested_id} is already bound to conversation \
             {holder_row_id}; refusing to move it onto conversation \
             {conversation_id}"
        ))),
    }
}

/// The rows holding `external_id` on one account, as
/// `idx_conversation_external_agent` counts them: at most one, soft-deleted
/// ones included. `agent_type` and `agent_instance` are the columns of a row on
/// that account (NULL: the agent's default one).
pub fn holds_session_on(
    external_id: &str,
    agent_type: &str,
    agent_instance: Option<&str>,
) -> Condition {
    let instance = agent_instance.unwrap_or(agent_type);
    let mut account = Condition::any().add(conversation::Column::AgentInstance.eq(instance));
    if instance == agent_type {
        account = account.add(conversation::Column::AgentInstance.is_null());
    }
    Condition::all()
        .add(conversation::Column::ExternalId.eq(external_id))
        .add(conversation::Column::AgentType.eq(agent_type))
        .add(account)
}

/// The moves that took a conversation into another session, or back into an
/// earlier one (`MoveMethod::opens_segment`), as ids of `conversation_id`.
fn opening_moves(conversation_id: i32) -> sea_orm::sea_query::SelectStatement {
    use conversation_instance_move::Column;
    sea_orm::sea_query::Query::select()
        .column(Column::ConversationId)
        .from(conversation_instance_move::Entity)
        .and_where(Column::ConversationId.eq(conversation_id))
        .and_where(Column::Method.is_in(["fresh_with_handoff", "resume_with_handoff"]))
        .to_owned()
}

/// No move took the conversation out of the session it began in, and none is
/// about to.
fn never_left_its_first_session(conversation_id: i32) -> Condition {
    let left = opening_moves(conversation_id)
        .and_where(conversation_instance_move::Column::Status.ne(MoveStatus::RolledBack))
        .to_owned();
    Condition::all().add(conversation::Column::Id.not_in_subquery(left))
}

/// What a reader read a conversation from: the session it was on, and which of
/// its segments that was. Parsing a long session takes a while, and by the end
/// another agent may have the conversation: what the reader learned is written
/// only while the row is still on what it read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFrom {
    conversation_id: i32,
    agent_type: String,
    agent_instance: Option<String>,
    external_id: String,
    /// The `seq` of the move that opened the segment; 0 for the original one.
    segment: i32,
}

impl ReadFrom {
    /// The session `summary`'s conversation is on, in the segment the move
    /// `segment` opened (0: the original one); `None` when it is on none.
    pub fn new(summary: &DbConversationSummary, segment: i32) -> Option<Self> {
        Some(Self {
            conversation_id: summary.id,
            agent_type: summary.agent_type.as_wire().into_owned(),
            agent_instance: summary.agent_instance.as_ref().map(|id| id.to_string()),
            external_id: summary.external_id.clone()?,
            segment,
        })
    }

    /// The conversation's row, as long as it is on this session as the same
    /// agent and source, in the same segment.
    fn still_on_it(&self) -> Condition {
        let later = opening_moves(self.conversation_id)
            .and_where(conversation_instance_move::Column::Status.eq(MoveStatus::Committed))
            .and_where(conversation_instance_move::Column::Seq.gt(self.segment))
            .to_owned();
        holds_session_on(
            &self.external_id,
            &self.agent_type,
            self.agent_instance.as_deref(),
        )
        .add(conversation::Column::Id.eq(self.conversation_id))
        .add(conversation::Column::DeletedAt.is_null())
        .add(conversation::Column::Id.not_in_subquery(later))
    }
}

/// What [`bind_external_id`]'s transaction concluded.
///
/// A refusal has to leave the closure as a distinct VALUE rather than an early
/// `Ok(None)`, because the two mean opposite things to a caller: `Bound` means
/// the row now holds the requested session and it is safe to build on that,
/// while `Refused` means nothing was written and the operation must be
/// abandoned. It is translated to [`DbError::Conflict`] outside the
/// transaction (a `sea_orm::DbErr` raised inside would be flattened into
/// `DbError::Database` by the `TransactionError` mapping and become
/// indistinguishable from transient contention).
enum BindTxOutcome {
    /// The row holds `external_id`. `Some(id)` when the outgoing session had to
    /// be split onto a new row to stay reachable.
    Bound(Option<i32>),
    /// Another row already holds the session on this account. Nothing written.
    Refused { holder_row_id: i32 },
}

/// The fields a preserving row inherits from the row it is splitting off from.
///
/// Snapshotted before the re-point because turning the model into an
/// `ActiveModel` consumes it.
struct CarriedOverRow {
    folder_id: i32,
    title: Option<String>,
    title_locked: bool,
    agent_type: String,
    status: conversation::ConversationStatus,
    kind: ConversationKind,
    model: Option<String>,
    git_branch: Option<String>,
    parent_id: Option<i32>,
    message_count: i32,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
    origin_cwd: Option<String>,
    assistant_id: Option<i32>,
    assistant_snapshot: Option<String>,
    bot_uid: Option<String>,
    source: Option<String>,
    selector_state: Option<String>,
    agent_instance: Option<String>,
    instance_pinned: bool,
    cut_off_at: Option<chrono::DateTime<Utc>>,
    background_work: Option<String>,
    turn_failed: bool,
}

impl CarriedOverRow {
    fn from(row: &conversation::Model) -> Self {
        Self {
            folder_id: row.folder_id,
            title: row.title.clone(),
            title_locked: row.title_locked,
            agent_type: row.agent_type.clone(),
            // `InProgress` is deliberately NOT carried over: no agent is
            // attached to the outgoing session any more, so copying it would
            // leave a row spinning in the sidebar forever. This is the same
            // call `persist_fork_outcome` makes for its sibling. A row that
            // already reached a terminal state keeps it — that state is
            // user-visible and still true of the history being preserved.
            status: match row.status {
                conversation::ConversationStatus::InProgress => {
                    conversation::ConversationStatus::PendingReview
                }
                ref settled => settled.clone(),
            },
            kind: row.kind.clone(),
            model: row.model.clone(),
            git_branch: row.git_branch.clone(),
            // Carried so the `kind == Delegate ⟺ parent_id IS NOT NULL`
            // invariant survives, and so a preserved child stays inside its
            // parent's sub-session subtree instead of surfacing as a root.
            parent_id: row.parent_id,
            message_count: row.message_count,
            // Copied, not stamped `now`: the preserving row IS the old
            // conversation, so it must keep its place in the sidebar's
            // activity ordering rather than jumping to the top as if new.
            created_at: row.created_at,
            updated_at: row.updated_at,
            // The Gemini/Cline stale-external-id fallback matches on
            // `origin_cwd ?? folder.path`, so dropping this would break
            // history lookup for a re-parented conversation.
            origin_cwd: row.origin_cwd.clone(),
            // Carried: the preserved history is what ran as that assistant,
            // so it keeps drawing as it.
            assistant_id: row.assistant_id,
            assistant_snapshot: row.assistant_snapshot.clone(),
            bot_uid: row.bot_uid.clone(),
            // Carried: the history was started where the conversation was.
            source: row.source.clone(),
            // Carried: the preserved history ran with this selection. A fork
            // overwrites it afterwards with the selection the fork actually
            // inherited (`persist_fork_outcome`).
            selector_state: row.selector_state.clone(),
            // Carried: the preserved history is in that agent instance's
            // home, and stays on it.
            agent_instance: row.agent_instance.clone(),
            instance_pinned: row.instance_pinned,
            // Moves over: what was cut off is a turn of this session.
            cut_off_at: row.cut_off_at,
            // What was lost with it. What still runs is no part of the
            // history.
            background_work: row.cut_off_at.and(row.background_work.clone()),
            // Carried with `status`, which says no more than `cancelled`.
            turn_failed: row.turn_failed,
            // Carried: the preserved history belongs to the same ask, so it
            // stays under its main conversation instead of surfacing in the
            // sidebar.
        }
    }

    fn into_active_model(self, external_id: String) -> conversation::ActiveModel {
        conversation::ActiveModel {
            id: NotSet,
            folder_id: Set(self.folder_id),
            title: Set(self.title),
            title_locked: Set(self.title_locked),
            agent_type: Set(self.agent_type),
            status: Set(self.status),
            kind: Set(self.kind),
            model: Set(self.model),
            git_branch: Set(self.git_branch),
            external_id: Set(Some(external_id)),
            parent_id: Set(self.parent_id),
            // Deliberately NOT carried: both are close to unique per delegation
            // call, and duplicating them would point the parent's tool-call view
            // at two children for one call.
            parent_tool_use_id: Set(None),
            delegation_call_id: Set(None),
            message_count: Set(self.message_count),
            created_at: Set(self.created_at),
            updated_at: Set(self.updated_at),
            deleted_at: Set(None),
            // Pinning is a view preference attached to the row the user pinned,
            // not to the history.
            pinned_at: Set(None),
            origin_cwd: Set(self.origin_cwd),
            assistant_id: Set(self.assistant_id),
            assistant_snapshot: Set(self.assistant_snapshot),
            bot_uid: Set(self.bot_uid),
            source: Set(self.source),
            selector_state: Set(self.selector_state),
            // Not carried: the preserved history reads as read, like every
            // conversation from before read state — only the live row nags.
            turn_ended_at: Set(None),
            read_through_at: Set(None),
            agent_instance: Set(self.agent_instance),
            instance_pinned: Set(self.instance_pinned),
            cut_off_at: Set(self.cut_off_at),
            background_work: Set(self.background_work),
            turn_failed: Set(self.turn_failed),
        }
    }
}

/// Re-point a conversation at the id its own session goes by now: the reader
/// that looked for the session it holds found it under another one. That is a
/// different spelling (an ACP-minted UUID resolved to the branch id the parser
/// indexes by, Gemini / Cline) or the transcript a Claude `/clear` went on in.
/// Either way it is the same conversation: there is no history to preserve, and
/// [`bind_external_id`]'s split would manufacture a phantom one for the old id.
///
/// Returns whether the row holds `external_id` now. `false`: the conversation
/// isn't on the session that was read any more (a `SessionStarted`, or a move
/// to another agent, landed mid-parse), and keeps the one it is on. Another row
/// holding the id fails the unique index.
pub async fn follow_session_id(
    conn: &DatabaseConnection,
    read: &ReadFrom,
    external_id: &str,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    // Another reader of the same session may have been first.
    let followed = ReadFrom {
        external_id: external_id.to_owned(),
        ..read.clone()
    };
    let row = Condition::any()
        .add(read.still_on_it())
        .add(followed.still_on_it());
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::ExternalId, Expr::value(external_id))
        .col_expr(conversation::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(row)
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Re-parent every live conversation of `from_folder_id` (a task worktree
/// folder about to be removed) onto the project folder, remembering where each
/// one ran. History loading is external_id-driven and unaffected; the
/// Gemini/Cline/OpenClaw stale-id fallback matches on `origin_cwd ?? folder.path`,
/// which [`effective_origin_after_move`] preserves.
///
/// A thin wrapper over [`relocate_conversations`] — the same primitive a user's
/// "move to project" uses — so both paths share the `origin_cwd` rule. Bumps
/// `updated_at`, as this always has. `origin_cwd` is the worktree folder's own
/// path. Returns the number of rows moved.
pub async fn reparent_folder_conversations(
    conn: &DatabaseConnection,
    from_folder_id: i32,
    to_folder_id: i32,
    origin_cwd: &str,
) -> Result<u64, DbError> {
    let target_path = folder::Entity::find_by_id(to_folder_id)
        .one(conn)
        .await?
        .map(|f| f.path)
        .unwrap_or_default();
    let outcome = relocate_conversations(
        conn,
        RelocateSelection::Folder {
            from_folder_id,
            from_path: origin_cwd.to_string(),
        },
        to_folder_id,
        &target_path,
        RelocateOptions {
            touch_updated_at: true,
        },
    )
    .await?;
    Ok(match outcome {
        RelocateOutcome::Moved(rows) => rows.len() as u64,
        RelocateOutcome::Skipped(_) => 0,
    })
}

/// The `origin_cwd` a conversation should carry after it moves from a folder at
/// `from_path` to one at `to_path`.
///
/// `origin_cwd` names the directory the agent's session was actually recorded
/// in, which is what the stale-id history fallback has to match. So:
/// - empty → the source folder's path (the conversation ran where it lived);
/// - already set → kept (it moved before; its session still lives at the
///   first place, not at the folder it is leaving);
/// - the destination IS that place → cleared (back home, nothing to remember).
pub fn effective_origin_after_move(
    existing: Option<&str>,
    from_path: &str,
    to_path: &str,
) -> Option<String> {
    let effective = existing.filter(|s| !s.is_empty()).unwrap_or(from_path);
    if effective.is_empty() || crate::parsers::path_eq_for_matching(effective, to_path) {
        None
    } else {
        Some(effective.to_string())
    }
}

/// Which rows [`relocate_conversations`] moves.
#[derive(Debug, Clone)]
pub enum RelocateSelection {
    /// Every live row in a folder, children included (a removed worktree).
    /// `from_path` is the folder's own registered path.
    Folder {
        from_folder_id: i32,
        from_path: String,
    },
    /// A root conversation plus its live delegation subtree that shares the
    /// root's folder (a user's "move to project"). A child that was delegated
    /// into a different folder stays where it is.
    Tree { root_id: i32 },
}

#[derive(Debug, Clone, Copy)]
pub struct RelocateOptions {
    /// Stamp `updated_at` on the moved rows. Worktree re-parenting does (it
    /// always has); a user's move does not — reorganizing is not activity.
    pub touch_updated_at: bool,
}

/// One row [`relocate_conversations`] moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocatedRow {
    pub id: i32,
    pub from_folder_id: i32,
    /// The row was a chat conversation and is now a regular one.
    pub was_chat: bool,
}

/// Why a `Tree` relocation moved nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocateSkip {
    /// No such row, or it is soft-deleted.
    NotFound,
    /// A loop or delegation row — only root regular/chat conversations move.
    NotMovable,
    /// Already in the target folder.
    AlreadyThere,
    /// A row changed folder (or was deleted) between the read and the write;
    /// nothing was moved.
    Conflict,
    /// The target is no longer an open project folder (closed, removed, or not
    /// a regular folder) — checked inside the transaction, so a folder removed
    /// after the caller's own check never receives the rows.
    TargetUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelocateOutcome {
    Moved(Vec<RelocatedRow>),
    Skipped(RelocateSkip),
}

/// Move conversations to `target_folder_id` (at `target_path`), in one
/// transaction. Shared by the worktree re-parent and the user's "move to
/// project", so the two cannot drift on what a move does to a row:
///
/// - `folder_id` → the target;
/// - `origin_cwd` → [`effective_origin_after_move`];
/// - `kind` chat → regular (a chat conversation that lands in a project is an
///   ordinary project conversation from then on — the sidebar groups by the
///   row's own kind, so it would otherwise stay in the Chat section);
/// - `updated_at` only when [`RelocateOptions::touch_updated_at`].
///
/// Each row is written with a compare-and-set on the folder it was read in,
/// so a concurrent move or delete is never overwritten. In `Tree` mode a lost
/// CAS rolls the whole tree back (`Skipped(Conflict)`) — a tree is never split
/// across folders; in `Folder` mode the row that changed is simply left alone.
///
/// The transaction opens with a self-assigning write, the same claim
/// `bind_external_id` uses: it takes SQLite's writer lock up front instead of
/// a read snapshot that could fail to upgrade ("database is locked").
#[codeg_macros::boxed_async]
pub async fn relocate_conversations(
    conn: &DatabaseConnection,
    selection: RelocateSelection,
    target_folder_id: i32,
    target_path: &str,
    opts: RelocateOptions,
) -> Result<RelocateOutcome, DbError> {
    use sea_orm::sea_query::Expr;
    use sea_orm::TransactionTrait;

    let txn = conn.begin().await?;

    // Claim the writer lock without changing anything.
    let claim = conversation::Entity::update_many().col_expr(
        conversation::Column::UpdatedAt,
        Expr::col(conversation::Column::UpdatedAt),
    );
    let claim = match &selection {
        RelocateSelection::Folder { from_folder_id, .. } => {
            claim.filter(conversation::Column::FolderId.eq(*from_folder_id))
        }
        RelocateSelection::Tree { root_id } => claim.filter(conversation::Column::Id.eq(*root_id)),
    };
    claim
        .filter(conversation::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;

    let (rows, from_path, strict) = match &selection {
        RelocateSelection::Folder {
            from_folder_id,
            from_path,
        } => {
            let rows = conversation::Entity::find()
                .filter(conversation::Column::FolderId.eq(*from_folder_id))
                .filter(conversation::Column::DeletedAt.is_null())
                .all(&txn)
                .await?;
            (rows, from_path.clone(), false)
        }
        RelocateSelection::Tree { root_id } => {
            let Some(root) = conversation::Entity::find_by_id(*root_id)
                .filter(conversation::Column::DeletedAt.is_null())
                .one(&txn)
                .await?
            else {
                return Ok(RelocateOutcome::Skipped(RelocateSkip::NotFound));
            };
            if root.parent_id.is_some()
                || !matches!(
                    root.kind,
                    ConversationKind::Regular | ConversationKind::Chat
                )
            {
                return Ok(RelocateOutcome::Skipped(RelocateSkip::NotMovable));
            }
            if root.folder_id == target_folder_id {
                return Ok(RelocateOutcome::Skipped(RelocateSkip::AlreadyThere));
            }
            // Re-validated under the writer lock: a target closed or removed
            // since the caller looked must not end up holding the rows.
            let target_open = folder::Entity::find_by_id(target_folder_id)
                .one(&txn)
                .await?
                .is_some_and(|f| {
                    f.deleted_at.is_none()
                        && f.is_open
                        && f.kind == crate::db::entities::folder::FolderKind::Regular
                });
            if !target_open {
                return Ok(RelocateOutcome::Skipped(RelocateSkip::TargetUnavailable));
            }
            let from_path = folder::Entity::find_by_id(root.folder_id)
                .one(&txn)
                .await?
                .map(|f| f.path)
                .unwrap_or_default();
            let rows = collect_same_folder_subtree(&txn, root).await?;
            (rows, from_path, true)
        }
    };

    let now = Utc::now();
    let mut moved = Vec::with_capacity(rows.len());
    for row in rows {
        let origin =
            effective_origin_after_move(row.origin_cwd.as_deref(), &from_path, target_path);
        let was_chat = row.kind == ConversationKind::Chat;
        let mut update = conversation::Entity::update_many()
            .col_expr(
                conversation::Column::FolderId,
                Expr::value(target_folder_id),
            )
            .col_expr(conversation::Column::OriginCwd, Expr::value(origin));
        if was_chat {
            update = update.col_expr(
                conversation::Column::Kind,
                Expr::value(ConversationKind::Regular),
            );
        }
        if opts.touch_updated_at {
            update = update.col_expr(conversation::Column::UpdatedAt, Expr::value(now));
        }
        let res = update
            .filter(conversation::Column::Id.eq(row.id))
            .filter(conversation::Column::FolderId.eq(row.folder_id))
            .filter(conversation::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
        if res.rows_affected == 0 {
            if strict {
                txn.rollback().await?;
                return Ok(RelocateOutcome::Skipped(RelocateSkip::Conflict));
            }
            continue;
        }
        moved.push(RelocatedRow {
            id: row.id,
            from_folder_id: row.folder_id,
            was_chat,
        });
    }
    txn.commit().await?;
    Ok(RelocateOutcome::Moved(moved))
}

/// `root` plus every live descendant (by `parent_id`) that sits in the root's
/// folder. A descendant elsewhere is not followed: it was delegated into
/// another folder on purpose, and so were its own children.
async fn collect_same_folder_subtree<C: sea_orm::ConnectionTrait>(
    conn: &C,
    root: conversation::Model,
) -> Result<Vec<conversation::Model>, DbError> {
    let folder_id = root.folder_id;
    let mut frontier = vec![root.id];
    let mut seen: std::collections::HashSet<i32> = frontier.iter().copied().collect();
    let mut out = vec![root];
    while !frontier.is_empty() {
        let children = conversation::Entity::find()
            .filter(conversation::Column::ParentId.is_in(frontier.clone()))
            .filter(conversation::Column::FolderId.eq(folder_id))
            .filter(conversation::Column::DeletedAt.is_null())
            .all(conn)
            .await?;
        frontier.clear();
        for child in children {
            if seen.insert(child.id) {
                frontier.push(child.id);
                out.push(child);
            }
        }
    }
    Ok(out)
}

pub async fn soft_delete(conn: &DatabaseConnection, conversation_id: i32) -> Result<(), DbError> {
    let conv = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Conversation not found: {conversation_id}")))?;
    let mut active: conversation::ActiveModel = conv.into();
    active.deleted_at = Set(Some(Utc::now()));
    active.update(conn).await?;
    Ok(())
}

/// Soft-delete `conversation_id` only while it is live and holds no message:
/// no agent session was ever bound to it (`external_id` unset), or only
/// `own_session` — the fresh session of the caller's own connection, which
/// never got a prompt — was. A row its caller created for a first prompt that
/// an extension then refused. One conditional UPDATE, so a row another session
/// was bound to meanwhile is kept. Returns the row's folder and parent when
/// this call is the one that dropped it, `None` otherwise (missing, already
/// deleted, or bound to another session).
pub async fn discard_unbound(
    conn: &DatabaseConnection,
    conversation_id: i32,
    own_session: Option<&str>,
) -> Result<Option<(i32, Option<i32>)>, DbError> {
    use sea_orm::sea_query::Expr;
    let unbound = || {
        let mut unbound = sea_orm::Condition::any().add(conversation::Column::ExternalId.is_null());
        if let Some(session) = own_session {
            unbound = unbound.add(conversation::Column::ExternalId.eq(session));
        }
        unbound
    };
    let Some(row) = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(unbound())
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    let result = conversation::Entity::update_many()
        .col_expr(conversation::Column::DeletedAt, Expr::value(Utc::now()))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(unbound())
        .exec(conn)
        .await?;
    Ok((result.rows_affected > 0).then_some((row.folder_id, row.parent_id)))
}

/// Undo [`soft_delete`] for a conversation the user re-selected in the
/// import picker. Returns `true` when this call is the one that brought the row
/// back, `false` when it was already live (or is a delegation child, which is
/// never a sidebar row) — so a caller can count restores without double-
/// counting a concurrent one.
///
/// Deleting a conversation in codeg never touches the agent's own session file
/// and never removes the row: it only stamps `deleted_at`. Everything needed to
/// bring it back is therefore still on both sides, which is what makes restore
/// a single conditional UPDATE rather than a re-insert — the conversation keeps
/// its id, so bound tabs, token-usage rows and delegation children all still
/// point at it.
///
/// Three columns move, and only these:
/// * `deleted_at → NULL` — the restore itself.
/// * `folder_id → folder_id` — the folder the import is landing this session's
///   group in, which `add_folder` has just made live AND open. The row's own
///   `folder_id` is deliberately NOT preserved: it may point at a folder the
///   user has since removed or closed, and restoring into an invisible folder
///   looks exactly like a restore that did not work. This is also the folder
///   header the user checked the row under in the picker. (Live rows are still
///   never moved — see `import_service::refresh_existing`; this applies only to
///   a row being brought back.)
/// * `status → pending_review` — the same status a fresh import lands on, and
///   for the same reason: the sidebar's "show completed" filter defaults OFF,
///   so a conversation restored as `completed` would come back invisible.
///
/// `updated_at` is deliberately left alone: a restore is not activity, and the
/// caller's `refresh_external_activity` pass adopts the transcript's real
/// last-activity time right after, so the row sorts where it belongs.
///
/// The `deleted_at IS NOT NULL` guard is re-evaluated by the database at write
/// time, so a row that was un-deleted between the caller's read and this write
/// is not clobbered back to `pending_review`.
pub async fn restore_soft_deleted(
    conn: &DatabaseConnection,
    conversation_id: i32,
    folder_id: i32,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let res = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::DeletedAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(conversation::Column::FolderId, Expr::value(folder_id))
        .col_expr(
            conversation::Column::Status,
            Expr::value(conversation::ConversationStatus::PendingReview),
        )
        .col_expr(conversation::Column::TurnFailed, Expr::value(false))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::DeletedAt.is_not_null())
        .filter(conversation::Column::ParentId.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

pub fn parse_agent_type(s: &str) -> AgentType {
    match serde_json::from_value(serde_json::Value::String(s.to_string())) {
        Ok(at) => at,
        Err(_) => {
            // DB has a value the enum does not recognise (manual edit or removed variant).
            // Fall back to ClaudeCode so the row stays readable, but log so resume-as-wrong-agent
            // regressions are traceable.
            tracing::warn!(target: "codeg_lib::db::service::conversation_service", 
                "[conversation_service] unknown agent_type {s:?} in DB, falling back to ClaudeCode"
            );
            AgentType::ClaudeCode
        }
    }
}

fn conv_to_summary(r: conversation::Model) -> DbConversationSummary {
    let status = serde_json::to_value(&r.status)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| format!("{:?}", r.status));
    let agent_type = parse_agent_type(&r.agent_type);
    let agent_instance = r
        .agent_instance
        .as_deref()
        .and_then(|raw| raw.parse::<codeg_protocol::agent::AgentInstanceId>().ok())
        .filter(|instance| instance.kind() == agent_type);
    DbConversationSummary {
        id: r.id,
        folder_id: r.folder_id,
        title: r.title,
        title_locked: r.title_locked,
        agent_type,
        status,
        kind: r.kind.clone(),
        model: r.model,
        git_branch: r.git_branch,
        external_id: r.external_id,
        message_count: r.message_count as u32,
        // Pure mapper: `child_count` is backfilled by `fill_child_counts` over
        // the returned set, never queried per-row here.
        child_count: 0,
        created_at: r.created_at,
        updated_at: r.updated_at,
        pinned_at: r.pinned_at,
        turn_ended_at: r.turn_ended_at,
        read_through_at: r.read_through_at,
        cut_off_at: r.cut_off_at,
        turn_failed: r.turn_failed,
        background_work: BackgroundWork::parse(r.background_work.as_deref()),
        parent_id: r.parent_id,
        parent_tool_use_id: r.parent_tool_use_id,
        delegation_call_id: r.delegation_call_id,
        origin_cwd: r.origin_cwd,
        assistant_name: r
            .assistant_snapshot
            .as_deref()
            .and_then(AssistantRunSnapshot::name_from_json),
        assistant_id: r.assistant_id,
        bot_uid: r.bot_uid,
        source: r.source,
        agent_instance,
        // Backfilled by `fill_summary_extras`, like `child_count`.
        tag_ids: Vec::new(),
    }
}

/// Backfill each summary's `child_count` with its number of direct, non-deleted
/// delegation children using ONE `GROUP BY` aggregate over the whole set (never
/// per-row — no N+1). `child_count > 0` iff `list_children` would return rows
/// (same `parent_id == id AND deleted_at IS NULL` predicate), so the sidebar
/// chevron neither expands to nothing nor hides a real subtree. No-op on an
/// empty slice (avoids an `IN ()`).
async fn fill_child_counts(
    conn: &DatabaseConnection,
    summaries: &mut [DbConversationSummary],
) -> Result<(), DbError> {
    if summaries.is_empty() {
        return Ok(());
    }
    let ids: Vec<i32> = summaries.iter().map(|s| s.id).collect();
    let pairs: Vec<(Option<i32>, i64)> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::ParentId)
        .column_as(conversation::Column::Id.count(), "cnt")
        .filter(conversation::Column::ParentId.is_in(ids))
        .filter(conversation::Column::DeletedAt.is_null())
        .group_by(conversation::Column::ParentId)
        .into_tuple()
        .all(conn)
        .await?;
    let mut counts: std::collections::HashMap<i32, u32> =
        std::collections::HashMap::with_capacity(pairs.len());
    for (parent_id, cnt) in pairs {
        if let Some(pid) = parent_id {
            counts.insert(pid, cnt.max(0) as u32);
        }
    }
    for s in summaries.iter_mut() {
        s.child_count = counts.get(&s.id).copied().unwrap_or(0);
    }
    Ok(())
}

/// Backfill what a summary carries but its row does not: `child_count` and
/// `tag_ids`, each with ONE query over the whole set. Every summary that leaves
/// this module for the UI goes through here — the sidebar replaces a row
/// wholesale on each `conversation://changed` upsert, so a path that skipped the
/// tags would wipe them from the sidebar until the next full refresh.
pub(crate) async fn fill_summary_extras(
    conn: &DatabaseConnection,
    summaries: &mut [DbConversationSummary],
) -> Result<(), DbError> {
    fill_child_counts(conn, summaries).await?;
    if summaries.is_empty() {
        return Ok(());
    }
    let ids: Vec<i32> = summaries.iter().map(|s| s.id).collect();
    let mut tags = conversation_tag_service::tag_ids_by_conversation(conn, &ids).await?;
    for s in summaries.iter_mut() {
        s.tag_ids = tags.remove(&s.id).unwrap_or_default();
    }
    Ok(())
}

/// The stored selection of a LIVE conversation row. `None` when the row is
/// missing, deleted, has no stored selection (legacy NULL) or holds
/// unparsable JSON.
pub async fn get_selector_state<C: sea_orm::ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<ConversationSelection>, DbError> {
    let row = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await?;
    Ok(row.and_then(|r| ConversationSelection::parse(r.selector_state.as_deref())))
}

/// Write a live row's selection. Unchanged values are a no-op, and the write
/// never bumps `updated_at` — the selection is not activity and must not
/// reorder the sidebar. Returns whether a row changed.
pub async fn set_selector_state<C: sea_orm::ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    selection: &ConversationSelection,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::{Condition, Expr};
    let json = selection.to_json();
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::SelectorState, Expr::value(json.clone()))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(
            Condition::any()
                .add(conversation::Column::SelectorState.is_null())
                .add(conversation::Column::SelectorState.ne(json)),
        )
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

/// Write a selection only where none is stored yet (`selector_state IS
/// NULL`) — freezes a legacy row so its next reopen never takes the
/// new-conversation default. Returns whether a row changed.
pub async fn set_selector_state_if_absent<C: sea_orm::ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    selection: &ConversationSelection,
) -> Result<bool, DbError> {
    use sea_orm::sea_query::Expr;
    let res = conversation::Entity::update_many()
        .col_expr(
            conversation::Column::SelectorState,
            Expr::value(selection.to_json()),
        )
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::SelectorState.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

#[codeg_macros::boxed_async]
pub async fn get_by_id(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<DbConversationSummary, DbError> {
    let conv = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Conversation not found: {conversation_id}")))?;

    let mut summary = conv_to_summary(conv);
    fill_summary_extras(conn, std::slice::from_mut(&mut summary)).await?;
    Ok(summary)
}

/// [`get_by_id`] with the conversation's account moves, in order, for a reader
/// of its history: the committed ones, and one still pending. One read
/// transaction: a move that commits between two reads would pair the row of
/// before with the moves of after, and the session it left would be read twice.
#[codeg_macros::boxed_async]
pub async fn get_with_moves(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<(DbConversationSummary, Vec<conversation_instance_move::Model>), DbError> {
    use sea_orm::TransactionTrait;

    let txn = conn.begin().await?;
    let conv = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("Conversation not found: {conversation_id}")))?;
    let moves = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .filter(conversation_instance_move::Column::Status.ne(MoveStatus::RolledBack))
        .order_by_asc(conversation_instance_move::Column::Seq)
        .all(&txn)
        .await?;
    txn.commit().await?;

    let mut summary = conv_to_summary(conv);
    fill_summary_extras(conn, std::slice::from_mut(&mut summary)).await?;
    Ok((summary, moves))
}

/// Resolve a `codeg://session/<ref>` path to a live (non-deleted) conversation.
///
/// `session_ref` is either Codeg's numeric primary key (what MCP and the
/// `codeg://session/<id>` markdown mentions use) or the agent's own session
/// id stored as `external_id` (a Grok UUID, a Codex thread id, …). Several
/// rows can share an `external_id` across agents and accounts; the most recently
/// updated live row wins. Missing rows return `Ok(None)` — a stale deep link is not
/// an error.
///
/// A numeric ref is tried as a primary key *first* and as an `external_id`
/// only if no live row carries that id: nothing stops an agent from handing
/// out all-digit session ids, and silently resolving one to an unrelated
/// conversation that happens to own that PK is worse than a second query.
pub async fn find_live_by_session_ref(
    conn: &DatabaseConnection,
    session_ref: &str,
) -> Result<Option<DbConversationSummary>, DbError> {
    let session_ref = session_ref.trim();
    if session_ref.is_empty() {
        return Ok(None);
    }
    let by_pk = match session_ref.parse::<i32>() {
        Ok(id) if id > 0 => {
            conversation::Entity::find_by_id(id)
                .filter(conversation::Column::DeletedAt.is_null())
                .one(conn)
                .await?
        }
        _ => None,
    };
    let conv = match by_pk {
        Some(conv) => Some(conv),
        None => {
            conversation::Entity::find()
                .filter(conversation::Column::ExternalId.eq(session_ref))
                .filter(conversation::Column::DeletedAt.is_null())
                .order_by_desc(conversation::Column::UpdatedAt)
                .one(conn)
                .await?
        }
    };
    match conv {
        Some(conv) => {
            let mut summary = conv_to_summary(conv);
            fill_summary_extras(conn, std::slice::from_mut(&mut summary)).await?;
            Ok(Some(summary))
        }
        None => Ok(None),
    }
}

/// The snapshot an assistant delegation child's row was written with — one
/// of the owner's assistants (`bot_uid`), or a collaboration settings'
/// assistant from before them (`assistant_id`). `None` for any row that is
/// not an assistant child (or no row); `Some(None)` for an assistant child
/// whose snapshot is missing or no longer parses — the caller must not
/// mistake that for "no options".
pub async fn get_assistant_run(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<Option<AssistantRunSnapshot>>, DbError> {
    let Some(row) = conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    if row.assistant_id.is_none() && row.bot_uid.is_none() {
        return Ok(None);
    }
    let snapshot = row.assistant_snapshot.as_deref().and_then(|raw| {
        serde_json::from_str::<AssistantRunSnapshot>(raw)
            .map_err(|e| {
                tracing::warn!(target: "codeg_lib::db::service::conversation_service", 
                    "[conversation_service] conversation {conversation_id}: unreadable \
                     assistant snapshot: {e}"
                );
            })
            .ok()
    });
    Ok(Some(snapshot))
}

#[codeg_macros::boxed_async]
pub async fn list_by_folder(
    conn: &DatabaseConnection,
    folder_id: i32,
    agent_type: Option<AgentType>,
    search: Option<String>,
    sort_by: Option<String>,
    status: Option<String>,
) -> Result<Vec<DbConversationSummary>, DbError> {
    let mut query = conversation::Entity::find()
        .filter(conversation::Column::FolderId.eq(folder_id))
        .filter(conversation::Column::DeletedAt.is_null());

    // Filter by agent_type
    if let Some(ref at) = agent_type {
        let at_str = serde_json::to_value(at)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        query = query.filter(conversation::Column::AgentType.eq(at_str));
    }

    // Search by title
    if let Some(ref s) = search {
        if !s.is_empty() {
            query = query.filter(conversation::Column::Title.contains(s));
        }
    }

    // Filter by status
    if let Some(ref st) = status {
        if let Ok(status_enum) = serde_json::from_value::<conversation::ConversationStatus>(
            serde_json::Value::String(st.clone()),
        ) {
            query = query.filter(conversation::Column::Status.eq(status_enum));
        }
    }

    // Sort
    query = match sort_by.as_deref() {
        Some("oldest") => query.order_by_asc(conversation::Column::CreatedAt),
        _ => query.order_by_desc(conversation::Column::CreatedAt),
    };

    let rows = query.all(conn).await?;

    let mut summaries: Vec<DbConversationSummary> = rows.into_iter().map(conv_to_summary).collect();
    fill_summary_extras(conn, &mut summaries).await?;

    Ok(summaries)
}

/// List conversations across folders. When `folder_ids` is `None`, queries all
/// When `folder_ids` is provided, results are scoped to that set. Otherwise
/// returns conversations across every non-deleted folder (open or not).
///
/// `include_children` controls visibility of delegation sub-sessions. When
/// `false` (the default for the top-level list), rows whose `parent_id` is
/// non-null are filtered out — they belong to their parent's tool-call view,
/// not the workspace conversation list. Rows with `kind = 'loop'` are always
/// excluded — they belong to the loops workbench.
#[codeg_macros::boxed_async]
pub async fn list_all(
    conn: &DatabaseConnection,
    folder_ids: Option<Vec<i32>>,
    agent_type: Option<AgentType>,
    search: Option<String>,
    sort_by: Option<String>,
    status: Option<String>,
    include_children: bool,
) -> Result<Vec<DbConversationSummary>, DbError> {
    let mut query = conversation::Entity::find().filter(conversation::Column::DeletedAt.is_null());

    // Loop-engineering runs never surface in the workspace conversation list —
    // their entry point is the loops workbench — and neither do the personal
    // agent's own session segments, which live on its page.
    query = query.filter(conversation::Column::Kind.ne(ConversationKind::Loop));
    query = query.filter(conversation::Column::Kind.ne(ConversationKind::Personal));

    if !include_children {
        query = query.filter(conversation::Column::ParentId.is_null());
    }

    match folder_ids {
        Some(ids) if !ids.is_empty() => {
            query = query.filter(conversation::Column::FolderId.is_in(ids));
        }
        _ => {
            // Exclude conversations whose folder was soft-deleted.
            let active_folder_ids: Vec<i32> = folder::Entity::find()
                .filter(folder::Column::DeletedAt.is_null())
                .all(conn)
                .await?
                .into_iter()
                .map(|m| m.id)
                .collect();
            if active_folder_ids.is_empty() {
                return Ok(Vec::new());
            }
            query = query.filter(conversation::Column::FolderId.is_in(active_folder_ids));
        }
    }

    if let Some(ref at) = agent_type {
        let at_str = serde_json::to_value(at)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        query = query.filter(conversation::Column::AgentType.eq(at_str));
    }

    if let Some(ref s) = search {
        if !s.is_empty() {
            query = query.filter(conversation::Column::Title.contains(s));
        }
    }

    if let Some(ref st) = status {
        if let Ok(status_enum) = serde_json::from_value::<conversation::ConversationStatus>(
            serde_json::Value::String(st.clone()),
        ) {
            query = query.filter(conversation::Column::Status.eq(status_enum));
        }
    }

    query = match sort_by.as_deref() {
        Some("oldest") => query.order_by_asc(conversation::Column::UpdatedAt),
        _ => query.order_by_desc(conversation::Column::UpdatedAt),
    };

    let rows = query.all(conn).await?;
    let mut summaries: Vec<DbConversationSummary> = rows.into_iter().map(conv_to_summary).collect();
    fill_summary_extras(conn, &mut summaries).await?;
    Ok(summaries)
}

/// `updated_at` in whole milliseconds since the epoch, as SQL: the key
/// `chrono::DateTime::timestamp_millis` gives the decoded row. SQLite's own
/// millisecond functions round the fraction (`.1236` → 124) where chrono
/// truncates it, so only the whole seconds come from `strftime` (exact: its
/// rounding never crosses a second) and the milliseconds are read off the
/// text — `YYYY-MM-DD?HH:MM:SS` then an optional `.fraction` at offset 20,
/// as sqlx writes it — rounded to three digits after cutting the fraction to
/// three, so a shorter fraction (`.5`) counts too.
const UPDATED_MS_SQL: &str = "(CAST(strftime('%s', \"conversation\".\"updated_at\") AS INTEGER) * 1000 \
     + CASE WHEN substr(\"conversation\".\"updated_at\", 20, 1) = '.' \
     THEN CAST(ROUND(CAST(substr(\"conversation\".\"updated_at\", 20, 4) AS REAL) * 1000) AS INTEGER) \
     ELSE 0 END)";

/// One page of conversations, newest activity first: ordered by (`updated_at`
/// in whole milliseconds, id), both descending, only the rows after `after`
/// in that order (exclusive), at most `limit` of them. With `folder_id` the
/// rows [`list_by_folder`] gives for that folder (every kind, children
/// too); without, the rows [`list_all`] gives with no filters and no
/// children (live folders only, no loop or personal rows).
///
/// The extension gateway's `conversations/list` pages with this: the cursor,
/// the order and the `LIMIT` are in the query, and only the page's rows get
/// their child counts and tags, where filling and sorting the whole table
/// per page held one of the caller's few database permits for as long.
#[codeg_macros::boxed_async]
pub async fn list_page_by_activity(
    conn: &DatabaseConnection,
    folder_id: Option<i32>,
    after: Option<(i64, i32)>,
    limit: u64,
) -> Result<Vec<DbConversationSummary>, DbError> {
    use sea_orm::sea_query::{Expr, Query};

    let mut query = conversation::Entity::find().filter(conversation::Column::DeletedAt.is_null());
    query = match folder_id {
        Some(folder_id) => query.filter(conversation::Column::FolderId.eq(folder_id)),
        None => query
            .filter(conversation::Column::Kind.ne(ConversationKind::Loop))
            .filter(conversation::Column::Kind.ne(ConversationKind::Personal))
            .filter(conversation::Column::ParentId.is_null())
            .filter(
                conversation::Column::FolderId.in_subquery(
                    Query::select()
                        .column(folder::Column::Id)
                        .from(folder::Entity)
                        .and_where(folder::Column::DeletedAt.is_null())
                        .to_owned(),
                ),
            ),
    };
    if let Some((updated_ms, id)) = after {
        query = query.filter(Expr::cust_with_values(
            format!(
                "({UPDATED_MS_SQL} < ? OR ({UPDATED_MS_SQL} = ? AND \"conversation\".\"id\" < ?))"
            ),
            [
                sea_orm::Value::from(updated_ms),
                sea_orm::Value::from(updated_ms),
                sea_orm::Value::from(id),
            ],
        ));
    }
    let rows = query
        .order_by_desc(Expr::cust(UPDATED_MS_SQL))
        .order_by_desc(conversation::Column::Id)
        .limit(limit)
        .all(conn)
        .await?;
    let mut summaries: Vec<DbConversationSummary> = rows.into_iter().map(conv_to_summary).collect();
    fill_summary_extras(conn, &mut summaries).await?;
    Ok(summaries)
}

/// List the children of a single parent conversation — delegation sub-sessions
/// and ask conversations alike — newest first (`created_at` DESC), matching
/// the sidebar's newest-on-top ordering so a freshly-spawned sub-agent (or a
/// new ask) surfaces right under its parent. The only other
/// consumer (`inject_delegation_meta`) keys these by `parent_tool_use_id` and
/// is order-agnostic. Returns rows where `parent_id == parent_conversation_id`.
/// Soft-deleted children are filtered out so a removed sub-session stays hidden
/// in the parent's tool-call view too.
/// The live (not deleted) conversations among `ids`, in no particular order;
/// an id with no such row is left out. `child_count` and `tag_ids` are left
/// empty: what shows them calls [`fill_summary_extras`].
pub async fn list_by_ids(
    conn: &DatabaseConnection,
    ids: &[i32],
) -> Result<Vec<DbConversationSummary>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = conversation::Entity::find()
        .filter(conversation::Column::Id.is_in(ids.iter().copied()))
        .filter(conversation::Column::DeletedAt.is_null())
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(conv_to_summary).collect())
}

/// The conversations the inbox lists as finished and unseen: top-level
/// project or chat conversations (no sub-session, assistant, loop, ask or
/// check) whose latest turn ended — waiting for review or cancelled — at or
/// after `ended_since_ms`, and that nobody has read since. See
/// `models::conversation::is_unread`. `deleted_at IS NULL`, `parent_id IS
/// NULL` and the bound on `turn_ended_at` are what `idx_conversation_turn_ended`
/// serves.
fn unread_finished(ended_since_ms: i64) -> sea_orm::Select<conversation::Entity> {
    use sea_orm::sea_query::Expr;
    conversation::Entity::find()
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::ParentId.is_null())
        .filter(conversation::Column::Kind.is_in([ConversationKind::Regular, ConversationKind::Chat]))
        .filter(conversation::Column::Status.is_in([
            conversation::ConversationStatus::PendingReview,
            conversation::ConversationStatus::Cancelled,
        ]))
        .filter(conversation::Column::TurnEndedAt.gte(ended_since_ms))
        .filter(
            sea_orm::Condition::any()
                .add(conversation::Column::ReadThroughAt.is_null())
                .add(Expr::cust("\"read_through_at\" < \"turn_ended_at\"")),
        )
}

/// The [`unread_finished`] conversations, latest first, at most `limit`. For
/// the inbox only: like [`list_by_ids`], no [`fill_summary_extras`].
pub async fn list_unread_finished(
    conn: &DatabaseConnection,
    ended_since_ms: i64,
    limit: u64,
) -> Result<Vec<DbConversationSummary>, DbError> {
    let rows = unread_finished(ended_since_ms)
        .order_by_desc(conversation::Column::TurnEndedAt)
        .order_by_desc(conversation::Column::Id)
        .limit(limit)
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(conv_to_summary).collect())
}

/// How many [`unread_finished`] conversations there are, past any limit on
/// the list: cancelled, and the rest (waiting for review) as done.
pub async fn count_unread_finished(
    conn: &DatabaseConnection,
    ended_since_ms: i64,
) -> Result<UnreadFinishedCounts, DbError> {
    let pairs: Vec<(conversation::ConversationStatus, i64)> = unread_finished(ended_since_ms)
        .select_only()
        .column(conversation::Column::Status)
        .column_as(conversation::Column::Id.count(), "cnt")
        .group_by(conversation::Column::Status)
        .into_tuple()
        .all(conn)
        .await?;
    let mut counts = UnreadFinishedCounts::default();
    for (status, cnt) in pairs {
        let cnt = cnt.max(0) as u32;
        match status {
            conversation::ConversationStatus::Cancelled => counts.cancelled += cnt,
            _ => counts.done += cnt,
        }
    }
    Ok(counts)
}

pub async fn list_children(
    conn: &DatabaseConnection,
    parent_conversation_id: i32,
) -> Result<Vec<DbConversationSummary>, DbError> {
    let rows = conversation::Entity::find()
        .filter(conversation::Column::ParentId.eq(parent_conversation_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .order_by_desc(conversation::Column::CreatedAt)
        // Explicit id tie-break so same-timestamp siblings are deterministic and
        // match the frontend re-sort (which tie-breaks id DESC): the raw fetch
        // snapshot and a live-inserted child then land in the same order.
        .order_by_desc(conversation::Column::Id)
        .all(conn)
        .await?;
    let mut summaries: Vec<DbConversationSummary> = rows.into_iter().map(conv_to_summary).collect();
    fill_summary_extras(conn, &mut summaries).await?;
    Ok(summaries)
}

/// The ask conversations of `parent_conversation_id` — its children of kind
/// `ask` — newest first (`created_at` DESC, id DESC as the tie-break).
/// Soft-deleted rows are left out.
pub async fn list_ask_children(
    conn: &DatabaseConnection,
    parent_conversation_id: i32,
) -> Result<Vec<DbConversationSummary>, DbError> {
    list_children_of_kind(conn, parent_conversation_id, ConversationKind::Ask).await
}

/// The check conversations of `parent_conversation_id` — its children of kind
/// `check` — in the order [`list_ask_children`] lists asks.
pub async fn list_check_children(
    conn: &DatabaseConnection,
    parent_conversation_id: i32,
) -> Result<Vec<DbConversationSummary>, DbError> {
    list_children_of_kind(conn, parent_conversation_id, ConversationKind::Check).await
}

async fn list_children_of_kind(
    conn: &DatabaseConnection,
    parent_conversation_id: i32,
    kind: ConversationKind,
) -> Result<Vec<DbConversationSummary>, DbError> {
    let rows = conversation::Entity::find()
        .filter(conversation::Column::ParentId.eq(parent_conversation_id))
        .filter(conversation::Column::Kind.eq(kind))
        .filter(conversation::Column::DeletedAt.is_null())
        .order_by_desc(conversation::Column::CreatedAt)
        .order_by_desc(conversation::Column::Id)
        .all(conn)
        .await?;
    let mut summaries: Vec<DbConversationSummary> = rows.into_iter().map(conv_to_summary).collect();
    fill_summary_extras(conn, &mut summaries).await?;
    Ok(summaries)
}

/// Turn a live ask or check conversation into an ordinary one: drop its
/// `parent_id` and give it the kind of the folder it runs in (`chat` in a
/// hidden chat folder, `regular` anywhere else), so it becomes a root row of
/// the sidebar. Never bumps `updated_at` — unlinking is not activity. `None`
/// for a row that is missing, deleted, or neither an ask nor a check.
#[codeg_macros::boxed_async]
pub async fn detach_ask(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<DetachedAsk>, DbError> {
    use sea_orm::sea_query::Expr;
    let Some(row) = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::Kind.is_in([ConversationKind::Ask, ConversationKind::Check]))
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    let in_chat_folder = folder::Entity::find_by_id(row.folder_id)
        .one(conn)
        .await?
        .is_some_and(|f| f.kind == crate::db::entities::folder::FolderKind::Chat);
    let kind = if in_chat_folder {
        ConversationKind::Chat
    } else {
        ConversationKind::Regular
    };
    // Conditional on the row still being the same live ask (or check) in the
    // same folder: a concurrent unlink, delete or move leaves it alone.
    let res = conversation::Entity::update_many()
        .col_expr(conversation::Column::ParentId, Expr::value(None::<i32>))
        .col_expr(conversation::Column::Kind, Expr::value(kind))
        .filter(conversation::Column::Id.eq(conversation_id))
        .filter(conversation::Column::Kind.eq(row.kind.clone()))
        .filter(conversation::Column::FolderId.eq(row.folder_id))
        .filter(conversation::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok((res.rows_affected > 0).then_some(DetachedAsk {
        former_parent_id: row.parent_id,
    }))
}

/// What [`detach_ask`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetachedAsk {
    /// The conversation the ask was linked to — its `child_count` just
    /// dropped.
    pub former_parent_id: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::delegation::link::DelegationLink;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};

    /// A conversation started on an account carries it from the insert;
    /// the default one is the NULL column, the caller's wins over a
    /// delegation link's, and an account of another agent is refused.
    #[tokio::test]
    async fn a_conversation_is_written_with_the_account_it_starts_on() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-create-on-instance").await;
        let work: AgentInstanceId = "codex@work".parse().unwrap();
        let default = AgentInstanceId::default_for(AgentType::Codex);

        let on_work = create_on_instance(
            &db.conn,
            folder,
            AgentType::Codex,
            Some(&work),
            None,
            None,
            None,
        )
        .await
        .expect("on work");
        assert_eq!(on_work.agent_instance.as_deref(), Some("codex@work"));
        assert_eq!(on_work.kind, ConversationKind::Regular);
        for instance in [Some(&default), None] {
            let row = create_on_instance(
                &db.conn,
                folder,
                AgentType::Codex,
                instance,
                None,
                None,
                None,
            )
            .await
            .expect("on default");
            assert_eq!(row.agent_instance, None);
        }

        let parent = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("parent");
        let child = create_on_instance(
            &db.conn,
            folder,
            AgentType::Codex,
            Some(&work),
            None,
            None,
            Some(DelegationLink {
                parent_conversation_id: parent.id,
                parent_tool_use_id: "tu-account".into(),
                delegation_call_id: "call-account".into(),
                assistant: None,
                agent_instance: Some("codex@other".parse().unwrap()),
            }),
        )
        .await
        .expect("child");
        assert_eq!(child.kind, ConversationKind::Delegate);
        assert_eq!(child.agent_instance.as_deref(), Some("codex@work"));

        let segment = create_personal(&db.conn, folder, AgentType::Codex, Some(&work), None)
            .await
            .expect("segment");
        assert_eq!(segment.agent_instance.as_deref(), Some("codex@work"));
        let placement = prepare_ask(&db.conn, parent.id, folder)
            .await
            .expect("placement");
        let ask = insert_ask(
            &db.conn,
            placement,
            AgentType::Codex,
            Some(&work),
            None,
            None,
        )
        .await
        .expect("ask");
        assert_eq!(ask.agent_instance.as_deref(), Some("codex@work"));

        let claude: AgentInstanceId = "claude_code@work".parse().unwrap();
        assert!(matches!(
            create_on_instance(
                &db.conn,
                folder,
                AgentType::Codex,
                Some(&claude),
                None,
                None,
                None,
            )
            .await,
            Err(DbError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn a_check_is_created_under_the_conversation_it_checks_until_converted() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-check-list").await;
        let main = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("main");
        let ask = create_ask(&db.conn, main.id, folder, AgentType::Codex, None, None)
            .await
            .expect("ask");
        let check = create_check(
            &db.conn,
            main.id,
            folder,
            AgentType::Codex,
            None,
            None,
            None,
        )
        .await
        .expect("check");
        assert_eq!(check.kind, ConversationKind::Check);
        assert_eq!(check.parent_id, Some(main.id));
        assert_eq!(
            (check.parent_tool_use_id, check.delegation_call_id),
            (None, None),
            "not a delegation"
        );

        // Nested, apart from the asks.
        let roots = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        assert_eq!(
            roots.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![main.id]
        );
        assert_eq!(roots[0].child_count, 2);
        let checks = list_check_children(&db.conn, main.id)
            .await
            .expect("checks");
        assert_eq!(
            checks.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![check.id]
        );
        let asks = list_ask_children(&db.conn, main.id).await.expect("asks");
        assert_eq!(asks.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ask.id]);

        // Converted, it is an ordinary root conversation.
        assert_eq!(
            detach_ask(&db.conn, check.id).await.expect("detach"),
            Some(DetachedAsk {
                former_parent_id: Some(main.id)
            })
        );
        let row = get_by_id(&db.conn, check.id).await.expect("row");
        assert_eq!((row.kind, row.parent_id), (ConversationKind::Regular, None));
        assert!(list_check_children(&db.conn, main.id)
            .await
            .expect("checks")
            .is_empty());
    }

    #[tokio::test]
    async fn a_check_of_a_deleted_conversation_is_hidden_with_it() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-check-gone").await;
        let main = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("main");
        soft_delete(&db.conn, main.id).await.expect("delete");
        let check = create_check(
            &db.conn,
            main.id,
            folder,
            AgentType::Codex,
            None,
            None,
            None,
        )
        .await
        .expect("check");
        assert_eq!(
            (check.kind, check.parent_id),
            (ConversationKind::Check, Some(main.id))
        );
        let roots = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        assert!(roots.iter().all(|s| s.id != check.id), "not a root row");
    }

    #[tokio::test]
    async fn an_ask_is_a_child_of_its_main_conversation_until_converted() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-ask-list").await;
        let main = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("main");
        let ask = create_ask(&db.conn, main.id, folder, AgentType::Codex, None, None)
            .await
            .expect("ask");
        assert_eq!(ask.kind, ConversationKind::Ask);
        assert_eq!(ask.parent_id, Some(main.id));
        assert_eq!(ask.folder_id, folder);
        assert_eq!(
            (ask.parent_tool_use_id, ask.delegation_call_id),
            (None, None),
            "not a delegation"
        );

        // Not a root of the workspace list; nested under its main conversation,
        // which counts it toward its chevron.
        let roots = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        assert_eq!(
            roots.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![main.id]
        );
        assert_eq!(roots[0].child_count, 1);
        let children = list_children(&db.conn, main.id).await.expect("children");
        assert_eq!(
            children.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![ask.id]
        );
        let asks = list_ask_children(&db.conn, main.id).await.expect("asks");
        assert_eq!(asks.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ask.id]);

        // Converted, it is an ordinary root conversation.
        let detached = detach_ask(&db.conn, ask.id).await.expect("detach");
        assert_eq!(
            detached,
            Some(DetachedAsk {
                former_parent_id: Some(main.id)
            })
        );
        assert_eq!(
            detach_ask(&db.conn, ask.id).await.expect("detach twice"),
            None
        );
        let row = get_by_id(&db.conn, ask.id).await.expect("row");
        assert_eq!((row.kind, row.parent_id), (ConversationKind::Regular, None));
        let mut ids: Vec<i32> = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list")
            .into_iter()
            .map(|s| s.id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec![main.id, ask.id]);
        assert!(list_ask_children(&db.conn, main.id)
            .await
            .expect("asks")
            .is_empty());
    }

    #[tokio::test]
    async fn only_ask_conversations_convert_and_asks_list_only_asks() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-ask-only-asks").await;
        let (parent, child) = seed_parent_with_child(&db.conn, folder).await;
        let ask = create_ask(&db.conn, parent, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("ask");
        let asks = list_ask_children(&db.conn, parent).await.expect("asks");
        assert_eq!(asks.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ask.id]);
        assert_eq!(detach_ask(&db.conn, child).await.expect("delegate"), None);
        assert_eq!(detach_ask(&db.conn, parent).await.expect("root"), None);
        let child_row = get_by_id(&db.conn, child).await.expect("child");
        assert_eq!(child_row.kind, ConversationKind::Delegate);
        assert_eq!(child_row.parent_id, Some(parent));
    }

    #[tokio::test]
    async fn asking_from_an_ask_links_to_the_main_conversation() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-ask-nested").await;
        let main = create_chat(&db.conn, folder, AgentType::ClaudeCode, None, None, None)
            .await
            .expect("main");
        let first = create_ask(&db.conn, main.id, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("first");
        let second = create_ask(
            &db.conn,
            first.id,
            folder,
            AgentType::ClaudeCode,
            None,
            None,
        )
        .await
        .expect("second");
        assert_eq!(second.parent_id, Some(main.id));
        let ids: Vec<i32> = list_ask_children(&db.conn, main.id)
            .await
            .expect("asks")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec![second.id, first.id], "newest first");
        assert!(list_ask_children(&db.conn, first.id)
            .await
            .expect("asks")
            .is_empty());
    }

    #[tokio::test]
    async fn an_ask_is_filed_in_the_folder_it_runs_in_and_unlinks_to_its_routing() {
        let db = fresh_in_memory_db().await;
        let project = seed_folder(&db, "/tmp/codeg-ask-route-project").await;
        let chat = seed_folder(&db, "/tmp/codeg-ask-route-chat").await;
        folder::Entity::update_many()
            .col_expr(
                folder::Column::Kind,
                sea_orm::sea_query::Expr::value(crate::db::entities::folder::FolderKind::Chat),
            )
            .filter(folder::Column::Id.eq(chat))
            .exec(&db.conn)
            .await
            .expect("make chat folder");
        let main = create_chat(&db.conn, chat, AgentType::ClaudeCode, None, None, None)
            .await
            .expect("main");
        let in_chat = create_ask(&db.conn, main.id, chat, AgentType::ClaudeCode, None, None)
            .await
            .expect("ask in chat folder");
        assert_eq!(in_chat.kind, ConversationKind::Ask);
        assert_eq!(in_chat.folder_id, chat);
        // The main conversation moved to a project while the ask's agent was
        // starting in the chat folder: the row is filed where that agent runs,
        // not where the main conversation is now.
        let moved = create_ask(
            &db.conn,
            main.id,
            project,
            AgentType::ClaudeCode,
            None,
            None,
        )
        .await
        .expect("ask in project");
        assert_eq!(moved.kind, ConversationKind::Ask);
        assert_eq!(moved.folder_id, project);

        // Converted, each takes the sidebar routing of its own folder.
        let detached = detach_ask(&db.conn, in_chat.id).await.expect("detach");
        assert_eq!(
            detached,
            Some(DetachedAsk {
                former_parent_id: Some(main.id)
            })
        );
        detach_ask(&db.conn, moved.id).await.expect("detach");
        let find = |id| conversation::Entity::find_by_id(id).one(&db.conn);
        let in_chat = find(in_chat.id).await.expect("query").expect("row");
        assert_eq!(
            (in_chat.kind, in_chat.parent_id),
            (ConversationKind::Chat, None)
        );
        let moved = find(moved.id).await.expect("query").expect("row");
        assert_eq!(
            (moved.kind, moved.parent_id),
            (ConversationKind::Regular, None)
        );
    }

    #[tokio::test]
    async fn a_chat_folder_retired_under_a_starting_ask_comes_back() {
        use crate::db::service::folder_service;
        let db = fresh_in_memory_db().await;
        let chat = seed_folder(&db, "/tmp/codeg-ask-retired-chat").await;
        folder::Entity::update_many()
            .col_expr(
                folder::Column::Kind,
                sea_orm::sea_query::Expr::value(crate::db::entities::folder::FolderKind::Chat),
            )
            .filter(folder::Column::Id.eq(chat))
            .exec(&db.conn)
            .await
            .expect("make chat folder");
        let main = create_chat(&db.conn, chat, AgentType::ClaudeCode, None, None, None)
            .await
            .expect("main");
        // In use: the retirement is refused in the same statement.
        assert!(!folder_service::retire_folder_if_unused(&db.conn, chat)
            .await
            .expect("retire in use"));
        // The main conversation leaves (moved away); the folder retires.
        soft_delete(&db.conn, main.id).await.expect("leave");
        assert!(folder_service::retire_folder_if_unused(&db.conn, chat)
            .await
            .expect("retire unused"));

        // The ask whose agent was already running in that folder still lands.
        let other = create(&db.conn, chat, AgentType::ClaudeCode, None, None)
            .await
            .expect("another root");
        let ask = create_ask(&db.conn, other.id, chat, AgentType::ClaudeCode, None, None)
            .await
            .expect("ask in the retired chat folder");
        assert_eq!(ask.kind, ConversationKind::Ask);
        let row = folder::Entity::find_by_id(chat)
            .one(&db.conn)
            .await
            .expect("query")
            .expect("folder");
        assert_eq!(row.deleted_at, None, "the folder is live again");
        assert!(!folder_service::retire_folder_if_unused(&db.conn, chat)
            .await
            .expect("retire with the ask in it"));
    }

    #[tokio::test]
    async fn an_ask_is_refused_in_a_removed_project_folder() {
        use crate::db::service::folder_service;
        let db = fresh_in_memory_db().await;
        let project = seed_folder(&db, "/tmp/codeg-ask-removed-project").await;
        let home = seed_folder(&db, "/tmp/codeg-ask-removed-project-home").await;
        let main = create(&db.conn, home, AgentType::ClaudeCode, None, None)
            .await
            .expect("main");
        folder_service::soft_delete_folder(&db.conn, project)
            .await
            .expect("remove project");
        assert!(create_ask(
            &db.conn,
            main.id,
            project,
            AgentType::ClaudeCode,
            None,
            None
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn asks_are_left_as_they_are_when_their_main_conversation_is_deleted() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-ask-root-gone").await;
        let main = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("main");
        let first = create_ask(&db.conn, main.id, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("first");
        soft_delete(&db.conn, main.id).await.expect("delete main");
        let row = get_by_id(&db.conn, first.id).await.expect("ask");
        assert_eq!(
            (row.kind, row.parent_id),
            (ConversationKind::Ask, Some(main.id))
        );
        // Asked from that ask now, the new one hangs off the ask itself — the
        // only place left to show it under.
        let late = create_ask(
            &db.conn,
            first.id,
            folder,
            AgentType::ClaudeCode,
            None,
            None,
        )
        .await
        .expect("late ask");
        assert_eq!(late.parent_id, Some(first.id));
    }

    /// Build a parent + a delegation child for filter assertions.
    async fn seed_parent_with_child(conn: &DatabaseConnection, folder_id: i32) -> (i32, i32) {
        let parent = create(
            conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("P".into()),
            None,
        )
        .await
        .expect("parent");
        let link = DelegationLink {
            parent_conversation_id: parent.id,
            parent_tool_use_id: "tu-1".into(),
            delegation_call_id: "call-1".into(),
            assistant: None,
            agent_instance: None,
        };
        let child = create_with_delegation(
            conn,
            folder_id,
            AgentType::Codex,
            Some("C".into()),
            None,
            Some(link),
        )
        .await
        .expect("child");
        (parent.id, child.id)
    }

    #[tokio::test]
    async fn list_all_excludes_children_by_default() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-list-children-default").await;
        let (parent, _child) = seed_parent_with_child(&db.conn, folder).await;

        let rows = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        let ids: Vec<i32> = rows.iter().map(|r| r.id).collect();
        assert!(ids.contains(&parent), "parent must remain visible: {ids:?}");
        assert_eq!(
            rows.len(),
            1,
            "expected only the parent, got {} rows: {ids:?}",
            rows.len()
        );
    }

    #[tokio::test]
    async fn list_all_includes_children_when_requested() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-list-children-on").await;
        let (parent, child) = seed_parent_with_child(&db.conn, folder).await;

        let rows = list_all(&db.conn, None, None, None, None, None, true)
            .await
            .expect("list");
        let ids: Vec<i32> = rows.iter().map(|r| r.id).collect();
        assert!(
            ids.contains(&parent) && ids.contains(&child),
            "both parent + child must appear when include_children=true, got: {ids:?}",
        );
    }

    #[tokio::test]
    async fn list_children_returns_only_matching_parent() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-list-children-only").await;
        let (parent_a, child_a) = seed_parent_with_child(&db.conn, folder).await;
        let (_parent_b, _child_b) = seed_parent_with_child(&db.conn, folder).await;

        let rows = list_children(&db.conn, parent_a).await.expect("list");
        assert_eq!(
            rows.len(),
            1,
            "expected 1 child of parent_a, got {}",
            rows.len()
        );
        assert_eq!(rows[0].id, child_a);
        assert_eq!(rows[0].parent_id, Some(parent_a));
    }

    #[tokio::test]
    async fn list_children_orders_newest_first() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-list-children-order").await;
        let parent = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("P".into()),
            None,
        )
        .await
        .expect("parent");
        // Two children created oldest → newest under the same parent.
        let first = create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("first".into()),
            None,
            Some(DelegationLink {
                parent_conversation_id: parent.id,
                parent_tool_use_id: "tu-1".into(),
                delegation_call_id: "call-1".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("first child");
        let second = create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("second".into()),
            None,
            Some(DelegationLink {
                parent_conversation_id: parent.id,
                parent_tool_use_id: "tu-2".into(),
                delegation_call_id: "call-2".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("second child");

        // The sidebar shows sub-sessions newest-first so a freshly-spawned
        // sub-agent surfaces right under its parent.
        let rows = list_children(&db.conn, parent.id).await.expect("list");
        let ids: Vec<i32> = rows.iter().map(|r| r.id).collect();
        assert_eq!(
            ids,
            vec![second.id, first.id],
            "newest child must come first"
        );
    }

    #[tokio::test]
    async fn child_count_reflects_direct_children() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-child-count-direct").await;
        let (parent, child) = seed_parent_with_child(&db.conn, folder).await;

        // The root listing carries the parent's direct-child count so the
        // sidebar knows to show a chevron; the leaf child carries 0.
        let roots = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        let parent_row = roots.iter().find(|r| r.id == parent).expect("parent row");
        assert_eq!(parent_row.child_count, 1, "parent has one delegation child");

        let children = list_children(&db.conn, parent).await.expect("children");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, child);
        assert_eq!(children[0].child_count, 0, "leaf child has no children");
    }

    #[tokio::test]
    async fn child_count_counts_grandchildren_for_nested_chevron() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-child-count-nested").await;
        let (parent, child) = seed_parent_with_child(&db.conn, folder).await;

        // Delegate a grandchild from the child so the child itself becomes
        // expandable one level down.
        let link = DelegationLink {
            parent_conversation_id: child,
            parent_tool_use_id: "tu-2".into(),
            delegation_call_id: "call-2".into(),
            assistant: None,
            agent_instance: None,
        };
        create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("G".into()),
            None,
            Some(link),
        )
        .await
        .expect("grandchild");

        // list_children(parent) must report the child's OWN child_count (1) so
        // the recursive chevron appears on the nested row.
        let children = list_children(&db.conn, parent).await.expect("children");
        let child_row = children.iter().find(|r| r.id == child).expect("child row");
        assert_eq!(child_row.child_count, 1, "child has one grandchild");
    }

    #[tokio::test]
    async fn child_count_excludes_soft_deleted_children() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-child-count-deleted").await;
        let (parent, child) = seed_parent_with_child(&db.conn, folder).await;

        soft_delete(&db.conn, child)
            .await
            .expect("soft delete child");

        // A removed sub-session must not keep the parent's chevron alive: the
        // aggregate filters deleted_at IS NULL, matching list_children.
        let roots = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        let parent_row = roots.iter().find(|r| r.id == parent).expect("parent row");
        assert_eq!(
            parent_row.child_count, 0,
            "soft-deleted child must not be counted"
        );
    }

    #[tokio::test]
    async fn seed_model_fills_an_empty_column_once_without_bumping_updated_at() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-seed-model").await;
        let conv = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("c".into()),
            None,
        )
        .await
        .expect("create");

        bind_external_id(&db.conn, conv.id, "S1", &[])
            .await
            .expect("bind");

        // The gap this closes: a row created in-app carries no model at all,
        // which is why the sidebar could only ever show one for imported
        // sessions.
        let before = get_by_id(&db.conn, conv.id).await.expect("get before");
        assert!(before.model.is_none(), "a new row names no model");
        let updated_at_before = before.updated_at;
        let read = ReadFrom::new(&before, 0).expect("on a session");

        assert!(
            seed_model_if_empty(&db.conn, &read, "  gpt-5-codex  ")
                .await
                .expect("seed"),
            "an empty column must be filled, and report that it was so the \
             caller knows to broadcast"
        );
        let seeded = get_by_id(&db.conn, conv.id).await.expect("get seeded");
        assert_eq!(seeded.model.as_deref(), Some("gpt-5-codex"), "trimmed");
        assert_eq!(
            seeded.updated_at, updated_at_before,
            "seeding must not bump updated_at: the sidebar sorts on it, and \
             merely opening a conversation must not float it to the top"
        );

        // First value wins. The detail view re-reads the transcript and stays
        // exact; the column is a projection for the list, not a second source
        // of truth that fights the parse.
        assert!(
            !seed_model_if_empty(&db.conn, &read, "gpt-5.2")
                .await
                .expect("second seed"),
            "a populated column must be left alone, and say nothing was written"
        );
        assert_eq!(
            get_by_id(&db.conn, conv.id)
                .await
                .expect("get after")
                .model
                .as_deref(),
            Some("gpt-5-codex")
        );

        // A transcript that names no model asks for no write at all.
        assert!(
            !seed_model_if_empty(&db.conn, &read, "   ")
                .await
                .expect("blank seed")
        );
    }

    #[tokio::test]
    async fn seed_model_skips_a_soft_deleted_row() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-seed-model-deleted").await;
        let conv = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("c".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, conv.id, "S1", &[])
            .await
            .expect("bind");
        let row = get_by_id(&db.conn, conv.id).await.expect("get");
        let read = ReadFrom::new(&row, 0).expect("on a session");
        soft_delete(&db.conn, conv.id).await.expect("delete");

        assert!(
            !seed_model_if_empty(&db.conn, &read, "gpt-5-codex")
                .await
                .expect("seed"),
            "a deleted conversation is not something an open can resurrect a \
             column on"
        );
    }

    #[tokio::test]
    async fn update_pin_sets_and_clears_without_bumping_updated_at() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-update-pin").await;
        let conv = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("c".into()),
            None,
        )
        .await
        .expect("create");

        // Freshly created rows are unpinned, and the summary projection carries
        // the field through (conv_to_summary mapping).
        let before = get_by_id(&db.conn, conv.id).await.expect("get before");
        assert!(
            before.pinned_at.is_none(),
            "new conversation must be unpinned"
        );
        let updated_at_before = before.updated_at;

        // Pin → pinned_at populated; updated_at must NOT move (pin is a view
        // preference, not activity).
        update_pin(&db.conn, conv.id, true).await.expect("pin");
        let pinned = get_by_id(&db.conn, conv.id).await.expect("get pinned");
        assert!(
            pinned.pinned_at.is_some(),
            "pinned_at must be set after pin"
        );
        assert_eq!(
            pinned.updated_at, updated_at_before,
            "pinning must not bump updated_at"
        );

        // Unpin → pinned_at cleared back to NULL; updated_at still unchanged.
        update_pin(&db.conn, conv.id, false).await.expect("unpin");
        let unpinned = get_by_id(&db.conn, conv.id).await.expect("get unpinned");
        assert!(
            unpinned.pinned_at.is_none(),
            "pinned_at must clear after unpin"
        );
        assert_eq!(
            unpinned.updated_at, updated_at_before,
            "unpinning must not bump updated_at"
        );
    }

    #[tokio::test]
    async fn list_children_excludes_soft_deleted() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-list-children-soft-del").await;
        let (parent, child) = seed_parent_with_child(&db.conn, folder).await;

        soft_delete(&db.conn, child).await.expect("soft delete");

        let rows = list_children(&db.conn, parent).await.expect("list");
        assert!(
            rows.is_empty(),
            "soft-deleted child must not appear: {rows:?}"
        );
    }

    #[tokio::test]
    async fn create_leaves_title_unlocked() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-unlocked").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("hi".into()),
            None,
        )
        .await
        .expect("create");
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert!(
            !summary.title_locked,
            "new conversation must start unlocked"
        );
    }

    #[tokio::test]
    async fn update_title_locks_the_title() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-lock").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");
        update_title(&db.conn, row.id, "My name".into())
            .await
            .expect("rename");
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("My name"));
        assert!(summary.title_locked, "manual rename must lock the title");
    }

    /// Read a row straight from the table — `get_by_id` returns a summary and
    /// filters deleted rows, but these tests assert on raw persisted columns.
    async fn raw_row(conn: &DatabaseConnection, id: i32) -> conversation::Model {
        conversation::Entity::find_by_id(id)
            .one(conn)
            .await
            .expect("query")
            .expect("row")
    }

    /// The single live row (if any) holding `external_id`, whatever its id.
    async fn rows_holding(conn: &DatabaseConnection, external_id: &str) -> Vec<conversation::Model> {
        conversation::Entity::find()
            .filter(conversation::Column::ExternalId.eq(external_id))
            .filter(conversation::Column::DeletedAt.is_null())
            .all(conn)
            .await
            .expect("query by external_id")
    }

    #[tokio::test]
    async fn bind_external_id_preserves_the_outgoing_session_on_a_new_row() {
        // codeg#500 in miniature: a row bound to S1 is handed S2 (a fresh
        // session that knows nothing about it). S1 must survive on a row of its
        // own, wearing the identity the user recognises, or it disappears from
        // a sidebar that is built purely from DB rows.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-preserve").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("nouveauté de cette version".into()),
            Some("main".into()),
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("first bind");
        let bound = get_by_id(&db.conn, row.id).await.expect("get");
        let read = ReadFrom::new(&bound, 0).expect("on S1");
        seed_model_if_empty(&db.conn, &read, "gpt-5-codex")
            .await
            .expect("seed S1's model");
        let before = raw_row(&db.conn, row.id).await;

        let preserved_id = bind_external_id(&db.conn, row.id, "S2", &[])
            .await
            .expect("rebind")
            .expect("a session change with nothing holding S1 must preserve it");

        let current = raw_row(&db.conn, row.id).await;
        assert_eq!(
            current.external_id.as_deref(),
            Some("S2"),
            "the live row advances to the new session"
        );
        assert!(
            current.model.is_none(),
            "the model described S1; left behind it would name S1's model on a \
             row that is now S2, and `seed_model_if_empty` only fills an EMPTY \
             column, so nothing would ever correct it"
        );

        let preserved = raw_row(&db.conn, preserved_id).await;
        assert_eq!(preserved.external_id.as_deref(), Some("S1"));
        assert_eq!(
            preserved.title.as_deref(),
            Some("nouveauté de cette version"),
            "the preserved row must keep the name the user recognises"
        );
        assert_eq!(preserved.folder_id, before.folder_id);
        assert_eq!(preserved.agent_type, before.agent_type);
        assert_eq!(preserved.git_branch.as_deref(), Some("main"));
        assert_eq!(
            preserved.model.as_deref(),
            Some("gpt-5-codex"),
            "the model belongs to S1, and this row is what S1 becomes"
        );
        assert_eq!(
            preserved.created_at, before.created_at,
            "created_at is carried, not stamped now — the preserved row IS the \
             old conversation and must not read as freshly created"
        );
        assert_eq!(
            preserved.updated_at, before.updated_at,
            "updated_at is carried so the sidebar's activity ordering keeps the \
             conversation in place instead of floating it to the top. This also \
             pins the self-assigning claim write: bumping updated_at to claim \
             the writer lock would make the SELECT read the clobbered value."
        );
        assert!(preserved.deleted_at.is_none());
        assert!(
            preserved.pinned_at.is_none(),
            "pinning belongs to the row the user pinned, not to the history"
        );
    }

    #[tokio::test]
    async fn bind_external_id_advances_in_place_when_the_session_is_carried_forward() {
        // A custom agent that keeps sessions in memory forgets them on every
        // restart. codeg's answer is to open a fresh session and link the
        // transcripts (`continues_from`), and both the reader and the generic
        // parser then render the chain as ONE conversation — the parser even
        // hides the superseded ids, precisely so the conversation isn't listed
        // twice.
        //
        // So a bind whose incoming session carries the outgoing one forward
        // must NOT split. Splitting would clone the conversation in the sidebar
        // on every restart, with each copy rendering a longer prefix of the
        // same history (S1, S1+S2, S1+S2+S3...), and double-count its tokens.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-continues").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Custom("goose"),
            Some("Long-running chat".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("first bind");

        // Restart 1: S2 continues S1.
        let preserved = bind_external_id(&db.conn, row.id, "S2", &["S1".to_string()])
            .await
            .expect("continuation bind");
        assert_eq!(
            preserved, None,
            "a carried-forward session is the same conversation, not a new one"
        );

        // Restart 2: S3 continues S2 (and transitively S1).
        let preserved = bind_external_id(
            &db.conn,
            row.id,
            "S3",
            &["S2".to_string(), "S1".to_string()],
        )
        .await
        .expect("second continuation bind");
        assert_eq!(preserved, None);

        let rows = conversation::Entity::find()
            .filter(conversation::Column::DeletedAt.is_null())
            .all(&db.conn)
            .await
            .expect("list");
        assert_eq!(
            rows.len(),
            1,
            "two restarts must leave ONE conversation, got {rows:?}"
        );
        assert_eq!(rows[0].external_id.as_deref(), Some("S3"));

        // The guard is not over-broad: an UNRELATED session on the same row is
        // still split off, which is the bug this whole primitive exists for.
        let preserved = bind_external_id(&db.conn, row.id, "UNRELATED", &[])
            .await
            .expect("unrelated bind")
            .expect("an unrelated session must still preserve the history");
        assert_eq!(
            raw_row(&db.conn, preserved).await.external_id.as_deref(),
            Some("S3")
        );
    }

    #[tokio::test]
    async fn bind_external_id_survives_the_unique_index() {
        // `idx_conversation_external_agent` admits one row per session on an
        // account, so the preserving row can only be
        // inserted after the current row has released S1. Insert-first would
        // fail the constraint every single time — this test exists so a
        // refactor that "tidies" the two writes into the intuitive order gets
        // caught here rather than in production.
        //
        // The migrations run in `fresh_in_memory_db`, so the index is real.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-unique").await;
        let row = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("first bind");

        bind_external_id(&db.conn, row.id, "S2", &[])
            .await
            .expect("the split must not trip the unique index")
            .expect("preserved");

        assert_eq!(
            rows_holding(&db.conn, "S1").await.len(),
            1,
            "exactly one row holds the old session"
        );
        assert_eq!(
            rows_holding(&db.conn, "S2").await.len(),
            1,
            "exactly one row holds the new session"
        );
    }

    #[tokio::test]
    async fn bind_external_id_refuses_a_session_another_row_already_holds() {
        // The incoming id is exposed to the unique index in BOTH branches, and
        // neither used to check for a holder, so each of these used to raise a
        // raw `UNIQUE constraint failed`.
        //
        // Two things are asserted together because they only make sense
        // together: the DB is left completely untouched, AND the caller is told
        // so. `Conflict` rather than `Ok(None)` is the load-bearing half —
        // `send_prompt_linked` reads any `Ok` as "the row is bound now" and
        // goes on to dispatch the prompt, which would then land in the HOLDER
        // row's transcript while every event named this row.
        for repointing in [false, true] {
            let db = fresh_in_memory_db().await;
            let folder = seed_folder(&db, "/tmp/codeg-bind-conflict").await;
            let holder = create(&db.conn, folder, AgentType::Codex, None, None)
                .await
                .expect("holder");
            bind_external_id(&db.conn, holder.id, "S_SHARED", &[])
                .await
                .expect("seed holder");

            let row = create(&db.conn, folder, AgentType::Codex, None, None)
                .await
                .expect("create");
            // `false` exercises the plain-bind branch (a fresh row whose
            // connection resumed a session codeg already indexed); `true` the
            // split branch, which would otherwise fail on the release write
            // before ever reaching its INSERT.
            if repointing {
                bind_external_id(&db.conn, row.id, "S_OWN", &[])
                    .await
                    .expect("seed own session");
            }

            let err = bind_external_id(&db.conn, row.id, "S_SHARED", &[])
                .await
                .expect_err("a taken session id must be refused, not reported bound");

            assert!(
                matches!(err, DbError::Conflict(_)),
                "must be distinguishable from transient contention, got {err:?}"
            );
            assert!(
                err.to_string().contains(&holder.id.to_string()),
                "the message must name the row that actually holds the session, got {err}"
            );
            assert_eq!(
                raw_row(&db.conn, row.id).await.external_id.as_deref(),
                repointing.then_some("S_OWN"),
                "the refused row keeps exactly the session it had"
            );
            let holders = rows_holding(&db.conn, "S_SHARED").await;
            assert_eq!(holders.len(), 1, "the original holder is untouched");
            assert_eq!(holders[0].id, holder.id);
        }
    }

    #[tokio::test]
    async fn bind_external_id_counts_the_holders_of_the_rows_own_account() {
        // A native session can be on two accounts (a copied home): each one's
        // conversation holds its own copy, and only a second conversation on the
        // same account is refused.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-accounts").await;
        let work: AgentInstanceId = "codex@work".parse().expect("an instance id");
        let on = |instance: Option<AgentInstanceId>| {
            let conn = db.conn.clone();
            async move {
                let row = create(&conn, folder, AgentType::Codex, None, None)
                    .await
                    .expect("create");
                let mut active: conversation::ActiveModel = raw_row(&conn, row.id).await.into();
                active.agent_instance = Set(instance.map(|id| id.to_string()));
                active.update(&conn).await.expect("set the account").id
            }
        };
        let own = on(None).await;
        let copy = on(Some(work.clone())).await;
        bind_external_id(&db.conn, own, "S1", &[]).await.expect("the default's");
        bind_external_id(&db.conn, copy, "S1", &[]).await.expect("the account's copy");

        for (instance, holder) in [(None, own), (Some(work), copy)] {
            let second = on(instance).await;
            let err = bind_external_id(&db.conn, second, "S1", &[])
                .await
                .expect_err("one conversation per account");
            assert!(matches!(err, DbError::Conflict(_)), "got {err:?}");
            assert!(
                err.to_string().contains(&format!("conversation {holder};")),
                "the holder on the same account is named, got {err}"
            );
        }

        // The account's row leaves S1: its history is kept on its own
        // account, although the default's row holds S1 as well.
        let preserved = bind_external_id(&db.conn, copy, "S2", &[])
            .await
            .expect("re-point")
            .expect("the account's S1 is preserved");
        let preserved = raw_row(&db.conn, preserved).await;
        assert_eq!(preserved.agent_instance.as_deref(), Some("codex@work"));
        assert_eq!(rows_holding(&db.conn, "S1").await.len(), 2);
    }

    #[tokio::test]
    async fn bind_external_id_refuses_a_session_a_soft_deleted_row_holds() {
        // The unique index carries no `deleted_at` predicate, so a soft-deleted
        // row still occupies its id — a lookup that filtered on `deleted_at IS
        // NULL` would miss it and walk straight into the constraint. Refused on
        // the same terms as a live holder rather than having its id taken,
        // matching `import_one` / `refresh_existing`, which skip such a row
        // instead of rewriting it.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-conflict-deleted").await;
        let holder = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("holder");
        bind_external_id(&db.conn, holder.id, "S_SHARED", &[])
            .await
            .expect("seed holder");
        soft_delete(&db.conn, holder.id).await.expect("soft delete");

        let row = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "S_OWN", &[])
            .await
            .expect("seed own session");

        let err = bind_external_id(&db.conn, row.id, "S_SHARED", &[])
            .await
            .expect_err("a deleted row's id is still taken; refuse it");

        assert!(matches!(err, DbError::Conflict(_)), "got {err:?}");
        assert_eq!(
            raw_row(&db.conn, row.id).await.external_id.as_deref(),
            Some("S_OWN")
        );
        let holder_after = raw_row(&db.conn, holder.id).await;
        assert_eq!(holder_after.external_id.as_deref(), Some("S_SHARED"));
        assert!(
            holder_after.deleted_at.is_some(),
            "a refused bind must not resurrect the deleted holder"
        );
    }

    #[tokio::test]
    async fn bind_external_id_is_a_plain_write_on_first_bind() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-first").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");

        let preserved = bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("first bind");

        assert_eq!(
            preserved, None,
            "a row with no session yet has nothing to preserve"
        );
        assert_eq!(raw_row(&db.conn, row.id).await.external_id.as_deref(), Some("S1"));
    }

    #[tokio::test]
    async fn bind_external_id_is_idempotent_for_the_same_session() {
        // A duplicate SessionStarted (replay, agent re-init, or simply both
        // subscribers handling the same event) must not fork the history.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-idem").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[]).await.expect("bind");

        let preserved = bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("rebind to the same id");

        assert_eq!(preserved, None, "rebinding the same id preserves nothing");
        assert_eq!(rows_holding(&db.conn, "S1").await.len(), 1);
    }

    #[tokio::test]
    async fn bind_external_id_adopts_a_row_that_already_holds_the_old_session() {
        // What fork establishes: a sibling already carries S1, so the invariant
        // holds before we start and re-preserving would both duplicate the row
        // and (given the unique index) fail outright. Either race order must
        // land on exactly two rows.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-adopt").await;
        let row = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[]).await.expect("bind");
        // Stand in for fork's sibling insert.
        let sibling = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("sibling");
        bind_external_id(&db.conn, sibling.id, "S1_HOLDER", &[])
            .await
            .expect("seed");
        let mut active: conversation::ActiveModel = raw_row(&db.conn, sibling.id).await.into();
        active.external_id = Set(Some("S1".into()));
        // Release S1 on the original first, exactly as the real fork does.
        let mut original: conversation::ActiveModel = raw_row(&db.conn, row.id).await.into();
        original.external_id = Set(Some("S2".into()));
        original.update(&db.conn).await.expect("release");
        active.update(&db.conn).await.expect("hand S1 to the sibling");

        // Now the late SessionStarted{S2} arrives for the original row.
        let preserved = bind_external_id(&db.conn, row.id, "S2", &[])
            .await
            .expect("late rebind");

        assert_eq!(
            preserved, None,
            "S1 already has a home; preserving again would duplicate it"
        );
        assert_eq!(rows_holding(&db.conn, "S1").await.len(), 1);
    }

    #[tokio::test]
    async fn bind_external_id_maps_in_progress_to_pending_review() {
        // The preserved row has no agent attached any more, so carrying
        // `InProgress` over would leave it spinning in the sidebar forever.
        // Settled states are carried as-is — they are user-visible and still
        // true of the history being preserved.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-status").await;

        for (original, expected) in [
            (
                conversation::ConversationStatus::InProgress,
                conversation::ConversationStatus::PendingReview,
            ),
            (
                conversation::ConversationStatus::Completed,
                conversation::ConversationStatus::Completed,
            ),
            (
                conversation::ConversationStatus::Cancelled,
                conversation::ConversationStatus::Cancelled,
            ),
        ] {
            let row = create(&db.conn, folder, AgentType::Codex, None, None)
                .await
                .expect("create");
            let seed = format!("S1-{original:?}");
            bind_external_id(&db.conn, row.id, &seed, &[]).await.expect("bind");
            update_status(&db.conn, row.id, original.clone())
                .await
                .expect("status");

            let preserved_id = bind_external_id(&db.conn, row.id, &format!("S2-{original:?}"), &[])
                .await
                .expect("rebind")
                .expect("preserved");

            assert_eq!(
                raw_row(&db.conn, preserved_id).await.status,
                expected,
                "{original:?} must be preserved as {expected:?}"
            );
        }
    }

    #[tokio::test]
    async fn bind_external_id_keeps_a_delegation_child_inside_its_parent() {
        // `kind == Delegate ⟺ parent_id IS NOT NULL` is a documented invariant,
        // and a preserved child that lost its parent would surface as a stray
        // root in the sidebar. The two near-unique delegation identity fields
        // are deliberately NOT carried — duplicating them would point the
        // parent's tool-call view at two children for one call.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-delegate").await;
        let (parent_id, child_id) = seed_parent_with_child(&db.conn, folder).await;
        bind_external_id(&db.conn, child_id, "S1", &[])
            .await
            .expect("bind child");

        let preserved_id = bind_external_id(&db.conn, child_id, "S2", &[])
            .await
            .expect("rebind child")
            .expect("preserved");

        let preserved = raw_row(&db.conn, preserved_id).await;
        assert_eq!(preserved.parent_id, Some(parent_id));
        assert_eq!(preserved.kind, ConversationKind::Delegate);
        assert_eq!(preserved.parent_tool_use_id, None);
        assert_eq!(preserved.delegation_call_id, None);
    }

    #[tokio::test]
    async fn bind_external_id_ignores_the_same_session_under_another_agent() {
        // The uniqueness the index enforces is per-AGENT, and so is the
        // "already preserved" lookup. A row belonging to a different agent that
        // happens to share the id string must not be mistaken for a home for
        // this agent's outgoing session.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-bind-agent-scope").await;
        let other_agent = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("other agent row");
        bind_external_id(&db.conn, other_agent.id, "S1", &[])
            .await
            .expect("bind other agent");
        let row = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("same id, different agent is allowed by the index");

        let preserved = bind_external_id(&db.conn, row.id, "S2", &[])
            .await
            .expect("rebind")
            .expect("the other agent's row is not a home for OUR session");

        let preserved = raw_row(&db.conn, preserved).await;
        assert_eq!(preserved.agent_type, row.agent_type);
    }

    #[tokio::test]
    async fn follow_session_id_is_a_compare_and_swap() {
        // Following one spelling of a session into another must NOT split
        // history. It holds what was read against the row, so a
        // `SessionStarted` that rebound the row while the parse was running
        // cannot be clobbered by the stale write that follows.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-alias").await;
        let row = create(&db.conn, folder, AgentType::Gemini, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "acp-uuid", &[])
            .await
            .expect("bind");
        let bound = get_by_id(&db.conn, row.id).await.expect("get");
        let read = ReadFrom::new(&bound, 0).expect("on a session");

        assert!(follow_session_id(&db.conn, &read, "branch-id")
            .await
            .expect("follow"));
        assert_eq!(
            raw_row(&db.conn, row.id).await.external_id.as_deref(),
            Some("branch-id"),
            "the alias is normalized in place, with no second row"
        );
        assert_eq!(
            rows_holding(&db.conn, "acp-uuid").await.len(),
            0,
            "an alias rewrite must not leave a phantom conversation behind"
        );
        assert!(
            follow_session_id(&db.conn, &read, "branch-id")
                .await
                .expect("follow again"),
            "two readers of the session may both have found it"
        );

        // Stale write: the row has since moved on. It must match nothing.
        assert!(!follow_session_id(&db.conn, &read, "stale")
            .await
            .expect("a no-match is no error"));
        assert_eq!(
            raw_row(&db.conn, row.id).await.external_id.as_deref(),
            Some("branch-id"),
            "a stale alias write must not clobber a newer binding"
        );
    }

    /// Record a move of `conversation_id` that began and ended on `S1`.
    async fn record_move(
        db: &crate::db::AppDatabase,
        conversation_id: i32,
        seq: i32,
        method: &str,
        status: MoveStatus,
    ) {
        conversation_instance_move::ActiveModel {
            conversation_id: Set(conversation_id),
            seq: Set(seq),
            from_instance: Set("codex".to_owned()),
            to_instance: Set("codex".to_owned()),
            from_external_id: Set(Some("S1".to_owned())),
            to_external_id: Set(Some("S1".to_owned())),
            method: Set(method.to_owned()),
            reason: Set("manual".to_owned()),
            actor: Set("interactive".to_owned()),
            status: Set(status),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .expect("record the move");
    }

    /// A Codex conversation on the session `S1`, and what a reader of it read.
    async fn read_of_s1(db: &crate::db::AppDatabase) -> (i32, ReadFrom) {
        let folder = seed_folder(db, "/tmp/codeg-read-from").await;
        let row = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "S1", &[])
            .await
            .expect("bind");
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        (row.id, ReadFrom::new(&summary, 0).expect("on S1"))
    }

    /// Whether any of the writes a reader ends with reached the row.
    async fn a_reader_writes(db: &crate::db::AppDatabase, id: i32, read: &ReadFrom) -> bool {
        let title = refresh_read_title(&db.conn, read, "read title")
            .await
            .expect("title")
            .is_some();
        let model = seed_model_if_empty(&db.conn, read, "read-model")
            .await
            .expect("model");
        let session = follow_session_id(&db.conn, read, "S1-renamed")
            .await
            .expect("session");
        assert_eq!((title, model), (session, session), "all of them or none");
        let row = raw_row(&db.conn, id).await;
        assert_eq!(row.title.as_deref() == Some("read title"), title);
        assert_eq!(row.model.as_deref() == Some("read-model"), model);
        assert_eq!(row.external_id.as_deref() == Some("S1-renamed"), session);
        session
    }

    #[tokio::test]
    async fn a_reader_writes_while_the_conversation_is_where_it_was_read() {
        let db = fresh_in_memory_db().await;
        let (id, read) = read_of_s1(&db).await;
        // Neither of these leaves the segment.
        record_move(&db, id, 1, "resume_in_group", MoveStatus::Committed).await;
        record_move(&db, id, 2, "fresh_with_handoff", MoveStatus::RolledBack).await;
        assert!(a_reader_writes(&db, id, &read).await);
    }

    #[tokio::test]
    async fn a_reader_that_ends_after_a_switch_writes_nothing() {
        // The conversation is on another agent.
        let db = fresh_in_memory_db().await;
        let (id, read) = read_of_s1(&db).await;
        let mut row: conversation::ActiveModel = raw_row(&db.conn, id).await.into();
        row.agent_type = Set("claude_code".to_owned());
        row.update(&db.conn).await.expect("switch the agent");
        assert!(!a_reader_writes(&db, id, &read).await);

        // On another source of the same one.
        let db = fresh_in_memory_db().await;
        let (id, read) = read_of_s1(&db).await;
        let mut row: conversation::ActiveModel = raw_row(&db.conn, id).await.into();
        row.agent_instance = Set(Some("codex@work".to_owned()));
        row.update(&db.conn).await.expect("switch the source");
        assert!(!a_reader_writes(&db, id, &read).await);

        // Back on the very session, and past what was read of it.
        let db = fresh_in_memory_db().await;
        let (id, read) = read_of_s1(&db).await;
        record_move(&db, id, 1, "fresh_with_handoff", MoveStatus::Committed).await;
        record_move(&db, id, 2, "resume_with_handoff", MoveStatus::Committed).await;
        assert!(!a_reader_writes(&db, id, &read).await);
    }

    #[tokio::test]
    async fn only_the_first_session_names_a_conversation() {
        let db = fresh_in_memory_db().await;
        let (id, _) = read_of_s1(&db).await;
        let titled = |title: &str| refresh_auto_title(&db.conn, id, title.to_owned());
        assert!(titled("of the first session").await.expect("title"));

        record_move(&db, id, 1, "resume_in_group", MoveStatus::Committed).await;
        assert!(titled("the same on another account").await.expect("title"));

        // From when the other session is being opened.
        record_move(&db, id, 2, "fresh_with_handoff", MoveStatus::Pending).await;
        assert!(!titled("of the second session").await.expect("title"));
        let titles = HashMap::from([("S1".to_owned(), "from the index".to_owned())]);
        assert!(refresh_codex_auto_titles(&db.conn, &titles)
            .await
            .is_empty());
        let row = raw_row(&db.conn, id).await;
        assert_eq!(row.title.as_deref(), Some("the same on another account"));
    }

    #[tokio::test]
    async fn bind_external_id_skips_soft_deleted_row() {
        // A late/stale `SessionStarted` write — e.g. a fork's SessionStarted{S2}
        // landing after the user deleted the conversation — must NOT mutate a
        // soft-deleted row. `bind_external_id` is guarded on `deleted_at IS
        // NULL`, so it is a silent no-op: the deleted row keeps its old
        // external_id and is never half-resurrected.
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-extid-deleted").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("Doomed".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "session-S1", &[])
            .await
            .expect("seed external_id");
        soft_delete(&db.conn, row.id).await.expect("soft delete");

        // The guarded write must no-op (Ok) without touching the deleted row.
        // Critically it must ALSO not preserve anything: a deleted row's
        // session is not being orphaned, so manufacturing a preserving row
        // here would resurrect a conversation the user just deleted.
        let preserved = bind_external_id(&db.conn, row.id, "session-S2", &[])
            .await
            .expect("a stale SessionStarted write must be a no-op, not an error");
        assert_eq!(
            preserved, None,
            "a soft-deleted row must not spawn a preserving row"
        );

        // Inspect the raw row directly — `get_by_id` filters deleted rows out.
        let raw = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query")
            .expect("row still exists (soft-deleted)");
        assert!(raw.deleted_at.is_some(), "row must remain soft-deleted");
        assert_eq!(
            raw.external_id.as_deref(),
            Some("session-S1"),
            "a stale external_id write must not re-point a soft-deleted row"
        );

        // Sanity: the guard is not over-broad — a LIVE row still updates.
        let live = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("Live".into()),
            None,
        )
        .await
        .expect("create live");
        bind_external_id(&db.conn, live.id, "session-S9", &[])
            .await
            .expect("live update");
        let live_raw = conversation::Entity::find_by_id(live.id)
            .one(&db.conn)
            .await
            .expect("query live")
            .expect("live row");
        assert_eq!(
            live_raw.external_id.as_deref(),
            Some("session-S9"),
            "a live row must still receive its external_id"
        );
    }

    #[tokio::test]
    async fn refresh_auto_title_writes_when_unlocked_and_changed() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-auto").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("old".into()),
            None,
        )
        .await
        .expect("create");

        let wrote = refresh_auto_title(&db.conn, row.id, "fresh".into())
            .await
            .expect("auto");
        assert!(wrote, "an unlocked, changed title must be written");

        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("fresh"));
        assert!(
            !summary.title_locked,
            "auto refresh must NOT lock — the title stays eligible for future refreshes"
        );
    }

    /// Some agents call a session by its first message, as it was sent and cut
    /// short: in the middle of a reference link, when one is there.
    #[tokio::test]
    async fn the_first_message_cut_short_takes_no_titles_place() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-cut").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None).await.expect("create");
        let cut = "[@Codex CLI](codeg://agent/codex) [@Pi · low](codeg://agent";
        let titled = |title: &str| refresh_auto_title(&db.conn, row.id, title.to_owned());
        let now = || async { get_by_id(&db.conn, row.id).await.expect("get").title };
        // Better than none.
        assert!(titled(cut).await.unwrap());
        assert_eq!(now().await.as_deref(), Some("@Codex CLI @Pi · low"));
        assert!(!titled(cut).await.unwrap());

        let whole = "@Codex CLI @Pi · low build me a page";
        assert!(titled(whole).await.unwrap());
        for cut in [cut, "[@Codex CLI](codeg://agent/codex) [@Pi · low](cod..."] {
            assert!(!titled(cut).await.unwrap(), "the row has all of it: {cut}");
        }
        assert_eq!(now().await.as_deref(), Some(whole));
        // A name of the agent's own does, be it how the message begins.
        assert!(titled("@Codex CLI").await.unwrap());
        assert!(titled("[@Pi](codeg://agent/pi) again").await.unwrap());
        assert_eq!(now().await.as_deref(), Some("@Pi again"));
    }

    #[tokio::test]
    async fn refresh_auto_title_skips_when_unchanged_or_empty() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-auto-skip").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("same".into()),
            None,
        )
        .await
        .expect("create");

        assert!(
            !refresh_auto_title(&db.conn, row.id, "same".into())
                .await
                .expect("auto-same"),
            "identical title must be a no-op"
        );
        assert!(
            !refresh_auto_title(&db.conn, row.id, String::new())
                .await
                .expect("auto-empty"),
            "empty title must be a no-op"
        );
    }

    #[tokio::test]
    async fn refresh_auto_title_never_clobbers_a_locked_title() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-auto-locked").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");
        update_title(&db.conn, row.id, "User pick".into())
            .await
            .expect("rename");

        let wrote = refresh_auto_title(&db.conn, row.id, "parser title".into())
            .await
            .expect("auto");
        assert!(!wrote, "a locked title must never be auto-overwritten");
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("User pick"));
        assert!(summary.title_locked);
    }

    #[tokio::test]
    async fn refresh_auto_title_does_not_bump_updated_at() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-no-bump").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("old".into()),
            None,
        )
        .await
        .expect("create");
        let before = row.updated_at;

        let wrote = refresh_auto_title(&db.conn, row.id, "fresh".into())
            .await
            .expect("auto");
        assert!(wrote);

        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("fresh"));
        assert_eq!(
            summary.updated_at, before,
            "auto-title backfill is metadata, not activity — it must not bump updated_at"
        );
    }

    #[tokio::test]
    async fn seed_auto_title_if_empty_writes_only_when_untitled() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-seed").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");
        let before = row.updated_at;

        assert!(
            seed_auto_title_if_empty(&db.conn, row.id, "  First prompt  ".into())
                .await
                .expect("seed"),
            "an empty unlocked title must be seeded"
        );
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("First prompt"));
        assert!(!summary.title_locked);
        assert_eq!(summary.updated_at, before, "seed must not bump updated_at");

        assert!(
            !seed_auto_title_if_empty(&db.conn, row.id, "Second prompt".into())
                .await
                .expect("seed-2"),
            "a later prompt must not replace the first-prompt seed"
        );
        let summary = get_by_id(&db.conn, row.id).await.expect("get-2");
        assert_eq!(summary.title.as_deref(), Some("First prompt"));
    }

    #[tokio::test]
    async fn seed_auto_title_if_empty_skips_locked_and_empty() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-seed-skip").await;
        let row = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");
        update_title(&db.conn, row.id, "User pick".into())
            .await
            .expect("rename");

        assert!(
            !seed_auto_title_if_empty(&db.conn, row.id, "First prompt".into())
                .await
                .expect("seed-locked"),
            "a locked title must not be seeded over"
        );
        assert!(
            !seed_auto_title_if_empty(&db.conn, row.id, String::new())
                .await
                .expect("seed-empty")
        );
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("User pick"));
    }

    /// Neither auto-title primitive may write a soft-deleted row. Both are now
    /// driven from the live ACP path (a title can land while the user is
    /// deleting the conversation), and a late write to a deleted row is a
    /// resurrection the sidebar can never show — `emit_conversation_upsert`
    /// filters it out, so the row would silently diverge from every client.
    #[tokio::test]
    async fn auto_title_writes_skip_soft_deleted_rows() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-deleted").await;

        // Untitled + deleted: the first-prompt seed must not name it.
        let seeded = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("create");
        soft_delete(&db.conn, seeded.id).await.expect("soft delete");
        assert!(
            !seed_auto_title_if_empty(&db.conn, seeded.id, "First prompt".into())
                .await
                .expect("seed"),
            "a soft-deleted row must not be seeded"
        );

        // Titled + deleted: a live ACP title must not replace it either.
        let refreshed = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("Old name".into()),
            None,
        )
        .await
        .expect("create");
        soft_delete(&db.conn, refreshed.id).await.expect("soft delete");
        assert!(
            !refresh_auto_title(&db.conn, refreshed.id, "Agent title".into())
                .await
                .expect("refresh"),
            "a soft-deleted row must not be auto-retitled"
        );

        for (id, expected) in [(seeded.id, None), (refreshed.id, Some("Old name"))] {
            let row = conversation::Entity::find_by_id(id)
                .one(&db.conn)
                .await
                .expect("query")
                .expect("row still present");
            assert_eq!(row.title.as_deref(), expected);
        }
    }

    /// The work-task / automation launch path: the seed IS the name, so locking
    /// must keep the title byte-identical, keep the row where it is in a
    /// recency-sorted sidebar, and make the next auto-title a no-op.
    #[tokio::test]
    async fn lock_title_freezes_the_seed_without_rewriting_or_bumping() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-title-lock-seed").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("Fix the login flow".into()),
            None,
        )
        .await
        .expect("create");
        let before = row.updated_at;
        assert!(!row.title_locked, "a fresh row starts unlocked");

        lock_title(&db.conn, row.id).await.expect("lock");

        let locked = get_by_id(&db.conn, row.id).await.expect("get");
        assert!(locked.title_locked, "lock_title must set the flag");
        assert_eq!(
            locked.title.as_deref(),
            Some("Fix the login flow"),
            "lock_title must not rewrite the title"
        );
        assert_eq!(
            locked.updated_at, before,
            "locking is metadata, not activity — it must not bump updated_at"
        );

        // The whole point: the parsed session title can no longer take over.
        assert!(
            !refresh_auto_title(&db.conn, row.id, "项目：/Users/me/app".into())
                .await
                .expect("auto"),
            "a seeded-and-locked title must survive the per-turn backfill"
        );
        let after = get_by_id(&db.conn, row.id).await.expect("get again");
        assert_eq!(after.title.as_deref(), Some("Fix the login flow"));
    }

    /// A missing row must not be an error — the caller locks on a best-effort
    /// path where a failure would be worse than the drift it prevents.
    #[tokio::test]
    async fn lock_title_on_a_missing_row_is_a_no_op() {
        let db = fresh_in_memory_db().await;
        lock_title(&db.conn, 999_999).await.expect("no-op lock");
    }

    #[tokio::test]
    async fn retitle_if_unchanged_follows_the_owner_rename() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-retitle-follow").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("old".into()),
            None,
        )
        .await
        .expect("create");
        let before = row.updated_at;
        lock_title(&db.conn, row.id).await.expect("lock");

        let wrote = retitle_if_unchanged(&db.conn, row.id, "old", "new")
            .await
            .expect("retitle");
        assert!(wrote, "a title still in sync with its owner must follow it");

        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("new"));
        assert!(summary.title_locked, "the row must stay locked");
        assert_eq!(
            summary.updated_at, before,
            "following an owner rename is metadata, not activity"
        );
    }

    /// The guard that makes the sync safe: once the user names the conversation
    /// themselves, the owner's rename must not reach it. `title_locked` is true
    /// in BOTH cases, so only the expected-value comparison can tell them apart.
    #[tokio::test]
    async fn retitle_if_unchanged_refuses_after_a_manual_rename() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-retitle-refuse").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("old".into()),
            None,
        )
        .await
        .expect("create");
        update_title(&db.conn, row.id, "User pick".into())
            .await
            .expect("rename");

        let wrote = retitle_if_unchanged(&db.conn, row.id, "old", "new")
            .await
            .expect("retitle");
        assert!(!wrote, "a hand-picked title must not follow the owner");
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("User pick"));
    }

    #[tokio::test]
    async fn retitle_if_unchanged_skips_empty_and_identical() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-retitle-skip").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("same".into()),
            None,
        )
        .await
        .expect("create");

        assert!(
            !retitle_if_unchanged(&db.conn, row.id, "same", "same")
                .await
                .expect("identical"),
            "an unchanged owner name must be a no-op"
        );
        assert!(
            !retitle_if_unchanged(&db.conn, row.id, "same", "   ")
                .await
                .expect("blank"),
            "a blank new title must never erase the name"
        );
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.title.as_deref(), Some("same"));
    }

    #[tokio::test]
    async fn refresh_codex_auto_titles_converges_without_bumping_updated_at() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-title").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("Makefile 文件的作用".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "codex-session-1", &[])
            .await
            .expect("set external id");
        let before = get_by_id(&db.conn, row.id).await.expect("get before");
        let titles = HashMap::from([(
            "codex-session-1".to_string(),
            "解释 Makefile 文件作用".to_string(),
        )]);

        assert_eq!(
            refresh_codex_auto_titles(&db.conn, &titles).await,
            vec![row.id]
        );
        let refreshed = get_by_id(&db.conn, row.id).await.expect("get refreshed");
        assert_eq!(refreshed.title.as_deref(), Some("解释 Makefile 文件作用"));
        assert_eq!(
            refreshed.updated_at, before.updated_at,
            "index title refresh must not count as conversation activity"
        );

        assert_eq!(
            refresh_codex_auto_titles(&db.conn, &titles).await,
            Vec::<i32>::new(),
            "a converged title map must issue no UPDATE"
        );
    }

    #[tokio::test]
    async fn refresh_codex_auto_titles_keeps_partial_successes_after_row_failure() {
        use sea_orm::{ConnectionTrait, DbBackend, Statement};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-partial-failure").await;
        let successful = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("old success".into()),
            None,
        )
        .await
        .expect("create successful candidate");
        bind_external_id(&db.conn, successful.id, "session-success", &[])
            .await
            .expect("set successful external id");
        let failing = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("old failure".into()),
            None,
        )
        .await
        .expect("create failing candidate");
        bind_external_id(&db.conn, failing.id, "session-failure", &[])
            .await
            .expect("set failing external id");
        db.conn
            .execute_raw(Statement::from_string(
                DbBackend::Sqlite,
                format!(
                    r#"CREATE TRIGGER fail_second_codex_title_sync
                       BEFORE UPDATE OF title ON conversation
                       WHEN OLD.id = {}
                       BEGIN
                         SELECT RAISE(FAIL, 'injected partial title sync failure');
                       END"#,
                    failing.id
                ),
            ))
            .await
            .expect("install title failure trigger");
        let titles = HashMap::from([
            ("session-success".to_string(), "new success".to_string()),
            ("session-failure".to_string(), "new failure".to_string()),
        ]);

        let refreshed = refresh_codex_auto_titles(&db.conn, &titles).await;

        assert_eq!(refreshed, vec![successful.id]);
        assert_eq!(
            get_by_id(&db.conn, successful.id)
                .await
                .expect("get successful row")
                .title
                .as_deref(),
            Some("new success")
        );
        assert_eq!(
            get_by_id(&db.conn, failing.id)
                .await
                .expect("get failing row")
                .title
                .as_deref(),
            Some("old failure")
        );
    }

    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_rechecks_external_id_at_write_time() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-race").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("old title".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "session-before", &[])
            .await
            .expect("set initial external id");
        let stale_candidate = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query candidate")
            .expect("candidate exists");

        // In-place re-point: this test is about the CAS seeing a changed
        // `external_id`, not about session preservation, so it uses the alias
        // rewrite rather than `bind_external_id` (which would additionally
        // split `session-before` onto a preserving row and put a second
        // candidate-shaped row in front of the assertions below).
        let before = get_by_id(&db.conn, row.id).await.expect("read row");
        let read = ReadFrom::new(&before, 0).expect("on a session");
        follow_session_id(&db.conn, &read, "session-after")
            .await
            .expect("re-point conversation");
        let wrote = refresh_codex_auto_title_candidate(
            &db.conn,
            &stale_candidate,
            "title for session-before",
        )
        .await
        .expect("conditional refresh");

        assert!(!wrote, "a stale candidate must not update a re-pointed row");
        let current = get_by_id(&db.conn, row.id).await.expect("read current row");
        assert_eq!(current.external_id.as_deref(), Some("session-after"));
        assert_eq!(current.title.as_deref(), Some("old title"));
    }

    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_rechecks_original_title_at_write_time() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-title-race").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("candidate title".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "session-title-race", &[])
            .await
            .expect("set external id");
        let stale_candidate = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query candidate")
            .expect("candidate exists");

        refresh_auto_title(&db.conn, row.id, "newer automatic title".into())
            .await
            .expect("apply concurrent automatic title");
        let wrote = refresh_codex_auto_title_candidate(
            &db.conn,
            &stale_candidate,
            "stale session index title",
        )
        .await
        .expect("conditional refresh");

        assert!(!wrote, "a stale candidate must not overwrite a newer title");
        let current = get_by_id(&db.conn, row.id).await.expect("read current row");
        assert_eq!(current.title.as_deref(), Some("newer automatic title"));
    }

    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_rechecks_deleted_at_at_write_time() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-delete-race").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("candidate title".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "session-delete-race", &[])
            .await
            .expect("set external id");
        let stale_candidate = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query candidate")
            .expect("candidate exists");

        soft_delete(&db.conn, row.id)
            .await
            .expect("concurrently delete candidate");
        let wrote = refresh_codex_auto_title_candidate(
            &db.conn,
            &stale_candidate,
            "stale session index title",
        )
        .await
        .expect("conditional refresh");

        assert!(!wrote, "a stale candidate must not update a deleted row");
        let current = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("read current row")
            .expect("soft-deleted row remains persisted");
        assert!(current.deleted_at.is_some());
        assert_eq!(current.title.as_deref(), Some("candidate title"));
    }

    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_rechecks_title_lock_at_write_time() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-lock-race").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("same manual title".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "session-lock-race", &[])
            .await
            .expect("set external id");
        let stale_candidate = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query candidate")
            .expect("candidate exists");

        update_title(&db.conn, row.id, "same manual title".into())
            .await
            .expect("lock title without changing its value");
        let wrote = refresh_codex_auto_title_candidate(
            &db.conn,
            &stale_candidate,
            "stale session index title",
        )
        .await
        .expect("conditional refresh");

        assert!(
            !wrote,
            "a stale candidate must not overwrite a locked title"
        );
        let current = get_by_id(&db.conn, row.id).await.expect("read current row");
        assert!(current.title_locked);
        assert_eq!(current.title.as_deref(), Some("same manual title"));
    }

    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_rechecks_folder_deletion_at_write_time() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-folder-race").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some("old title".into()),
            None,
        )
        .await
        .expect("create");
        bind_external_id(&db.conn, row.id, "session-folder-race", &[])
            .await
            .expect("set external id");
        let stale_candidate = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query candidate")
            .expect("candidate exists");

        crate::db::service::folder_service::soft_delete_folder(&db.conn, folder)
            .await
            .expect("soft delete folder");
        let wrote =
            refresh_codex_auto_title_candidate(&db.conn, &stale_candidate, "index title").await;

        assert!(
            !wrote.expect("conditional refresh"),
            "a row whose folder was deleted mid-refresh must not be rewritten (and so must not be broadcast)"
        );
        let current = get_by_id(&db.conn, row.id).await.expect("read current row");
        assert_eq!(current.title.as_deref(), Some("old title"));
    }

    /// Nor does the index take its place, each time the list is read.
    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_keeps_the_whole_first_message() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-cut").await;
        let whole = Some("@Pi build me a page".to_owned());
        let row = create(&db.conn, folder, AgentType::Codex, whole, None).await.expect("create");
        bind_external_id(&db.conn, row.id, "session-cut", &[]).await.expect("bind");
        let candidate = raw_row(&db.conn, row.id).await;
        for (title, wrote) in [
            ("[@Pi](codeg://agent/pi)", false),
            ("[@Pi](codeg://agent/pi) build me", false),
            ("A page", true),
        ] {
            let done = refresh_codex_auto_title_candidate(&db.conn, &candidate, title).await;
            assert_eq!(done.expect("refresh"), wrote, "{title}");
        }
    }

    #[tokio::test]
    async fn refresh_codex_auto_title_candidate_adopts_a_title_over_null() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-codex-index-null-title").await;
        let row = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        bind_external_id(&db.conn, row.id, "session-null-title", &[])
            .await
            .expect("set external id");
        let candidate = conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .expect("query candidate")
            .expect("candidate exists");
        assert!(candidate.title.is_none(), "fixture must start titleless");

        assert!(
            refresh_codex_auto_title_candidate(&db.conn, &candidate, "first Codex title")
                .await
                .expect("conditional refresh"),
            "the IS NULL branch of the observed-title CAS must still write"
        );
        assert_eq!(
            get_by_id(&db.conn, row.id)
                .await
                .expect("read current row")
                .title
                .as_deref(),
            Some("first Codex title")
        );

        // ...and once a title exists, the same stale (title = NULL) candidate
        // must no longer match.
        assert!(
            !refresh_codex_auto_title_candidate(&db.conn, &candidate, "second Codex title")
                .await
                .expect("conditional refresh"),
            "a stale titleless candidate must not clobber the title it just wrote"
        );
    }

    #[tokio::test]
    async fn refresh_codex_auto_titles_skips_rows_the_sidebar_list_hides() {
        let db = fresh_in_memory_db().await;
        let live_folder = seed_folder(&db, "/tmp/codeg-codex-index-visible").await;
        let dead_folder = seed_folder(&db, "/tmp/codeg-codex-index-hidden").await;

        let visible = create(
            &db.conn,
            live_folder,
            AgentType::Codex,
            Some("old visible".into()),
            None,
        )
        .await
        .expect("create visible");
        bind_external_id(&db.conn, visible.id, "session-visible", &[])
            .await
            .expect("set visible external id");

        let in_dead_folder = create(
            &db.conn,
            dead_folder,
            AgentType::Codex,
            Some("old hidden".into()),
            None,
        )
        .await
        .expect("create hidden");
        bind_external_id(&db.conn, in_dead_folder.id, "session-hidden", &[])
            .await
            .expect("set hidden external id");
        crate::db::service::folder_service::soft_delete_folder(&db.conn, dead_folder)
            .await
            .expect("soft delete folder");

        let loop_row = create(
            &db.conn,
            live_folder,
            AgentType::Codex,
            Some("old loop".into()),
            None,
        )
        .await
        .expect("create loop row");
        bind_external_id(&db.conn, loop_row.id, "session-loop", &[])
            .await
            .expect("set loop external id");
        // No public write path mints kind='loop' yet, so flip it directly.
        let mut active: conversation::ActiveModel = conversation::Entity::find_by_id(loop_row.id)
            .one(&db.conn)
            .await
            .expect("query loop row")
            .expect("loop row exists")
            .into();
        active.kind = Set(ConversationKind::Loop);
        active.update(&db.conn).await.expect("flip kind");

        let titles = HashMap::from([
            ("session-visible".to_string(), "new visible".to_string()),
            ("session-hidden".to_string(), "new hidden".to_string()),
            ("session-loop".to_string(), "new loop".to_string()),
        ]);

        let refreshed = refresh_codex_auto_titles(&db.conn, &titles).await;

        assert_eq!(
            refreshed,
            vec![visible.id],
            "only rows `list_all` would return may be refreshed — every refreshed id is broadcast as a sidebar upsert"
        );
        assert_eq!(
            get_by_id(&db.conn, in_dead_folder.id)
                .await
                .expect("read hidden row")
                .title
                .as_deref(),
            Some("old hidden")
        );
        assert_eq!(
            get_by_id(&db.conn, loop_row.id)
                .await
                .expect("read loop row")
                .title
                .as_deref(),
            Some("old loop")
        );
    }

    #[tokio::test]
    async fn refresh_external_activity_moves_forward_only() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-activity").await;
        let row = create(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            Some("kept".into()),
            None,
        )
        .await
        .expect("create");
        let created_at = row.created_at;
        let before = row.updated_at;

        // The session kept running in the agent's own CLI after import.
        let later = before + chrono::Duration::hours(2);
        assert!(
            refresh_external_activity(&db.conn, row.id, later, 7)
                .await
                .expect("newer"),
            "newer transcript activity must be adopted"
        );
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.updated_at, later);
        assert_eq!(summary.message_count, 7);
        assert_eq!(
            summary.created_at, created_at,
            "created_at is the import/creation time and must not move"
        );
        assert_eq!(summary.title.as_deref(), Some("kept"));

        // Re-scanning the same (or an older) transcript must not move the row
        // back or re-order a sidebar sorted by recency.
        for (at, label) in [(later, "identical"), (before, "older")] {
            assert!(
                !refresh_external_activity(&db.conn, row.id, at, 1)
                    .await
                    .expect("no-op"),
                "{label} activity must be a no-op"
            );
        }
        let summary = get_by_id(&db.conn, row.id).await.expect("get");
        assert_eq!(summary.updated_at, later);
        assert_eq!(summary.message_count, 7, "a no-op must not resync counts");
    }

    #[tokio::test]
    async fn refresh_external_activity_skips_deleted_and_child_rows() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-activity-guards").await;
        let parent = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("parent");
        let child = create_with_delegation(
            &db.conn,
            folder,
            AgentType::ClaudeCode,
            None,
            None,
            Some(DelegationLink {
                parent_conversation_id: parent.id,
                parent_tool_use_id: "tu-activity".into(),
                delegation_call_id: "call-activity".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("child");
        let deleted = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("deleted");
        soft_delete(&db.conn, deleted.id)
            .await
            .expect("soft delete");

        let later = Utc::now() + chrono::Duration::hours(1);
        assert!(
            !refresh_external_activity(&db.conn, child.id, later, 9)
                .await
                .expect("child"),
            "a delegation child is not a sidebar row"
        );
        assert!(
            !refresh_external_activity(&db.conn, deleted.id, later, 9)
                .await
                .expect("deleted"),
            "a soft-deleted conversation must never be half-resurrected"
        );

        for id in [child.id, deleted.id] {
            let raw = conversation::Entity::find_by_id(id)
                .one(&db.conn)
                .await
                .expect("query")
                .expect("row present");
            assert_eq!(raw.message_count, 0, "row {id} untouched");
        }
    }

    #[tokio::test]
    async fn create_paths_write_expected_kinds() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/kinds").await;

        let regular = create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
            .await
            .expect("regular");
        assert_eq!(regular.kind, ConversationKind::Regular);

        let chat = create_chat(&db.conn, folder_id, AgentType::ClaudeCode, None, None, None)
            .await
            .expect("chat");
        assert_eq!(chat.kind, ConversationKind::Chat);

        let child = create_with_delegation(
            &db.conn,
            folder_id,
            AgentType::Codex,
            None,
            None,
            Some(DelegationLink {
                parent_conversation_id: regular.id,
                parent_tool_use_id: "tu-kind".into(),
                delegation_call_id: "call-kind".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("delegate");
        assert_eq!(child.kind, ConversationKind::Delegate);
        assert_eq!(child.parent_id, Some(regular.id));
    }

    #[tokio::test]
    async fn list_all_excludes_loop_kind_rows() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/loop-filter").await;
        let keep = create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("keep".into()),
            None,
        )
        .await
        .expect("keep");
        let hide = create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("hide".into()),
            None,
        )
        .await
        .expect("hide");
        // No public write path mints kind='loop' yet (reserved for the loop
        // engine), so flip the row directly to exercise the filter.
        let mut active: conversation::ActiveModel = hide.into();
        active.kind = Set(ConversationKind::Loop);
        active.update(&db.conn).await.expect("flip kind");

        let rows = list_all(&db.conn, None, None, None, None, None, false)
            .await
            .expect("list");
        assert!(rows.iter().any(|r| r.id == keep.id), "regular row stays");
        assert!(
            !rows.iter().any(|r| r.title.as_deref() == Some("hide")),
            "loop row must be excluded"
        );
    }

    #[tokio::test]
    async fn list_page_by_activity_pages_the_lists_in_millisecond_order() {
        use chrono::TimeZone;
        use sea_orm::sea_query::Expr;

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-page-a").await;
        let other = seed_folder(&db, "/tmp/codeg-page-b").await;
        let gone = seed_folder(&db, "/tmp/codeg-page-gone").await;
        let set_updated = |id: i32, at: chrono::DateTime<Utc>| {
            conversation::Entity::update_many()
                .col_expr(conversation::Column::UpdatedAt, Expr::value(at))
                .filter(conversation::Column::Id.eq(id))
                .exec(&db.conn)
        };
        let second = Utc
            .with_ymd_and_hms(2026, 12, 11, 10, 0, 0)
            .single()
            .expect("a time");
        // Rows sharing a millisecond (one of them SQLite would round up into
        // the next), whole seconds, and every offset twice so ids break ties.
        let offsets_ns: [i64; 8] = [
            0,
            123_000_000,
            123_456_789,
            123_999_999,
            124_000_000,
            500_000_000,
            999_999_999,
            1_000_000_000,
        ];
        for (i, offset) in offsets_ns.iter().chain(offsets_ns.iter()).enumerate() {
            let in_folder = if i % 3 == 0 { other } else { folder };
            let row = create(&db.conn, in_folder, AgentType::ClaudeCode, None, None)
                .await
                .expect("row");
            set_updated(row.id, second + chrono::Duration::nanoseconds(*offset))
                .await
                .expect("updated_at");
        }
        // Rows only one of the two lists shows, or neither.
        let (parent, _child) = seed_parent_with_child(&db.conn, folder).await;
        create_personal(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("personal");
        let looped = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("loop");
        let mut looped: conversation::ActiveModel = looped.into();
        looped.kind = Set(ConversationKind::Loop);
        looped.update(&db.conn).await.expect("loop kind");
        let deleted = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("deleted");
        soft_delete(&db.conn, deleted.id).await.expect("delete");
        create(&db.conn, gone, AgentType::ClaudeCode, None, None)
            .await
            .expect("in a deleted folder");
        folder::Entity::update_many()
            .col_expr(folder::Column::DeletedAt, Expr::value(Utc::now()))
            .filter(folder::Column::Id.eq(gone))
            .exec(&db.conn)
            .await
            .expect("delete the folder");

        let key = |s: &DbConversationSummary| (s.updated_at.timestamp_millis(), s.id);
        let sorted = |mut rows: Vec<DbConversationSummary>| {
            rows.sort_by_key(|s| std::cmp::Reverse(key(s)));
            rows.into_iter().map(|s| s.id).collect::<Vec<_>>()
        };
        for scope in [None, Some(folder)] {
            let expected = match scope {
                Some(folder) => sorted(
                    list_by_folder(&db.conn, folder, None, None, None, None)
                        .await
                        .expect("list_by_folder"),
                ),
                None => sorted(
                    list_all(&db.conn, None, None, None, None, None, false)
                        .await
                        .expect("list_all"),
                ),
            };
            let mut paged = Vec::new();
            let mut after = None;
            loop {
                let mut page = list_page_by_activity(&db.conn, scope, after, 4)
                    .await
                    .expect("page");
                let more = page.len() > 3;
                page.truncate(3);
                if let Some(row) = page.iter().find(|s| s.id == parent) {
                    assert_eq!(row.child_count, 1, "the page's extras are filled");
                }
                after = page.last().map(key);
                paged.extend(page.into_iter().map(|s| s.id));
                if !more {
                    break;
                }
            }
            assert_eq!(paged, expected, "scope {scope:?}");
        }
    }

    // -- relocation (move to project / worktree re-parent) -------------------

    async fn raw(conn: &DatabaseConnection, id: i32) -> conversation::Model {
        conversation::Entity::find_by_id(id)
            .one(conn)
            .await
            .expect("query")
            .expect("row")
    }

    async fn tree_move(
        conn: &DatabaseConnection,
        root_id: i32,
        target: i32,
        target_path: &str,
    ) -> RelocateOutcome {
        relocate_conversations(
            conn,
            RelocateSelection::Tree { root_id },
            target,
            target_path,
            RelocateOptions {
                touch_updated_at: false,
            },
        )
        .await
        .expect("relocate")
    }

    #[test]
    fn effective_origin_follows_the_session_not_the_folder() {
        // Never moved: the session was recorded where the row lived.
        assert_eq!(
            effective_origin_after_move(None, "/x", "/y").as_deref(),
            Some("/x")
        );
        // Moved before: the session is still at the first place.
        assert_eq!(
            effective_origin_after_move(Some("/x"), "/w", "/y").as_deref(),
            Some("/x")
        );
        // Back where it started: nothing to remember (trailing slash ignored).
        assert_eq!(effective_origin_after_move(Some("/x"), "/w", "/x/"), None);
        assert_eq!(effective_origin_after_move(None, "/x", "/x"), None);
        // An empty stored value counts as unset.
        assert_eq!(
            effective_origin_after_move(Some(""), "/x", "/y").as_deref(),
            Some("/x")
        );
    }

    #[tokio::test]
    async fn tree_move_takes_the_same_folder_subtree_and_leaves_the_rest() {
        let db = fresh_in_memory_db().await;
        let from = seed_folder(&db, "/tmp/codeg-move-from").await;
        let to = seed_folder(&db, "/tmp/codeg-move-to").await;
        let elsewhere = seed_folder(&db, "/tmp/codeg-move-elsewhere").await;
        let (root, child) = seed_parent_with_child(&db.conn, from).await;
        // A grandchild in the same folder moves too.
        let grandchild = create_with_delegation(
            &db.conn,
            from,
            AgentType::Codex,
            None,
            None,
            Some(DelegationLink {
                parent_conversation_id: child,
                parent_tool_use_id: "tu-2".into(),
                delegation_call_id: "call-2".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("grandchild")
        .id;
        // A child delegated into another folder stays there.
        let remote = create_with_delegation(
            &db.conn,
            elsewhere,
            AgentType::Codex,
            None,
            None,
            Some(DelegationLink {
                parent_conversation_id: root,
                parent_tool_use_id: "tu-3".into(),
                delegation_call_id: "call-3".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("remote child")
        .id;
        let before = raw(&db.conn, root).await.updated_at;

        let outcome = tree_move(&db.conn, root, to, "/tmp/codeg-move-to").await;
        let RelocateOutcome::Moved(rows) = outcome else {
            panic!("expected a move, got {outcome:?}");
        };
        let mut ids: Vec<i32> = rows.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        let mut expected = vec![root, child, grandchild];
        expected.sort_unstable();
        assert_eq!(ids, expected);
        assert!(rows.iter().all(|r| r.from_folder_id == from && !r.was_chat));

        for id in [root, child, grandchild] {
            let row = raw(&db.conn, id).await;
            assert_eq!(row.folder_id, to);
            assert_eq!(row.origin_cwd.as_deref(), Some("/tmp/codeg-move-from"));
        }
        assert_eq!(raw(&db.conn, child).await.kind, ConversationKind::Delegate);
        assert_eq!(
            raw(&db.conn, root).await.updated_at,
            before,
            "a user's move is not activity"
        );
        let remote_row = raw(&db.conn, remote).await;
        assert_eq!(remote_row.folder_id, elsewhere);
        assert_eq!(remote_row.origin_cwd, None);
    }

    #[tokio::test]
    async fn tree_move_turns_a_chat_root_into_a_regular_conversation() {
        let db = fresh_in_memory_db().await;
        let chat_folder = crate::db::service::folder_service::add_chat_folder(
            &db.conn,
            "/data/chat-sessions/2026-11-12/abc",
        )
        .await
        .expect("chat folder")
        .id;
        let to = seed_folder(&db, "/tmp/codeg-move-chat-to").await;
        let chat = create_chat(
            &db.conn,
            chat_folder,
            AgentType::ClaudeCode,
            None,
            None,
            None,
        )
        .await
        .expect("chat");

        let RelocateOutcome::Moved(rows) =
            tree_move(&db.conn, chat.id, to, "/tmp/codeg-move-chat-to").await
        else {
            panic!("chat root should move");
        };
        assert_eq!(
            rows,
            vec![RelocatedRow {
                id: chat.id,
                from_folder_id: chat_folder,
                was_chat: true,
            }]
        );
        let row = raw(&db.conn, chat.id).await;
        assert_eq!(row.kind, ConversationKind::Regular);
        assert_eq!(row.folder_id, to);
        assert_eq!(
            row.origin_cwd.as_deref(),
            Some("/data/chat-sessions/2026-11-12/abc")
        );
    }

    #[tokio::test]
    async fn tree_move_skips_what_it_must_not_move() {
        let db = fresh_in_memory_db().await;
        let from = seed_folder(&db, "/tmp/codeg-move-skip-from").await;
        let to = seed_folder(&db, "/tmp/codeg-move-skip-to").await;
        let (_root, child) = seed_parent_with_child(&db.conn, from).await;
        let deleted = create(&db.conn, from, AgentType::ClaudeCode, None, None)
            .await
            .unwrap()
            .id;
        soft_delete(&db.conn, deleted).await.unwrap();
        let looped = create(&db.conn, from, AgentType::ClaudeCode, None, None)
            .await
            .unwrap();
        let mut active: conversation::ActiveModel = looped.clone().into();
        active.kind = Set(ConversationKind::Loop);
        active.update(&db.conn).await.unwrap();
        let home = create(&db.conn, to, AgentType::ClaudeCode, None, None)
            .await
            .unwrap()
            .id;

        let path = "/tmp/codeg-move-skip-to";
        assert_eq!(
            tree_move(&db.conn, 9999, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::NotFound)
        );
        assert_eq!(
            tree_move(&db.conn, deleted, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::NotFound)
        );
        assert_eq!(
            tree_move(&db.conn, child, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::NotMovable)
        );
        assert_eq!(
            tree_move(&db.conn, looped.id, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::NotMovable)
        );
        assert_eq!(
            tree_move(&db.conn, home, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::AlreadyThere)
        );
        assert_eq!(raw(&db.conn, child).await.folder_id, from);
        assert_eq!(raw(&db.conn, looped.id).await.folder_id, from);

        // A target closed (or removed) after the caller checked it is refused
        // inside the transaction; nothing moves.
        let movable = create(&db.conn, from, AgentType::ClaudeCode, None, None)
            .await
            .unwrap()
            .id;
        crate::db::service::folder_service::set_folder_open(&db.conn, to, false)
            .await
            .unwrap();
        assert_eq!(
            tree_move(&db.conn, movable, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::TargetUnavailable)
        );
        crate::db::service::folder_service::set_folder_open(&db.conn, to, true)
            .await
            .unwrap();
        crate::db::service::folder_service::soft_delete_folder(&db.conn, to)
            .await
            .unwrap();
        assert_eq!(
            tree_move(&db.conn, movable, to, path).await,
            RelocateOutcome::Skipped(RelocateSkip::TargetUnavailable)
        );
        assert_eq!(raw(&db.conn, movable).await.folder_id, from);
    }

    #[tokio::test]
    async fn worktree_reparent_keeps_the_first_origin_and_clears_it_at_home() {
        let db = fresh_in_memory_db().await;
        let x = seed_folder(&db, "/tmp/codeg-origin-x").await;
        let p = seed_folder(&db, "/tmp/codeg-origin-p").await;
        let w = seed_folder(&db, "/tmp/codeg-origin-w").await;
        let from_x = create(&db.conn, x, AgentType::ClaudeCode, None, None)
            .await
            .unwrap()
            .id;
        let from_p = create(&db.conn, p, AgentType::ClaudeCode, None, None)
            .await
            .unwrap()
            .id;
        let born_in_w = create(&db.conn, w, AgentType::ClaudeCode, None, None)
            .await
            .unwrap()
            .id;
        // X → W and P → W by the user…
        tree_move(&db.conn, from_x, w, "/tmp/codeg-origin-w").await;
        tree_move(&db.conn, from_p, w, "/tmp/codeg-origin-w").await;
        let before = raw(&db.conn, born_in_w).await.updated_at;

        // …then W is removed and everything in it goes back to P.
        let moved = reparent_folder_conversations(&db.conn, w, p, "/tmp/codeg-origin-w")
            .await
            .unwrap();
        assert_eq!(moved, 3);

        let x_row = raw(&db.conn, from_x).await;
        assert_eq!(x_row.folder_id, p);
        assert_eq!(
            x_row.origin_cwd.as_deref(),
            Some("/tmp/codeg-origin-x"),
            "the session is still where it was first recorded"
        );
        assert_eq!(
            raw(&db.conn, from_p).await.origin_cwd,
            None,
            "back at its first folder, there is nothing to remember"
        );
        let w_row = raw(&db.conn, born_in_w).await;
        assert_eq!(w_row.origin_cwd.as_deref(), Some("/tmp/codeg-origin-w"));
        assert!(
            w_row.updated_at >= before,
            "the worktree re-parent keeps bumping updated_at"
        );
    }

    #[tokio::test]
    async fn discard_unbound_drops_only_a_live_row_no_session_was_bound_to() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-discard-unbound").await;
        let main = create(&db.conn, folder, AgentType::ClaudeCode, None, None)
            .await
            .expect("main");
        let check = create_check(
            &db.conn,
            main.id,
            folder,
            AgentType::Codex,
            None,
            None,
            None,
        )
        .await
        .expect("check");
        // A fresh row: dropped once, with its folder and parent.
        assert_eq!(
            discard_unbound(&db.conn, check.id, None)
                .await
                .expect("discard"),
            Some((folder, Some(main.id)))
        );
        assert!(get_by_id(&db.conn, check.id).await.is_err(), "soft-deleted");
        assert_eq!(
            discard_unbound(&db.conn, check.id, None)
                .await
                .expect("again"),
            None,
            "already gone"
        );
        // A row a session was bound to holds messages: kept.
        bind_external_id(&db.conn, main.id, "session-1", &[])
            .await
            .expect("bind");
        assert_eq!(
            discard_unbound(&db.conn, main.id, None)
                .await
                .expect("bound"),
            None
        );
        assert_eq!(
            discard_unbound(&db.conn, main.id, Some("session-2"))
                .await
                .expect("another session"),
            None
        );
        assert!(get_by_id(&db.conn, main.id).await.is_ok());
        // Bound only to the caller's own fresh session: still empty, dropped.
        assert_eq!(
            discard_unbound(&db.conn, main.id, Some("session-1"))
                .await
                .expect("own session"),
            Some((folder, None))
        );
        // An unknown id is not an error.
        assert_eq!(
            discard_unbound(&db.conn, 9_999, None)
                .await
                .expect("unknown"),
            None
        );
    }

    thread_local! {
        /// The turn ends the sink was told of on this thread. The sink
        /// installs once for the whole binary and is called synchronously
        /// from the status write, and each `#[tokio::test]` runs on its own
        /// thread — so a test sees only its own writes (ids repeat across the
        /// tests' separate databases).
        static TURN_ENDS_SEEN: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn install_recording_sink() {
        install_turn_end_sink(std::sync::Arc::new(|id| {
            TURN_ENDS_SEEN.with(|seen| seen.borrow_mut().push(id));
        }));
    }

    fn told_of(id: i32) -> usize {
        TURN_ENDS_SEEN.with(|seen| seen.borrow().iter().filter(|&&seen| seen == id).count())
    }

    async fn read_state(conn: &DatabaseConnection, id: i32) -> (Option<i64>, Option<i64>) {
        let row = conversation::Entity::find_by_id(id)
            .one(conn)
            .await
            .expect("query")
            .expect("row");
        (row.turn_ended_at, row.read_through_at)
    }

    #[tokio::test]
    async fn a_turn_end_is_stamped_told_and_kept_through_other_writes() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-turn-end").await;
        let conv = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create");
        let id = conv.id;
        install_recording_sink();
        assert_eq!(read_state(&db.conn, id).await, (None, None), "new: read");
        assert!(!get_by_id(&db.conn, id).await.expect("row").unread());

        // update_status: in_progress → pending_review ends a turn.
        update_status(&db.conn, id, PendingReview).await.expect("end");
        let (first, _) = read_state(&db.conn, id).await;
        let first = first.expect("stamped");
        assert_eq!(told_of(id), 1);
        let summary = get_by_id(&db.conn, id).await.expect("row");
        assert_eq!(summary.turn_ended_at, Some(first));
        assert!(summary.unread());

        // Not a turn end: told nothing, stamp kept.
        update_status(&db.conn, id, Completed).await.expect("complete");
        assert!(!update_status_if(&db.conn, id, InProgress, Cancelled)
            .await
            .expect("cas miss"));
        assert_eq!(told_of(id), 1);
        assert_eq!(read_state(&db.conn, id).await.0, Some(first));

        // Title, pin, auto-title: the stamp survives.
        update_title(&db.conn, id, "renamed".into()).await.expect("title");
        update_pin(&db.conn, id, true).await.expect("pin");
        refresh_auto_title(&db.conn, id, "auto".into()).await.expect("auto");
        assert_eq!(read_state(&db.conn, id).await.0, Some(first));

        // update_status_if: in_progress → cancelled ends the next one.
        update_status(&db.conn, id, InProgress).await.expect("again");
        assert!(update_status_if(&db.conn, id, InProgress, Cancelled)
            .await
            .expect("cas"));
        let second = read_state(&db.conn, id).await.0.expect("stamped");
        assert!(second > first, "{second} > {first}");
        assert_eq!(told_of(id), 2);
    }

    /// What each state of the row makes of a turn that failed.
    #[tokio::test]
    async fn a_failed_turn_is_told_apart_from_a_stopped_and_a_cut_off_one() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-turn-failed").await;
        for (before, cut_off, fails) in [
            (InProgress, false, true),
            (PendingReview, false, true),
            // Its turn had ended; only what ran behind it was cut off.
            (PendingReview, true, true),
            (Completed, false, true),
            // The user's stop, and a quit's cut.
            (Cancelled, false, false),
            (InProgress, true, false),
        ] {
            let row = create(&db.conn, folder, AgentType::Codex, None, None)
                .await
                .expect("create");
            conversation::ActiveModel {
                id: Set(row.id),
                status: Set(before.clone()),
                cut_off_at: Set(cut_off.then(Utc::now)),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .expect("before");

            // Once more changes nothing: a write is repeated after an error.
            for _ in 0..2 {
                fail_turn(&db.conn, row.id).await.expect("fail");
                let after = raw_row(&db.conn, row.id).await;
                assert_eq!(after.status, Cancelled);
                assert_eq!(after.turn_failed, fails, "{before:?}, cut off: {cut_off}");
                assert_eq!(after.cut_off_at.is_some(), cut_off);
            }
        }
        assert!(fail_turn(&db.conn, 9_999).await.is_err(), "no such row");
    }

    #[tokio::test]
    async fn a_failed_turn_ends_the_turn_and_the_next_status_clears_it() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-turn-failed-next").await;
        let conn = &db.conn;
        let id = create(conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        install_recording_sink();
        fail_turn(conn, id).await.expect("fail");
        assert_eq!(told_of(id), 1);
        let row = get_by_id(conn, id).await.expect("row");
        assert!(row.unread() && row.turn_failed);
        assert!(!fail_running_turn(conn, id).await.expect("not running"));
        assert_eq!(told_of(id), 1);

        // Whoever else saw it fail writes `cancelled` as well.
        update_status(conn, id, Cancelled).await.expect("again");
        assert!(raw_row(conn, id).await.turn_failed);

        update_status(conn, id, InProgress).await.expect("a new turn");
        assert!(!raw_row(conn, id).await.turn_failed);
        // This one the user stops.
        update_status_if(conn, id, InProgress, Cancelled)
            .await
            .expect("stop");
        assert!(!raw_row(conn, id).await.turn_failed);

        update_status(conn, id, InProgress).await.expect("a new turn");
        assert!(fail_running_turn(conn, id).await.expect("fail"));
        assert_eq!(told_of(id), 3);
        assert!(raw_row(conn, id).await.turn_failed);
        // Done with it, by hand.
        update_status_if(conn, id, Cancelled, Completed)
            .await
            .expect("done");
        assert!(!raw_row(conn, id).await.turn_failed);
    }

    /// Codeg crashed in a turn; the one the user goes on with fails.
    #[tokio::test]
    async fn a_crash_reads_as_cut_off_and_a_failure_after_it_as_failed() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-crash-then-failure").await;
        let id = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        left_running(&db.conn, id, 1).await;
        cancel_left_running(&db.conn, Utc::now()).await.expect("repair");
        let crashed = raw_row(&db.conn, id).await;
        assert_eq!(crashed.status, Cancelled);
        assert!(crashed.cut_off_at.is_some() && !crashed.turn_failed);

        take_cut_off(&db.conn, id).await.expect("go on");
        update_status(&db.conn, id, InProgress).await.expect("a new turn");
        fail_turn(&db.conn, id).await.expect("fail");
        let failed = raw_row(&db.conn, id).await;
        assert_eq!(failed.status, Cancelled);
        assert!(failed.cut_off_at.is_none() && failed.turn_failed);
    }

    /// Put `id` where a runtime killed mid-turn an hour ago left it: running,
    /// after `turns` turns that ended.
    async fn left_running(conn: &DatabaseConnection, id: i32, turns: usize) {
        use conversation::ConversationStatus::*;
        for _ in 0..turns {
            update_status(conn, id, PendingReview).await.expect("end");
            update_status(conn, id, InProgress).await.expect("again");
        }
        conversation::ActiveModel {
            id: Set(id),
            updated_at: Set(Utc::now() - chrono::Duration::hours(1)),
            ..Default::default()
        }
        .update(conn)
        .await
        .expect("an hour ago");
    }

    #[tokio::test]
    async fn a_row_started_after_boot_is_not_repaired() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-boot-repair-after").await;
        let mut ids = Vec::new();
        for _ in 0..3 {
            let conv = create(&db.conn, folder, AgentType::Codex, None, None).await;
            ids.push(conv.expect("create").id);
        }
        left_running(&db.conn, ids[0], 0).await;
        left_running(&db.conn, ids[1], 1).await;
        update_status(&db.conn, ids[1], Completed).await.expect("over");
        // Another runtime that started since runs the third one.
        let started = Utc::now() - chrono::Duration::minutes(1);

        let repaired = cancel_left_running(&db.conn, started).await.expect("repair");
        assert_eq!(repaired, vec![ids[0]]);
        let mut statuses = Vec::new();
        for id in ids {
            statuses.push(get_by_id(&db.conn, id).await.expect("row").status);
        }
        assert_eq!(statuses, ["cancelled", "completed", "in_progress"]);
    }

    #[tokio::test]
    async fn repair_keeps_read_state_and_sort_time() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-boot-repair-read").await;
        let mut ids = Vec::new();
        for turns in [0, 1, 1] {
            let conv = create(&db.conn, folder, AgentType::Codex, None, None).await;
            let id = conv.expect("create").id;
            left_running(&db.conn, id, turns).await;
            ids.push(id);
        }
        let [fresh, read, unread] = ids[..] else {
            panic!("three conversations");
        };
        let ended = read_state(&db.conn, read).await.0.expect("stamped");
        mark_read(&db.conn, read, ended).await.expect("mark");
        let mut before = Vec::new();
        for id in [fresh, read, unread] {
            before.push(get_by_id(&db.conn, id).await.expect("row"));
        }
        assert_eq!(
            before.iter().map(|row| row.unread()).collect::<Vec<_>>(),
            [false, false, true]
        );

        let repaired = cancel_left_running(&db.conn, Utc::now()).await.expect("repair");
        assert_eq!(repaired.len(), 3);
        for was in before {
            let now = get_by_id(&db.conn, was.id).await.expect("row");
            assert_eq!(now.status, "cancelled");
            assert_eq!(now.turn_ended_at, was.turn_ended_at);
            assert_eq!(now.read_through_at, was.read_through_at);
            assert_eq!(now.updated_at, was.updated_at);
        }
    }

    #[tokio::test]
    async fn the_repair_marks_a_recent_row_and_not_an_old_one() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-boot-repair-mark").await;
        let started = Utc::now();
        let mut ids = Vec::new();
        let days_ago = |days| started - chrono::Duration::days(days);
        for days in [6, 8] {
            let conv = create(&db.conn, folder, AgentType::Codex, None, None).await;
            let id = conv.expect("create").id;
            conversation::ActiveModel {
                id: Set(id),
                updated_at: Set(days_ago(days)),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .expect("days ago");
            ids.push(id);
        }

        let repaired = cancel_left_running(&db.conn, started).await.expect("repair");
        assert_eq!(repaired.len(), 2);
        let recent = get_by_id(&db.conn, ids[0]).await.expect("row");
        assert_eq!(recent.status, "cancelled");
        // It was cut off some time after that, not at this start.
        assert_eq!(recent.cut_off_at, Some(days_ago(6)));
        let old = get_by_id(&db.conn, ids[1]).await.expect("row");
        assert_eq!(old.status, "cancelled");
        assert_eq!(old.cut_off_at, None);
    }

    /// A quit marks before it closes anything, so the row may still read as
    /// running at the next start. A mark from before the turn that a crash then
    /// cut off is renewed.
    #[tokio::test]
    async fn the_repair_leaves_a_quits_mark_and_renews_an_older_one() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-boot-repair-marked").await;
        for (after_the_mark, kept) in [(-1, true), (1, false)] {
            let conv = create(&db.conn, folder, AgentType::Codex, None, None).await;
            let id = conv.expect("create").id;
            let at = Utc::now() - chrono::Duration::hours(2);
            assert!(mark_cut_off(&db.conn, id, at).await.expect("mark"));
            let active = at + chrono::Duration::minutes(after_the_mark);
            conversation::ActiveModel {
                id: Set(id),
                updated_at: Set(active),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .expect("active");
            cancel_left_running(&db.conn, Utc::now()).await.expect("repair");
            let row = raw_row(&db.conn, id).await;
            assert_eq!(row.status, conversation::ConversationStatus::Cancelled);
            assert!(!row.turn_failed);
            assert_eq!(row.cut_off_at, Some(if kept { at } else { active }));
        }
    }

    /// Only a turn that ended well takes a mark away, and not that of a turn
    /// that was cut off itself.
    #[tokio::test]
    async fn a_mark_is_dropped_unless_the_turn_itself_was_cut_off() {
        use codeg_protocol::agent::BackgroundTaskKind;
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let folder = seed_folder(&db, "/tmp/codeg-cut-off-dropped").await;
        let work = [BackgroundWork::new(BackgroundTaskKind::Agent, "Review")];
        // Running still, as a quit finds it; over; over and failed; cut off.
        for (status, failed, dropped) in [
            (InProgress, false, true),
            (PendingReview, false, true),
            (Cancelled, true, true),
            (Cancelled, false, false),
        ] {
            let conv = create(conn, folder, AgentType::ClaudeCode, None, None).await;
            let id = conv.expect("create").id;
            assert!(!drop_cut_off(conn, id).await.expect("not marked"));
            set_background_work(conn, id, &work).await.expect("work");
            let cut_off = CutOff {
                at: Utc::now(),
                lost: work.to_vec(),
            };
            assert!(put_back_cut_off(conn, id, &cut_off).await.expect("mark"));
            conversation::ActiveModel {
                id: Set(id),
                status: Set(status.clone()),
                turn_failed: Set(failed),
                ..Default::default()
            }
            .update(conn)
            .await
            .expect("status");
            let before = raw_row(conn, id).await;
            assert_eq!(drop_cut_off(conn, id).await.expect("drop"), dropped, "{status:?}");
            let after = raw_row(conn, id).await;
            assert_eq!(after.cut_off_at.is_none(), dropped);
            assert_eq!(after.background_work.is_none(), dropped);
            assert_eq!(after.updated_at, before.updated_at);
        }
    }

    #[tokio::test]
    async fn a_mark_that_was_held_goes_back_unless_a_message_went_out() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let folder = seed_folder(&db, "/tmp/codeg-cut-off-held").await;
        let id = create(conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        left_running(conn, id, 1).await;
        cancel_left_running(conn, Utc::now()).await.expect("repair");
        let ended = raw_row(conn, id).await.turn_ended_at;
        let held = take_cut_off(conn, id).await.expect("take").expect("marked");

        // Taken, and nothing happened: a turn of the agent's own is no message.
        update_status(conn, id, PendingReview).await.expect("the agent's own");
        assert!(is_untouched_since(conn, id, ended).await.expect("look"));
        assert!(return_cut_off(conn, id, &held, ended).await.expect("back"));
        assert_eq!(raw_row(conn, id).await.cut_off_at, Some(held.at));

        take_cut_off(conn, id).await.expect("take").expect("marked");
        update_status(conn, id, InProgress).await.expect("a message");
        assert!(!return_cut_off(conn, id, &held, ended).await.expect("its turn runs"));
        update_status(conn, id, PendingReview).await.expect("its turn ends");
        assert!(!is_untouched_since(conn, id, ended).await.expect("look"));
        assert!(!return_cut_off(conn, id, &held, ended).await.expect("it is over"));
        assert_eq!(raw_row(conn, id).await.cut_off_at, None);
    }

    /// What goes on by itself comes from here: the user's own conversations, the
    /// one active last first, and none that has an owner of its own.
    #[tokio::test]
    async fn those_cut_off_since_are_the_users_and_the_latest_come_first() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let folder = seed_folder(&db, "/tmp/codeg-cut-off-since").await;
        let now = Utc::now();
        let mut ids = Vec::new();
        for (marked, active) in [(3, 4), (1, 2), (1, 1)] {
            let conv = create(conn, folder, AgentType::Codex, None, None).await;
            let id = conv.expect("create").id;
            conversation::ActiveModel {
                id: Set(id),
                cut_off_at: Set(Some(now - chrono::Duration::hours(marked))),
                updated_at: Set(now - chrono::Duration::hours(active)),
                ..Default::default()
            }
            .update(conn)
            .await
            .expect("mark");
            ids.push(id);
        }
        // Marked before it got an owner.
        for (_, id) in not_the_users(&db, folder).await {
            conversation::ActiveModel {
                id: Set(id),
                cut_off_at: Set(Some(now)),
                ..Default::default()
            }
            .update(conn)
            .await
            .expect("mark");
        }
        let since = now - chrono::Duration::hours(2);
        for (only, expected) in [
            (None, vec![ids[2], ids[1]]),
            (Some(ids[1]), vec![ids[1]]),
            (Some(ids[0]), vec![]),
        ] {
            let found = cut_off_since(conn, since, only).await.expect("since");
            let found: Vec<i32> = found.into_iter().map(|row| row.id).collect();
            assert_eq!(found, expected);
        }
    }

    /// One running conversation of every kind that never offers to continue.
    async fn not_the_users(db: &crate::db::AppDatabase, folder: i32) -> Vec<(&'static str, i32)> {
        use crate::db::service::conversation_stop_service::{self, NewStop, StopState};
        use crate::db::service::{automation_service, work_task_service};
        use crate::db::test_helpers::seed_conversation;
        use codeg_protocol::agent::OutReason;
        use sea_orm::sea_query::Expr;

        let conn = &db.conn;
        let parent = seed_conversation(db, folder, AgentType::Codex).await;
        update_status(conn, parent, conversation::ConversationStatus::Completed)
            .await
            .expect("the parent is over");

        let task = work_task_service::create(
            conn,
            crate::models::WorkTaskDraft {
                folder_id: folder,
                title: "Fix the build".into(),
                config: serde_json::json!({
                    "display_text": "Fix the build",
                    "prompt_blocks": [{ "type": "text", "text": "Fix the build" }],
                }),
            },
        )
        .await
        .expect("task");
        let on_the_board = seed_conversation(db, folder, AgentType::Codex).await;
        work_task::Entity::update_many()
            .col_expr(
                work_task::Column::ConversationId,
                Expr::value(Some(on_the_board)),
            )
            .filter(work_task::Column::Id.eq(task.id))
            .exec(conn)
            .await
            .expect("the task's conversation");

        let automation = automation_service::create(
            conn,
            crate::models::AutomationDraft {
                name: "Nightly".into(),
                enabled: true,
                trigger_kind: crate::models::TriggerKind::Manual,
                cron: None,
                timezone: "UTC".into(),
                agent_type: "codex".into(),
                agent_instance: None,
                root_folder_id: None,
                isolation: crate::models::IsolationMode::WorktreePerRun,
                branch: None,
                is_remote_branch: false,
                config: serde_json::json!({ "display_text": "Nightly", "prompt_blocks": [] }),
            },
        )
        .await
        .expect("automation");
        let run = automation_service::start_run(conn, automation.id, "manual", None)
            .await
            .expect("run");
        let scheduled = seed_conversation(db, folder, AgentType::Codex).await;
        automation_service::attach_run_runtime(conn, run.id, Some(scheduled), None, None)
            .await
            .expect("the run's conversation");

        let assistant = create_personal(conn, folder, AgentType::Codex, None, None)
            .await
            .expect("assistant")
            .id;
        let dispatched = seed_conversation(db, folder, AgentType::Codex).await;
        set_source(conn, dispatched, conversation::SOURCE_PERSONAL_AGENT)
            .await
            .expect("dispatched");
        let check = create_check(conn, parent, folder, AgentType::Codex, None, None, None)
            .await
            .expect("check")
            .id;
        let child = create_with_delegation(
            conn,
            folder,
            AgentType::Codex,
            None,
            None,
            Some(DelegationLink {
                parent_conversation_id: parent,
                parent_tool_use_id: "toolu-1".into(),
                delegation_call_id: "call-1".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("child")
        .id;
        let cli_run = seed_conversation(db, folder, AgentType::Codex).await;
        set_source(conn, cli_run, conversation::SOURCE_CLI)
            .await
            .expect("cli run");
        let stopped = seed_conversation(db, folder, AgentType::Codex).await;
        let stop = NewStop {
            conversation_id: stopped,
            attempt_id: "turn/1".to_owned(),
            instance: AgentInstanceId::default_for(AgentType::Codex),
            reason: OutReason::UsageLimit,
            until: None,
            state: StopState::Asking,
            failure: None,
            input: None,
            evidence: None,
            owner: None,
            unattended: false,
        };
        conversation_stop_service::put(conn, stop)
            .await
            .expect("stopped");
        vec![
            ("board task", on_the_board),
            ("automation", scheduled),
            ("assistant", assistant),
            ("dispatched by an assistant", dispatched),
            ("an assistant's check", check),
            ("child", child),
            ("cli run", cli_run),
            ("stopped on its source", stopped),
        ]
    }

    #[tokio::test]
    async fn a_board_task_an_assistant_a_child_and_a_stop_are_never_marked() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-cut-off-kinds").await;
        let own = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        let others = not_the_users(&db, folder).await;

        // A quit in the middle of all their turns.
        let quit = Utc::now();
        assert!(mark_cut_off(&db.conn, own, quit).await.expect("quit"));
        for (what, id) in &others {
            let marked = mark_cut_off(&db.conn, *id, quit).await.expect("quit");
            assert!(!marked, "{what}");
        }

        // The next start finds them all still running.
        take_cut_off(&db.conn, own).await.expect("take");
        let started = Utc::now();
        let repaired = cancel_left_running(&db.conn, started).await.expect("repair");
        assert_eq!(repaired.len(), 1 + others.len());
        let own = raw_row(&db.conn, own).await;
        assert_eq!((own.cut_off_at, own.turn_failed), (Some(own.updated_at), false));
        for (what, id) in others {
            let row = raw_row(&db.conn, id).await;
            assert_eq!(row.status, conversation::ConversationStatus::Cancelled);
            assert_eq!(row.cut_off_at, None, "{what}");
            assert!(row.turn_failed, "nobody stopped the {what}");
        }
    }

    /// Neither writing nor clearing the mark reorders the sidebar or turns the
    /// conversation unread, and whoever takes it is the only one.
    #[tokio::test]
    async fn the_mark_is_taken_once_and_moves_nothing_else() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-cut-off-quiet").await;
        let id = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        left_running(&db.conn, id, 1).await;
        let before = raw_row(&db.conn, id).await;

        let at = Utc::now();
        assert!(mark_cut_off(&db.conn, id, at).await.expect("mark"));
        let taken = take_cut_off(&db.conn, id).await.expect("take");
        let cut_off = |at| CutOff {
            at,
            lost: Vec::new(),
        };
        assert_eq!(taken, Some(cut_off(at)));
        assert_eq!(take_cut_off(&db.conn, id).await.expect("again"), None);
        assert_eq!(raw_row(&db.conn, id).await, before);

        let back = put_back_cut_off(&db.conn, id, &cut_off(at)).await;
        assert!(back.expect("put back"));
        // Marked again since: the newer mark stays.
        let older = cut_off(at - chrono::Duration::hours(1));
        assert!(!put_back_cut_off(&db.conn, id, &older).await.expect("late"));
        let after = raw_row(&db.conn, id).await;
        assert_eq!(
            after,
            conversation::Model {
                cut_off_at: Some(at),
                ..before
            }
        );
    }

    /// What a crash left running behind an ended turn is lost: the user's own
    /// recent conversation offers to go on, and names it.
    #[tokio::test]
    async fn work_lost_behind_an_ended_turn_is_offered_and_named() {
        use codeg_protocol::agent::BackgroundTaskKind;
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-lost-work").await;
        let started = Utc::now();
        let work = [BackgroundWork::new(BackgroundTaskKind::Shell, "pnpm dev")];
        let mut ids = Vec::new();
        // Recent; its turn stopped by the user; long ago; nothing left behind;
        // recent, and its turn failed.
        for (status, days, work, failed) in [
            (PendingReview, 1, &work[..], false),
            (Cancelled, 1, &work[..], false),
            (PendingReview, 8, &work[..], false),
            (PendingReview, 1, &work[..0], false),
            (Cancelled, 1, &work[..], true),
        ] {
            let conv = create(&db.conn, folder, AgentType::Codex, None, None).await;
            let id = conv.expect("create").id;
            let changed = set_background_work(&db.conn, id, work).await.expect("set");
            assert_eq!(changed, !work.is_empty());
            assert!(!set_background_work(&db.conn, id, work).await.expect("again"));
            conversation::ActiveModel {
                id: Set(id),
                status: Set(status),
                turn_failed: Set(failed),
                updated_at: Set(started - chrono::Duration::days(days)),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .expect("days ago");
            ids.push(id);
        }

        let mut settled = cancel_left_running(&db.conn, started).await.expect("repair");
        settled.sort_unstable();
        assert_eq!(settled, [ids[0], ids[1], ids[2], ids[4]]);
        let mut rows = Vec::new();
        for id in ids {
            rows.push(get_by_id(&db.conn, id).await.expect("row"));
        }
        let failed = rows.pop().expect("the failed one");
        let yesterday = Some(started - chrono::Duration::days(1));
        assert_eq!(failed.cut_off_at, yesterday);
        assert_eq!(failed.background_work, work);
        assert!(failed.turn_failed, "the turn itself wasn't cut off");
        assert_eq!(rows[0].cut_off_at, yesterday);
        assert_eq!(rows[0].status, "pending_review");
        assert_eq!(rows[0].background_work, work);
        for row in &rows[1..] {
            assert_eq!(row.cut_off_at, None);
            assert!(row.background_work.is_empty());
        }

        // The list belongs to the mark now: only the next message moves it.
        let id = rows[0].id;
        assert!(!set_background_work(&db.conn, id, &[]).await.expect("late"));
        let taken = take_cut_off(&db.conn, id).await.expect("take");
        let taken = taken.expect("cut off");
        assert_eq!(taken.lost, work);
        let row = get_by_id(&db.conn, id).await.expect("row");
        assert!(row.background_work.is_empty(), "nothing of it runs");

        // That message was refused: what was lost is named again.
        assert!(put_back_cut_off(&db.conn, id, &taken).await.expect("back"));
        let row = get_by_id(&db.conn, id).await.expect("row");
        assert_eq!((row.cut_off_at, row.background_work), (yesterday, work.to_vec()));
    }

    /// A conversation whose session changes under it leaves the mark with the
    /// session that was cut off.
    #[tokio::test]
    async fn the_mark_stays_with_the_session_that_was_cut_off() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-cut-off-split").await;
        let id = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        bind_external_id(&db.conn, id, "session-1", &[])
            .await
            .expect("first session");
        let at = Utc::now();
        assert!(mark_cut_off(&db.conn, id, at).await.expect("mark"));

        let preserved = bind_external_id(&db.conn, id, "session-2", &[])
            .await
            .expect("another session")
            .expect("the first one gets its own row");
        assert_eq!(raw_row(&db.conn, id).await.cut_off_at, None);
        assert_eq!(raw_row(&db.conn, preserved).await.cut_off_at, Some(at));
    }

    #[tokio::test]
    async fn a_failed_turn_stays_with_the_session_it_failed_in() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-turn-failed-split").await;
        let id = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        bind_external_id(&db.conn, id, "session-1", &[])
            .await
            .expect("first session");
        fail_turn(&db.conn, id).await.expect("fail");
        let preserved = bind_external_id(&db.conn, id, "session-2", &[])
            .await
            .expect("another session")
            .expect("the first one gets its own row");
        let row = raw_row(&db.conn, preserved).await;
        assert_eq!(row.status, conversation::ConversationStatus::Cancelled);
        assert!(row.turn_failed);
    }

    #[tokio::test]
    async fn repair_sends_no_turn_end() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-boot-repair-quiet").await;
        let id = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;
        left_running(&db.conn, id, 0).await;
        install_recording_sink();
        let repaired = cancel_left_running(&db.conn, Utc::now()).await.expect("repair");
        assert_eq!(repaired, vec![id]);
        assert_eq!(told_of(id), 0);
    }

    #[tokio::test]
    async fn the_read_watermark_only_moves_forward_and_never_past_the_turn() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-mark-read").await;
        let id = create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .expect("create")
            .id;

        // No turn ended yet: nothing to mark.
        assert_eq!(mark_read(&db.conn, id, 5).await.expect("mark"), None);
        assert_eq!(read_state(&db.conn, id).await, (None, None));

        update_status(&db.conn, id, PendingReview).await.expect("end");
        let ended = read_state(&db.conn, id).await.0.expect("stamped");

        // An older turn seen: forward to it, still unread.
        assert_eq!(
            mark_read(&db.conn, id, ended - 10).await.expect("mark"),
            Some(ended - 10)
        );
        assert!(get_by_id(&db.conn, id).await.expect("row").unread());
        // Late, repeated, or behind: no write.
        assert_eq!(mark_read(&db.conn, id, ended - 20).await.expect("mark"), None);
        assert_eq!(mark_read(&db.conn, id, ended - 10).await.expect("mark"), None);
        assert_eq!(read_state(&db.conn, id).await.1, Some(ended - 10));

        // From the future: clamped to the turn on record.
        assert_eq!(
            mark_read(&db.conn, id, ended + 1_000_000).await.expect("mark"),
            Some(ended)
        );
        assert!(!get_by_id(&db.conn, id).await.expect("row").unread());
        assert_eq!(mark_read(&db.conn, id, ended).await.expect("mark"), None);

        // The next turn is unread again, whatever was sent before.
        update_status(&db.conn, id, InProgress).await.expect("again");
        update_status(&db.conn, id, PendingReview).await.expect("end");
        assert!(get_by_id(&db.conn, id).await.expect("row").unread());

        // No such row.
        assert_eq!(mark_read(&db.conn, 9_999, 1).await.expect("mark"), None);
    }

    #[tokio::test]
    async fn unseen_finished_turns_are_counted_past_the_listed_ones() {
        use conversation::ConversationStatus::*;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-unread-count").await;
        let mut ids = Vec::new();
        for status in [PendingReview, Cancelled, PendingReview, Cancelled, PendingReview] {
            let id = create(&db.conn, folder, AgentType::Codex, None, None)
                .await
                .expect("create")
                .id;
            update_status(&db.conn, id, status).await.expect("end");
            ids.push(id);
        }
        // Seen: neither listed nor counted.
        let last = read_state(&db.conn, ids[4]).await.0.expect("stamped");
        mark_read(&db.conn, ids[4], last).await.expect("mark");

        let listed = list_unread_finished(&db.conn, 0, 2).await.expect("list");
        assert_eq!(
            listed.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![ids[3], ids[2]]
        );
        assert_eq!(
            count_unread_finished(&db.conn, 0).await.expect("count"),
            UnreadFinishedCounts {
                cancelled: 2,
                done: 2,
            }
        );
        // Ended before the window: neither.
        assert_eq!(
            count_unread_finished(&db.conn, last + 1)
                .await
                .expect("count"),
            UnreadFinishedCounts::default()
        );
    }
}
