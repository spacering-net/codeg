//! The conversation timeline's extension items (plan §8.5 "时间线条目",
//! phase two): the `extension_timeline_items` table's queries, used by the
//! gateway (`gateway/methods/timeline.rs`) and `extensions_timeline_items`.
//!
//! Owner after K2: B2.
//!
//! Rules: one row per (conversation, instance, kind, item id); appending an
//! existing item replaces `data` and `updated_at` and keeps `created_at`
//! (its place in the timeline); deleting a conversation cascades; an
//! uninstall, and the removal of a development link, delete the instance's
//! rows (the installer does, under the lock that keeps the id from coming
//! back meanwhile: `codeg-harness` `transition::remove_timeline_items`);
//! items are listed in `created_at` order, then by row id. Every change
//! emits `extensions://timeline-changed`.
//!
//! The crate-private functions take the database connection and the
//! emitter rather than the [`ExtensionHost`]: the gateway's handlers only
//! hold `HostServices`. They are written for any writer, not just the two
//! methods: an item is (instance, kind, id, data), with the per-conversation
//! cap given by the caller, so the host can later keep items of its own
//! (deltas D80: a hook's lasting trace) under a kind no extension declares.

use chrono::{DateTime, Utc};
use codeg_extension::api::timeline::TimelineItem;
use codeg_extension::ids::InstanceId;
use codeg_extension::mounts::{TimelineChanged, TIMELINE_CHANGED_EVENT};
use codeg_extension::{ExtError, ExtResult};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveValue, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbErr,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QueryTrait, SqlErr, TransactionTrait,
};
use serde_json::Value;

use super::ExtensionHost;
use crate::db::entities::{conversation, extension_timeline_items};
use crate::web::event_bridge::{emit_event, EventEmitter};

/// The extension items of a conversation, oldest first. Items of instances
/// that are not active now are listed too (their renderer shows a
/// placeholder until the extension is back).
///
/// Errors: `invalid_params` (an id that is not a number), `internal`
/// (database).
pub async fn list_items(
    host: &ExtensionHost,
    conversation_id: &str,
) -> ExtResult<Vec<TimelineItem>> {
    let conversation_id = parse_conversation_id(conversation_id)?;
    list(&host.services().db.conn, conversation_id).await
}

/// Removes every item `instance` keeps, in every conversation (on
/// uninstall). Returns how many rows went.
///
/// Errors: `internal` (database).
pub async fn remove_for_instance(host: &ExtensionHost, instance: &InstanceId) -> ExtResult<u64> {
    remove_for_instance_until(host, instance, Utc::now()).await
}

/// Removes the items `instance` keeps that were last written at or before
/// `until`, in every conversation, and tells the clients of each
/// conversation that lost any: an item written after `until` (a new one, or
/// an old one written again) stays. Returns how many rows went. (The
/// uninstall and unlink paths delete inside the installer instead.)
///
/// Errors: `internal` (database).
pub async fn remove_for_instance_until(
    host: &ExtensionHost,
    instance: &InstanceId,
    until: DateTime<Utc>,
) -> ExtResult<u64> {
    let services = host.services();
    let removed = delete_for_instance(&services.db.conn, instance, until).await?;
    for conversation_id in &removed.conversations {
        emit_changed(&services.emitter, *conversation_id);
    }
    Ok(removed.rows)
}

// ---------------------------------------------------------------------------
// Queries (crate-private: the gateway's handlers, and later host writers)
// ---------------------------------------------------------------------------

/// What [`delete_for_instance`] removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RemovedItems {
    /// Rows deleted.
    pub rows: u64,
    /// The conversations that had any of them, each once.
    pub conversations: Vec<i32>,
}

/// A conversation id as the extension API and the frontend write it: a
/// positive decimal number.
///
/// Errors: `invalid_params`.
pub(crate) fn parse_conversation_id(raw: &str) -> ExtResult<i32> {
    let digits = !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit());
    match raw.parse::<i32>() {
        Ok(id) if digits && id > 0 => Ok(id),
        _ => Err(ExtError::invalid_params(format!(
            "`conversationId` must be a decimal id, got {raw:?}"
        ))),
    }
}

/// Adds the item (`conversation_id`, `instance`, `kind`, `item_id`) or
/// replaces its data. Returns `true` when it is new.
///
/// One transaction: the existing row is updated in place (`data`,
/// `updated_at`; `created_at` stays); the conversation must exist and not
/// be deleted (`not_found`, the update rolled back); a new row is refused
/// with `rate_limited` when `instance` already keeps `max_items` items in
/// this conversation (other instances' rows do not count). The update runs
/// first, so it takes SQLite's write lock before any read: two writers of
/// one instance cannot both pass the cap, and no read is stale by the time
/// the transaction writes. Emits nothing (the caller does, after it
/// returns). Errors: `not_found`, `rate_limited`, `internal`
/// (database).
pub(crate) async fn upsert(
    conn: &DatabaseConnection,
    conversation_id: i32,
    instance: &InstanceId,
    kind: &str,
    item_id: &str,
    data: &Value,
    max_items: usize,
) -> ExtResult<bool> {
    let text = serde_json::to_string(data)
        .map_err(|error| ExtError::invalid_params(format!("the data is not JSON: {error}")))?;
    let instance_id = instance.to_string();
    let now = chrono::Utc::now();

    let txn = conn.begin().await.map_err(db_error)?;
    // A write first: it takes SQLite's write lock, so the reads below see
    // what no other writer can change before this commits (a read first
    // would make the later write fail with a busy snapshot when another
    // connection wrote in between).
    let updated = extension_timeline_items::Entity::update_many()
        .col_expr(
            extension_timeline_items::Column::Data,
            Expr::value(text.clone()),
        )
        .col_expr(
            extension_timeline_items::Column::UpdatedAt,
            Expr::value(now),
        )
        .filter(extension_timeline_items::Column::ConversationId.eq(conversation_id))
        .filter(extension_timeline_items::Column::InstanceId.eq(instance_id.as_str()))
        .filter(extension_timeline_items::Column::Kind.eq(kind))
        .filter(extension_timeline_items::Column::ItemId.eq(item_id))
        .exec(&txn)
        .await
        .map_err(|error| write_error(error, conversation_id))?;
    if !conversation_exists(&txn, conversation_id).await? {
        txn.rollback().await.map_err(db_error)?;
        return Err(missing_conversation(conversation_id));
    }
    if updated.rows_affected > 0 {
        txn.commit().await.map_err(db_error)?;
        return Ok(false);
    }

    let kept = extension_timeline_items::Entity::find()
        .filter(extension_timeline_items::Column::ConversationId.eq(conversation_id))
        .filter(extension_timeline_items::Column::InstanceId.eq(instance_id.as_str()))
        .count(&txn)
        .await
        .map_err(db_error)?;
    if kept >= max_items as u64 {
        txn.rollback().await.map_err(db_error)?;
        return Err(ExtError::rate_limited(format!(
            "the extension already keeps {kept} items in conversation {conversation_id}; \
             at most {max_items} are allowed (replacing one of them still works)"
        )));
    }

    extension_timeline_items::Entity::insert(extension_timeline_items::ActiveModel {
        id: ActiveValue::NotSet,
        conversation_id: ActiveValue::Set(conversation_id),
        instance_id: ActiveValue::Set(instance_id),
        kind: ActiveValue::Set(kind.to_owned()),
        item_id: ActiveValue::Set(item_id.to_owned()),
        data: ActiveValue::Set(text),
        created_at: ActiveValue::Set(now),
        updated_at: ActiveValue::Set(now),
    })
    .exec(&txn)
    .await
    .map_err(|error| write_error(error, conversation_id))?;
    txn.commit().await.map_err(db_error)?;
    Ok(true)
}

/// Removes the one item (`conversation_id`, `instance`, `kind`, `item_id`).
/// Returns whether there was one. Emits nothing.
///
/// Errors: `internal` (database).
pub(crate) async fn delete_one(
    conn: &DatabaseConnection,
    conversation_id: i32,
    instance: &InstanceId,
    kind: &str,
    item_id: &str,
) -> ExtResult<bool> {
    let result = extension_timeline_items::Entity::delete_many()
        .filter(extension_timeline_items::Column::ConversationId.eq(conversation_id))
        .filter(extension_timeline_items::Column::InstanceId.eq(instance.to_string()))
        .filter(extension_timeline_items::Column::Kind.eq(kind))
        .filter(extension_timeline_items::Column::ItemId.eq(item_id))
        .exec(conn)
        .await
        .map_err(db_error)?;
    Ok(result.rows_affected > 0)
}

/// The conversation's items, by `created_at`, then row id. A row whose data
/// is not JSON, or whose instance is not an instance id, is skipped (and
/// logged): one bad row never hides the others.
///
/// Errors: `internal` (database).
pub(crate) async fn list(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> ExtResult<Vec<TimelineItem>> {
    let rows = extension_timeline_items::Entity::find()
        .filter(extension_timeline_items::Column::ConversationId.eq(conversation_id))
        .order_by_asc(extension_timeline_items::Column::CreatedAt)
        .order_by_asc(extension_timeline_items::Column::Id)
        .all(conn)
        .await
        .map_err(db_error)?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let instance = match row.instance_id.parse::<InstanceId>() {
            Ok(instance) => instance,
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::extensions::contributions",
                    row = row.id,
                    instance = %row.instance_id,
                    "skipped a timeline item with an invalid instance id: {error}"
                );
                continue;
            }
        };
        let data = match serde_json::from_str::<Value>(&row.data) {
            Ok(data) => data,
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::extensions::contributions",
                    row = row.id,
                    instance = %row.instance_id,
                    "skipped a timeline item whose data is not JSON: {error}"
                );
                continue;
            }
        };
        items.push(TimelineItem {
            conversation_id: row.conversation_id.to_string(),
            instance,
            kind: row.kind,
            id: row.item_id,
            data,
            created_at: row.created_at.timestamp_millis(),
            updated_at: row.updated_at.timestamp_millis(),
        });
    }
    Ok(items)
}

/// Removes the rows of `instance` last written at or before `until`, in
/// one `DELETE … RETURNING conversation_id` statement (atomic, no read
/// before the write, and only the conversation ids come back, never the
/// data). Emits nothing. (SeaORM's own `exec_with_returning` needs a feature
/// for SQLite that this build leaves off, as `srn_web_service` notes.)
///
/// Errors: `internal` (database).
pub(crate) async fn delete_for_instance(
    conn: &DatabaseConnection,
    instance: &InstanceId,
    until: DateTime<Utc>,
) -> ExtResult<RemovedItems> {
    let mut query = extension_timeline_items::Entity::delete_many()
        .filter(extension_timeline_items::Column::InstanceId.eq(instance.to_string()))
        .filter(extension_timeline_items::Column::UpdatedAt.lte(until))
        .into_query();
    query.returning_col(extension_timeline_items::Column::ConversationId);
    let statement = conn.get_database_backend().build(&query);
    let rows = conn.query_all_raw(statement).await.map_err(db_error)?;
    let mut conversations = Vec::with_capacity(rows.len());
    for row in &rows {
        conversations.push(
            row.try_get::<i32>("", "conversation_id")
                .map_err(db_error)?,
        );
    }
    conversations.sort_unstable();
    conversations.dedup();
    Ok(RemovedItems {
        rows: rows.len() as u64,
        conversations,
    })
}

/// Tells the clients that `conversation_id`'s items changed
/// ([`TIMELINE_CHANGED_EVENT`]): they read them again.
pub(crate) fn emit_changed(emitter: &EventEmitter, conversation_id: i32) {
    emit_event(
        emitter,
        TIMELINE_CHANGED_EVENT,
        TimelineChanged {
            conversation_id: conversation_id.to_string(),
        },
    );
}

/// Whether the conversation row exists and is not (soft) deleted.
async fn conversation_exists(txn: &DatabaseTransaction, conversation_id: i32) -> ExtResult<bool> {
    let found = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .count(txn)
        .await
        .map_err(db_error)?;
    Ok(found > 0)
}

fn missing_conversation(conversation_id: i32) -> ExtError {
    ExtError::not_found(format!("no conversation {conversation_id}"))
}

/// A write's error: the foreign key failing means the conversation went
/// away meanwhile (`not_found`), not a database fault.
fn write_error(error: DbErr, conversation_id: i32) -> ExtError {
    match error.sql_err() {
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => missing_conversation(conversation_id),
        _ => db_error(error),
    }
}

fn db_error(error: DbErr) -> ExtError {
    ExtError::internal(format!("extension timeline items: {error}"))
}

#[cfg(test)]
mod tests {
    use codeg_extension::api::timeline::MAX_TIMELINE_ITEMS_PER_CONVERSATION;
    use codeg_extension::testing::instance;
    use codeg_extension::ExtErrorCode;
    use serde_json::json;

    use super::*;
    use crate::db::test_helpers::{seed_conversation, seed_folder};
    use crate::extensions::gateway::testkit::fixture;
    use crate::models::AgentType;

    const CAP: usize = MAX_TIMELINE_ITEMS_PER_CONVERSATION;

    #[tokio::test]
    async fn timeline_store_lists_items_in_creation_order() {
        // Three appends across two instances in one conversation: listed by
        // `created_at`, then row id; a replace keeps the item's place.
        let fx = fixture().await;
        let conn = &fx.state.db.conn;
        let folder = seed_folder(&fx.state.db, "/tmp/ext-b2-order").await;
        let chat = seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await;
        let other = seed_conversation(&fx.state.db, folder, AgentType::Codex).await;
        let board = instance("acme.board");
        let review = instance("acme.review");

        assert!(
            upsert(conn, chat, &board, "report", "a", &json!({ "n": 1 }), CAP)
                .await
                .expect("first")
        );
        assert!(
            upsert(conn, chat, &review, "verdict", "v", &json!("ok"), CAP)
                .await
                .expect("second")
        );
        assert!(
            upsert(conn, chat, &board, "report", "b", &json!([1, 2]), CAP)
                .await
                .expect("third")
        );
        assert!(
            upsert(conn, other, &board, "report", "a", &json!(null), CAP)
                .await
                .expect("another conversation")
        );
        // Replacing the first item keeps it first.
        assert!(
            !upsert(conn, chat, &board, "report", "a", &json!({ "n": 2 }), CAP)
                .await
                .expect("replace")
        );

        let items = list(conn, chat).await.expect("list");
        let order: Vec<(&str, &str)> = items
            .iter()
            .map(|item| (item.kind.as_str(), item.id.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![("report", "a"), ("verdict", "v"), ("report", "b")]
        );
        assert_eq!(items[0].data, json!({ "n": 2 }));
        assert_eq!(items[0].instance, board);
        assert_eq!(items[1].instance, review);
        assert_eq!(items[0].conversation_id, chat.to_string());
        assert!(items[0].created_at <= items[0].updated_at);
        assert!(items
            .windows(2)
            .all(|pair| pair[0].created_at <= pair[1].created_at));

        // Through the host, as `extensions_timeline_items` reads them.
        let read = list_items(&fx.state.extensions, &chat.to_string())
            .await
            .expect("list_items");
        assert_eq!(read, items);
        let bad = list_items(&fx.state.extensions, "12a")
            .await
            .expect_err("not a number");
        assert!(bad.is(ExtErrorCode::InvalidParams));
        assert!(list_items(&fx.state.extensions, "999999")
            .await
            .expect("no such conversation")
            .is_empty());

        // A row whose data is not JSON is skipped, not an error.
        extension_timeline_items::Entity::update_many()
            .col_expr(
                extension_timeline_items::Column::Data,
                Expr::value("{not json".to_owned()),
            )
            .filter(extension_timeline_items::Column::ItemId.eq("b"))
            .exec(conn)
            .await
            .expect("corrupt a row");
        let left = list(conn, chat).await.expect("list");
        assert_eq!(left.len(), 2);
    }

    #[tokio::test]
    async fn timeline_store_deleting_a_conversation_removes_its_items() {
        // The foreign key cascades: no orphan rows after the conversation
        // row is deleted.
        let fx = fixture().await;
        let conn = &fx.state.db.conn;
        let folder = seed_folder(&fx.state.db, "/tmp/ext-b2-cascade").await;
        let gone = seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await;
        let kept = seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await;
        let board = instance("acme.board");
        for id in ["a", "b"] {
            upsert(conn, gone, &board, "report", id, &json!(1), CAP)
                .await
                .expect("append");
        }
        upsert(conn, kept, &board, "report", "a", &json!(1), CAP)
            .await
            .expect("append");

        conversation::Entity::delete_by_id(gone)
            .exec(conn)
            .await
            .expect("delete the conversation");

        let rows = extension_timeline_items::Entity::find()
            .all(conn)
            .await
            .expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conversation_id, kept);

        // Appending to it now is `not_found`, and writes nothing.
        let error = upsert(conn, gone, &board, "report", "c", &json!(1), CAP)
            .await
            .expect_err("deleted conversation");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");
        assert_eq!(
            extension_timeline_items::Entity::find()
                .count(conn)
                .await
                .expect("count"),
            1
        );
    }

    #[tokio::test]
    async fn timeline_store_uninstall_removes_only_that_instances_items() {
        // `remove_for_instance(acme.a)` leaves `acme.b`'s and `dev:acme.a`'s
        // rows.
        let fx = fixture().await;
        let conn = &fx.state.db.conn;
        let folder = seed_folder(&fx.state.db, "/tmp/ext-b2-uninstall").await;
        let first = seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await;
        let second = seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await;
        let a = instance("acme.a");
        let b = instance("acme.b");
        let dev_a = instance("dev:acme.a");
        for chat in [first, second] {
            for (who, id) in [(&a, "x"), (&a, "y"), (&b, "x"), (&dev_a, "x")] {
                upsert(conn, chat, who, "report", id, &json!(1), CAP)
                    .await
                    .expect("append");
            }
        }
        let mut events = fx.state.event_broadcaster.subscribe();

        let removed = remove_for_instance(&fx.state.extensions, &a)
            .await
            .expect("remove");
        assert_eq!(removed, 4);

        let left: Vec<String> = extension_timeline_items::Entity::find()
            .all(conn)
            .await
            .expect("rows")
            .into_iter()
            .map(|row| row.instance_id)
            .collect();
        assert_eq!(left.len(), 4);
        assert!(left.iter().all(|id| id == "acme.b" || id == "dev:acme.a"));

        // One timeline-changed per conversation that lost items.
        let mut changed = Vec::new();
        while let Ok(event) = events.try_recv() {
            if event.channel == TIMELINE_CHANGED_EVENT {
                let payload: TimelineChanged =
                    serde_json::from_value((*event.payload).clone()).expect("a payload");
                changed.push(payload.conversation_id);
            }
        }
        changed.sort();
        let mut expected = vec![first.to_string(), second.to_string()];
        expected.sort();
        assert_eq!(changed, expected);

        // Nothing left of it: a second removal is a no-op without events.
        assert_eq!(
            remove_for_instance(&fx.state.extensions, &a)
                .await
                .expect("remove again"),
            0
        );
        assert!(events.try_recv().is_err());

        // An item written after the cut-off (a reinstall's) stays.
        let cutoff = Utc::now();
        upsert(conn, first, &a, "report", "new", &json!(1), CAP)
            .await
            .expect("append after the cut-off");
        assert_eq!(
            remove_for_instance_until(&fx.state.extensions, &a, cutoff)
                .await
                .expect("remove until"),
            0
        );
        assert_eq!(
            extension_timeline_items::Entity::find()
                .filter(extension_timeline_items::Column::InstanceId.eq("acme.a"))
                .count(conn)
                .await
                .expect("count"),
            1
        );
    }
}
