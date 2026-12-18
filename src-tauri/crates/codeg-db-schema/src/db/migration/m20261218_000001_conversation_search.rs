use sea_orm::{ConnectionTrait, TransactionTrait};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLES: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS "conversation_search_turn" (
        "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
        "conversation_id" integer NOT NULL,
        "turn_index" integer NOT NULL,
        "turn_id" text NOT NULL,
        "role" text NOT NULL,
        "content" text NOT NULL,
        FOREIGN KEY ("conversation_id") REFERENCES "conversation" ("id") ON DELETE CASCADE
    )"#,
    r#"CREATE TABLE IF NOT EXISTS "conversation_search_state" (
        "conversation_id" integer NOT NULL PRIMARY KEY,
        "source_updated_at" timestamp_with_timezone_text NOT NULL,
        "content_hash" text NOT NULL,
        "indexed_at" timestamp_with_timezone_text NOT NULL,
        FOREIGN KEY ("conversation_id") REFERENCES "conversation" ("id") ON DELETE CASCADE
    )"#,
    r#"CREATE VIRTUAL TABLE IF NOT EXISTS conversation_search_fts USING fts5(content, content='conversation_search_turn', content_rowid='id', tokenize='trigram')"#,
];

const INDEXES: &[&str] = &[
    r#"CREATE INDEX IF NOT EXISTS "idx_conversation_search_turn_conv_idx" ON "conversation_search_turn" ("conversation_id", "turn_index")"#,
];

const TRIGGERS: &[&str] = &[
    r#"CREATE TRIGGER IF NOT EXISTS conversation_search_turn_ai AFTER INSERT ON conversation_search_turn BEGIN INSERT INTO conversation_search_fts(rowid, content) VALUES (new.id, new.content); END"#,
    r#"CREATE TRIGGER IF NOT EXISTS conversation_search_turn_ad AFTER DELETE ON conversation_search_turn BEGIN INSERT INTO conversation_search_fts(conversation_search_fts, rowid, content) VALUES ('delete', old.id, old.content); END"#,
    r#"CREATE TRIGGER IF NOT EXISTS conversation_search_turn_au AFTER UPDATE OF content ON conversation_search_turn BEGIN INSERT INTO conversation_search_fts(conversation_search_fts, rowid, content) VALUES ('delete', old.id, old.content); INSERT INTO conversation_search_fts(rowid, content) VALUES (new.id, new.content); END"#,
];

const DROP: &[&str] = &[
    "DROP TRIGGER IF EXISTS conversation_search_turn_au",
    "DROP TRIGGER IF EXISTS conversation_search_turn_ad",
    "DROP TRIGGER IF EXISTS conversation_search_turn_ai",
    "DROP TABLE IF EXISTS conversation_search_fts",
    "DROP TABLE IF EXISTS conversation_search_state",
    "DROP TABLE IF EXISTS conversation_search_turn",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        txn.execute_unprepared("UPDATE seaql_migrations SET version = version WHERE 0")
            .await?;
        for sql in TABLES.iter().chain(INDEXES.iter()).chain(TRIGGERS.iter()) {
            txn.execute_unprepared(sql).await?;
        }
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        for sql in DROP {
            txn.execute_unprepared(sql).await?;
        }
        txn.commit().await
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    #[tokio::test]
    async fn conversation_search_migration_creates_fts_and_triggers() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        conn.execute_raw(sql("PRAGMA foreign_keys = ON"))
            .await
            .expect("fk");
        Migrator::up(&conn, None).await.expect("migrations");

        conn.execute_raw(sql(
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/tmp/repo', '2026-12-15 00:00:00', '2026-12-15 00:00:00', '2026-12-15 00:00:00')",
        ))
        .await
        .expect("folder");
        conn.execute_raw(sql(
            "INSERT INTO conversation (id, folder_id, agent_type, status, message_count, created_at, updated_at) VALUES \
             (10, 1, 'claude_code', 'completed', 2, '2026-12-15 00:00:00', '2026-12-15 00:00:00')",
        ))
        .await
        .expect("conversation");
        conn.execute_raw(sql(
            "INSERT INTO conversation_search_turn (conversation_id, turn_index, turn_id, role, content) VALUES \
             (10, 0, 'turn-0', 'user', '修复登录超时问题 retry timeout')",
        ))
        .await
        .expect("insert turn");

        let rows = conn
            .query_all_raw(sql(
                "SELECT t.conversation_id FROM conversation_search_fts f \
                 JOIN conversation_search_turn t ON t.id = f.rowid \
                 WHERE conversation_search_fts MATCH '\"登录超\"'",
            ))
            .await
            .expect("fts match");
        assert_eq!(rows.len(), 1);

        // Cascade delete removes turn + FTS row.
        conn.execute_raw(sql("DELETE FROM conversation WHERE id = 10"))
            .await
            .expect("delete conv");
        let after = conn
            .query_all_raw(sql(
                "SELECT rowid FROM conversation_search_fts WHERE conversation_search_fts MATCH '\"登录超\"'",
            ))
            .await
            .expect("fts after delete");
        assert!(after.is_empty());
    }
}
