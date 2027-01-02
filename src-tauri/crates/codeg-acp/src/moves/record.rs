//! The move rows (`conversation_instance_move`) and the commit transaction
//! (§5B steps 1 and 4).

use chrono::{DateTime, Utc};
use codeg_history::segments::{boundary_of, Boundary, SegmentStore};
use codeg_protocol::agent::{
    AgentInstanceId, Carried, LastRoute, MoveMethod, MoveReason, OutReason, PickReason,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, NotSet, QueryFilter, QueryOrder, Set,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::MoveOpts;
use crate::acp::account_moves::{drop_mode, MODEL_OPTION};
use crate::db::begin_write;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::entities::{chat_channel_sender_context, conversation, personal_agent_segment};
use crate::db::error::DbError;
use crate::db::service::conversation_service::{self, holds_session_on};
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::{sent_prompt_service, token_usage_service};
use crate::models::agent::AgentType;
use crate::models::ConversationSelection;
use crate::sources::route;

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

/// The agent an instance column names.
fn kind_of(instance: &str) -> Option<AgentType> {
    instance.parse::<AgentInstanceId>().ok().map(|id| id.kind())
}

/// Whether the row takes its conversation to another agent.
pub(super) fn changes_agent(row: &MoveRow) -> bool {
    kind_of(&row.from_instance)
        .zip(kind_of(&row.to_instance))
        .is_some_and(|(from, to)| from != to)
}

/// The row's method.
pub(super) fn method_of(row: &MoveRow) -> Option<MoveMethod> {
    from_wire(&row.method)
}

/// Why the row's conversation moved.
pub(super) fn reason_of(row: &MoveRow) -> Option<MoveReason> {
    from_wire(&row.reason)
}

/// Where the last turn on the session it leaves went.
fn left_route(row: &MoveRow) -> Option<LastRoute> {
    serde_json::from_str(row.from_route.as_deref()?).ok()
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
        MoveMethod::ResumeInGroup | MoveMethod::ResumeCopied => Carried::Native,
        MoveMethod::FreshWithHandoff => Carried::Recent,
        MoveMethod::ResumeWithHandoff => Carried::SinceThen,
    }
}

/// The row's method when it opens a segment: it may wait for the next send.
pub(super) fn fresh_method_of(row: &MoveRow) -> Option<MoveMethod> {
    method_of(row).filter(|method| method.opens_segment())
}

/// The message another agent is told first: its text, and the id it is sent
/// under (`sent_prompt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FirstMessage {
    pub text: String,
    pub id: String,
    /// What the user wrote, where that is something else.
    pub written: Option<String>,
}

/// What a new pending row holds.
pub(super) struct NewMove<'a> {
    pub conversation_id: i32,
    pub from: &'a AgentInstanceId,
    pub to: &'a AgentInstanceId,
    pub from_external_id: Option<String>,
    /// `None` when the launch locates no store.
    pub from_store: Option<&'a SegmentStore>,
    pub from_route: Option<&'a LastRoute>,
    pub to_store: Option<&'a SegmentStore>,
    pub method: MoveMethod,
    pub opts: &'a MoveOpts,
    pub anchor_item: Option<String>,
    /// The conversation's `selector_state`.
    pub from_selection: Option<String>,
    /// Where an earlier session it goes back to ended.
    pub to_start: Option<String>,
    /// What the message that settles it says, when it is sent right away. Its id
    /// comes with the sending ([`set_first_message`]).
    pub first: Option<&'a str>,
    /// What another agent is opened with.
    pub with: Option<&'a NextSource>,
}

/// What a switch to another agent has to do with the pick for the conversation's
/// next message: while the move is pending that is what the agent was opened
/// with, unless something else is picked since.
#[derive(Debug, Clone)]
pub(super) enum Pick {
    /// The move was found pending, or isn't to another agent. What is picked
    /// stays when it is taken back: the next message goes there.
    Found,
    /// It was found pending, and the user goes on somewhere else: what is picked
    /// for its target goes with it.
    Dropped,
    /// This move wrote `with` over `before`, which is picked again when it is
    /// taken back.
    Written {
        with: NextSource,
        before: Option<Box<NextSource>>,
    },
}

/// The pick for the conversation's next message.
async fn picked(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
) -> Result<Option<NextSource>, DbError> {
    let row = conversation_source_service::get(conn, conversation_id).await?;
    Ok(row.as_ref().and_then(conversation_source_service::next_of))
}

/// The same, when it is for `instance`, and then it is used. A pick of anything
/// else stays.
async fn take_pick(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
    instance: &str,
) -> Result<Option<NextSource>, DbError> {
    let next = picked(conn, conversation_id)
        .await?
        .filter(|next| next.instance.to_string() == instance);
    if next.is_some() {
        conversation_source_service::set_next(conn, conversation_id, None).await?;
    }
    Ok(next)
}

/// Whether nothing else is picked by now than when the move was decided on
/// ([`MoveOpts::goes_by`]).
pub(super) async fn is_up_to_date(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
    opts: &MoveOpts,
) -> Result<bool, DbError> {
    match &opts.goes_by {
        Some(by) => Ok(picked(conn, conversation_id).await? == *by),
        None => Ok(true),
    }
}

/// Step 1: the `pending` row, with every column, at the conversation's next
/// `seq`; and what became of the pick. `None`: something else is picked by now
/// than the move goes by.
pub(super) async fn insert_pending(
    conn: &DatabaseConnection,
    new: NewMove<'_>,
) -> Result<Option<(MoveRow, Pick)>, DbError> {
    let txn = begin_write(conn).await?;
    if !is_up_to_date(&txn, new.conversation_id, new.opts).await? {
        txn.rollback().await?;
        return Ok(None);
    }
    let before = picked(&txn, new.conversation_id).await?;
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
        from_route: Set(new.from_route.and_then(|route| serde_json::to_string(route).ok())),
        method: Set(wire(&new.method)),
        reason: Set(wire(&new.opts.reason)),
        actor: Set(wire(&new.opts.actor)),
        status: Set(MoveStatus::Pending),
        anchor_item: Set(new.anchor_item),
        failure_code: Set(new.opts.because.as_ref().map(wire)),
        window_id: Set(failure
            .and_then(|failure| failure.limit.as_ref())
            .and_then(|limit| limit.window_id.clone())),
        resets_at: Set(resets_at),
        from_model: Set(new.opts.from_model.clone()),
        to_model: Set(new.opts.other_model.clone()),
        carried: Set(Some(wire(&carried_by(new.method)))),
        from_selection: Set(new.from_selection),
        to_selection: Set(new.with.and_then(selection_of).map(|with| with.to_json())),
        from_end: Set(None),
        to_start: Set(new.to_start),
        first_message: Set(new.first.map(str::to_owned)),
        first_message_id: Set(None),
        first_written: Set(None),
        created_at: Set(Utc::now()),
        committed_at: Set(None),
        rolled_back_at: Set(None),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let pick = match new.with {
        Some(with) => {
            conversation_source_service::set_next(&txn, new.conversation_id, Some(with)).await?;
            Pick::Written {
                with: with.clone(),
                before: before.map(Box::new),
            }
        }
        None => Pick::Found,
    };
    txn.commit().await?;
    Ok(Some((row, pick)))
}

pub(super) async fn find(conn: &impl ConnectionTrait, id: i32) -> Result<MoveRow, DbError> {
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

/// Whether another conversation has the native session `external_id` of an
/// agent of `kind`, a deleted one included: on its row, or as one of the
/// segments its moves name (a fork goes on from the same session).
pub(super) async fn session_shared(
    conn: &DatabaseConnection,
    conversation_id: i32,
    external_id: &str,
    kind: AgentType,
) -> Result<bool, DbError> {
    let on_a_row = conversation::Entity::find()
        .filter(conversation::Column::Id.ne(conversation_id))
        .filter(conversation::Column::ExternalId.eq(external_id))
        .filter(conversation::Column::AgentType.eq(kind.as_wire().into_owned()))
        .one(conn)
        .await?;
    if on_a_row.is_some() {
        return Ok(true);
    }
    let named = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.ne(conversation_id))
        .filter(conversation_instance_move::Column::Status.ne(MoveStatus::RolledBack))
        .filter(
            Condition::any()
                .add(conversation_instance_move::Column::FromExternalId.eq(external_id))
                .add(conversation_instance_move::Column::ToExternalId.eq(external_id)),
        )
        .all(conn)
        .await?;
    let is = |session: &Option<String>, instance: &str| {
        session.as_deref() == Some(external_id) && kind_of(instance) == Some(kind)
    };
    Ok(named.iter().any(|row| {
        is(&row.from_external_id, &row.from_instance) || is(&row.to_external_id, &row.to_instance)
    }))
}

/// The sources of the other conversations that go on from the native session
/// `external_id` of an agent of `kind`, or may go back to it, deleted ones included:
/// the one it is written on, and those they left it on for another. What one of them
/// had before it was copied away it doesn't read any more. `None`: one of them isn't
/// known.
pub(super) async fn others_on(
    conn: &DatabaseConnection,
    conversation_id: i32,
    external_id: &str,
    kind: AgentType,
) -> Result<Option<Vec<AgentInstanceId>>, DbError> {
    let on_it = conversation::Entity::find()
        .filter(conversation::Column::Id.ne(conversation_id))
        .filter(conversation::Column::ExternalId.eq(external_id))
        .filter(conversation::Column::AgentType.eq(kind.as_wire().into_owned()))
        .all(conn)
        .await?;
    let left = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.ne(conversation_id))
        .filter(conversation_instance_move::Column::Status.ne(MoveStatus::RolledBack))
        .filter(
            Condition::any()
                .add(conversation_instance_move::Column::FromExternalId.eq(external_id))
                .add(conversation_instance_move::Column::ToExternalId.eq(external_id)),
        )
        .all(conn)
        .await?;
    let on_rows = on_it.iter().map(|row| match row.agent_instance.as_deref() {
        Some(instance) => instance.parse().ok(),
        None => Some(AgentInstanceId::default_for(kind)),
    });
    let on_moves = left.iter().filter(|row| fresh_method_of(row).is_some()).flat_map(|row| {
        let from = (&row.from_external_id, &row.from_instance);
        let to = (&row.to_external_id, &row.to_instance);
        [from, to]
            .into_iter()
            .filter(move |(session, _)| session.as_deref() == Some(external_id))
            .map(|(_, instance)| instance.parse::<AgentInstanceId>().ok())
    });
    let mut found: Vec<AgentInstanceId> = Vec::new();
    for instance in on_rows.chain(on_moves) {
        let Some(instance) = instance else {
            return Ok(None);
        };
        if instance.kind() == kind && !found.contains(&instance) {
            found.push(instance);
        }
    }
    Ok(Some(found))
}

/// Whether the conversation's native session `external_id` was copied between the
/// two sources before, either way.
pub(super) async fn was_copied_between(
    conn: &DatabaseConnection,
    conversation_id: i32,
    external_id: &str,
    one: &AgentInstanceId,
    other: &AgentInstanceId,
) -> Result<bool, DbError> {
    let (one, other) = (one.to_string(), other.to_string());
    let rows = committed(conn, conversation_id).await?;
    Ok(rows.iter().any(|row| {
        let between = (&row.from_instance, &row.to_instance);
        method_of(row) == Some(MoveMethod::ResumeCopied)
            && row.to_external_id.as_deref() == Some(external_id)
            && (between == (&one, &other) || between == (&other, &one))
    }))
}

/// The session the row was to go on in doesn't open: a new one takes its place.
pub(super) async fn start_over(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    let method = MoveMethod::FreshWithHandoff;
    let row = find(conn, id).await?;
    let only_reopened = reason_of(&row) == Some(MoveReason::Reopened);
    let mut row = row.into_active_model();
    row.method = Set(wire(&method));
    row.carried = Set(Some(wire(&carried_by(method))));
    row.to_start = Set(None);
    if only_reopened {
        row.reason = Set(wire(&MoveReason::HistoryRefused));
    }
    row.update(conn).await?;
    Ok(())
}

/// Where the session the conversation leaves ended.
pub(super) async fn set_from_end(
    conn: &DatabaseConnection,
    id: i32,
    end: &str,
) -> Result<(), DbError> {
    let mut row = find(conn, id).await?.into_active_model();
    row.from_end = Set(Some(end.to_owned()));
    row.update(conn).await?;
    Ok(())
}

/// The message that settles the move, once it goes out: written together with its
/// `sent_prompt`, so that a row names only a message that went. `None`: the next
/// one settles it.
pub(super) async fn set_first_message(
    conn: &impl ConnectionTrait,
    id: i32,
    first: Option<&FirstMessage>,
) -> Result<(), DbError> {
    let mut row = find(conn, id).await?.into_active_model();
    row.first_message = Set(first.map(|first| first.text.clone()));
    row.first_message_id = Set(first.map(|first| first.id.clone()));
    row.first_written = Set(first.and_then(|first| first.written.clone()));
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

/// The row is rolled back, and `pick` with it. A first message nobody knows the
/// fate of may be sent again under its id.
pub(super) async fn mark_rolled_back(
    conn: &DatabaseConnection,
    id: i32,
    failure_code: Option<&str>,
    pick: &Pick,
) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    let row = find(&txn, id).await?;
    let conversation_id = row.conversation_id;
    if let Some(message) = row.first_message_id.as_deref() {
        sent_prompt_service::forget(&txn, message).await?;
    }
    match pick {
        Pick::Dropped if changes_agent(&row) => {
            take_pick(&txn, conversation_id, &row.to_instance).await?;
        }
        Pick::Found | Pick::Dropped => {}
        // Unless the user picked something else since.
        Pick::Written { with, before } => {
            if conversation_source_service::clear_next(&txn, conversation_id, with).await? {
                let before = before.as_deref();
                conversation_source_service::set_next(&txn, conversation_id, before).await?;
            }
        }
    }
    if changes_agent(&row) {
        // Picked while the other agent had it, and there it is.
        go_back(&txn, &row).await?;
    }
    let mut row = row.into_active_model();
    row.status = Set(MoveStatus::RolledBack);
    row.rolled_back_at = Set(Some(Utc::now()));
    row.first_message = Set(None);
    row.first_message_id = Set(None);
    row.first_written = Set(None);
    if let Some(code) = failure_code {
        row.failure_code = Set(Some(code.to_owned()));
    }
    row.update(&txn).await?;
    txn.commit().await?;
    Ok(())
}

/// The conversation of `row` is with the agent it was with again. What the user
/// picked to go back there with is what that is opened with next; a pick of its
/// other source stays, for the next message to go there.
async fn go_back(conn: &impl ConnectionTrait, row: &MoveRow) -> Result<(), DbError> {
    let id = row.conversation_id;
    let next = picked(conn, id).await?;
    let back = next.filter(|next| kind_of(&row.from_instance) == Some(next.instance.kind()));
    let Some(mut back) = back else {
        return Ok(());
    };
    if take_pick(conn, id, &row.from_instance).await?.is_none() {
        // As its other source calls it.
        back.model = None;
    }
    let Some(with) = selection_of(&back) else {
        return Ok(());
    };
    let left = conversation_service::get_selector_state(conn, id).await?;
    let mut selection = left.unwrap_or_default();
    if with.mode_id.is_some() {
        // Or it would be opened in what it was left in all the same.
        drop_mode(back.instance.kind(), &mut selection.config_values);
        selection.mode_id = with.mode_id;
        selection.picked_mode = with.picked_mode;
        selection.composer_mode_id = None;
    }
    selection.config_values.extend(with.config_values);
    conversation_service::set_selector_state(conn, id, &selection).await?;
    Ok(())
}

/// What another agent was opened with, as its conversation keeps it; `None` when
/// nothing was said.
fn selection_of(with: &NextSource) -> Option<ConversationSelection> {
    let mut config_values = with.start.options.clone();
    if let Some(model) = &with.model {
        config_values.insert(MODEL_OPTION.to_owned(), model.clone());
    }
    let selection = ConversationSelection {
        mode_id: with.start.mode.clone(),
        composer_mode_id: None,
        // The user's own, or one that does no more without asking than theirs did.
        picked_mode: with.start.mode.clone(),
        config_values,
        unchosen: Default::default(),
    };
    (selection != ConversationSelection::default()).then_some(selection)
}

/// What [`commit`] writes.
pub(super) struct Commit<'a> {
    pub to: &'a AgentInstanceId,
    /// The session it goes on in. `None`: the one it is in, or, with another
    /// agent, none yet.
    pub external_id: Option<&'a str>,
    pub method: MoveMethod,
    pub pick: &'a Pick,
    /// The agent is known to have the row's first message. Not when it is only
    /// the user who goes on there.
    pub arrived: bool,
    /// It happens now, so the conversation was active now. Not one that is made
    /// up for at the start of Codeg.
    pub active_now: bool,
}

/// Step 4, one transaction: the conversation's instance and external id, why
/// it is on that instance, the row, and the rows that carry the conversation's
/// instance (its personal-agent segment, the chat senders currently on it).
/// Work tasks and automation runs name the conversation, not an instance. A
/// pick for the next message that it is on now is used.
///
/// To another agent the conversation's agent changes with them. Its settings are
/// the ones that agent was opened with (the row's `to_selection`), and what it
/// spent until now stays the agent's it leaves.
pub(super) async fn commit(
    conn: &DatabaseConnection,
    row_id: i32,
    new: Commit<'_>,
) -> Result<(), DbError> {
    let Commit {
        to,
        external_id,
        method,
        ..
    } = new;
    let txn = begin_write(conn).await?;
    let row = find(&txn, row_id).await?;
    if row.status != MoveStatus::Pending {
        return Err(DbError::Conflict(format!("move {row_id} is no longer pending")));
    }
    let conversation_id = row.conversation_id;
    let reason = picked_by(&row);
    let other_agent = changes_agent(&row);
    let agent_type = to.kind().as_wire().into_owned();
    let column = instance_column(to);
    let now = Utc::now();
    if let Some(message) = row.first_message_id.as_deref().filter(|_| new.arrived) {
        sent_prompt_service::note_confirmed(&txn, message).await?;
    }
    match new.pick {
        // One made since stays.
        Pick::Written { with, .. } => {
            conversation_source_service::clear_next(&txn, conversation_id, with).await?;
        }
        Pick::Found | Pick::Dropped => {
            take_pick(&txn, conversation_id, &to.to_string()).await?;
        }
    }

    let left = conversation::Entity::find_by_id(conversation_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("conversation {conversation_id}")))?;
    if other_agent {
        token_usage_service::stamp_agent(&txn, conversation_id, &left.agent_type).await?;
    }
    let mut conv = left.into_active_model();
    conv.agent_instance = Set(column.clone());
    if let Some(external_id) = external_id {
        conv.external_id = Set(Some(external_id.to_owned()));
    }
    if other_agent {
        conv.agent_type = Set(agent_type.clone());
        conv.external_id = Set(external_id.map(str::to_owned));
        conv.selector_state = Set(row.to_selection.clone());
        conv.model = Set(None);
    }
    if new.active_now {
        conv.updated_at = Set(now);
    }
    conv.update(&txn).await?;

    let mut active = row.into_active_model();
    active.status = Set(MoveStatus::Committed);
    active.committed_at = Set(Some(now));
    active.method = Set(wire(&method));
    active.carried = Set(Some(wire(&carried_by(method))));
    if let Some(external_id) = external_id {
        active.to_external_id = Set(Some(external_id.to_owned()));
    }
    active.first_message = Set(None);
    active.first_message_id = Set(None);
    active.first_written = Set(None);
    active.update(&txn).await?;

    if reason.is_some() {
        conversation_source_service::set_reason(&txn, conversation_id, reason.as_ref()).await?;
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

    let mut senders = chat_channel_sender_context::Entity::update_many()
        .col_expr(
            chat_channel_sender_context::Column::CurrentAgentInstance,
            Expr::value(column),
        )
        .filter(chat_channel_sender_context::Column::CurrentConversationId.eq(conversation_id));
    if other_agent {
        senders = senders.col_expr(
            chat_channel_sender_context::Column::CurrentAgentType,
            Expr::value(Some(agent_type)),
        );
    }
    senders.exec(&txn).await?;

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

/// Whether the conversation's last move took it away from what it ran on.
pub(crate) async fn moved_away_last(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<bool, DbError> {
    let last = last_committed(conn, conversation_id).await?;
    Ok(last.is_some_and(|row| {
        row.from_instance != row.to_instance
            || reason_of(&row) == Some(MoveReason::SourceChanged)
    }))
}

/// The conversation's committed moves, oldest first.
async fn committed(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
) -> Result<Vec<MoveRow>, DbError> {
    Ok(conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .filter(conversation_instance_move::Column::Status.eq(MoveStatus::Committed))
        .order_by_asc(conversation_instance_move::Column::Seq)
        .all(conn)
        .await?)
}

/// A source, and where it led when that is known: the agent's own settings may lead
/// somewhere else by now.
#[derive(Debug, Clone)]
pub(super) struct Place {
    instance: String,
    route: Option<LastRoute>,
}

impl Place {
    pub fn new(instance: &AgentInstanceId, route: Option<LastRoute>) -> Self {
        let instance = instance.to_string();
        Self { instance, route }
    }

    fn is(&self, other: &Self) -> bool {
        let routes = self.route.as_ref().zip(other.route.as_ref());
        self.instance == other.instance
            && routes.is_none_or(|(one, other)| route::same_address(one, other))
    }
}

/// The conversation's committed moves, for which source has read what.
pub(super) struct Past(Vec<MoveRow>);

impl Past {
    pub async fn of(conn: &DatabaseConnection, conversation_id: i32) -> Result<Self, DbError> {
        committed(conn, conversation_id).await.map(Self)
    }

    /// The source that couldn't go on with the session `row` leaves, and began
    /// another one.
    fn refuser(row: &MoveRow) -> Option<Place> {
        let refused = reason_of(row) == Some(MoveReason::HistoryRefused);
        (refused && row.from_instance == row.to_instance).then(|| Place {
            instance: row.from_instance.clone(),
            route: left_route(row),
        })
    }

    /// Where the conversation was while it was in `session`. One that refused it
    /// is among them.
    fn places_of(&self, session: &str) -> Vec<Place> {
        let is = |id: &Option<String>| id.as_deref() == Some(session);
        let of = |row: &MoveRow| {
            let left = is(&row.from_external_id).then(|| Place {
                instance: row.from_instance.clone(),
                route: left_route(row),
            });
            let came = is(&row.to_external_id).then(|| Place {
                instance: row.to_instance.clone(),
                route: None,
            });
            left.into_iter().chain(came)
        };
        self.0.iter().flat_map(of).collect()
    }

    /// Whether `target` is known not to read `session`: it refused that, or one
    /// that was written where this one was. Which of several sources wrote what it
    /// couldn't read nobody knows, so it is all of them. `on`: where the session is
    /// now.
    pub fn refuses(&self, target: &Place, session: &str, on: Option<&Place>) -> bool {
        let refused = self.0.iter().filter(|row| {
            Self::refuser(row).is_some_and(|refuser| refuser.is(target))
        });
        let sessions: Vec<&str> =
            refused.filter_map(|row| row.from_external_id.as_deref()).collect();
        if sessions.contains(&session) {
            return true;
        }
        let of_others = |session| {
            let mut places = self.places_of(session);
            places.retain(|place| !place.is(target));
            places
        };
        let theirs: Vec<Place> = sessions.into_iter().flat_map(of_others).collect();
        let written = of_others(session);
        let on = on.filter(|on| !on.is(target));
        written.iter().chain(on).any(|one| theirs.iter().any(|other| other.is(one)))
    }

    /// Whether `session` was only told the latest when it began, and what it was
    /// told of is a session `target` had, in the same folder: one source couldn't go
    /// on with what the other one wrote. Each then keeps the session it has, and is
    /// told what happened since.
    pub fn has_the_rest(&self, target: &Place, session: &str) -> bool {
        let began = self.0.iter().find(|row| {
            row.to_external_id.as_deref() == Some(session)
                && method_of(row) == Some(MoveMethod::FreshWithHandoff)
        });
        let in_place = |row: &&MoveRow| !changes_agent(row) && row.from_store == row.to_store;
        let Some(row) = began.filter(in_place) else {
            return false;
        };
        let there = Self::refuser(row).unwrap_or_else(|| Place {
            instance: row.to_instance.clone(),
            route: None,
        });
        let before = row.from_external_id.as_deref();
        !there.is(target)
            && before.is_some_and(|id| self.places_of(id).iter().any(|place| place.is(target)))
    }

    /// The moves by which the conversation left a session of an agent of `kind`
    /// where it was, for another one or in a copy, the latest first: that session,
    /// where it is and where it ended are their `from_*`.
    pub fn sessions_left(&self, kind: AgentType) -> impl Iterator<Item = &MoveRow> {
        self.0.iter().rev().filter(move |row| {
            let stays = method_of(row).is_some_and(|method| {
                method.opens_segment() || method == MoveMethod::ResumeCopied
            });
            stays && kind_of(&row.from_instance) == Some(kind)
        })
    }
}

/// The move by which the conversation left the session that ended with the item
/// `end`.
pub(super) async fn left_at(
    conn: &DatabaseConnection,
    conversation_id: i32,
    end: &str,
) -> Result<Option<MoveRow>, DbError> {
    let rows = committed(conn, conversation_id).await?;
    Ok(rows
        .into_iter()
        .rev()
        .find(|row| row.from_end.as_deref() == Some(end)))
}

/// Whether the session `session_id`, which the conversation goes back to on `to`,
/// was on another source when it was left.
pub(crate) async fn was_on_another(
    conn: &DatabaseConnection,
    conversation_id: i32,
    session_id: &str,
    to: &AgentInstanceId,
) -> Result<bool, DbError> {
    let past = Past::of(conn, conversation_id).await?;
    let last = past
        .sessions_left(to.kind())
        .find(|row| row.from_external_id.as_deref() == Some(session_id));
    Ok(last.is_some_and(|row| row.from_instance != to.to_string()))
}

/// The other agents than `than` that had the conversation, which is with `now`:
/// each once, in their order. `since`: only from the move with that `seq` on.
pub(super) async fn other_agents(
    conn: &DatabaseConnection,
    conversation_id: i32,
    now: AgentType,
    than: AgentType,
    since: Option<i32>,
) -> Result<Vec<AgentType>, DbError> {
    let rows = committed(conn, conversation_id).await?;
    let began = rows.first().filter(|_| since.is_none());
    let mut had: Vec<AgentType> = Vec::new();
    let kinds = began
        .and_then(|row| kind_of(&row.from_instance))
        .into_iter()
        .chain(
            rows.iter()
                .filter(|row| since.is_none_or(|seq| row.seq >= seq))
                .filter_map(|row| kind_of(&row.to_instance)),
        )
        .chain([now]);
    for kind in kinds {
        if kind != than && !had.contains(&kind) {
            had.push(kind);
        }
    }
    Ok(had)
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

/// The session a fork made, and who goes on in it.
pub struct ForkedSession<'a> {
    /// The forked conversation or its copy; the other one keeps the session
    /// that was forked.
    pub conversation_id: i32,
    pub session_id: &'a str,
    /// What an item of the session that was forked, given by its id, is called
    /// in the new one. `None`: it isn't there.
    pub item: &'a (dyn Fn(&str) -> Option<String> + Send + Sync),
}

/// Give `copy`, made of the conversation `original` by a fork, its earlier
/// segments: both show what came before. The one that goes on in the new
/// session has it on its last move too, or that would name the other's session
/// once it moves on; where such a segment begins in its session is found again
/// in the new one, and when it isn't there nothing is written and the fork can't
/// be made ([`DbError::Conflict`]).
///
/// Inside the transaction that forks. A copy that has moves of its own keeps
/// them; an `original` that never moved has nothing to give.
pub async fn copy_moves_for_fork<C: ConnectionTrait>(
    conn: &C,
    original: i32,
    copy: i32,
    forked: &ForkedSession<'_>,
) -> Result<(), DbError> {
    let rows = committed(conn, original).await?;
    let Some(last) = rows.last().map(|row| row.id) else {
        return Ok(());
    };
    // The move that opened the segment they both are in.
    let opened = rows.iter().rev().find(|row| fresh_method_of(row).is_some());
    let begins = match opened.and_then(|row| Some((row.id, row.to_start.as_deref()?))) {
        Some((id, start)) => {
            let there = (forked.item)(start).ok_or_else(|| {
                DbError::Conflict(format!(
                    "the forked session doesn't have the item its part of conversation \
                     {original} begins after ({start})"
                ))
            })?;
            Some((id, there))
        }
        None => None,
    };
    let goes_on = |row: &MoveRow| {
        let mut row = row.clone();
        if row.id == last {
            row.to_external_id = Some(forked.session_id.to_owned());
        }
        if let Some((_, there)) = begins.as_ref().filter(|(id, _)| *id == row.id) {
            row.to_start = Some(there.clone());
        }
        row
    };

    if committed(conn, copy).await?.is_empty() {
        for row in &rows {
            let row = if forked.conversation_id == copy {
                goes_on(row)
            } else {
                row.clone()
            };
            let mut active = row.into_active_model().reset_all();
            active.id = NotSet;
            active.conversation_id = Set(copy);
            active.insert(conn).await?;
        }
    }
    if forked.conversation_id == original {
        for row in &rows {
            let changed = goes_on(row);
            if changed != *row {
                let mut active = row.clone().into_active_model();
                active.to_external_id = Set(changed.to_external_id);
                active.to_start = Set(changed.to_start);
                active.update(conn).await?;
            }
        }
    }
    Ok(())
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
        // By rows from before every agent went by one rule.
        for (then, now) in [
            ("transplant", MoveMethod::ResumeInGroup),
            ("fresh_with_history", MoveMethod::FreshWithHandoff),
        ] {
            assert_eq!(from_wire(then), Some(now));
        }
        assert_eq!(from_wire::<MoveMethod>("teleport"), None);
    }

    #[test]
    fn a_default_instance_is_stored_as_none() {
        assert_eq!(
            instance_column(&AgentInstanceId::default_for(AgentType::Codex)),
            None
        );
        let work = AgentInstanceId::new(AgentType::Codex, "work").unwrap();
        assert_eq!(instance_column(&work), Some(work.to_string()));
    }
}
