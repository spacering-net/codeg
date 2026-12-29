//! Sources: one list per agent of what it can run on (a login, a key, what
//! its own CLI is set up with), and what conversations remember about it.
//!
//! - `agent_instance` holds every source of a kind, the kind's own settings
//!   (`<kind>`, no slug, `source_type = 'own'`) included; before, only added
//!   accounts had a row. The table is rebuilt: its CHECK refused the bare
//!   kind. Every row is carried over, deleted ones too. `sort_order` and
//!   `auto_use` take the place of `backup_order` and `use_as_backup`, and the
//!   account mode `preset` is `same_folder`. A kind with added accounts gets
//!   its `own` row here, with the place and the flag its settings row had;
//!   the other kinds get theirs from the conversion at startup
//!   (`source_conversion`), which knows what their CLI is set up with.
//! - `agent_setting.source_policy_json`: how sources are picked (new
//!   sessions, one that stops working, background work). A database that
//!   switched accounts on a usage limit goes on doing so.
//! - `model_provider`: `uid` (sync finds a provider by it), `billing`, and
//!   `no_key` (an endpoint that takes no key, told from a key that is
//!   missing).
//! - `conversation_source`: what a conversation remembers beside its current
//!   source: the one picked for its next message, what its last turn really
//!   ran on, and why it is on the source it is on.
//! - `conversation_stop`: a conversation that stopped because of its source,
//!   until it goes on; at most one row each. The card, the wait for a reset
//!   and the push all read it, so a restart loses none of them.
//! - `conversation_instance_move`: the models on both sides, and how much of
//!   the conversation went along.
//! - `folder.source_limits_json`: the sources a folder may use, by kind, in
//!   place of `default_agent_instance`.
//! - `opened_tab.agent_instance`: the source picked for a draft.
//! - An empty account column of an automation, an assistant, a chat sender or
//!   a personal assistant now means "pick by the rules". Where the kind had
//!   added accounts it meant the default one, so that one is written out.
//!
//! One transaction, and a table already rebuilt is left alone, so it is safe
//! to run again.

use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement, TransactionTrait};
use sea_orm_migration::prelude::*;

use super::m20261125_000001_personal_agent::add_column;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// The kinds with an added account that is not deleted.
const KINDS_WITH_ACCOUNTS: &str =
    r#"SELECT "agent_type" FROM "agent_instance" WHERE "slug" IS NOT NULL AND "removed_at" IS NULL"#;

/// The rebuilt table, and the rows it takes over.
const REBUILD: &[&str] = &[
    r#"CREATE TABLE "agent_instance_rebuilt" (
        "id" text NOT NULL PRIMARY KEY,
        "agent_type" text NOT NULL,
        "slug" text NULL,
        "source_type" text NOT NULL,
        "name" text NOT NULL DEFAULT '',
        "color" text NULL,
        "enabled" boolean NOT NULL DEFAULT TRUE,
        "pending" boolean NOT NULL DEFAULT FALSE,
        "sort_order" integer NOT NULL DEFAULT 0,
        "auto_use" boolean NOT NULL DEFAULT TRUE,
        "fallback_model" text NULL,
        "last_started_at" timestamp_with_timezone_text NULL,
        "last_chosen_at" timestamp_with_timezone_text NULL,
        "account_mode" text NULL,
        "home_dir" text NULL,
        "share_with" text NULL,
        "env_json" text NULL,
        "secret_refs_json" text NULL,
        "model_provider_id" integer NULL,
        "model_provider_protocol" text NULL,
        "model_provider_model" text NULL,
        "native_provider" text NULL,
        "default_model" text NULL,
        "created_at" timestamp_with_timezone_text NOT NULL,
        "updated_at" timestamp_with_timezone_text NOT NULL,
        "removed_at" timestamp_with_timezone_text NULL,
        CHECK ("id" = CASE WHEN "slug" IS NULL THEN "agent_type"
                      ELSE "agent_type" || '@' || "slug" END),
        CHECK (("slug" IS NULL) = ("source_type" = 'own'))
    )"#,
    r#"INSERT INTO "agent_instance_rebuilt" (
        "id", "agent_type", "slug", "source_type", "name", "color", "enabled",
        "sort_order", "auto_use", "account_mode", "home_dir", "share_with",
        "env_json", "secret_refs_json", "model_provider_id",
        "model_provider_protocol", "model_provider_model", "default_model",
        "created_at", "updated_at", "removed_at")
    SELECT
        "id", "agent_type", "slug",
        CASE WHEN "model_provider_id" IS NULL THEN 'login' ELSE 'provider' END,
        "name", "color", "enabled", "backup_order", "use_as_backup",
        CASE "account_mode" WHEN 'preset' THEN 'same_folder' ELSE "account_mode" END,
        "home_dir", "share_with", "env_json", "secret_refs_json",
        "model_provider_id", "model_provider_protocol", "model_provider_model",
        CASE WHEN json_valid("defaults_json")
             THEN json_extract("defaults_json", '$.model') END,
        "created_at", "updated_at", "removed_at"
    FROM "agent_instance""#,
    r#"DROP TABLE "agent_instance""#,
    r#"ALTER TABLE "agent_instance_rebuilt" RENAME TO "agent_instance""#,
];

const TABLES: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS "conversation_source" (
        "conversation_id" integer NOT NULL PRIMARY KEY,
        "next_instance" text NULL,
        "next_model" text NULL,
        "last_route_json" text NULL,
        "reason_json" text NULL,
        "updated_at" timestamp_with_timezone_text NOT NULL,
        FOREIGN KEY ("conversation_id") REFERENCES "conversation" ("id") ON DELETE CASCADE
    )"#,
    r#"CREATE TABLE IF NOT EXISTS "conversation_stop" (
        "conversation_id" integer NOT NULL PRIMARY KEY,
        "attempt_id" text NOT NULL,
        "instance" text NOT NULL,
        "reason" text NOT NULL,
        "until" timestamp_with_timezone_text NULL,
        "state" text NOT NULL,
        "failure_json" text NULL,
        "input_json" text NULL,
        "evidence_json" text NULL,
        "task_ref_json" text NULL,
        "unattended" boolean NOT NULL DEFAULT FALSE,
        "created_at" timestamp_with_timezone_text NOT NULL,
        "updated_at" timestamp_with_timezone_text NOT NULL,
        FOREIGN KEY ("conversation_id") REFERENCES "conversation" ("id") ON DELETE CASCADE
    )"#,
];

const INDEXES: &[&str] = &[
    // One kind's sources in their list's order.
    r#"CREATE INDEX IF NOT EXISTS "idx_agent_instance_agent_type" ON "agent_instance" ("agent_type", "sort_order")"#,
    // What waits for a reset, by when it is due.
    r#"CREATE INDEX IF NOT EXISTS "idx_conversation_stop_state" ON "conversation_stop" ("state", "until")"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx_model_provider_uid" ON "model_provider" ("uid") WHERE "uid" <> ''"#,
];

/// `(table, column, declaration)`.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("agent_setting", "source_policy_json", "text NULL"),
    ("model_provider", "uid", "text NOT NULL DEFAULT ''"),
    ("model_provider", "billing", "text NULL"),
    ("model_provider", "no_key", "boolean NOT NULL DEFAULT FALSE"),
    ("conversation_instance_move", "from_model", "text NULL"),
    ("conversation_instance_move", "to_model", "text NULL"),
    ("conversation_instance_move", "carried", "text NULL"),
    ("folder", "source_limits_json", "text NULL"),
    ("opened_tab", "agent_instance", "text NULL"),
    ("automation_run", "waits_until", "timestamp_with_timezone_text NULL"),
];

/// Columns whose meaning moved elsewhere.
const GONE: &[(&str, &str)] = &[
    ("agent_setting", "use_as_backup"),
    ("agent_setting", "backup_order"),
    ("folder", "default_agent_instance"),
];

/// `(table, agent column, account column)` of the rows an account can be
/// fixed for. The agent columns hold the plain kind.
const FIXED: &[(&str, &str, &str)] = &[
    ("automation", "agent_type", "agent_instance"),
    ("assistant", "agent_type", "agent_instance"),
    (
        "chat_channel_sender_context",
        "current_agent_type",
        "current_agent_instance",
    ),
    ("personal_agent", "agent_type", "agent_instance"),
    ("personal_agent", "work_agent_type", "work_agent_instance"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        // A write first: the transaction holds the write lock from its start.
        txn.execute_unprepared("UPDATE seaql_migrations SET version = version WHERE 0")
            .await?;
        for (table, column, decl) in COLUMNS {
            add_column(&txn, table, column, decl).await?;
        }
        for sql in TABLES {
            txn.execute_unprepared(sql).await?;
        }
        if !has_column(&txn, "agent_instance", "source_type").await? {
            // Dropping the table drops its index with it.
            for sql in REBUILD {
                txn.execute_unprepared(sql).await?;
            }
            carry_accounts(&txn).await?;
        }
        // `randomblob` is evaluated for every row.
        txn.execute_unprepared(
            r#"UPDATE "model_provider" SET "uid" = lower(hex(randomblob(16))) WHERE "uid" = ''"#,
        )
        .await?;
        // A provider saved without a key worked without one.
        txn.execute_unprepared(
            r#"UPDATE "model_provider" SET "no_key" = TRUE WHERE trim("api_key") = ''"#,
        )
        .await?;
        for sql in INDEXES {
            txn.execute_unprepared(sql).await?;
        }
        for (table, column) in GONE {
            drop_column(&txn, table, column).await?;
        }
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        add_column(&txn, "agent_setting", "use_as_backup", "boolean NOT NULL DEFAULT TRUE").await?;
        add_column(&txn, "agent_setting", "backup_order", "integer NOT NULL DEFAULT 0").await?;
        add_column(&txn, "folder", "default_agent_instance", "text NULL").await?;
        for sql in DOWN {
            txn.execute_unprepared(sql).await?;
        }
        for (table, column, _) in COLUMNS.iter().rev() {
            drop_column(&txn, table, column).await?;
        }
        txn.commit().await
    }
}

/// What the accounts of before mean now, for the kinds that had some.
async fn carry_accounts(txn: &DatabaseTransaction) -> Result<(), DbErr> {
    // The default account of such a kind was one of its list.
    txn.execute_unprepared(&format!(
        r#"INSERT INTO "agent_instance" (
            "id", "agent_type", "source_type", "sort_order", "auto_use",
            "created_at", "updated_at")
        SELECT trim("agent_type", '"'), trim("agent_type", '"'), 'own',
            "backup_order", "use_as_backup", "created_at", "updated_at"
        FROM "agent_setting"
        WHERE trim("agent_type", '"') IN ({KINDS_WITH_ACCOUNTS})"#
    ))
    .await?;
    // "Switch accounts automatically when a usage limit is reached".
    txn.execute_unprepared(&format!(
        r#"UPDATE "agent_setting" SET "source_policy_json" = '{{"when_out":"switch_in_order"}}'
        WHERE trim("agent_type", '"') IN ({KINDS_WITH_ACCOUNTS})
          AND EXISTS (SELECT 1 FROM "app_metadata"
                      WHERE "key" = 'agents.auto_switch_on_limit' AND "value" = 'true')"#
    ))
    .await?;
    txn.execute_unprepared(
        r#"DELETE FROM "app_metadata" WHERE "key" = 'agents.auto_switch_on_limit'"#,
    )
    .await?;
    // No account named was the default one; now it is "by the rules".
    for (table, kind, account) in FIXED {
        txn.execute_unprepared(&format!(
            r#"UPDATE "{table}" SET "{account}" = "{kind}"
            WHERE "{account}" IS NULL AND "{kind}" IN ({KINDS_WITH_ACCOUNTS})"#
        ))
        .await?;
    }
    // A folder that named an account for its new conversations uses that one.
    if has_column(txn, "folder", "default_agent_instance").await? {
        txn.execute_unprepared(
            r#"UPDATE "folder"
            SET "source_limits_json" = json_object(
                trim("default_agent_type", '"'), json_array("default_agent_instance"))
            WHERE "default_agent_instance" IS NOT NULL AND "default_agent_type" IS NOT NULL"#,
        )
        .await?;
    }
    Ok(())
}

const DOWN: &[&str] = &[
    r#"UPDATE "agent_setting" SET
        "use_as_backup" = COALESCE((SELECT "auto_use" FROM "agent_instance"
            WHERE "id" = trim("agent_setting"."agent_type", '"')), TRUE),
        "backup_order" = COALESCE((SELECT "sort_order" FROM "agent_instance"
            WHERE "id" = trim("agent_setting"."agent_type", '"')), 0)"#,
    r#"DROP INDEX IF EXISTS "idx_model_provider_uid""#,
    r#"DROP TABLE IF EXISTS "conversation_stop""#,
    r#"DROP TABLE IF EXISTS "conversation_source""#,
    r#"CREATE TABLE "agent_instance_before" (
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
    r#"INSERT INTO "agent_instance_before" (
        "id", "agent_type", "slug", "name", "color", "account_mode",
        "home_dir", "share_with", "env_json", "secret_refs_json",
        "model_provider_id", "model_provider_protocol", "model_provider_model",
        "enabled", "use_as_backup", "backup_order", "defaults_json",
        "created_at", "updated_at", "removed_at")
    SELECT "id", "agent_type", "slug", "name", "color",
        CASE COALESCE("account_mode", 'same_folder')
            WHEN 'same_folder' THEN 'preset' ELSE "account_mode" END,
        "home_dir", "share_with", "env_json", "secret_refs_json",
        "model_provider_id", "model_provider_protocol", "model_provider_model",
        "enabled", "auto_use", "sort_order",
        CASE WHEN "default_model" IS NOT NULL
             THEN json_object('model', "default_model") END,
        "created_at", "updated_at", "removed_at"
    FROM "agent_instance" WHERE "slug" IS NOT NULL AND NOT "pending""#,
    r#"DROP TABLE "agent_instance""#,
    r#"ALTER TABLE "agent_instance_before" RENAME TO "agent_instance""#,
    r#"CREATE INDEX IF NOT EXISTS "idx_agent_instance_agent_type" ON "agent_instance" ("agent_type", "backup_order")"#,
];

async fn has_column(
    conn: &DatabaseTransaction,
    table: &str,
    column: &str,
) -> Result<bool, DbErr> {
    Ok(conn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT 1 FROM pragma_table_info(?) WHERE name = ?",
            [table.into(), column.into()],
        ))
        .await?
        .is_some())
}

/// Drop `column` from `table` when it is there.
async fn drop_column(conn: &DatabaseTransaction, table: &str, column: &str) -> Result<(), DbErr> {
    if has_column(conn, table, column).await? {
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
        agent_instance, agent_setting, automation, conversation, conversation_source,
        conversation_stop, folder, model_provider, opened_tab,
    };
    use crate::db::migration::Migrator;

    const THIS: &str = "m20261226_000001_sources";
    const AT: &str = "'2026-12-20 00:00:00'";

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    async fn exec(conn: &DatabaseConnection, query: &str) {
        conn.execute_raw(sql(query))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"));
    }

    async fn text(conn: &DatabaseConnection, query: &str) -> Option<String> {
        conn.query_one_raw(sql(query))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"))
            .and_then(|row| row.try_get_by_index::<Option<String>>(0).expect("text"))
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

    async fn setting(conn: &DatabaseConnection, id: i32, kind: &str, backup: bool, order: i32) {
        exec(
            conn,
            &format!(
                "INSERT INTO agent_setting (id, agent_type, registry_id, enabled, sort_order, \
                 created_at, updated_at, use_as_backup, backup_order) VALUES \
                 ({id}, '\"{kind}\"', '{kind}', 1, {id}, {AT}, {AT}, {backup}, {order})"
            ),
        )
        .await;
    }

    async fn an_automation(conn: &DatabaseConnection, id: i32, kind: &str) {
        exec(
            conn,
            &format!(
                "INSERT INTO automation (id, name, enabled, trigger_kind, timezone, \
                 agent_type, isolation, is_remote_branch, config, unseen_failures, \
                 created_at, updated_at) VALUES \
                 ({id}, 'a', 1, 'manual', 'UTC', '{kind}', 'shared_in_root', 0, '{{}}', 0, \
                  {AT}, {AT})"
            ),
        )
        .await;
    }

    async fn a_folder(conn: &DatabaseConnection, id: i32, columns: &str, values: &str) {
        exec(
            conn,
            &format!(
                "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at\
                 {columns}) VALUES ({id}, 'repo', '/work/{id}', {AT}, {AT}, {AT}{values})"
            ),
        )
        .await;
    }

    /// A database from a release: no accounts, so nothing is said about any
    /// source, and every entity reads the new tables.
    #[tokio::test]
    async fn a_released_database_gets_no_sources_of_its_own() {
        let conn = before_this().await;
        setting(&conn, 1, "codex", true, 0).await;
        a_folder(&conn, 1, "", "").await;
        exec(
            &conn,
            &format!(
                "INSERT INTO model_provider (id, name, api_url, api_key, agent_types_json, \
                 agent_type, endpoints_json, created_at, updated_at) VALUES \
                 (1, 'GW', '', 'sk-1', '[]', '', '[]', {AT}, {AT}), \
                 (2, 'Local', '', '  ', '[]', '', '[]', {AT}, {AT})"
            ),
        )
        .await;

        Migrator::up(&conn, None).await.expect("this migration");

        assert!(agent_instance::Entity::find()
            .all(&conn)
            .await
            .expect("agent_instance")
            .is_empty());
        let row = agent_setting::Entity::find_by_id(1)
            .one(&conn)
            .await
            .expect("agent_setting")
            .expect("there");
        assert_eq!(row.source_policy_json, None);
        let providers = model_provider::Entity::find()
            .all(&conn)
            .await
            .expect("model_provider");
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0].uid.len(), 32);
        assert_ne!(providers[0].uid, providers[1].uid);
        assert_eq!(
            providers.iter().map(|p| p.no_key).collect::<Vec<_>>(),
            [false, true]
        );
        for found in [
            conversation::Entity::find().all(&conn).await.map(|_| ()),
            conversation_source::Entity::find().all(&conn).await.map(|_| ()),
            conversation_stop::Entity::find().all(&conn).await.map(|_| ()),
            folder::Entity::find().all(&conn).await.map(|_| ()),
            opened_tab::Entity::find().all(&conn).await.map(|_| ()),
        ] {
            found.expect("the entity reads its table");
        }
    }

    /// The accounts of a development database: all of them carried over, the
    /// default one listed among them, the switch-over setting kept, and what
    /// named no account still on the default one.
    #[tokio::test]
    async fn accounts_become_sources() {
        let conn = before_this().await;
        setting(&conn, 1, "claude_code", false, 2).await;
        setting(&conn, 2, "codex", true, 0).await;
        exec(
            &conn,
            &format!(
                "INSERT INTO agent_instance (id, agent_type, slug, name, account_mode, \
                 use_as_backup, backup_order, model_provider_id, created_at, updated_at, \
                 removed_at) VALUES \
                 ('claude_code@work', 'claude_code', 'work', 'Work', 'separate_folder', \
                  1, 1, NULL, {AT}, {AT}, NULL), \
                 ('claude_code@gw', 'claude_code', 'gw', 'GW', 'preset', \
                  0, 3, 7, {AT}, {AT}, NULL), \
                 ('codex@old', 'codex', 'old', 'Old', 'share_history', \
                  1, 1, NULL, {AT}, {AT}, {AT})"
            ),
        )
        .await;
        exec(
            &conn,
            "INSERT INTO app_metadata (key, value, created_at, updated_at) VALUES \
             ('agents.auto_switch_on_limit', 'true', '2026-12-20 00:00:00', \
              '2026-12-20 00:00:00')",
        )
        .await;
        a_folder(
            &conn,
            1,
            ", default_agent_type, default_agent_instance",
            ", '\"claude_code\"', 'claude_code@work'",
        )
        .await;
        an_automation(&conn, 1, "claude_code").await;
        an_automation(&conn, 2, "codex").await;

        Migrator::up(&conn, None).await.expect("this migration");

        let read = |id: &'static str| {
            let conn = &conn;
            async move {
                agent_instance::Entity::find_by_id(id.to_owned())
                    .one(conn)
                    .await
                    .expect("decodes")
            }
        };
        let own = read("claude_code").await.expect("the default one");
        assert_eq!((own.slug.as_deref(), own.source_type.as_str()), (None, "own"));
        assert_eq!((own.sort_order, own.auto_use, own.enabled), (2, false, true));
        assert_eq!(own.account_mode, None);
        let work = read("claude_code@work").await.expect("an account");
        assert_eq!(work.source_type, "login");
        assert_eq!(work.account_mode.as_deref(), Some("separate_folder"));
        assert_eq!((work.sort_order, work.auto_use, work.pending), (1, true, false));
        let gw = read("claude_code@gw").await.expect("a provider's");
        assert_eq!(gw.source_type, "provider");
        assert_eq!(gw.account_mode.as_deref(), Some("same_folder"));
        assert_eq!((gw.model_provider_id, gw.auto_use), (Some(7), false));
        assert!(read("codex@old").await.expect("a tombstone").removed_at.is_some());
        // Its only added account is deleted: nothing tells it apart.
        assert_eq!(read("codex").await, None);

        assert_eq!(
            text(&conn, "SELECT source_policy_json FROM agent_setting WHERE id = 1").await,
            Some(r#"{"when_out":"switch_in_order"}"#.to_owned())
        );
        assert_eq!(
            text(&conn, "SELECT source_policy_json FROM agent_setting WHERE id = 2").await,
            None
        );
        assert_eq!(
            text(
                &conn,
                "SELECT value FROM app_metadata WHERE key = 'agents.auto_switch_on_limit'"
            )
            .await,
            None
        );
        let automations = automation::Entity::find().all(&conn).await.expect("rows");
        assert_eq!(
            automations
                .iter()
                .map(|a| a.agent_instance.as_deref())
                .collect::<Vec<_>>(),
            [Some("claude_code"), None]
        );
        let row = folder::Entity::find_by_id(1)
            .one(&conn)
            .await
            .expect("decodes")
            .expect("there");
        assert_eq!(
            row.source_limits_json.as_deref(),
            Some(r#"{"claude_code":["claude_code@work"]}"#)
        );
    }

    /// An id is its kind, or its kind and slug, and only the kind's own
    /// settings go without one.
    #[tokio::test]
    async fn an_id_says_what_the_row_is() {
        let conn = before_this().await;
        Migrator::up(&conn, None).await.expect("this migration");
        let row = |id: &str, slug: &str, source: &str| {
            format!(
                "INSERT INTO agent_instance (id, agent_type, slug, source_type, created_at, \
                 updated_at) VALUES ('{id}', 'codex', {slug}, '{source}', {AT}, {AT})"
            )
        };
        exec(&conn, &row("codex", "NULL", "own")).await;
        exec(&conn, &row("codex@work", "'work'", "login")).await;
        for (id, slug, source) in [
            ("codex", "NULL", "own"),
            ("pi", "NULL", "own"),
            ("codex@home", "'work'", "login"),
            ("codex@home", "NULL", "login"),
            ("codex@home", "'home'", "own"),
        ] {
            assert!(
                conn.execute_raw(sql(&row(id, slug, source))).await.is_err(),
                "{id} {slug} {source}"
            );
        }
    }

    /// Down and up again keeps the accounts, their order and their flags.
    #[tokio::test]
    async fn down_keeps_the_accounts() {
        let conn = before_this().await;
        setting(&conn, 1, "codex", true, 1).await;
        exec(
            &conn,
            &format!(
                "INSERT INTO agent_instance (id, agent_type, slug, name, account_mode, \
                 use_as_backup, backup_order, created_at, updated_at) VALUES \
                 ('codex@work', 'codex', 'work', 'Work', 'preset', 0, 0, {AT}, {AT})"
            ),
        )
        .await;
        Migrator::up(&conn, None).await.expect("up");
        let after = <Migrator as MigratorTrait>::migrations()
            .iter()
            .rev()
            .position(|m| m.name() == THIS)
            .expect("registered");
        Migrator::down(&conn, Some(after as u32 + 1)).await.expect("down");

        assert_eq!(
            text(
                &conn,
                "SELECT account_mode || backup_order || use_as_backup FROM agent_instance"
            )
            .await
            .as_deref(),
            Some("preset00")
        );
        assert_eq!(
            text(&conn, "SELECT backup_order || use_as_backup FROM agent_setting")
                .await
                .as_deref(),
            Some("11")
        );
        Migrator::up(&conn, None).await.expect("up again");
    }
}
