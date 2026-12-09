//! The owner's words reach the work as they wrote them: each dispatch and
//! each handed-on message keeps the inputs it was made from (its handoff
//! bundle), versioned as more are added to a dispatch.
//!
//! The assistants' run data from before is not carried over: nothing kept the
//! inputs a dispatch was made from, so an old dispatch has no bundle to read
//! and there is one flow only. The assistants themselves, their settings,
//! their directories, the owner's profile, the rules' state and the routines
//! stay; everything they were doing is cleared.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, ConnectionTrait, DatabaseTransaction,
    DbBackend, EntityTrait, IntoActiveModel, QueryFilter, Set, Statement, TransactionTrait,
};
use sea_orm_migration::prelude::*;

use super::m20261125_000001_personal_agent::add_column;
use crate::db::entities::canvas_node::{self, CanvasNodeKind};
use crate::db::entities::{app_metadata, opened_tab};

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "personal_agent_handoff_source" (
    "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
    "holder_kind" text NOT NULL,
    "holder_id" integer NOT NULL,
    "seq" integer NOT NULL,
    "version" integer NOT NULL,
    "kind" text NOT NULL,
    "author" text NOT NULL,
    "input_ref" text NOT NULL,
    "body" text NOT NULL,
    "blocks" text NULL,
    "created_at" timestamp_with_timezone_text NOT NULL
)"#;

const INDEXES: &[&str] = &[
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx_personal_agent_handoff_source_ref" ON "personal_agent_handoff_source" ("holder_kind", "holder_id", "input_ref")"#,
    r#"CREATE INDEX IF NOT EXISTS "idx_personal_agent_handoff_source_version" ON "personal_agent_handoff_source" ("holder_kind", "holder_id", "version")"#,
];

const COLUMNS: &[(&str, &str, &str)] = &[
    ("personal_agent_dispatch", "bundle_version", "integer NULL"),
    ("personal_agent_dispatch", "delivered_version", "integer NULL"),
    ("personal_agent_dispatch", "sending_version", "integer NULL"),
    ("personal_agent_dispatch", "sending_op", "text NULL"),
    ("personal_agent_dispatch", "sending_run_seq", "integer NULL"),
    ("personal_agent_dispatch", "send_failed_version", "integer NULL"),
    ("personal_agent_dispatch", "notes", "text NULL"),
    ("personal_agent_message", "has_bundle", "boolean NOT NULL DEFAULT FALSE"),
    ("personal_agent_verification", "bundle_version", "integer NULL"),
    ("personal_agent_verification", "accepted_unverified", "boolean NOT NULL DEFAULT FALSE"),
];

/// Cleared whole: what the assistants said and did, and every record of it.
/// The history index goes by its documents (the delete trigger takes each
/// out of the full-text table; clearing that table directly would leave the
/// external-content index malformed).
const CLEARED: &[&str] = &[
    "personal_agent_timeline",
    "personal_agent_batch",
    "personal_agent_message",
    "personal_agent_thread",
    "personal_agent_dispatch",
    "personal_agent_verification",
    "personal_agent_check",
    "personal_agent_event",
    "personal_agent_action",
    "personal_agent_signal",
    "personal_agent_item",
    "personal_agent_watch",
    "personal_agent_watch_name",
    "personal_agent_plan",
    "personal_agent_plan_step",
    "personal_agent_routine_run",
    "personal_agent_brief",
    "personal_agent_segment",
    "personal_agent_activity",
    "personal_agent_history_doc",
    "personal_agent_history_cursor",
    "personal_agent_handoff_source",
];

/// The rules codeg scans for (`personal_agent::rules::SCANNED`), written out
/// so the migration keeps meaning what it meant when it was written.
const SCANNED_RULES: &[&str] = &[
    "failed",
    "review",
    "session",
    "pr_review",
    "uncommitted",
    "idle",
    "behind",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        // A write first: the transaction holds the write lock from its start.
        txn.execute_unprepared("UPDATE seaql_migrations SET version = version WHERE 0")
            .await?;
        txn.execute_unprepared(TABLE).await?;
        for sql in INDEXES {
            txn.execute_unprepared(sql).await?;
        }
        for (table, column, decl) in COLUMNS {
            add_column(&txn, table, column, decl).await?;
        }
        clear_run_data(&txn).await?;
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared("DROP TABLE IF EXISTS personal_agent_handoff_source")
            .await?;
        for (table, column, _) in COLUMNS {
            conn.execute_unprepared(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
                .await?;
        }
        Ok(())
    }
}

/// Clear the assistants' run data (what they said, did and were doing), and
/// keep what they are: the assistants and their settings, the owner's
/// profile, the rules' state, the routines. Runs again unharmed when the
/// migration is interrupted after it and before it is registered: it runs
/// before the engine starts, so nothing new was written in between.
async fn clear_run_data(txn: &DatabaseTransaction) -> Result<(), DbErr> {
    let now = chrono::Utc::now();
    let stamp = now.to_rfc3339();
    for table in CLEARED {
        txn.execute_unprepared(&format!("DELETE FROM {table}")).await?;
    }
    // The cards the owner turned off for one object of a rule stay (muted or
    // dismissed): without them those cards come back. Nothing they pointed
    // at is left.
    txn.execute_unprepared(
        "DELETE FROM personal_agent_notice \
         WHERE NOT (kind = 'rule' AND state IN ('muted', 'dismissed'))",
    )
    .await?;
    txn.execute_unprepared(
        "UPDATE personal_agent_notice SET timeline_id = NULL, batch_id = NULL",
    )
    .await?;
    txn.execute_unprepared("UPDATE personal_agent SET unread_mark = FALSE")
        .await?;

    // A rule is lowered after the owner turns down its last three cards
    // counted from its own record's `reset_at`. Only the turned-down cards
    // were kept, so the count starts again now.
    for rule in SCANNED_RULES {
        reset_rule(txn, rule, &stamp).await?;
    }

    // An event routine that reads the board's signals: their record of what
    // was seen is gone, so an old task's state could pass for news. Paused
    // until the owner says it is still wanted; resuming takes up the signals
    // from then on. The forge's and the timed ones read nothing cleared.
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "UPDATE personal_agent_routine SET enabled = FALSE, paused_reason = 'upgrade', \
         updated_at = ? WHERE trigger = 'event' AND enabled = TRUE \
         AND COALESCE(event_kind, '') != 'forge_issue' AND deleted_at IS NULL",
        [now.into()],
    ))
    .await?;

    // The board's tasks are the board's own from now on.
    txn.execute_unprepared(
        "UPDATE work_task SET personal_agent_dispatch_id = NULL \
         WHERE personal_agent_dispatch_id IS NOT NULL",
    )
    .await?;
    txn.execute_unprepared(
        "UPDATE work_task_event SET payload = CASE \
           WHEN json_remove(payload, '$.personal_agent_dispatch') = '{}' THEN NULL \
           ELSE json_remove(payload, '$.personal_agent_dispatch') END \
         WHERE payload IS NOT NULL AND json_valid(payload) \
           AND json_type(payload, '$.personal_agent_dispatch') IS NOT NULL",
    )
    .await?;

    // The assistants' brain conversations, deleted as the sidebar deletes a
    // conversation: their tabs and canvas references go with them. Each
    // assistant starts a new one when it next runs.
    let rows = txn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT id FROM conversation WHERE kind = 'personal' AND deleted_at IS NULL"
                .to_owned(),
        ))
        .await?;
    let brains: Vec<i32> = rows
        .iter()
        .map(|r| r.try_get_by_index::<i32>(0))
        .collect::<Result<_, _>>()?;
    if !brains.is_empty() {
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE conversation SET deleted_at = ? WHERE kind = 'personal' AND deleted_at IS NULL",
            [now.into()],
        ))
        .await?;
        // A failure reads as the services' own did (their `DbError` shown).
        delete_conversations_tabs(txn, &brains)
            .await
            .map_err(|e| DbErr::Custom(format!("database error: {e}")))?;
        prune_canvas_for_conversations(txn, &brains)
            .await
            .map_err(|e| DbErr::Custom(format!("database error: {e}")))?;
    }
    Ok(())
}

/// Write `reset_at` into rule `rule`'s own record (its row with no object),
/// made when it has none; the rest of the record is kept.
async fn reset_rule(txn: &DatabaseTransaction, rule: &str, stamp: &str) -> Result<(), DbErr> {
    let now = chrono::Utc::now();
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id, data FROM personal_agent_rule_state WHERE rule = ? AND object = ''",
            [rule.into()],
        ))
        .await?;
    match row {
        Some(row) => {
            let id: i32 = row.try_get("", "id")?;
            let data: Option<String> = row.try_get("", "data")?;
            let mut record = data
                .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
                .filter(|v| v.is_object())
                .unwrap_or_else(|| serde_json::json!({}));
            record["reset_at"] = serde_json::json!(stamp);
            txn.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE personal_agent_rule_state SET data = ?, updated_at = ? WHERE id = ?",
                [record.to_string().into(), now.into(), id.into()],
            ))
            .await?;
        }
        None => {
            let record = serde_json::json!({ "reset_at": stamp });
            txn.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO personal_agent_rule_state \
                 (rule, object, bot_id, first_seen_at, last_seen_at, data, created_at, updated_at) \
                 VALUES (?, '', NULL, ?, ?, ?, ?, ?)",
                [
                    rule.into(),
                    now.into(),
                    now.into(),
                    record.to_string().into(),
                    now.into(),
                    now.into(),
                ],
            ))
            .await?;
        }
    }
    Ok(())
}

// What the sidebar's delete does to a conversation's tabs and canvas
// references (`db::service::tab_service::delete_conversations_tabs_in` and
// `db::service::canvas_service::prune_for_conversations_in`, with the
// `app_metadata` reads and writes they make), as they were when this
// migration was written, frozen here: the schema crate cannot call the
// services.

/// `app_metadata` key of the open tabs' version.
const OPENED_TABS_VERSION_KEY: &str = "opened_tabs_version";
/// `app_metadata` key of the canvas' revision.
const CANVAS_REVISION_KEY: &str = "canvas_revision";

/// Close every tab of `conversation_ids` and bump the tabs' version.
async fn delete_conversations_tabs(
    txn: &DatabaseTransaction,
    conversation_ids: &[i32],
) -> Result<(), DbErr> {
    if conversation_ids.is_empty() {
        return Ok(());
    }
    opened_tab::Entity::delete_many()
        .filter(opened_tab::Column::ConversationId.is_in(conversation_ids.to_vec()))
        .exec(txn)
        .await?;
    let next = metadata_counter(txn, OPENED_TABS_VERSION_KEY).await? + 1;
    upsert_metadata(txn, OPENED_TABS_VERSION_KEY, &next.to_string()).await
}

/// Take `conversation_ids` off every canvas board: delete the nodes bound to
/// them, drop them from every custom region's members, and bump the
/// canvas' revision when anything changed. The revision row is touched
/// first, so the transaction claims the writer lock before it reads.
async fn prune_canvas_for_conversations(
    txn: &DatabaseTransaction,
    conversation_ids: &[i32],
) -> Result<(), DbErr> {
    if conversation_ids.is_empty() {
        return Ok(());
    }
    let touched = app_metadata::Entity::update_many()
        .col_expr(
            app_metadata::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(Utc::now()),
        )
        .filter(app_metadata::Column::Key.eq(CANVAS_REVISION_KEY))
        .exec(txn)
        .await?;
    if touched.rows_affected == 0 {
        upsert_metadata(txn, CANVAS_REVISION_KEY, "0").await?;
    }

    let doomed = canvas_node::Entity::find()
        .filter(canvas_node::Column::ConversationId.is_in(conversation_ids.iter().copied()))
        .all(txn)
        .await?;
    let deleted_ids: Vec<i32> = doomed.iter().map(|n| n.id).collect();
    if !deleted_ids.is_empty() {
        canvas_node::Entity::delete_many()
            .filter(canvas_node::Column::Id.is_in(deleted_ids.iter().copied()))
            .exec(txn)
            .await?;
    }

    let customs = canvas_node::Entity::find()
        .filter(canvas_node::Column::Kind.eq(CanvasNodeKind::Custom))
        .all(txn)
        .await?;
    let mut updated = false;
    let now = Utc::now();
    for region in customs {
        let members: Vec<i32> = region
            .member_ids
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<i32>>(s).ok())
            .unwrap_or_default();
        let next: Vec<i32> = members
            .iter()
            .copied()
            .filter(|m| !conversation_ids.contains(m))
            .collect();
        if next.len() == members.len() {
            continue;
        }
        let mut active = region.into_active_model();
        active.member_ids = Set(Some(
            serde_json::to_string(&next).unwrap_or_else(|_| "[]".to_string()),
        ));
        active.updated_at = Set(now);
        active.update(txn).await?;
        updated = true;
    }

    if deleted_ids.is_empty() && !updated {
        return Ok(());
    }
    let next = metadata_counter(txn, CANVAS_REVISION_KEY).await? + 1;
    upsert_metadata(txn, CANVAS_REVISION_KEY, &next.to_string()).await
}

/// A counter kept in `app_metadata`; missing or unreadable reads as 0.
async fn metadata_counter(txn: &DatabaseTransaction, key: &str) -> Result<i64, DbErr> {
    let row = app_metadata::Entity::find()
        .filter(app_metadata::Column::Key.eq(key))
        .filter(app_metadata::Column::DeletedAt.is_null())
        .one(txn)
        .await?;
    Ok(row.and_then(|m| m.value.parse::<i64>().ok()).unwrap_or(0))
}

/// Write `value` under `key` in `app_metadata`, made when it is not there.
async fn upsert_metadata(txn: &DatabaseTransaction, key: &str, value: &str) -> Result<(), DbErr> {
    let now = Utc::now();
    app_metadata::Entity::insert(app_metadata::ActiveModel {
        id: NotSet,
        key: Set(key.to_string()),
        value: Set(value.to_string()),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: NotSet,
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::column(app_metadata::Column::Key)
            .update_columns([app_metadata::Column::Value, app_metadata::Column::UpdatedAt])
            .to_owned(),
    )
    .exec(txn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    async fn names(conn: &DatabaseConnection, sql: &str) -> Vec<String> {
        conn.query_all_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned()))
            .await
            .expect("query")
            .into_iter()
            .map(|r| r.try_get_by_index::<String>(0).expect("text"))
            .collect()
    }

    async fn count(conn: &DatabaseConnection, sql: &str) -> i64 {
        conn.query_one_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned()))
            .await
            .expect("query")
            .expect("row")
            .try_get_by_index::<i64>(0)
            .expect("count")
    }

    /// The database as the release before this one left it, with the
    /// assistants at work: run data in each table, a board task one of them
    /// dispatched, a rule the owner muted for one object and one card they
    /// acted on, routines of each kind, a brain conversation open in a tab
    /// and pinned on the canvas.
    async fn released_at_work() -> DatabaseConnection {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let idx = <Migrator as MigratorTrait>::migrations()
            .iter()
            .position(|m| m.name().contains("m20261201_000001_personal_agent_handoff"))
            .expect("migration is registered");
        Migrator::up(&conn, Some(idx as u32)).await.expect("released");
        let at = "'2026-11-20T00:00:00Z'";
        for sql in [
            format!(
                "INSERT INTO personal_agent (id, avatar, created_at, updated_at, unread_mark, \
                 work_agent_type, work_agent_options, work_label_snapshot) \
                 VALUES (1, '{{}}', {at}, {at}, TRUE, 'codex', '{{}}', '{{}}')"
            ),
            format!(
                "INSERT INTO personal_agent_timeline (id, kind, body, created_at, updated_at, bot_id) \
                 VALUES (7, 'owner', 'fix the login page', {at}, {at}, 1)"
            ),
            format!(
                "INSERT INTO personal_agent_dispatch (id, mode, work_snapshot, title, prompt, state, \
                 created_at, updated_at, bot_id) VALUES (3, 'task', '{{}}', 'Login', 'fix it', \
                 'running', {at}, {at}, 1)"
            ),
            format!(
                "INSERT INTO personal_agent_signal (kind, key, facts, created_at) \
                 VALUES ('task', 'task:1:1:review', '{{}}', {at})"
            ),
            format!(
                "INSERT INTO personal_agent_history_doc (source, ref_id, part, role, body, weight, at) \
                 VALUES ('timeline', 7, 'body', 'owner', 'fix the login page', 1, {at})"
            ),
            format!(
                "INSERT INTO personal_agent_notice (id, kind, level, state, timeline_id, batch_id, payload, \
                 created_at, updated_at, bot_id) VALUES (1, 'rule', 'low', 'muted', 7, 2, '{{}}', {at}, {at}, 1)"
            ),
            format!(
                "INSERT INTO personal_agent_notice (id, kind, level, state, payload, created_at, updated_at, bot_id) \
                 VALUES (2, 'rule', 'low', 'acted', '{{}}', {at}, {at}, 1)"
            ),
            format!(
                "INSERT INTO personal_agent_notice (id, kind, level, state, payload, created_at, updated_at, bot_id) \
                 VALUES (3, 'acceptance', 'normal', 'open', '{{}}', {at}, {at}, 1)"
            ),
            format!(
                "INSERT INTO personal_agent_rule_state (rule, object, first_seen_at, last_seen_at, data, \
                 created_at, updated_at) VALUES ('failed', '', {at}, {at}, '{{\"quiet_since\":null,\"keep\":1}}', {at}, {at})"
            ),
            format!(
                "INSERT INTO personal_agent_routine (id, bot_id, title, what, kind, trigger, event_kind, \
                 enabled, source, created_at, updated_at) VALUES \
                 (1, 1, 'On review', 'look', 'dispatch', 'event', 'task_review', TRUE, 'owner', {at}, {at}), \
                 (2, 1, 'Issues', 'look', 'dispatch', 'event', 'forge_issue', TRUE, 'owner', {at}, {at}), \
                 (3, 1, 'Daily', 'look', 'dispatch', 'schedule', NULL, TRUE, 'owner', {at}, {at}), \
                 (4, 1, 'Off', 'look', 'dispatch', 'event', 'task_failed', FALSE, 'owner', {at}, {at})"
            ),
            "UPDATE personal_agent_routine SET paused_reason = 'owner' WHERE id = 4".to_string(),
            format!(
                "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) \
                 VALUES (1, 'app', '/tmp/codeg-handoff-migration', {at}, {at}, {at})"
            ),
            format!(
                "INSERT INTO work_task (id, folder_id, title, config, status, run_seq, sort_order, \
                 created_at, updated_at, personal_agent_dispatch_id) \
                 VALUES (1, 1, 'Login', '{{}}', 'running', 1, 0, {at}, {at}, 3)"
            ),
            format!(
                "INSERT INTO work_task_event (task_id, kind, actor, payload, created_at) VALUES \
                 (1, 'created', 'agent', '{{\"personal_agent_dispatch\":3}}', {at}), \
                 (1, 'note', 'agent', '{{\"personal_agent_dispatch\":3,\"x\":1}}', {at}), \
                 (1, 'other', 'owner', '{{\"y\":2}}', {at})"
            ),
            format!(
                "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
                 message_count, created_at, updated_at) \
                 VALUES (10, 1, FALSE, 'codex', 'completed', 'personal', 0, {at}, {at}), \
                 (11, 1, FALSE, 'codex', 'completed', 'regular', 0, {at}, {at})"
            ),
        ] {
            conn.execute_unprepared(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        conn
    }

    /// Upgrading clears the run data and keeps the assistants, the rules'
    /// muted objects, the routines (an event routine that reads the board's
    /// signals paused), and the board's tasks, no longer the assistants';
    /// the brain conversations are deleted. Run again, it does the same.
    #[tokio::test]
    async fn upgrading_clears_the_run_data() {
        let conn = released_at_work().await;
        Migrator::up(&conn, None).await.expect("upgrade");
        for _ in 0..2 {
            for table in [
                "personal_agent_timeline",
                "personal_agent_dispatch",
                "personal_agent_signal",
                "personal_agent_history_doc",
            ] {
                assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM {table}")).await, 0, "{table}");
            }
            assert_eq!(
                count(
                    &conn,
                    "SELECT COUNT(*) FROM personal_agent_history_fts \
                     WHERE personal_agent_history_fts MATCH 'login'"
                )
                .await,
                0
            );
            assert_eq!(
                names(&conn, "SELECT CAST(id AS TEXT) FROM personal_agent_notice").await,
                vec!["1"]
            );
            assert_eq!(
                count(
                    &conn,
                    "SELECT COUNT(*) FROM personal_agent_notice \
                     WHERE timeline_id IS NULL AND batch_id IS NULL"
                )
                .await,
                1
            );
            assert_eq!(count(&conn, "SELECT COUNT(*) FROM personal_agent WHERE unread_mark").await, 0);
            let failed = names(
                &conn,
                "SELECT data FROM personal_agent_rule_state WHERE rule = 'failed' AND object = ''",
            )
            .await;
            let record: serde_json::Value = serde_json::from_str(&failed[0]).expect("record");
            assert!(record["reset_at"].is_string() && record["keep"] == 1, "{record}");
            assert_eq!(
                count(&conn, "SELECT COUNT(*) FROM personal_agent_rule_state WHERE object = ''").await,
                super::SCANNED_RULES.len() as i64
            );
            assert_eq!(
                names(
                    &conn,
                    "SELECT CAST(id AS TEXT) || ':' || enabled || ':' || COALESCE(paused_reason, '-') \
                     FROM personal_agent_routine ORDER BY id"
                )
                .await,
                vec!["1:0:upgrade", "2:1:-", "3:1:-", "4:0:owner"]
            );
            assert_eq!(
                count(&conn, "SELECT COUNT(*) FROM work_task WHERE personal_agent_dispatch_id IS NOT NULL")
                    .await,
                0
            );
            assert_eq!(
                names(&conn, "SELECT COALESCE(payload, 'NULL') FROM work_task_event ORDER BY id").await,
                vec!["NULL", "{\"x\":1}", "{\"y\":2}"]
            );
            assert_eq!(
                names(
                    &conn,
                    "SELECT CAST(id AS TEXT) FROM conversation WHERE deleted_at IS NOT NULL"
                )
                .await,
                vec!["10"]
            );
            conn.execute_unprepared(
                "DELETE FROM seaql_migrations WHERE version LIKE '%m20261201_000001_personal_agent_handoff%'",
            )
            .await
            .expect("lose the registration");
            Migrator::up(&conn, None).await.expect("run again");
        }
    }

    /// The brain conversations leave the tabs and the canvas as a deleted
    /// conversation does: their tabs close, the node pinned to one goes, a
    /// region keeps its other members, and the tabs' version and the canvas'
    /// revision move on. The other conversation's stay.
    #[tokio::test]
    async fn the_brains_leave_the_tabs_and_the_canvas() {
        let conn = released_at_work().await;
        let at = "'2026-11-20 00:00:00'";
        for sql in [
            format!(
                "INSERT INTO opened_tab (id, folder_id, conversation_id, agent_type, position, \
                 is_active, is_pinned, created_at, updated_at) VALUES \
                 (1, 1, 10, 'codex', 0, TRUE, FALSE, {at}, {at}), \
                 (2, 1, 11, 'codex', 1, FALSE, FALSE, {at}, {at})"
            ),
            format!(
                "INSERT INTO canvas_node (id, board_id, kind, conversation_id, member_ids, \
                 collapsed, grid_columns, grid_rows, x, y, width, height, created_at, updated_at) \
                 VALUES \
                 (1, 1, 'conversation', 10, NULL, 0, 0, 0, 0.0, 0.0, 200.0, 140.0, {at}, {at}), \
                 (2, 1, 'custom', NULL, '[10,11]', 0, 0, 0, 0.0, 0.0, 400.0, 300.0, {at}, {at}), \
                 (3, 1, 'conversation', 11, NULL, 0, 0, 0, 0.0, 0.0, 200.0, 140.0, {at}, {at})"
            ),
        ] {
            conn.execute_unprepared(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        Migrator::up(&conn, None).await.expect("upgrade");
        assert_eq!(
            names(&conn, "SELECT CAST(conversation_id AS TEXT) FROM opened_tab").await,
            vec!["11"]
        );
        assert_eq!(
            names(&conn, "SELECT CAST(id AS TEXT) FROM canvas_node ORDER BY id").await,
            vec!["2", "3"]
        );
        assert_eq!(
            names(&conn, "SELECT member_ids FROM canvas_node WHERE id = 2").await,
            vec!["[11]"]
        );
        for key in ["opened_tabs_version", "canvas_revision"] {
            assert_eq!(
                names(&conn, &format!("SELECT value FROM app_metadata WHERE key = '{key}'")).await,
                vec!["1"],
                "{key}"
            );
        }
    }

    /// Down takes back the table and the columns it added.
    #[tokio::test]
    async fn down_removes_what_it_added() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        Migrator::up(&conn, None).await.expect("migrate");
        let after = <Migrator as MigratorTrait>::migrations()
            .iter()
            .rev()
            .position(|m| m.name().contains("m20261201_000001_personal_agent_handoff"))
            .expect("migration is registered");
        Migrator::down(&conn, Some(after as u32 + 1)).await.expect("down");
        assert!(names(
            &conn,
            "SELECT name FROM sqlite_master WHERE name = 'personal_agent_handoff_source'"
        )
        .await
        .is_empty());
        let columns =
            names(&conn, "SELECT name FROM pragma_table_info('personal_agent_dispatch')").await;
        assert!(!columns.iter().any(|c| c == "bundle_version"));
        Migrator::up(&conn, None).await.expect("up again");
    }
}
