//! The move rows (`conversation_instance_move`) and the commit transaction
//! (§5B steps 1 and 5).

use std::collections::HashSet;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use codeg_history::segments::{boundary_of, Boundary, SegmentStore};
use codeg_protocol::agent::{
    AgentInstanceId, Carried, MoveMethod, MoveReason, OutReason, PickReason,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, Set,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::files::PlannedFile;
use super::MoveOpts;
use crate::db::begin_write;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::entities::{chat_channel_sender_context, conversation, personal_agent_segment};
use crate::db::error::DbError;
use crate::db::service::conversation_service::holds_session_on;
use crate::db::service::conversation_source_service;

pub(super) type MoveRow = conversation_instance_move::Model;

/// A unit enum's wire form (`resume_in_group`, `switched`, …).
pub(super) fn wire<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => String::new(),
    }
}

/// A unit enum from its wire form.
pub(super) fn from_wire<T: DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

/// How a conversation row stores an instance: `None` for the default one.
pub(super) fn instance_column(instance: &AgentInstanceId) -> Option<String> {
    (!instance.is_default()).then(|| instance.to_string())
}

/// The row's method.
pub(super) fn method_of(row: &MoveRow) -> Option<MoveMethod> {
    from_wire(&row.method)
}

/// Why the row's conversation moved.
pub(super) fn reason_of(row: &MoveRow) -> Option<MoveReason> {
    from_wire(&row.reason)
}

/// Why the conversation is on the source the row took it to; `None`: for the
/// reason it was on it before.
fn picked_by(row: &MoveRow) -> Option<PickReason> {
    let from = row.from_instance.parse().ok()?;
    match reason_of(row)? {
        MoveReason::Manual | MoveReason::Answered => Some(PickReason::ByHand),
        MoveReason::Switched => {
            let because = row.failure_code.as_deref().and_then(from_wire);
            Some(PickReason::Switched {
                from,
                because: because.unwrap_or(OutReason::Other),
            })
        }
        MoveReason::WentBack => Some(PickReason::WentBack { from }),
        MoveReason::SourceChanged | MoveReason::HistoryRefused | MoveReason::Reopened => None,
    }
}

/// How much of the conversation goes along with `method`.
pub(crate) fn carried_by(method: MoveMethod) -> Carried {
    match method {
        MoveMethod::ResumeInGroup | MoveMethod::Transplant => Carried::Native,
        MoveMethod::FreshWithHistory => Carried::Full,
        MoveMethod::FreshWithHandoff => Carried::Recent,
        MoveMethod::ResumeWithHandoff => Carried::SinceThen,
    }
}

/// The row's method when it opens a segment: it may wait for the next send.
pub(super) fn fresh_method_of(row: &MoveRow) -> Option<MoveMethod> {
    method_of(row).filter(|method| method.opens_segment())
}

/// The files a row planned (an unreadable column reads as none: nothing of
/// it may be deleted).
pub(super) fn planned_of(row: &MoveRow) -> Vec<PlannedFile> {
    serde_json::from_str(&row.planned_files).unwrap_or_default()
}

/// What a new pending row holds.
pub(super) struct NewMove<'a> {
    pub conversation_id: i32,
    pub from: &'a AgentInstanceId,
    pub to: &'a AgentInstanceId,
    pub from_external_id: Option<String>,
    /// `None` when the launch locates no store.
    pub from_store: Option<&'a SegmentStore>,
    pub to_store: Option<&'a SegmentStore>,
    pub method: MoveMethod,
    pub opts: &'a MoveOpts,
    pub anchor_item: Option<String>,
}

/// Step 1: the `pending` row, with every column, at the conversation's next
/// `seq`.
pub(super) async fn insert_pending(
    conn: &DatabaseConnection,
    new: NewMove<'_>,
) -> Result<MoveRow, DbError> {
    let txn = begin_write(conn).await?;
    let last = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(new.conversation_id))
        .order_by_desc(conversation_instance_move::Column::Seq)
        .one(&txn)
        .await?;
    let seq = last.map_or(1, |row| row.seq + 1);
    let failure = new.opts.failure.as_ref();
    let resets_at: Option<DateTime<Utc>> = failure.and_then(|failure| failure.reset_at);
    let row = conversation_instance_move::ActiveModel {
        conversation_id: Set(new.conversation_id),
        seq: Set(seq),
        from_instance: Set(new.from.to_string()),
        to_instance: Set(new.to.to_string()),
        from_external_id: Set(new.from_external_id),
        to_external_id: Set(None),
        from_store: Set(new.from_store.map(SegmentStore::to_json)),
        to_store: Set(new.to_store.map(SegmentStore::to_json)),
        method: Set(wire(&new.method)),
        reason: Set(wire(&new.opts.reason)),
        actor: Set(wire(&new.opts.actor)),
        status: Set(MoveStatus::Pending),
        planned_files: Set("[]".to_owned()),
        anchor_item: Set(new.anchor_item),
        failure_code: Set(new.opts.because.as_ref().map(wire)),
        window_id: Set(failure
            .and_then(|failure| failure.limit.as_ref())
            .and_then(|limit| limit.window_id.clone())),
        resets_at: Set(resets_at),
        from_model: Set(new.opts.from_model.clone()),
        to_model: Set(new.opts.other_model.clone()),
        carried: Set(Some(wire(&carried_by(new.method)))),
        created_at: Set(Utc::now()),
        committed_at: Set(None),
        rolled_back_at: Set(None),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row)
}

async fn find(conn: &impl ConnectionTrait, id: i32) -> Result<MoveRow, DbError> {
    conversation_instance_move::Entity::find_by_id(id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("move {id}")))
}

/// Whether a conversation on `instance` holds the native session
/// `external_id`, a deleted one included (the unique index counts it too).
pub(super) async fn session_held_on(
    conn: &DatabaseConnection,
    external_id: &str,
    instance: &AgentInstanceId,
) -> Result<bool, DbError> {
    let held = conversation::Entity::find()
        .filter(holds_session_on(
            external_id,
            &instance.kind().as_wire(),
            instance_column(instance).as_deref(),
        ))
        .one(conn)
        .await?;
    Ok(held.is_some())
}

/// Keep what the move plans or has published, before each step that
/// changes the disk.
pub(super) async fn set_planned_files(
    conn: &DatabaseConnection,
    id: i32,
    planned: &[PlannedFile],
) -> Result<(), DbError> {
    let json = serde_json::to_string(planned).unwrap_or_else(|_| "[]".to_owned());
    let mut row = find(conn, id).await?.into_active_model();
    row.planned_files = Set(json);
    row.update(conn).await?;
    Ok(())
}

/// A row's method once a plan turned into another (a transplant whose
/// destination differs starts fresh).
pub(super) async fn set_method(
    conn: &DatabaseConnection,
    id: i32,
    method: MoveMethod,
) -> Result<(), DbError> {
    let mut row = find(conn, id).await?.into_active_model();
    row.method = Set(wire(&method));
    row.update(conn).await?;
    Ok(())
}

/// A fresh session's id once known.
pub(super) async fn set_to_external_id(
    conn: &DatabaseConnection,
    id: i32,
    external_id: &str,
) -> Result<(), DbError> {
    let mut row = find(conn, id).await?.into_active_model();
    row.to_external_id = Set(Some(external_id.to_owned()));
    row.update(conn).await?;
    Ok(())
}

/// The row is rolled back (its files already undone).
pub(super) async fn mark_rolled_back(
    conn: &DatabaseConnection,
    id: i32,
    failure_code: Option<&str>,
) -> Result<(), DbError> {
    let mut row = find(conn, id).await?.into_active_model();
    row.status = Set(MoveStatus::RolledBack);
    row.rolled_back_at = Set(Some(Utc::now()));
    if let Some(code) = failure_code {
        row.failure_code = Set(Some(code.to_owned()));
    }
    row.update(conn).await?;
    Ok(())
}

/// Step 5, one transaction: the conversation's instance and external id, why
/// it is on that instance, the row, and the rows that carry the conversation's
/// instance (its personal-agent segment, the chat senders currently on it).
/// Work tasks and automation runs name the conversation, not an instance. A
/// pick for the next message that it is on now is used.
pub(super) async fn commit(
    conn: &DatabaseConnection,
    row_id: i32,
    to: &AgentInstanceId,
    external_id: Option<&str>,
    method: MoveMethod,
) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    let row = find(&txn, row_id).await?;
    if row.status != MoveStatus::Pending {
        return Err(DbError::Conflict(format!("move {row_id} is no longer pending")));
    }
    let conversation_id = row.conversation_id;
    let picked = picked_by(&row);
    let column = instance_column(to);
    let now = Utc::now();

    let mut conv = conversation::Entity::find_by_id(conversation_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("conversation {conversation_id}")))?
        .into_active_model();
    conv.agent_instance = Set(column.clone());
    if let Some(external_id) = external_id {
        conv.external_id = Set(Some(external_id.to_owned()));
    }
    conv.updated_at = Set(now);
    conv.update(&txn).await?;

    let mut active = row.into_active_model();
    active.status = Set(MoveStatus::Committed);
    active.committed_at = Set(Some(now));
    active.method = Set(wire(&method));
    active.carried = Set(Some(wire(&carried_by(method))));
    if let Some(external_id) = external_id {
        active.to_external_id = Set(Some(external_id.to_owned()));
    }
    active.update(&txn).await?;

    if picked.is_some() {
        conversation_source_service::set_reason(&txn, conversation_id, picked.as_ref()).await?;
    }
    let next = conversation_source_service::get(&txn, conversation_id)
        .await?
        .as_ref()
        .and_then(conversation_source_service::next_of);
    if next.is_some_and(|next| next.instance == *to) {
        conversation_source_service::set_next(&txn, conversation_id, None).await?;
    }
    // What its last turn ran on says nothing of where it is now.
    conversation_source_service::set_last_route(&txn, conversation_id, None).await?;

    let mut segments = personal_agent_segment::Entity::update_many()
        .col_expr(
            personal_agent_segment::Column::AgentInstance,
            Expr::value(column.clone()),
        )
        .filter(personal_agent_segment::Column::ConversationId.eq(conversation_id))
        .filter(personal_agent_segment::Column::EndedAt.is_null());
    if let Some(external_id) = external_id {
        segments = segments.col_expr(
            personal_agent_segment::Column::AgentSessionId,
            Expr::value(Some(external_id.to_owned())),
        );
    }
    segments.exec(&txn).await?;

    chat_channel_sender_context::Entity::update_many()
        .col_expr(
            chat_channel_sender_context::Column::CurrentAgentInstance,
            Expr::value(column),
        )
        .filter(chat_channel_sender_context::Column::CurrentConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;

    txn.commit().await?;
    Ok(())
}

/// Every `pending` row, oldest first.
pub(super) async fn pending_rows(conn: &DatabaseConnection) -> Result<Vec<MoveRow>, DbError> {
    Ok(conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::Status.eq(MoveStatus::Pending))
        .order_by_asc(conversation_instance_move::Column::Id)
        .all(conn)
        .await?)
}

/// The conversation's `pending` row (a fresh session waiting for the next
/// send), when there is one.
pub(super) async fn pending_for(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<MoveRow>, DbError> {
    Ok(conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .filter(conversation_instance_move::Column::Status.eq(MoveStatus::Pending))
        .order_by_desc(conversation_instance_move::Column::Seq)
        .one(conn)
        .await?)
}

/// The conversation's last committed move.
pub(super) async fn last_committed(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<MoveRow>, DbError> {
    Ok(conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .filter(conversation_instance_move::Column::Status.eq(MoveStatus::Committed))
        .order_by_desc(conversation_instance_move::Column::Seq)
        .one(conn)
        .await?)
}

/// The model the conversation was on when it last left `instance`, as that
/// calls it; `None` when it never did, or nobody knows.
pub(crate) async fn last_left(
    conn: &DatabaseConnection,
    conversation_id: i32,
    instance: &AgentInstanceId,
) -> Result<Option<String>, DbError> {
    let left = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .filter(conversation_instance_move::Column::Status.eq(MoveStatus::Committed))
        .filter(conversation_instance_move::Column::FromInstance.eq(instance.to_string()))
        .filter(conversation_instance_move::Column::ToInstance.ne(instance.to_string()))
        .order_by_desc(conversation_instance_move::Column::Seq)
        .one(conn)
        .await?;
    Ok(left.and_then(|row| row.from_model))
}

/// Every file the conversation's moves planned, whatever became of them.
pub(super) async fn planned_in(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<PlannedFile>, DbError> {
    let rows = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .all(conn)
        .await?;
    Ok(rows.iter().flat_map(planned_of).collect())
}

/// The conversation's last move when that is `status`, as the
/// `segment_boundary` history gives it once it is committed; none for one that
/// only opened the session again.
pub(crate) async fn last_boundary(
    conn: &DatabaseConnection,
    conversation_id: i32,
    status: MoveStatus,
) -> Result<Option<Boundary>, DbError> {
    let last = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .order_by_desc(conversation_instance_move::Column::Seq)
        .one(conn)
        .await?;
    Ok(last
        .filter(|row| row.status == status && reason_of(row) != Some(MoveReason::Reopened))
        .and_then(|row| boundary_of(&row, &mut false)))
}

/// Every destination the other committed or pending rows name, as written:
/// never deleted by a rollback (`files::Referenced` compares them by what
/// they resolve to).
pub(super) async fn referenced_paths(
    conn: &DatabaseConnection,
    except: i32,
) -> Result<HashSet<PathBuf>, DbError> {
    let rows = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::Id.ne(except))
        .filter(
            conversation_instance_move::Column::Status
                .is_in([MoveStatus::Pending, MoveStatus::Committed]),
        )
        .all(conn)
        .await?;
    Ok(rows
        .iter()
        .flat_map(planned_of)
        .map(|file| file.path)
        .collect())
}

/// The conversation's row.
pub(super) async fn conversation_row(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<conversation::Model, DbError> {
    conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("conversation {conversation_id}")))
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::MoveActor;

    use super::*;

    #[test]
    fn wire_forms_round_trip() {
        assert_eq!(wire(&MoveMethod::FreshWithHandoff), "fresh_with_handoff");
        assert_eq!(wire(&MoveReason::Switched), "switched");
        assert_eq!(
            from_wire::<MoveReason>("usage_limit_auto"),
            Some(MoveReason::Switched)
        );
        assert_eq!(wire(&MoveActor::Unattended), "unattended");
        assert_eq!(
            from_wire::<MoveMethod>("transplant"),
            Some(MoveMethod::Transplant)
        );
        assert_eq!(from_wire::<MoveMethod>("teleport"), None);
    }

    #[test]
    fn a_default_instance_is_stored_as_none() {
        use crate::models::agent::AgentType;
        assert_eq!(
            instance_column(&AgentInstanceId::default_for(AgentType::Codex)),
            None
        );
        let work = AgentInstanceId::new(AgentType::Codex, "work").unwrap();
        assert_eq!(instance_column(&work), Some(work.to_string()));
    }
}
