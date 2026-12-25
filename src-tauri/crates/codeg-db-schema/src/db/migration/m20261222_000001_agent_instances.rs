//! Several accounts per agent kind (DESIGN §5, §5B, §5C).
//!
//! - `agent_instance`: the instances added to a kind. A kind's default
//!   instance is its `agent_setting` row and has no row here, so every stored
//!   `agent_type` already names "the default instance" and nothing is
//!   rewritten. The id is the `AgentInstanceId` string `<kind>@<slug>`.
//!   Deleting an instance leaves its row as a tombstone (`removed_at`, home
//!   kept), so an id is never used twice.
//! - A nullable instance column beside the stored agent of every row that
//!   says which agent runs something: a conversation (delegation children
//!   included), an assistant, an automation, a folder's default agent, a chat
//!   channel sender's current agent, a personal assistant's brain and its
//!   work, a brain session segment. NULL = the default instance. `agent_type`
//!   stays as it is.
//! - `idx_conversation_external_agent` counts the instance too: each account
//!   may hold its own copy of one native session, one conversation per
//!   account.
//! - `conversation.instance_pinned`: "Stay on this account" (§5C).
//! - `agent_setting.use_as_backup` / `backup_order`: the default instance's
//!   half of the backup flags `agent_instance` carries (§5C). One order per
//!   kind, default and added instances together: the Accounts list's.
//! - `conversation_instance_move`: one row per move of a conversation to
//!   another instance (§5B), `pending` until it commits or is rolled back.
//!
//! The global "switch accounts automatically on a usage limit" setting is an
//! `app_metadata` key (`agents.auto_switch_on_limit`, absent = off), so it
//! needs nothing here.
//!
//! Safe to run again, like `m20261125_000001_personal_agent`: one
//! transaction, `IF NOT EXISTS` on every table and index, and a column added
//! only when `pragma_table_info` does not list it.

use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement, TransactionTrait};
use sea_orm_migration::prelude::*;

use super::m20261125_000001_personal_agent::add_column;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLES: &[&str] = &[
    // `account_mode`, `share_with` and `home_dir` together are the home
    // policy: `home_dir` is the directory exactly as the user gave it (never
    // resolved: Claude's keychain entry is keyed by the literal path), NULL
    // for one Codeg makes (`agent-homes/<id>`) or for a preset, which lives in
    // the directory of the instance it shares with. `env_json` is the env
    // overlay, a JSON object stored like `agent_setting.env_json`;
    // `secret_refs_json` maps env names to keyring ids, never to values.
    r#"CREATE TABLE IF NOT EXISTS "agent_instance" (
        "id" text NOT NULL PRIMARY KEY,
        "agent_type" text NOT NULL,
        "slug" text NOT NULL,
        "name" text NOT NULL,
        "color" text NULL,
        "account_mode" text NOT NULL,
        "home_dir" text NULL,
        "share_with" text NULL,
        "env_json" text NULL,
        "secret_refs_json" text NULL,
        "model_provider_id" integer NULL,
        "model_provider_protocol" text NULL,
        "model_provider_model" text NULL,
        "enabled" boolean NOT NULL DEFAULT TRUE,
        "use_as_backup" boolean NOT NULL DEFAULT TRUE,
        "backup_order" integer NOT NULL DEFAULT 0,
        "defaults_json" text NULL,
        "favorite_models_json" text NULL,
        "instance_pinned_default" boolean NOT NULL DEFAULT FALSE,
        "created_at" timestamp_with_timezone_text NOT NULL,
        "updated_at" timestamp_with_timezone_text NOT NULL,
        "removed_at" timestamp_with_timezone_text NULL,
        CHECK ("id" = "agent_type" || '@' || "slug")
    )"#,
    // `from_store` / `to_store`: where each side's native session store is
    // (written by the move engine), so reading a segment never depends on
    // the instance still existing. `planned_files`: JSON, every destination
    // path with whether it existed before and what this move published.
    r#"CREATE TABLE IF NOT EXISTS "conversation_instance_move" (
        "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
        "conversation_id" integer NOT NULL,
        "seq" integer NOT NULL,
        "from_instance" text NOT NULL,
        "to_instance" text NOT NULL,
        "from_external_id" text NULL,
        "to_external_id" text NULL,
        "from_store" text NULL,
        "to_store" text NULL,
        "method" text NOT NULL,
        "reason" text NOT NULL,
        "actor" text NOT NULL,
        "status" text NOT NULL,
        "planned_files" text NOT NULL DEFAULT '[]',
        "anchor_item" text NULL,
        "failure_code" text NULL,
        "window_id" text NULL,
        "resets_at" timestamp_with_timezone_text NULL,
        "created_at" timestamp_with_timezone_text NOT NULL,
        "committed_at" timestamp_with_timezone_text NULL,
        "rolled_back_at" timestamp_with_timezone_text NULL,
        FOREIGN KEY ("conversation_id") REFERENCES "conversation" ("id") ON DELETE CASCADE
    )"#,
];

const INDEXES: &[&str] = &[
    // One kind's instances in the Accounts list's order.
    r#"CREATE INDEX IF NOT EXISTS "idx_agent_instance_agent_type" ON "agent_instance" ("agent_type", "backup_order")"#,
    // A conversation's moves in order; segments fold them by `seq`.
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx_conversation_instance_move_seq" ON "conversation_instance_move" ("conversation_id", "seq")"#,
    // Startup rolls back every move still pending.
    r#"CREATE INDEX IF NOT EXISTS "idx_conversation_instance_move_pending" ON "conversation_instance_move" ("status") WHERE "status" = 'pending'"#,
    // The conversations of one added instance (deleting it, rebinding them);
    // the default instance's rows, nearly all of them, stay out.
    r#"CREATE INDEX IF NOT EXISTS "idx_conversation_agent_instance" ON "conversation" ("agent_instance") WHERE "agent_instance" IS NOT NULL"#,
    // One conversation per native session on an account, in place of the init
    // migration's index over the first two columns. SQLite counts NULLs as
    // distinct, so the default instance's rows are held together by its id,
    // the agent type.
    r#"DROP INDEX IF EXISTS "idx_conversation_external_agent""#,
    r#"CREATE UNIQUE INDEX "idx_conversation_external_agent" ON "conversation" ("external_id", "agent_type", COALESCE("agent_instance", "agent_type"))"#,
];

/// `(table, column, declaration)` of every column this adds to a table of
/// its own.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("conversation", "agent_instance", "text NULL"),
    ("conversation", "instance_pinned", "boolean NOT NULL DEFAULT FALSE"),
    ("assistant", "agent_instance", "text NULL"),
    ("automation", "agent_instance", "text NULL"),
    ("folder", "default_agent_instance", "text NULL"),
    (
        "chat_channel_sender_context",
        "current_agent_instance",
        "text NULL",
    ),
    ("personal_agent", "agent_instance", "text NULL"),
    ("personal_agent", "work_agent_instance", "text NULL"),
    ("personal_agent_segment", "agent_instance", "text NULL"),
    ("agent_setting", "use_as_backup", "boolean NOT NULL DEFAULT TRUE"),
    ("agent_setting", "backup_order", "integer NOT NULL DEFAULT 0"),
];

const DROP: &[&str] = &[
    r#"DROP INDEX IF EXISTS "idx_conversation_agent_instance""#,
    r#"DROP INDEX IF EXISTS "idx_conversation_external_agent""#,
    // Without the instances one conversation may hold a session: the default
    // instance's, else the oldest. The others stay, without a session.
    r#"UPDATE "conversation" SET "external_id" = NULL
        WHERE "external_id" IS NOT NULL AND EXISTS (
            SELECT 1 FROM "conversation" AS "other"
            WHERE "other"."external_id" = "conversation"."external_id"
              AND "other"."agent_type" = "conversation"."agent_type"
              AND ("other"."agent_instance" IS NOT NULL, "other"."id")
                < ("conversation"."agent_instance" IS NOT NULL, "conversation"."id")
        )"#,
    r#"CREATE UNIQUE INDEX "idx_conversation_external_agent" ON "conversation" ("external_id", "agent_type")"#,
    r#"DROP TABLE IF EXISTS "conversation_instance_move""#,
    r#"DROP TABLE IF EXISTS "agent_instance""#,
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        // A write first: the transaction holds the write lock from its start.
        txn.execute_unprepared("UPDATE seaql_migrations SET version = version WHERE 0")
            .await?;
        for sql in TABLES {
            txn.execute_unprepared(sql).await?;
        }
        // The columns before the indexes: one of them is on a new column.
        for (table, column, decl) in COLUMNS {
            add_column(&txn, table, column, decl).await?;
        }
        for sql in INDEXES {
            txn.execute_unprepared(sql).await?;
        }
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        // The indexes on `conversation.agent_instance` go first: SQLite does
        // not drop an indexed column.
        for sql in DROP {
            txn.execute_unprepared(sql).await?;
        }
        for (table, column, _) in COLUMNS.iter().rev() {
            drop_column(&txn, table, column).await?;
        }
        txn.commit().await
    }
}

/// Drop `column` from `table` when it is there.
async fn drop_column(conn: &DatabaseTransaction, table: &str, column: &str) -> Result<(), DbErr> {
    let there = conn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT 1 FROM pragma_table_info(?) WHERE name = ?",
            [table.into(), column.into()],
        ))
        .await?
        .is_some();
    if there {
        conn.execute_unprepared(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sea_orm::{
        ConnectionTrait, Database, DatabaseConnection, DbBackend, EntityTrait, Statement,
    };
    use sea_orm_migration::MigratorTrait;

    use crate::db::entities::{
        agent_instance, agent_setting, assistant, automation, chat_channel_sender_context,
        conversation, conversation_instance_move, folder, personal_agent, personal_agent_segment,
    };
    use crate::db::migration::Migrator;

    const THIS: &str = "m20261222_000001_agent_instances";

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    async fn names(conn: &DatabaseConnection, query: &str) -> Vec<String> {
        conn.query_all_raw(sql(query))
            .await
            .expect("query")
            .into_iter()
            .map(|r| r.try_get_by_index::<String>(0).expect("text"))
            .collect()
    }

    async fn count(conn: &DatabaseConnection, query: &str) -> i64 {
        conn.query_one_raw(sql(query))
            .await
            .expect("query")
            .expect("a row")
            .try_get_by_index::<i64>(0)
            .expect("a count")
    }

    async fn exec(conn: &DatabaseConnection, query: &str) {
        conn.execute_raw(sql(query))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"));
    }

    async fn columns(conn: &DatabaseConnection, table: &str) -> Vec<String> {
        names(
            conn,
            &format!("SELECT name FROM pragma_table_info('{table}')"),
        )
        .await
    }

    /// Every migration before this one, with foreign keys on as the app runs.
    async fn before_this() -> DatabaseConnection {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        exec(&conn, "PRAGMA foreign_keys=ON;").await;
        let before = <Migrator as MigratorTrait>::migrations()
            .iter()
            .position(|m| m.name() == THIS)
            .expect("the migration is registered");
        Migrator::up(&conn, Some(before as u32))
            .await
            .expect("the migrations before");
        conn
    }

    /// Every entity this touches reads its table: a SELECT naming a column
    /// the table lacks fails to prepare, even with no row.
    async fn entities_read(conn: &DatabaseConnection) {
        agent_instance::Entity::find().all(conn).await.expect("agent_instance");
        conversation_instance_move::Entity::find()
            .all(conn)
            .await
            .expect("conversation_instance_move");
        conversation::Entity::find().all(conn).await.expect("conversation");
        assistant::Entity::find().all(conn).await.expect("assistant");
        automation::Entity::find().all(conn).await.expect("automation");
        folder::Entity::find().all(conn).await.expect("folder");
        chat_channel_sender_context::Entity::find()
            .all(conn)
            .await
            .expect("chat_channel_sender_context");
        personal_agent::Entity::find().all(conn).await.expect("personal_agent");
        personal_agent_segment::Entity::find()
            .all(conn)
            .await
            .expect("personal_agent_segment");
        agent_setting::Entity::find().all(conn).await.expect("agent_setting");
    }

    /// Rows from before read as the default instance, the default instance
    /// is a backup at the front of its kind's order, and every entity reads
    /// the upgraded tables.
    #[tokio::test]
    async fn rows_from_before_read_as_the_default_instance() {
        let conn = before_this().await;
        exec(
            &conn,
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/work/repo', '2026-12-01 00:00:00', '2026-12-01 00:00:00', \
              '2026-12-01 00:00:00')",
        )
        .await;
        exec(
            &conn,
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, created_at, updated_at) VALUES \
             (7, 1, 0, 'codex', 'pending_review', 'regular', 1, \
              '2026-12-01 00:00:00', '2026-12-01 00:00:00')",
        )
        .await;
        exec(
            &conn,
            "INSERT INTO agent_setting (id, agent_type, registry_id, enabled, sort_order, \
             created_at, updated_at) VALUES \
             (1, '\"codex\"', 'codex', 1, 0, '2026-12-01 00:00:00', '2026-12-01 00:00:00')",
        )
        .await;

        Migrator::up(&conn, None).await.expect("this migration");

        let row = conversation::Entity::find_by_id(7)
            .one(&conn)
            .await
            .expect("the conversation decodes")
            .expect("it is there");
        assert_eq!(row.agent_type, "codex");
        assert_eq!(row.agent_instance, None);
        assert!(!row.instance_pinned);
        let setting = agent_setting::Entity::find_by_id(1)
            .one(&conn)
            .await
            .expect("the setting decodes")
            .expect("it is there");
        assert!(setting.use_as_backup);
        assert_eq!(setting.backup_order, 0);
        let folder = folder::Entity::find_by_id(1)
            .one(&conn)
            .await
            .expect("the folder decodes")
            .expect("it is there");
        assert_eq!(folder.default_agent_instance, None);
        entities_read(&conn).await;
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM agent_instance").await, 0);
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM conversation_instance_move").await,
            0
        );
    }

    /// An instance id is `<agent_type>@<slug>` and taken once; a move row
    /// belongs to a conversation, one per `seq`, and goes with it.
    #[tokio::test]
    async fn instance_ids_and_move_rows_keep_their_rules() {
        let conn = before_this().await;
        Migrator::up(&conn, None).await.expect("this migration");

        let instance = |id: &str, kind: &str, slug: &str| {
            format!(
                "INSERT INTO agent_instance (id, agent_type, slug, name, account_mode, \
                 created_at, updated_at) VALUES \
                 ('{id}', '{kind}', '{slug}', 'Work', 'separate_folder', \
                  '2026-12-22 00:00:00', '2026-12-22 00:00:00')"
            )
        };
        exec(&conn, &instance("codex@work", "codex", "work")).await;
        // Taken, tombstoned or not.
        assert!(conn
            .execute_raw(sql(&instance("codex@work", "codex", "work")))
            .await
            .is_err());
        // An id that is not its kind and slug.
        assert!(conn
            .execute_raw(sql(&instance("codex@home", "codex", "work")))
            .await
            .is_err());
        assert!(conn
            .execute_raw(sql(&instance("pi@work", "codex", "work")))
            .await
            .is_err());
        let row = agent_instance::Entity::find_by_id("codex@work".to_string())
            .one(&conn)
            .await
            .expect("decodes")
            .expect("there");
        assert!(row.enabled);
        assert!(row.use_as_backup);
        assert!(!row.instance_pinned_default);
        assert_eq!(row.removed_at, None);

        exec(
            &conn,
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/work/repo', '2026-12-01 00:00:00', '2026-12-01 00:00:00', \
              '2026-12-01 00:00:00')",
        )
        .await;
        exec(
            &conn,
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, created_at, updated_at, agent_instance) VALUES \
             (7, 1, 0, 'codex', 'pending_review', 'regular', 1, \
              '2026-12-01 00:00:00', '2026-12-01 00:00:00', 'codex@work')",
        )
        .await;
        let a_move = |conversation: i32, seq: i32| {
            format!(
                "INSERT INTO conversation_instance_move (conversation_id, seq, from_instance, \
                 to_instance, method, reason, actor, status, created_at) VALUES \
                 ({conversation}, {seq}, 'codex', 'codex@work', 'resume_in_group', 'manual', \
                  'interactive', 'pending', '2026-12-22 00:00:00')"
            )
        };
        exec(&conn, &a_move(7, 1)).await;
        assert!(conn.execute_raw(sql(&a_move(7, 1))).await.is_err());
        assert!(conn.execute_raw(sql(&a_move(99, 1))).await.is_err());
        exec(&conn, &a_move(7, 2)).await;
        let moves = conversation_instance_move::Entity::find()
            .all(&conn)
            .await
            .expect("move rows decode");
        assert_eq!(moves.len(), 2);
        assert_eq!(moves[0].status, conversation_instance_move::MoveStatus::Pending);
        assert_eq!(moves[0].planned_files, "[]");

        for index in [
            "idx_agent_instance_agent_type",
            "idx_conversation_instance_move_seq",
            "idx_conversation_instance_move_pending",
            "idx_conversation_agent_instance",
        ] {
            assert_eq!(
                count(
                    &conn,
                    &format!(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
                         AND name = '{index}'"
                    ),
                )
                .await,
                1,
                "{index}"
            );
        }

        exec(&conn, "DELETE FROM conversation WHERE id = 7").await;
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM conversation_instance_move").await,
            0
        );
    }

    async fn a_folder(conn: &DatabaseConnection) {
        exec(
            conn,
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/work/repo', '2026-12-01 00:00:00', '2026-12-01 00:00:00', \
              '2026-12-01 00:00:00')",
        )
        .await;
    }

    /// Conversation `id` of `kind` holding session `s1` on `instance` (SQL).
    fn holds_s1(id: i32, kind: &str, instance: &str) -> String {
        format!(
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, created_at, updated_at, external_id, agent_instance) VALUES \
             ({id}, 1, 0, '{kind}', 'pending_review', 'regular', 1, \
              '2026-12-01 00:00:00', '2026-12-01 00:00:00', 's1', {instance})"
        )
    }

    /// Each account may hold one session once: the default one, whose column
    /// is NULL, as much as an added one.
    #[tokio::test]
    async fn a_session_is_held_once_per_account() {
        let conn = before_this().await;
        Migrator::up(&conn, None).await.expect("this migration");
        a_folder(&conn).await;

        exec(&conn, &holds_s1(1, "codex", "NULL")).await;
        exec(&conn, &holds_s1(2, "codex", "'codex@work'")).await;
        exec(&conn, &holds_s1(3, "codex", "'codex@home'")).await;
        exec(&conn, &holds_s1(4, "claude_code", "NULL")).await;
        for (kind, instance) in [
            ("codex", "NULL"),
            ("codex", "'codex'"),
            ("codex", "'codex@work'"),
            ("claude_code", "NULL"),
        ] {
            assert!(
                conn.execute_raw(sql(&holds_s1(9, kind, instance)))
                    .await
                    .is_err(),
                "a second {kind} row on {instance}"
            );
        }
    }

    /// Down keeps a session several accounts hold with the default's
    /// conversation, else the oldest, and is unique per agent again.
    #[tokio::test]
    async fn down_leaves_a_shared_session_to_one_conversation() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        Migrator::up(&conn, None).await.expect("migrate");
        a_folder(&conn).await;
        exec(&conn, &holds_s1(1, "codex", "'codex@work'")).await;
        exec(&conn, &holds_s1(2, "codex", "NULL")).await;
        exec(&conn, &holds_s1(3, "pi", "'pi@work'")).await;
        exec(&conn, &holds_s1(4, "pi", "'pi@home'")).await;
        let after = <Migrator as MigratorTrait>::migrations()
            .iter()
            .rev()
            .position(|m| m.name() == THIS)
            .expect("the migration is registered");
        Migrator::down(&conn, Some(after as u32 + 1))
            .await
            .expect("down");

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM conversation").await, 4);
        assert_eq!(
            names(
                &conn,
                "SELECT CAST(id AS text) FROM conversation WHERE external_id = 's1' ORDER BY id"
            )
            .await,
            ["2", "3"]
        );
        assert!(conn
            .execute_raw(sql("UPDATE conversation SET external_id = 's1' WHERE id = 1"))
            .await
            .is_err());

        Migrator::up(&conn, None).await.expect("up again");
        exec(
            &conn,
            "UPDATE conversation SET external_id = 's1', agent_instance = 'codex@work' WHERE id = 1",
        )
        .await;
    }

    /// Down takes back the two tables and every column, and up runs again.
    #[tokio::test]
    async fn down_removes_what_it_added() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        Migrator::up(&conn, None).await.expect("migrate");
        // This step, and every one after it.
        let after = <Migrator as MigratorTrait>::migrations()
            .iter()
            .rev()
            .position(|m| m.name() == THIS)
            .expect("the migration is registered");
        Migrator::down(&conn, Some(after as u32 + 1))
            .await
            .expect("down");

        let left = names(
            &conn,
            "SELECT name FROM sqlite_master WHERE name IN ('agent_instance', \
             'conversation_instance_move', 'idx_conversation_agent_instance')",
        )
        .await;
        assert!(left.is_empty(), "left behind: {left:?}");
        for (table, column, _) in super::COLUMNS {
            assert!(
                !columns(&conn, table).await.iter().any(|c| c == column),
                "{table}.{column} is still there"
            );
        }

        Migrator::up(&conn, None).await.expect("up again");
        entities_read(&conn).await;
    }

    /// A run cut short after one of the columns (a crash, or a second
    /// process that read the same pending list): the next run finishes it.
    #[tokio::test]
    async fn a_run_cut_short_is_finished() {
        let conn = before_this().await;
        exec(
            &conn,
            "ALTER TABLE conversation ADD COLUMN agent_instance text NULL",
        )
        .await;

        Migrator::up(&conn, None).await.expect("the rest");
        for (table, column, _) in super::COLUMNS {
            assert!(
                columns(&conn, table).await.iter().any(|c| c == column),
                "{table}.{column} is missing"
            );
        }
        entities_read(&conn).await;
    }
}
