//! Durable turn results and automatic session-message delivery share one transaction.
use chrono::Utc;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};

use super::session_message_service as queue;
use crate::db::entities::{conversation, conversation_turn, delegation_delivery, session_message};

#[derive(Debug, Clone)]
pub struct DeliveryPolicy {
    pub parent_conversation_id: i32,
    pub notify_mode: String,
    pub follow: bool,
}

#[derive(Debug, Clone)]
pub struct MessageProvenance {
    pub result_turn_id: Option<String>,
    pub cause_message_id: Option<String>,
    pub root_id: String,
    pub source_conversation_id: i32,
    pub hop: i32,
}

/// What a delivered result row was produced by. The kind rides the row's
/// `mode`: delegation results take part in batched dispatch, directed replies
/// answer one specific message and always ship alone.
#[derive(Clone, Copy)]
enum ResultDeliveryKind {
    Delegation,
    DirectedReply,
}

impl ResultDeliveryKind {
    fn mode(self) -> &'static str {
        match self {
            Self::Delegation => queue::DELEGATION_RESULT_MODE,
            Self::DirectedReply => "queue",
        }
    }
}

/// Called under the connection's prompt admission lock, before sending to the CLI.
pub async fn begin(
    db: &DatabaseConnection,
    conversation_id: i32,
    input_message_id: Option<&str>,
    policy: Option<&DeliveryPolicy>,
) -> Result<String, DbErr> {
    let inputs = match input_message_id {
        Some(id) => TurnInputs::Claimed(id),
        None => TurnInputs::None,
    };
    begin_with_state(db, conversation_id, inputs, policy, "in_flight")
        .await
        .map(|turn_id| turn_id.expect("the claimed-input path always opens a turn"))
}

pub async fn admit(
    db: &DatabaseConnection,
    conversation_id: i32,
    input_message_id: Option<&str>,
    policy: Option<&DeliveryPolicy>,
) -> Result<String, DbErr> {
    let inputs = match input_message_id {
        Some(id) => TurnInputs::Claimed(id),
        None => TurnInputs::None,
    };
    begin_with_state(db, conversation_id, inputs, policy, "admitted")
        .await
        .map(|turn_id| turn_id.expect("the claimed-input path always opens a turn"))
}

/// Open one turn for a batch of already-queued rows: validate the snapshot and
/// bind every row to the new turn under one write transaction, so the prompt
/// never reaches the CLI before its inputs are settled. `Ok(None)` means the
/// snapshot tore (a row changed or vanished); nothing was created.
pub async fn admit_queued(
    db: &DatabaseConnection,
    conversation_id: i32,
    rows: &[session_message::Model],
) -> Result<Option<String>, DbErr> {
    if rows.is_empty() {
        return Err(DbErr::Custom(
            "a batched turn needs at least one row".into(),
        ));
    }
    begin_with_state(
        db,
        conversation_id,
        TurnInputs::Queued(rows),
        None,
        "admitted",
    )
    .await
}

/// A turn opened against claimed inputs, queued rows, or nothing.
enum TurnInputs<'a> {
    None,
    Claimed(&'a str),
    Queued(&'a [session_message::Model]),
}

async fn begin_with_state(
    db: &DatabaseConnection,
    conversation_id: i32,
    inputs: TurnInputs<'_>,
    policy: Option<&DeliveryPolicy>,
    state: &str,
) -> Result<Option<String>, DbErr> {
    let txn = queue::begin_write(db).await?;
    let turn_id = uuid::Uuid::new_v4().to_string();
    let input = match inputs {
        TurnInputs::Claimed(id) => {
            session_message::Entity::find()
                .filter(session_message::Column::MessageId.eq(id))
                .filter(session_message::Column::ConversationId.eq(conversation_id))
                .filter(session_message::Column::Status.eq("in_flight"))
                .one(&txn)
                .await?
        }
        TurnInputs::Queued(_) | TurnInputs::None => None,
    };
    let mut batch_head: Option<&session_message::Model> = None;
    if let TurnInputs::Queued(rows) = inputs {
        let mut ids = std::collections::HashSet::new();
        if !queue::is_live(&txn, conversation_id).await? {
            txn.rollback().await?;
            return Ok(None);
        }
        for row in rows {
            if !ids.insert(row.id) {
                return Err(DbErr::Custom("duplicate row in one batch".into()));
            }
            if row.conversation_id != conversation_id
                || !queue::is_live(&txn, row.sender_conversation_id).await?
            {
                txn.rollback().await?;
                return Ok(None);
            }
            let bound = queue::claim_in_tx(&txn, row, Some(&turn_id)).await?;
            if !bound {
                txn.rollback().await?;
                return Ok(None);
            }
            if batch_head.map_or(true, |head| (row.hop, row.id) > (head.hop, head.id)) {
                batch_head = Some(row);
            }
        }
    }
    let parent_turn = if let Some(policy) = policy {
        active(&txn, policy.parent_conversation_id).await?
    } else {
        None
    };
    let root_id = input
        .as_ref()
        .and_then(|row| row.root_id.clone())
        .or_else(|| batch_head.and_then(|row| row.root_id.clone()))
        .or_else(|| parent_turn.as_ref().map(|turn| turn.root_id.clone()))
        .unwrap_or_else(|| turn_id.clone());
    let source = input
        .as_ref()
        .and_then(|row| row.source_conversation_id)
        .or_else(|| batch_head.and_then(|row| row.source_conversation_id))
        .or_else(|| parent_turn.as_ref().map(|turn| turn.source_conversation_id))
        .unwrap_or(conversation_id);
    let hop = input
        .as_ref()
        .map(|row| row.hop)
        .or_else(|| batch_head.map(|row| row.hop))
        .or_else(|| parent_turn.as_ref().map(|turn| turn.hop))
        .unwrap_or(0);
    let cause = input
        .as_ref()
        .map(|row| row.message_id.clone())
        .or_else(|| batch_head.map(|row| row.message_id.clone()));
    conversation_turn::ActiveModel {
        turn_id: Set(turn_id.clone()),
        conversation_id: Set(conversation_id),
        state: Set(state.into()),
        result_text: Set(None),
        stop_reason: Set(None),
        cause_message_id: Set(cause),
        root_id: Set(root_id),
        source_conversation_id: Set(source),
        hop: Set(hop),
        created_at: Set(Utc::now()),
        completed_at: Set(None),
    }
    .insert(&txn)
    .await?;
    if let Some(input) = input {
        bind_in_tx(&txn, input.id, &turn_id).await?;
    }
    if let Some(policy) = policy {
        if !matches!(policy.notify_mode.as_str(), "poll" | "deliver") {
            return Err(DbErr::Custom("notify_mode must be poll or deliver".into()));
        }
        delegation_delivery::ActiveModel {
            child_conversation_id: Set(conversation_id),
            parent_conversation_id: Set(policy.parent_conversation_id),
            first_turn_id: Set(turn_id.clone()),
            notify_mode: Set(policy.notify_mode.clone()),
            follow: Set(policy.follow),
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(Some(turn_id))
}

/// Read the delegation's original, durable turn result after broker cache loss.
pub async fn delegation_result(
    db: &DatabaseConnection,
    child_conversation_id: i32,
) -> Result<Option<conversation_turn::Model>, DbErr> {
    let Some(policy) = delegation_delivery::Entity::find_by_id(child_conversation_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    conversation_turn::Entity::find_by_id(policy.first_turn_id)
        .one(db)
        .await
}

/// Transition at the connection's actual prompt boundary, before CLI delivery.
pub async fn activate(db: &DatabaseConnection, turn_id: &str) -> Result<(), DbErr> {
    activate_in_tx(db, turn_id).await
}

pub async fn activate_queued(
    db: &DatabaseConnection,
    turn_id: &str,
    conversation_id: i32,
) -> Result<(), DbErr> {
    let txn = queue::begin_write(db).await?;
    activate_in_tx(&txn, turn_id).await?;
    conversation::Entity::update_many()
        .col_expr(
            conversation::Column::Status,
            Expr::value(conversation::ConversationStatus::InProgress),
        )
        .col_expr(conversation::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(conversation::Column::Id.eq(conversation_id))
        .exec(&txn)
        .await?;
    txn.commit().await
}

async fn activate_in_tx<C: ConnectionTrait>(db: &C, turn_id: &str) -> Result<(), DbErr> {
    let updated = conversation_turn::Entity::update_many()
        .col_expr(conversation_turn::Column::State, Expr::value("in_flight"))
        .filter(conversation_turn::Column::TurnId.eq(turn_id))
        .filter(conversation_turn::Column::State.is_in(["admitted", "in_flight"]))
        .exec(db)
        .await?;
    if updated.rows_affected != 1 {
        return Err(DbErr::Custom("admitted turn is unavailable".into()));
    }
    Ok(())
}

/// Release a batch whose prompt never reached the connection loop: put every
/// row bound to this still-`admitted` turn back to `queued`, clear its binding,
/// and retire the empty turn. One transaction, so a torn release cannot leave
/// rows pointing at an interrupted turn.
pub async fn release_admitted_delivery(
    db: &DatabaseConnection,
    turn_id: &str,
    reason: &str,
) -> Result<(), DbErr> {
    let txn = queue::begin_write(db).await?;
    if let Some(turn) = conversation_turn::Entity::find_by_id(turn_id)
        .one(&txn)
        .await?
    {
        if delegation_delivery::Entity::find_by_id(turn.conversation_id)
            .one(&txn)
            .await?
            .is_some_and(|policy| policy.first_turn_id == turn_id)
        {
            return txn.rollback().await;
        }
    }
    release_admitted_in_tx(&txn, turn_id, reason, None).await?;
    txn.commit().await
}

async fn release_admitted_in_tx<C: ConnectionTrait>(
    txn: &C,
    turn_id: &str,
    reason: &str,
    observed_ids: Option<&[i32]>,
) -> Result<(), DbErr> {
    let turned = conversation_turn::Entity::update_many()
        .col_expr(conversation_turn::Column::State, Expr::value("interrupted"))
        .col_expr(conversation_turn::Column::StopReason, Expr::value(reason))
        .filter(conversation_turn::Column::TurnId.eq(turn_id))
        .filter(conversation_turn::Column::State.eq("admitted"))
        .exec(txn)
        .await?;
    if turned.rows_affected != 1 {
        return Ok(());
    }
    let mut release = session_message::Entity::update_many()
        .col_expr(session_message::Column::Status, Expr::value("queued"))
        .col_expr(
            session_message::Column::RecipientTurnId,
            Expr::value(None::<String>),
        )
        .col_expr(session_message::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(session_message::Column::RecipientTurnId.eq(turn_id))
        .filter(session_message::Column::Status.eq("in_flight"));
    if let Some(ids) = observed_ids {
        release = release.filter(session_message::Column::Id.is_in(ids.iter().copied()));
    }
    release.exec(txn).await?;
    Ok(())
}

pub async fn active<C: ConnectionTrait>(
    db: &C,
    conversation_id: i32,
) -> Result<Option<conversation_turn::Model>, DbErr> {
    conversation_turn::Entity::find()
        .filter(conversation_turn::Column::ConversationId.eq(conversation_id))
        .filter(conversation_turn::Column::State.eq("in_flight"))
        .order_by_desc(conversation_turn::Column::CreatedAt)
        .one(db)
        .await
}

async fn bind_in_tx<C: ConnectionTrait>(
    db: &C,
    message_id: i32,
    turn_id: &str,
) -> Result<(), DbErr> {
    session_message::Entity::update_many()
        .col_expr(
            session_message::Column::RecipientTurnId,
            Expr::value(turn_id),
        )
        .filter(session_message::Column::Id.eq(message_id))
        .filter(session_message::Column::Status.eq("in_flight"))
        .exec(db)
        .await?;
    Ok(())
}

/// Bind an accepted steer at the connection-loop boundary, before the CLI can
/// react. Keep its previous causal context so a rejected steer can restore it.
pub async fn bind(
    db: &DatabaseConnection,
    message_id: i32,
    turn_id: &str,
) -> Result<conversation_turn::Model, DbErr> {
    let txn = db.begin().await?;
    let turn = conversation_turn::Entity::find_by_id(turn_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::Custom("recipient turn is unavailable".into()))?;
    let input = session_message::Entity::find_by_id(message_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::Custom("session message is unavailable".into()))?;
    if turn.state != "in_flight"
        || input.status != "in_flight"
        || input.conversation_id != turn.conversation_id
    {
        return Err(DbErr::Custom(
            "recipient turn changed before message admission".into(),
        ));
    }
    bind_in_tx(&txn, message_id, turn_id).await?;
    // Several messages may steer one turn. Never lower its causal hop, which
    // would let an unrelated lower-hop input reset an existing delivery loop.
    if input.hop >= turn.hop {
        conversation_turn::Entity::update_many()
            .col_expr(
                conversation_turn::Column::CauseMessageId,
                Expr::value(input.message_id),
            )
            .col_expr(
                conversation_turn::Column::RootId,
                Expr::value(input.root_id.unwrap_or_else(|| turn.root_id.clone())),
            )
            .col_expr(
                conversation_turn::Column::SourceConversationId,
                Expr::value(
                    input
                        .source_conversation_id
                        .unwrap_or(input.sender_conversation_id),
                ),
            )
            .col_expr(conversation_turn::Column::Hop, Expr::value(input.hop))
            .filter(conversation_turn::Column::TurnId.eq(turn_id))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(turn)
}

pub async fn unbind(
    db: &DatabaseConnection,
    message_id: i32,
    previous: &conversation_turn::Model,
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    session_message::Entity::update_many()
        .col_expr(
            session_message::Column::RecipientTurnId,
            Expr::value(None::<String>),
        )
        .filter(session_message::Column::Id.eq(message_id))
        .filter(session_message::Column::Status.eq("in_flight"))
        .exec(&txn)
        .await?;
    conversation_turn::Entity::update_many()
        .col_expr(
            conversation_turn::Column::CauseMessageId,
            Expr::value(previous.cause_message_id.clone()),
        )
        .col_expr(
            conversation_turn::Column::RootId,
            Expr::value(previous.root_id.clone()),
        )
        .col_expr(
            conversation_turn::Column::SourceConversationId,
            Expr::value(previous.source_conversation_id),
        )
        .col_expr(conversation_turn::Column::Hop, Expr::value(previous.hop))
        .filter(conversation_turn::Column::TurnId.eq(previous.turn_id.clone()))
        .filter(conversation_turn::Column::State.eq("in_flight"))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

/// CAS the immutable result, settle its bound input messages and enqueue replies
/// atomically. Retries use the committed result, never a caller's newer text.
pub async fn complete(
    db: &DatabaseConnection,
    turn_id: &str,
    stop_reason: &str,
    text: &str,
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    conversation_turn::Entity::update_many()
        .col_expr(conversation_turn::Column::State, Expr::value("completed"))
        .col_expr(conversation_turn::Column::ResultText, Expr::value(text))
        .col_expr(
            conversation_turn::Column::StopReason,
            Expr::value(stop_reason),
        )
        .col_expr(
            conversation_turn::Column::CompletedAt,
            Expr::value(Utc::now()),
        )
        .filter(conversation_turn::Column::TurnId.eq(turn_id))
        .filter(conversation_turn::Column::State.is_in(["admitted", "in_flight"]))
        .exec(&txn)
        .await?;
    let turn = conversation_turn::Entity::find_by_id(turn_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::Custom(format!("turn {turn_id} not found")))?;
    if turn.state != "completed" {
        txn.commit().await?;
        return Ok(());
    }
    let inputs = session_message::Entity::find()
        .filter(session_message::Column::RecipientTurnId.eq(turn_id))
        .filter(session_message::Column::Status.is_in([
            "in_flight",
            "interrupted",
            "completed",
            "failed",
        ]))
        .order_by_asc(session_message::Column::Id)
        .all(&txn)
        .await?;
    for input in inputs {
        let success = turn.stop_reason.as_deref() == Some("end_turn");
        session_message::Entity::update_many()
            .col_expr(
                session_message::Column::Status,
                Expr::value(if success { "completed" } else { "failed" }),
            )
            .col_expr(
                session_message::Column::Error,
                Expr::value(if success {
                    None
                } else {
                    turn.stop_reason.clone()
                }),
            )
            .col_expr(session_message::Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(session_message::Column::Id.eq(input.id))
            .exec(&txn)
            .await?;
        if success && input.reply_back {
            deliver_in_tx(
                &txn,
                &turn,
                input.sender_conversation_id,
                Some(input.message_id),
                ResultDeliveryKind::DirectedReply,
            )
            .await?;
        }
    }
    if let Some(policy) = delegation_delivery::Entity::find_by_id(turn.conversation_id)
        .one(&txn)
        .await?
    {
        if (policy.notify_mode == "deliver" && policy.first_turn_id == turn.turn_id)
            || (policy.follow && policy.first_turn_id != turn.turn_id)
        {
            deliver_in_tx(
                &txn,
                &turn,
                policy.parent_conversation_id,
                None,
                ResultDeliveryKind::Delegation,
            )
            .await?;
        }
    }
    txn.commit().await?;
    Ok(())
}

async fn deliver_in_tx<C: ConnectionTrait>(
    db: &C,
    turn: &conversation_turn::Model,
    recipient: i32,
    cause: Option<String>,
    kind: ResultDeliveryKind,
) -> Result<(), DbErr> {
    let exists = session_message::Entity::find()
        .filter(session_message::Column::ResultTurnId.eq(turn.turn_id.clone()))
        .filter(session_message::Column::ConversationId.eq(recipient))
        .one(db)
        .await?
        .is_some();
    if exists {
        return Ok(());
    }
    for id in [turn.conversation_id, recipient] {
        if conversation::Entity::find_by_id(id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(db)
            .await?
            .is_none()
        {
            return Ok(());
        }
    }
    let reply_header = match (kind, &cause) {
        (ResultDeliveryKind::DirectedReply, Some(message_id)) => format!(
            "[Automatic reply from session {}; replying to {message_id}]\n\n",
            turn.conversation_id
        ),
        _ => String::new(),
    };
    let provenance = MessageProvenance {
        result_turn_id: Some(turn.turn_id.clone()),
        cause_message_id: cause.or_else(|| turn.cause_message_id.clone()),
        root_id: turn.root_id.clone(),
        source_conversation_id: turn.source_conversation_id,
        hop: turn.hop + 1,
    };
    queue::insert_in_tx(
        db,
        turn.conversation_id,
        recipient,
        format!(
            "{reply_header}[Result from conversation {}; turn {}; stop_reason {}]\n\n{}",
            turn.conversation_id,
            turn.turn_id,
            turn.stop_reason.as_deref().unwrap_or("unknown"),
            turn.result_text.as_deref().unwrap_or_default()
        ),
        kind.mode().into(),
        false,
        Some(&provenance),
    )
    .await?;
    Ok(())
}

/// Only committed results can be reconciled. An in-flight CLI delivery has an
/// unknowable acceptance boundary after process loss and must not be replayed.
#[derive(Clone)]
pub struct RecoverySnapshot {
    turns: Vec<String>,
    messages: Vec<(i32, chrono::DateTime<Utc>)>,
}

pub async fn capture_recovery(
    db: &DatabaseConnection,
    before: chrono::DateTime<Utc>,
) -> Result<RecoverySnapshot, DbErr> {
    let txn = db.begin().await?;
    let turns = conversation_turn::Entity::find()
        .filter(conversation_turn::Column::State.is_in(["admitted", "in_flight"]))
        .filter(conversation_turn::Column::CreatedAt.lte(before))
        .all(&txn)
        .await?
        .into_iter()
        .map(|turn| turn.turn_id)
        .collect();
    let messages = session_message::Entity::find()
        .filter(session_message::Column::Status.is_in(["dispatching", "in_flight", "received"]))
        .filter(session_message::Column::UpdatedAt.lte(before))
        .all(&txn)
        .await?
        .into_iter()
        .map(|message| (message.id, message.updated_at))
        .collect();
    txn.commit().await?;
    Ok(RecoverySnapshot { turns, messages })
}

pub async fn recover(db: &DatabaseConnection) -> Result<(), DbErr> {
    let snapshot = capture_recovery(db, Utc::now()).await?;
    recover_captured(db, snapshot).await
}

pub async fn recover_captured(
    db: &DatabaseConnection,
    snapshot: RecoverySnapshot,
) -> Result<(), DbErr> {
    let finished = conversation_turn::Entity::find()
        .filter(conversation_turn::Column::State.eq("completed"))
        .all(db)
        .await?;
    for turn in finished {
        complete(db, &turn.turn_id, "end_turn", "").await?;
    }
    let txn = queue::begin_write(db).await?;
    let observed: std::collections::HashMap<_, _> = snapshot.messages.into_iter().collect();
    let rows = if observed.is_empty() {
        Vec::new()
    } else {
        session_message::Entity::find()
            .filter(session_message::Column::Id.is_in(observed.keys().copied()))
            .all(&txn)
            .await?
    };
    // A retry can see the same message ID in a new delivery attempt.
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|row| observed.get(&row.id) == Some(&row.updated_at))
        .collect();
    let turns = if snapshot.turns.is_empty() {
        Vec::new()
    } else {
        conversation_turn::Entity::find()
            .filter(conversation_turn::Column::TurnId.is_in(snapshot.turns))
            .filter(conversation_turn::Column::State.is_in(["admitted", "in_flight"]))
            .all(&txn)
            .await?
    };
    let mut released = std::collections::HashSet::new();
    for turn in turns {
        let ids: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.status == "in_flight"
                    && row.recipient_turn_id.as_deref() == Some(turn.turn_id.as_str())
            })
            .map(|row| row.id)
            .collect();
        // Replaying a first prompt would orphan the durable delegation policy.
        let can_release = turn.state == "admitted"
            && !ids.is_empty()
            && delegation_delivery::Entity::find_by_id(turn.conversation_id)
                .one(&txn)
                .await?
                .is_none_or(|policy| policy.first_turn_id != turn.turn_id);
        if can_release {
            release_admitted_in_tx(
                &txn,
                &turn.turn_id,
                "delivery_not_activated_after_restart",
                Some(&ids),
            )
            .await?;
            released.extend(ids);
        } else {
            conversation_turn::Entity::update_many()
                .col_expr(conversation_turn::Column::State, Expr::value("interrupted"))
                .col_expr(
                    conversation_turn::Column::StopReason,
                    Expr::value("delivery_unconfirmed_after_restart"),
                )
                .filter(conversation_turn::Column::TurnId.eq(turn.turn_id))
                .exec(&txn)
                .await?;
        }
    }
    for row in rows.into_iter().filter(|row| !released.contains(&row.id)) {
        let (status, error) = match row.status.as_str() {
            "dispatching" => ("queued", None),
            "in_flight" | "received" => (
                "interrupted",
                Some("delivery unconfirmed: CLI may have accepted it before Codeg stopped; not automatically replayed"),
            ),
            _ => continue,
        };
        let mut update = session_message::Entity::update_many()
            .col_expr(session_message::Column::Status, Expr::value(status))
            .col_expr(session_message::Column::Error, Expr::value(error))
            .col_expr(session_message::Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(session_message::Column::Id.eq(row.id));
        if status == "queued" {
            update = update.col_expr(
                session_message::Column::RecipientTurnId,
                Expr::value(None::<String>),
            );
        }
        update.exec(&txn).await?;
    }
    txn.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder},
        models::AgentType,
    };

    async fn queue_two(
        db: &DatabaseConnection,
        sender: i32,
        recipient: i32,
    ) -> Vec<session_message::Model> {
        for body in ["first", "second"] {
            queue::enqueue(db, sender, recipient, body.into(), "queue".into(), false)
                .await
                .unwrap();
        }
        queue::queued(db).await.unwrap()
    }

    #[tokio::test]
    async fn queued_admission_rolls_back_when_the_second_claim_loses() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/queued-admission-cas").await;
        let sender = seed_conversation(&db, folder, AgentType::Codex).await;
        let recipient = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let rows = queue_two(&db.conn, sender, recipient).await;
        assert!(queue::claim(&db.conn, &rows[1]).await.unwrap());
        assert_eq!(
            admit_queued(&db.conn, recipient, &rows).await.unwrap(),
            None
        );
        assert_eq!(queue::queued(&db.conn).await.unwrap(), rows[..1]);
        let claimed = session_message::Entity::find_by_id(rows[1].id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.status, "in_flight");
        assert!(claimed.recipient_turn_id.is_none());
        assert!(conversation_turn::Entity::find()
            .all(&db.conn)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn recovery_releases_admitted_inputs_without_touching_a_new_attempt() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/queued-recovery").await;
        let sender = seed_conversation(&db, folder, AgentType::Codex).await;
        let recipient = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let rows = queue_two(&db.conn, sender, recipient).await;
        let first = admit_queued(&db.conn, recipient, &rows)
            .await
            .unwrap()
            .unwrap();
        let old = capture_recovery(&db.conn, Utc::now()).await.unwrap();
        recover_captured(&db.conn, old.clone()).await.unwrap();
        let queued = queue::queued(&db.conn).await.unwrap();
        assert_eq!(queued.len(), 2);
        assert!(queued.iter().all(|row| row.recipient_turn_id.is_none()));
        let second = admit_queued(&db.conn, recipient, &queued)
            .await
            .unwrap()
            .unwrap();
        release_admitted_delivery(&db.conn, &first, "late_release")
            .await
            .unwrap();
        recover_captured(&db.conn, old).await.unwrap();
        let rows = session_message::Entity::find().all(&db.conn).await.unwrap();
        assert!(rows.iter().all(|row| row.status == "in_flight"
            && row.recipient_turn_id.as_deref() == Some(second.as_str())));
        activate_queued(&db.conn, &second, recipient).await.unwrap();
        recover(&db.conn).await.unwrap();
        assert!(session_message::Entity::find()
            .all(&db.conn)
            .await
            .unwrap()
            .iter()
            .all(|row| row.status == "interrupted"));
    }

    #[tokio::test]
    async fn recovery_does_not_release_a_delegations_first_prompt() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/queued-first-prompt").await;
        let parent = seed_conversation(&db, folder, AgentType::Codex).await;
        let child = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let rows = queue_two(&db.conn, parent, child).await;
        assert!(queue::claim(&db.conn, &rows[0]).await.unwrap());
        let turn = admit(
            &db.conn,
            child,
            Some(&rows[0].message_id),
            Some(&DeliveryPolicy {
                parent_conversation_id: parent,
                notify_mode: "deliver".into(),
                follow: true,
            }),
        )
        .await
        .unwrap();
        release_admitted_delivery(&db.conn, &turn, "not_a_queue_admission")
            .await
            .unwrap();
        assert_eq!(
            delegation_result(&db.conn, child)
                .await
                .unwrap()
                .unwrap()
                .state,
            "admitted"
        );
        recover(&db.conn).await.unwrap();
        let recorded = delegation_result(&db.conn, child).await.unwrap().unwrap();
        assert_eq!(recorded.turn_id, turn);
        assert_eq!(recorded.state, "interrupted");
        let input = session_message::Entity::find_by_id(rows[0].id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(input.status, "interrupted");
        assert_eq!(queue::queued(&db.conn).await.unwrap(), rows[1..]);
    }

    #[tokio::test]
    async fn three_deliver_tasks_queue_results_after_parent_turn_ends() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/fanout-delivery").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let parent_turn = begin(&db.conn, parent, None, None).await.unwrap();
        complete(&db.conn, &parent_turn, "end_turn", "waiting")
            .await
            .unwrap();
        for index in 0..3 {
            let child = seed_conversation(&db, folder, AgentType::Codex).await;
            let policy = DeliveryPolicy {
                parent_conversation_id: parent,
                notify_mode: "deliver".into(),
                follow: false,
            };
            let turn = begin(&db.conn, child, None, Some(&policy)).await.unwrap();
            complete(&db.conn, &turn, "end_turn", &format!("result {index}"))
                .await
                .unwrap();
        }
        let messages = queue::queued(&db.conn).await.unwrap();
        assert_eq!(messages.len(), 3);
        assert!(messages
            .iter()
            .all(|message| message.conversation_id == parent));
        recover(&db.conn).await.unwrap();
        assert_eq!(queue::queued(&db.conn).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn reconcile_committed_first_result_repairs_missing_message_once() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/reconcile-delivery").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        let policy = DeliveryPolicy {
            parent_conversation_id: parent,
            notify_mode: "deliver".into(),
            follow: false,
        };
        let turn = begin(&db.conn, child, None, Some(&policy)).await.unwrap();
        complete(&db.conn, &turn, "end_turn", "saved result")
            .await
            .unwrap();
        session_message::Entity::delete_many()
            .exec(&db.conn)
            .await
            .unwrap();
        recover(&db.conn).await.unwrap();
        recover(&db.conn).await.unwrap();
        let messages = queue::queued(&db.conn).await.unwrap();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].message.contains("saved result"));
    }

    #[tokio::test]
    async fn polling_delegations_do_not_queue_automatic_first_results() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/poll-delivery").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        let policy = DeliveryPolicy {
            parent_conversation_id: parent,
            notify_mode: "poll".into(),
            follow: false,
        };
        let turn = begin(&db.conn, child, None, Some(&policy)).await.unwrap();
        complete(&db.conn, &turn, "end_turn", "result")
            .await
            .unwrap();
        assert!(queue::queued(&db.conn).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn follow_continuation_survives_reconnect_and_merges_with_reply_back() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/follow-delivery").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        let policy = DeliveryPolicy {
            parent_conversation_id: parent,
            notify_mode: "deliver".into(),
            follow: true,
        };
        let first = begin(&db.conn, child, None, Some(&policy)).await.unwrap();
        complete(&db.conn, &first, "end_turn", "first")
            .await
            .unwrap();
        let message_id = queue::enqueue(
            &db.conn,
            parent,
            child,
            "continue".into(),
            "queue".into(),
            true,
        )
        .await
        .unwrap();
        let row = session_message::Entity::find()
            .filter(session_message::Column::MessageId.eq(message_id.clone()))
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        queue::claim(&db.conn, &row).await.unwrap();
        // No process/connection identity is part of this continuation's binding.
        let next = begin(&db.conn, child, Some(&message_id), None)
            .await
            .unwrap();
        complete(&db.conn, &next, "end_turn", "second")
            .await
            .unwrap();
        recover(&db.conn).await.unwrap();
        let replies = session_message::Entity::find()
            .filter(session_message::Column::ConversationId.eq(parent))
            .all(&db.conn)
            .await
            .unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(
            replies
                .iter()
                .filter(|row| row.result_turn_id.as_deref() == Some(next.as_str()))
                .count(),
            1
        );
        let original = delegation_result(&db.conn, child).await.unwrap().unwrap();
        assert_eq!(original.result_text.as_deref(), Some("first"));
    }

    #[tokio::test]
    async fn follow_with_poll_starts_after_the_first_turn() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/follow-poll").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        let policy = DeliveryPolicy {
            parent_conversation_id: parent,
            notify_mode: "poll".into(),
            follow: true,
        };
        let first = begin(&db.conn, child, None, Some(&policy)).await.unwrap();
        complete(&db.conn, &first, "end_turn", "first")
            .await
            .unwrap();
        assert!(queue::queued(&db.conn).await.unwrap().is_empty());
        let next = begin(&db.conn, child, None, None).await.unwrap();
        complete(&db.conn, &next, "end_turn", "continued")
            .await
            .unwrap();
        assert_eq!(queue::queued(&db.conn).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn causal_send_loop_allows_eight_hops_and_keeps_ninth_failure_visible() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/hop-loop").await;
        let a = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let b = seed_conversation(&db, folder, AgentType::Codex).await;
        let mut from = a;
        let mut to = b;
        let mut turn = begin(&db.conn, a, None, None).await.unwrap();
        let root = turn.clone();
        for hop in 1..=9 {
            let id = queue::enqueue(
                &db.conn,
                from,
                to,
                "continue loop".into(),
                "queue".into(),
                false,
            )
            .await
            .unwrap();
            complete(&db.conn, &turn, "end_turn", "").await.unwrap();
            let message = session_message::Entity::find()
                .filter(session_message::Column::MessageId.eq(id.clone()))
                .one(&db.conn)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(message.hop, hop);
            assert_eq!(message.root_id.as_deref(), Some(root.as_str()));
            assert_eq!(message.source_conversation_id, Some(a));
            if hop == 9 {
                assert_eq!(message.status, "failed");
                assert_eq!(message.error.as_deref(), Some("hop_limit_exceeded"));
                break;
            }
            assert_eq!(message.status, "queued");
            assert!(queue::claim(&db.conn, &message).await.unwrap());
            turn = begin(&db.conn, to, Some(&id), None).await.unwrap();
            std::mem::swap(&mut from, &mut to);
        }
    }

    #[tokio::test]
    async fn automatic_reply_preserves_source_and_advances_causal_hop() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/reply-hop").await;
        let a = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let b = seed_conversation(&db, folder, AgentType::Codex).await;
        let root = begin(&db.conn, a, None, None).await.unwrap();
        let id = queue::enqueue(&db.conn, a, b, "question".into(), "queue".into(), true)
            .await
            .unwrap();
        let input = queue::queued(&db.conn).await.unwrap().remove(0);
        queue::claim(&db.conn, &input).await.unwrap();
        let turn = begin(&db.conn, b, Some(&id), None).await.unwrap();
        complete(&db.conn, &turn, "end_turn", "answer")
            .await
            .unwrap();
        let reply = queue::queued(&db.conn).await.unwrap().remove(0);
        assert_eq!(reply.hop, 2);
        assert_eq!(reply.root_id.as_deref(), Some(root.as_str()));
        assert_eq!(reply.source_conversation_id, Some(a));
        assert_eq!(reply.cause_message_id.as_deref(), Some(id.as_str()));
    }

    #[tokio::test]
    async fn committed_result_reply_is_atomic_and_restart_is_idempotent() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/delivery").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        let message_id =
            queue::enqueue(&db.conn, parent, child, "task".into(), "queue".into(), true)
                .await
                .unwrap();
        let row = queue::queued(&db.conn).await.unwrap().remove(0);
        queue::claim(&db.conn, &row).await.unwrap();
        let turn = begin(&db.conn, child, Some(&message_id), None)
            .await
            .unwrap();
        complete(&db.conn, &turn, "end_turn", "answer")
            .await
            .unwrap();
        complete(&db.conn, &turn, "end_turn", "wrong replay")
            .await
            .unwrap();
        recover(&db.conn).await.unwrap();
        recover(&db.conn).await.unwrap();
        let replies = queue::queued(&db.conn).await.unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].conversation_id, parent);
        assert!(replies[0].message.contains("answer"));
        assert_eq!(replies[0].result_turn_id.as_deref(), Some(turn.as_str()));
        let saved = conversation_turn::Entity::find_by_id(turn)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.result_text.as_deref(), Some("answer"));
    }

    #[tokio::test]
    async fn result_and_reply_insert_roll_back_together() {
        use sea_orm::{DbBackend, Statement};
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/delivery-rollback").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        let message = queue::enqueue(&db.conn, parent, child, "task".into(), "queue".into(), true)
            .await
            .unwrap();
        let row = queue::queued(&db.conn).await.unwrap().remove(0);
        queue::claim(&db.conn, &row).await.unwrap();
        let turn = begin(&db.conn, child, Some(&message), None).await.unwrap();
        db.conn.execute_raw(Statement::from_string(DbBackend::Sqlite,"CREATE TRIGGER reject_delivery BEFORE INSERT ON session_message BEGIN SELECT RAISE(ABORT, 'test'); END".to_owned())).await.unwrap();
        assert!(complete(&db.conn, &turn, "end_turn", "answer")
            .await
            .is_err());
        let saved = conversation_turn::Entity::find_by_id(turn)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.state, "in_flight");
        assert!(saved.result_text.is_none());
    }

    #[tokio::test]
    async fn startup_recovery_does_not_interrupt_newly_admitted_turn_or_message() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/recovery-concurrent").await;
        let a = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let b = seed_conversation(&db, folder, AgentType::Codex).await;
        let old = begin(&db.conn, a, None, None).await.unwrap();
        let snapshot = capture_recovery(&db.conn, Utc::now()).await.unwrap();
        let id = queue::enqueue(
            &db.conn,
            a,
            b,
            "new during recovery".into(),
            "queue".into(),
            true,
        )
        .await
        .unwrap();
        let message = queue::queued(&db.conn).await.unwrap().remove(0);
        queue::claim(&db.conn, &message).await.unwrap();
        let live = begin(&db.conn, b, Some(&id), None).await.unwrap();
        recover_captured(&db.conn, snapshot).await.unwrap();
        assert_eq!(
            conversation_turn::Entity::find_by_id(old)
                .one(&db.conn)
                .await
                .unwrap()
                .unwrap()
                .state,
            "interrupted"
        );
        assert_eq!(
            conversation_turn::Entity::find_by_id(live.clone())
                .one(&db.conn)
                .await
                .unwrap()
                .unwrap()
                .state,
            "in_flight"
        );
        assert_eq!(
            session_message::Entity::find_by_id(message.id)
                .one(&db.conn)
                .await
                .unwrap()
                .unwrap()
                .status,
            "in_flight"
        );
        complete(&db.conn, &live, "end_turn", "new answer")
            .await
            .unwrap();
        assert_eq!(queue::queued(&db.conn).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unconfirmed_cli_delivery_stays_interrupted_and_is_not_replayed() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/unconfirmed").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let child = seed_conversation(&db, folder, AgentType::Codex).await;
        queue::enqueue(&db.conn, parent, child, "task".into(), "queue".into(), true)
            .await
            .unwrap();
        let row = queue::queued(&db.conn).await.unwrap().remove(0);
        queue::claim(&db.conn, &row).await.unwrap();
        begin(&db.conn, child, Some(&row.message_id), None)
            .await
            .unwrap();
        recover(&db.conn).await.unwrap();
        let saved = session_message::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, "interrupted");
        assert!(saved.error.unwrap().contains("unconfirmed"));
        assert!(queue::queued(&db.conn).await.unwrap().is_empty());
    }
}
