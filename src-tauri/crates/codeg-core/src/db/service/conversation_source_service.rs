//! What a conversation remembers about its source beside the one it is on
//! (`conversation.agent_instance`): the one picked for its next message, what
//! its last turn really ran on, and why it is on the one it is on. One row a
//! conversation, made by the first thing there is to remember; it goes with
//! its conversation.
//!
//! Also what a switch to another agent goes by that other rows say: whether the
//! conversation may go to one, what it last had there, and whether the message
//! that takes it there arrived.
//!
//! A value this build can't read is nothing remembered, never an error: a
//! conversation always opens.

use chrono::Utc;
use codeg_protocol::agent::{AgentInstanceId, CannotSwitch, LastRoute, PickReason, SwitchStart};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, NotSet, PaginatorTrait, QueryFilter, QueryOrder,
    Set,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::db::entities::automation_run::{self, AutomationRunStatus};
use crate::db::entities::conversation::{self, ConversationKind, SOURCE_PERSONAL_AGENT};
use crate::db::entities::conversation_instance_move::{self as instance_move, MoveStatus};
use crate::db::entities::conversation_source::{ActiveModel, Column, Entity, Model};
use crate::db::entities::work_task::{self, WorkTaskStatus};
use crate::db::error::DbError;
use crate::db::service::sent_prompt_service;
use crate::models::agent::AgentType;
use crate::models::ConversationSelection;

/// The source the next message goes out on, and what was picked with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSource {
    pub instance: AgentInstanceId,
    pub model: Option<String>,
    /// What another agent starts with.
    pub start: SwitchStart,
    /// The background work the user agreed ends with the switch, by name.
    pub stops_work: Vec<String>,
    /// The whole conversation is to be copied there, where that can be done.
    pub keep_all: bool,
}

impl NextSource {
    pub fn new(instance: AgentInstanceId, model: Option<String>) -> Self {
        Self {
            instance,
            model,
            start: SwitchStart::default(),
            stops_work: Vec::new(),
            keep_all: false,
        }
    }

    /// Whether the user agreed that all of `work` ends: what began since they
    /// did isn't named.
    pub fn may_end(&self, work: &[String]) -> bool {
        let mut agreed = self.stops_work.clone();
        work.iter().all(|name| {
            let at = agreed.iter().position(|agreed| agreed == name);
            at.map(|at| agreed.swap_remove(at)).is_some()
        })
    }
}

pub async fn get<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<Model>, DbError> {
    Ok(Entity::find_by_id(conversation_id).one(conn).await?)
}

/// `raw`, or nothing when it doesn't read.
fn read<T: DeserializeOwned>(conversation_id: i32, what: &str, raw: Option<&str>) -> Option<T> {
    let raw = raw?;
    serde_json::from_str(raw)
        .inspect_err(|error| {
            tracing::warn!(target: "codeg_lib::db::service::conversation_source_service",
                conversation_id,
                what,
                %error,
                "conversation source: unreadable value read as none"
            );
        })
        .ok()
}

fn write<T: Serialize>(what: &str, value: Option<&T>) -> Result<Option<String>, DbError> {
    value
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| DbError::Validation(format!("{what}: {e}")))
}

/// What `row` picked for the next message.
pub fn next_of(row: &Model) -> Option<NextSource> {
    Some(NextSource {
        instance: row.next_instance.as_deref()?.parse().ok()?,
        model: row.next_model.clone(),
        start: read(row.conversation_id, "next settings", row.next_settings.as_deref())
            .unwrap_or_default(),
        stops_work: read(row.conversation_id, "work that ends", row.next_stops_work.as_deref())
            .unwrap_or_default(),
        keep_all: row.next_keep_all,
    })
}

/// What the conversation's last turn ran on.
pub fn last_route_of(row: &Model) -> Option<LastRoute> {
    read(row.conversation_id, "last route", row.last_route_json.as_deref())
}

/// Why the conversation is on the source it is on.
pub fn reason_of(row: &Model) -> Option<PickReason> {
    read(row.conversation_id, "reason", row.reason_json.as_deref())
}

/// Insert the row with what `row` sets, or change only `columns` of the one
/// there is.
async fn put<C: ConnectionTrait>(
    conn: &C,
    row: ActiveModel,
    columns: impl IntoIterator<Item = Column>,
) -> Result<(), DbError> {
    Entity::insert(row)
        .on_conflict(
            OnConflict::column(Column::ConversationId)
                .update_columns(columns.into_iter().chain([Column::UpdatedAt]))
                .to_owned(),
        )
        .exec_without_returning(conn)
        .await?;
    Ok(())
}

fn blank(conversation_id: i32) -> ActiveModel {
    ActiveModel {
        conversation_id: Set(conversation_id),
        next_instance: NotSet,
        next_model: NotSet,
        next_settings: NotSet,
        next_stops_work: NotSet,
        next_keep_all: NotSet,
        last_route_json: NotSet,
        reason_json: NotSet,
        updated_at: Set(Utc::now()),
    }
}

/// `start` as it is stored; nothing for one that says nothing.
fn stored_start(start: &SwitchStart) -> Result<Option<String>, DbError> {
    write("next settings", Some(start).filter(|start| !start.is_empty()))
}

/// Pick `next` for the next message; `None` takes a pick back.
pub async fn set_next<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    next: Option<&NextSource>,
) -> Result<(), DbError> {
    let row = ActiveModel {
        next_instance: Set(next.map(|next| next.instance.to_string())),
        next_model: Set(next.and_then(|next| next.model.clone())),
        next_settings: Set(match next {
            Some(next) => stored_start(&next.start)?,
            None => None,
        }),
        next_stops_work: Set(write(
            "work that ends",
            next.map(|next| &next.stops_work).filter(|names| !names.is_empty()),
        )?),
        next_keep_all: Set(next.is_some_and(|next| next.keep_all)),
        ..blank(conversation_id)
    };
    let columns = [
        Column::NextInstance,
        Column::NextModel,
        Column::NextSettings,
        Column::NextStopsWork,
        Column::NextKeepAll,
    ];
    put(conn, row, columns).await
}

/// `next` was used: clear it, unless the user picked something else since.
/// `true` when it was still the pick.
pub async fn clear_next<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    next: &NextSource,
) -> Result<bool, DbError> {
    let model = match &next.model {
        Some(model) => Column::NextModel.eq(model.clone()),
        None => Column::NextModel.is_null(),
    };
    let start = match stored_start(&next.start)? {
        Some(start) => Column::NextSettings.eq(start),
        None => Column::NextSettings.is_null(),
    };
    let done = Entity::update_many()
        .col_expr(Column::NextInstance, Expr::value(None::<String>))
        .col_expr(Column::NextModel, Expr::value(None::<String>))
        .col_expr(Column::NextSettings, Expr::value(None::<String>))
        .col_expr(Column::NextStopsWork, Expr::value(None::<String>))
        .col_expr(Column::NextKeepAll, Expr::value(false))
        .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::NextInstance.eq(next.instance.to_string()))
        .filter(Column::NextKeepAll.eq(next.keep_all))
        .filter(model)
        .filter(start)
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// `None`: the conversation is somewhere else now, and had no turn there yet.
pub async fn set_last_route<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    route: Option<&LastRoute>,
) -> Result<(), DbError> {
    let row = ActiveModel {
        last_route_json: Set(write("last route", route)?),
        ..blank(conversation_id)
    };
    put(conn, row, [Column::LastRouteJson]).await
}

pub async fn set_reason<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    reason: Option<&PickReason>,
) -> Result<(), DbError> {
    let row = ActiveModel {
        reason_json: Set(write("reason", reason)?),
        ..blank(conversation_id)
    };
    put(conn, row, [Column::ReasonJson]).await
}

/// The conversations whose next message was to go out on `instance`.
pub async fn picked_next<C: ConnectionTrait>(
    conn: &C,
    instance: &AgentInstanceId,
) -> Result<Vec<Model>, DbError> {
    Ok(Entity::find()
        .filter(Column::NextInstance.eq(instance.to_string()))
        .all(conn)
        .await?)
}

// ---------------------------------------------------------------------------
// Another agent
// ---------------------------------------------------------------------------

/// Why the conversation stays with its agent; `None`: it may go to another one.
pub async fn cannot_switch<C: ConnectionTrait>(
    conn: &C,
    row: &conversation::Model,
) -> Result<Option<CannotSwitch>, DbError> {
    if row.kind == ConversationKind::Delegate {
        return Ok(Some(CannotSwitch::SubAgent));
    }
    let assistants = row.kind == ConversationKind::Personal
        || row.bot_uid.is_some()
        || row.source.as_deref() == Some(SOURCE_PERSONAL_AGENT);
    if assistants {
        return Ok(Some(CannotSwitch::Assistant));
    }
    if row.kind == ConversationKind::Loop {
        return Ok(Some(CannotSwitch::Other));
    }
    // Work that goes on by itself has its agent until it is over.
    let tasks = work_task::Entity::find()
        .filter(work_task::Column::ConversationId.eq(row.id))
        .filter(work_task::Column::Status.is_in([
            WorkTaskStatus::Queued,
            WorkTaskStatus::Preparing,
            WorkTaskStatus::Running,
            WorkTaskStatus::AwaitingInput,
            WorkTaskStatus::Merging,
        ]))
        .count(conn)
        .await?;
    let runs = automation_run::Entity::find()
        .filter(automation_run::Column::ConversationId.eq(row.id))
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .count(conn)
        .await?;
    Ok((tasks + runs > 0).then_some(CannotSwitch::Other))
}

/// What the conversation was left with on one of `kind`'s sources the last
/// time: its settings, and its model there.
pub async fn last_had<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    kind: AgentType,
) -> Result<Option<(ConversationSelection, Option<String>)>, DbError> {
    let moves = instance_move::Entity::find()
        .filter(instance_move::Column::ConversationId.eq(conversation_id))
        .filter(instance_move::Column::Status.eq(MoveStatus::Committed))
        .order_by_desc(instance_move::Column::Seq)
        .all(conn)
        .await?;
    let left = moves.into_iter().find(|row| {
        let from = row.from_instance.parse::<AgentInstanceId>();
        from.is_ok_and(|from| from.kind() == kind)
    });
    Ok(left.map(|row| {
        let selection = ConversationSelection::parse(row.from_selection.as_deref());
        (selection.unwrap_or_default(), row.from_model)
    }))
}

/// The conversation's move that isn't settled yet.
pub async fn pending_move<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<instance_move::Model>, DbError> {
    Ok(instance_move::Entity::find()
        .filter(instance_move::Column::ConversationId.eq(conversation_id))
        .filter(instance_move::Column::Status.eq(MoveStatus::Pending))
        .order_by_desc(instance_move::Column::Seq)
        .one(conn)
        .await?)
}

/// The source of a pending move whose message went out and wasn't heard of
/// again. While it is on its way that says nothing yet. A move names its message
/// only once that is on record (`sent_prompt`), so one that isn't any more is
/// too old: nobody can say of it either.
pub async fn unsettled<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<AgentInstanceId>, DbError> {
    match pending_move(conn, conversation_id).await? {
        Some(pending) => unsettled_by(conn, &pending).await,
        None => Ok(None),
    }
}

/// [`unsettled`], for a conversation whose pending move is `pending`.
pub async fn unsettled_by<C: ConnectionTrait>(
    conn: &C,
    pending: &instance_move::Model,
) -> Result<Option<AgentInstanceId>, DbError> {
    let Some(message) = pending.first_message_id.as_deref() else {
        return Ok(None);
    };
    let sent = sent_prompt_service::get(conn, message).await?;
    let unknown = sent.is_none_or(|sent| sent.confirmed_at.is_none());
    Ok(pending.to_instance.parse().ok().filter(|_| unknown))
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{NewSessionRule, OutReason};
    use sea_orm::{ActiveModelTrait, IntoActiveModel};

    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

    fn next(id: &str, model: Option<&str>) -> NextSource {
        NextSource::new(id.parse().expect("an id"), model.map(str::to_owned))
    }

    #[tokio::test]
    async fn each_value_is_kept_beside_the_others() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/sources").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        assert_eq!(get(&db.conn, id).await.unwrap(), None);

        let reason = PickReason::Rule {
            rule: NewSessionRule::MostLeft,
        };
        set_reason(&db.conn, id, Some(&reason)).await.unwrap();
        let work = next("codex@work", Some("gpt-6"));
        set_next(&db.conn, id, Some(&work)).await.unwrap();
        let route = LastRoute {
            provider: Some("codeg-7".into()),
            base_url: Some("https://gw/v1".into()),
            account: None,
            credential: Some("abc".into()),
        };
        set_last_route(&db.conn, id, Some(&route)).await.unwrap();

        let row = get(&db.conn, id).await.unwrap().expect("remembered");
        assert_eq!(reason_of(&row), Some(reason));
        assert_eq!(next_of(&row), Some(work.clone()));
        assert_eq!(last_route_of(&row), Some(route.clone()));

        // Another pick meanwhile isn't cleared by the one that was used.
        let other = next("codex", None);
        set_next(&db.conn, id, Some(&other)).await.unwrap();
        assert!(!clear_next(&db.conn, id, &work).await.unwrap());
        assert_eq!(
            picked_next(&db.conn, &other.instance).await.unwrap().len(),
            1
        );
        assert!(clear_next(&db.conn, id, &other).await.unwrap());

        // The same source picked again with other settings is another pick.
        let start = SwitchStart {
            mode: Some("auto".into()),
            ..SwitchStart::default()
        };
        let set = NextSource {
            start,
            stops_work: vec!["npm run dev".into()],
            ..next("claude_code", None)
        };
        set_next(&db.conn, id, Some(&set)).await.unwrap();
        let bare = next("claude_code", None);
        assert!(!clear_next(&db.conn, id, &bare).await.unwrap());
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), Some(set.clone()));
        assert!(clear_next(&db.conn, id, &set).await.unwrap());
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!((row.next_settings, row.next_stops_work), (None, None));

        // And so is the same source with the whole conversation.
        let whole = NextSource {
            keep_all: true,
            ..next("codex@work", None)
        };
        set_next(&db.conn, id, Some(&whole)).await.unwrap();
        let bare = next("codex@work", None);
        assert!(!clear_next(&db.conn, id, &bare).await.unwrap());
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), Some(whole.clone()));
        assert!(clear_next(&db.conn, id, &whole).await.unwrap());
        assert!(!get(&db.conn, id).await.unwrap().unwrap().next_keep_all);

        let switched = PickReason::Switched {
            from: "codex@work".parse().unwrap(),
            because: OutReason::UsageLimit,
        };
        set_reason(&db.conn, id, Some(&switched)).await.unwrap();
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), None);
        assert_eq!(reason_of(&row), Some(switched));
        assert_eq!(last_route_of(&row), Some(route), "untouched");
    }

    #[test]
    fn only_the_work_that_was_named_may_end() {
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let agreed = NextSource {
            stops_work: names(&["npm run dev", "Remote Control"]),
            ..next("codex", None)
        };
        assert!(agreed.may_end(&[]));
        assert!(agreed.may_end(&names(&["npm run dev"])));
        assert!(agreed.may_end(&names(&["Remote Control", "npm run dev"])));
        assert!(!agreed.may_end(&names(&["npm run dev", "npm run dev"])));
        assert!(!agreed.may_end(&names(&["npm run dev", "cargo watch"])));
        assert!(!next("codex", None).may_end(&names(&["npm run dev"])));
    }

    #[tokio::test]
    async fn what_does_not_read_is_nothing_remembered() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/odd").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        put(
            &db.conn,
            ActiveModel {
                next_instance: Set(Some("no such agent@x".into())),
                last_route_json: Set(Some("not json".into())),
                reason_json: Set(Some("[]".into())),
                ..blank(id)
            },
            [Column::NextInstance],
        )
        .await
        .unwrap();
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), None);
        assert_eq!(last_route_of(&row), None);
        assert_eq!(reason_of(&row), None);
    }

    async fn row(conn: &sea_orm::DatabaseConnection, id: i32) -> conversation::Model {
        let row = conversation::Entity::find_by_id(id).one(conn).await;
        row.unwrap().expect("the conversation")
    }

    #[tokio::test]
    async fn only_what_the_user_leads_goes_to_another_agent() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/who").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let conn = &db.conn;
        let regular = row(conn, id).await;
        assert_eq!(cannot_switch(conn, &regular).await.unwrap(), None);

        let of = |change: fn(&mut conversation::Model)| {
            let mut other = regular.clone();
            change(&mut other);
            other
        };
        let cases = [
            (
                of(|row| row.kind = ConversationKind::Delegate),
                Some(CannotSwitch::SubAgent),
            ),
            (
                of(|row| row.kind = ConversationKind::Personal),
                Some(CannotSwitch::Assistant),
            ),
            (
                of(|row| row.source = Some(SOURCE_PERSONAL_AGENT.into())),
                Some(CannotSwitch::Assistant),
            ),
            (
                of(|row| row.kind = ConversationKind::Loop),
                Some(CannotSwitch::Other),
            ),
            (of(|row| row.kind = ConversationKind::Chat), None),
            (of(|row| row.kind = ConversationKind::Ask), None),
        ];
        for (row, expected) in cases {
            assert_eq!(cannot_switch(conn, &row).await.unwrap(), expected, "{row:?}");
        }
    }

    /// A move of `conversation_id` from `from` to `to`.
    async fn add_move(
        conn: &sea_orm::DatabaseConnection,
        (conversation_id, seq): (i32, i32),
        (from, to): (&str, &str),
        status: MoveStatus,
    ) -> instance_move::Model {
        let selection = ConversationSelection {
            mode_id: Some(format!("mode-{seq}")),
            ..ConversationSelection::default()
        };
        instance_move::ActiveModel {
            id: NotSet,
            conversation_id: Set(conversation_id),
            seq: Set(seq),
            from_instance: Set(from.into()),
            to_instance: Set(to.into()),
            from_external_id: Set(Some(format!("session-{seq}"))),
            to_external_id: Set(None),
            from_store: Set(None),
            to_store: Set(None),
            from_route: Set(None),
            method: Set("fresh_with_handoff".into()),
            reason: Set("manual".into()),
            actor: Set("interactive".into()),
            status: Set(status),
            anchor_item: Set(None),
            failure_code: Set(None),
            window_id: Set(None),
            resets_at: Set(None),
            from_model: Set(Some(format!("model-{seq}"))),
            to_model: Set(None),
            carried: Set(None),
            from_selection: Set(Some(selection.to_json())),
            to_selection: Set(None),
            from_end: Set(None),
            to_start: Set(None),
            first_message: Set(None),
            first_message_id: Set(None),
            first_written: Set(None),
            created_at: Set(Utc::now()),
            committed_at: Set(None),
            rolled_back_at: Set(None),
        }
        .insert(conn)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_agent_is_met_again_with_what_it_was_left_with() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/left").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let conn = &db.conn;
        let done = MoveStatus::Committed;
        add_move(conn, (id, 1), ("codex", "claude_code"), done).await;
        add_move(conn, (id, 2), ("claude_code@work", "codex"), done).await;
        add_move(conn, (id, 3), ("claude_code", "pi"), MoveStatus::RolledBack).await;

        let left = |kind| last_had(conn, id, kind);
        let (selection, model) = left(AgentType::ClaudeCode).await.unwrap().expect("left once");
        assert_eq!(selection.mode_id.as_deref(), Some("mode-2"));
        assert_eq!(model.as_deref(), Some("model-2"));
        assert!(left(AgentType::Pi).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_message_nobody_heard_of_again_leaves_its_move_unsettled() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/unsettled").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let conn = &db.conn;
        assert_eq!(unsettled(conn, id).await.unwrap(), None);

        let pair = ("codex", "claude_code");
        let pending = add_move(conn, (id, 1), pair, MoveStatus::Pending).await;
        assert_eq!(unsettled(conn, id).await.unwrap(), None, "it waits");
        sent_prompt_service::note_sent(conn, "m-1", id).await.unwrap();
        let mut goes_out = pending.into_active_model();
        goes_out.first_message_id = Set(Some("m-1".into()));
        goes_out.update(conn).await.unwrap();
        let there = Some(AgentInstanceId::default_for(AgentType::ClaudeCode));
        assert_eq!(unsettled(conn, id).await.unwrap(), there);

        // What is on record is forgotten after a month; the move waits still.
        let later = Utc::now() + chrono::Duration::days(1);
        assert_eq!(sent_prompt_service::forget_before(conn, later).await.unwrap(), 1);
        assert_eq!(unsettled(conn, id).await.unwrap(), there);

        sent_prompt_service::note_sent(conn, "m-1", id).await.unwrap();
        sent_prompt_service::note_confirmed(conn, "m-1").await.unwrap();
        assert_eq!(unsettled(conn, id).await.unwrap(), None, "it arrived");
    }
}
