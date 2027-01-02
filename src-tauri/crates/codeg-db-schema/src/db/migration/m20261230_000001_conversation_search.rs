//! The search over what conversations say: one row per message, its full-text
//! index, and how far each conversation was read.
//!
//! What the assistants' search held of conversations moves here. An agent's
//! CLI may have deleted the transcript it was read from since, so that text
//! can be the only copy: it is moved in the transaction that deletes it. The
//! conversations sub-agents ran in are not kept.
//!
//! Safe to run again, for the reasons `m20261125_000001_personal_agent`
//! gives: one transaction, and every step changes nothing the second time
//! (there are no old rows left to move by then).

use chrono::{DateTime, Utc};
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{
    ConnectionTrait, DatabaseTransaction, DbBackend, Statement, TransactionTrait,
};

#[derive(DeriveMigrationName)]
pub struct Migration;

const MAKE: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS "conversation_search_doc" (
        "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
        "conversation_id" integer NOT NULL,
        "item_id" text NOT NULL,
        "role" text NOT NULL,
        "body" text NOT NULL,
        "at" integer NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx_conversation_search_doc_item" ON "conversation_search_doc" ("conversation_id", "item_id")"#,
    r#"CREATE TABLE IF NOT EXISTS "conversation_search_state" (
        "conversation_id" integer NOT NULL PRIMARY KEY,
        "read_updated_at" timestamp_with_timezone_text NULL,
        "read_external_id" text NULL,
        "failures" integer NOT NULL DEFAULT 0,
        "revision" integer NOT NULL DEFAULT 0,
        "reader_version" integer NOT NULL DEFAULT 0
    )"#,
    r#"CREATE VIRTUAL TABLE IF NOT EXISTS conversation_search_fts USING fts5(body, content='conversation_search_doc', content_rowid='id', tokenize='trigram', detail='none')"#,
    r#"CREATE TRIGGER IF NOT EXISTS conversation_search_doc_ai AFTER INSERT ON conversation_search_doc BEGIN INSERT INTO conversation_search_fts(rowid, body) VALUES (new.id, new.body); END"#,
    r#"CREATE TRIGGER IF NOT EXISTS conversation_search_doc_ad AFTER DELETE ON conversation_search_doc BEGIN INSERT INTO conversation_search_fts(conversation_search_fts, rowid, body) VALUES ('delete', old.id, old.body); END"#,
    r#"CREATE TRIGGER IF NOT EXISTS conversation_search_doc_au AFTER UPDATE OF body ON conversation_search_doc BEGIN INSERT INTO conversation_search_fts(conversation_search_fts, rowid, body) VALUES ('delete', old.id, old.body); INSERT INTO conversation_search_fts(rowid, body) VALUES (new.id, new.body); END"#,
];

/// The assistants' index without its conversations. Its table goes and comes
/// back: deleting them row by row would take each out of the index on its own.
const SHRINK_OLD: &[&str] = &[
    "DROP TRIGGER IF EXISTS personal_agent_history_doc_au",
    "DROP TRIGGER IF EXISTS personal_agent_history_doc_ad",
    "DROP TRIGGER IF EXISTS personal_agent_history_doc_ai",
    "DROP TABLE IF EXISTS personal_agent_history_fts",
    "DELETE FROM personal_agent_history_doc WHERE source = 'session'",
    "DELETE FROM personal_agent_history_cursor WHERE source = 'session'",
    r#"CREATE VIRTUAL TABLE personal_agent_history_fts USING fts5(body, content='personal_agent_history_doc', content_rowid='id', tokenize='trigram')"#,
    "INSERT INTO personal_agent_history_fts(personal_agent_history_fts) VALUES ('rebuild')",
    r#"CREATE TRIGGER personal_agent_history_doc_ai AFTER INSERT ON personal_agent_history_doc BEGIN INSERT INTO personal_agent_history_fts(rowid, body) VALUES (new.id, new.body); END"#,
    r#"CREATE TRIGGER personal_agent_history_doc_ad AFTER DELETE ON personal_agent_history_doc BEGIN INSERT INTO personal_agent_history_fts(personal_agent_history_fts, rowid, body) VALUES ('delete', old.id, old.body); END"#,
    r#"CREATE TRIGGER personal_agent_history_doc_au AFTER UPDATE OF body ON personal_agent_history_doc BEGIN INSERT INTO personal_agent_history_fts(personal_agent_history_fts, rowid, body) VALUES ('delete', old.id, old.body); INSERT INTO personal_agent_history_fts(rowid, body) VALUES (new.id, new.body); END"#,
];

const DROP: &[&str] = &[
    "DROP TABLE IF EXISTS conversation_search_fts",
    "DROP TABLE IF EXISTS conversation_search_state",
    "DROP TABLE IF EXISTS conversation_search_doc",
];

/// How many characters a piece repeats of the end of the one before it.
const OVERLAP: usize = 200;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        // A write first, so the transaction holds the write lock from its start.
        txn.execute_unprepared("UPDATE seaql_migrations SET version = version WHERE 0")
            .await?;
        for sql in MAKE {
            txn.execute_unprepared(sql).await?;
        }
        move_conversations(&txn).await?;
        for sql in SHRINK_OLD {
            txn.execute_unprepared(sql).await?;
        }
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for sql in DROP {
            conn.execute_unprepared(sql).await?;
        }
        Ok(())
    }
}

/// One message as it was kept: its pieces joined again.
struct Kept {
    conversation_id: i32,
    part: String,
    role: String,
    body: String,
    at: DateTime<Utc>,
    /// The number of the last piece joined.
    piece: usize,
}

/// `body` without what it repeats of the end of `before`; `None` when it does
/// not go on from it.
fn continuation<'a>(before: &str, body: &'a str) -> Option<&'a str> {
    let cut = body
        .char_indices()
        .nth(OVERLAP)
        .map_or(body.len(), |(at, _)| at);
    before.ends_with(&body[..cut]).then(|| &body[cut..])
}

/// Every message the assistants' index held of a live conversation that is
/// searched, under `old:<part>`: where it stands in a transcript as it is read
/// today isn't known, so the next read gives it its item's id. Without a row
/// in `conversation_search_state` each of them is due to be read.
async fn move_conversations(txn: &DatabaseTransaction) -> Result<(), DbErr> {
    let rows = txn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT d.ref_id, d.part, d.role, d.body, d.at FROM personal_agent_history_doc d \
             JOIN conversation c ON c.id = d.ref_id \
             WHERE d.source = 'session' AND d.role <> 'title' AND c.deleted_at IS NULL \
             AND c.kind IN ('regular', 'chat', 'ask') ORDER BY d.ref_id, d.id"
                .to_owned(),
        ))
        .await?;
    let mut kept: Vec<Kept> = Vec::new();
    for row in rows {
        let conversation_id: i32 = row.try_get("", "ref_id")?;
        let part: String = row.try_get("", "part")?;
        let body: String = row.try_get("", "body")?;
        let piece = part
            .rsplit_once('#')
            .and_then(|(base, n)| Some((base, n.parse::<usize>().ok()?)));
        if let (Some((base, n)), Some(last)) = (piece, kept.last_mut()) {
            if last.conversation_id == conversation_id && last.part == base && last.piece + 1 == n {
                if let Some(rest) = continuation(&last.body, &body) {
                    last.body.push_str(rest);
                    last.piece = n;
                    continue;
                }
            }
        }
        kept.push(Kept {
            conversation_id,
            part,
            role: row.try_get("", "role")?,
            body,
            at: row.try_get("", "at")?,
            piece: 0,
        });
    }
    // A plain insert: one that fails takes the whole migration back, with
    // the rows it was made from still there.
    for message in kept {
        let role = if message.role == "agent" {
            "agent"
        } else {
            "user"
        };
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO conversation_search_doc (conversation_id, item_id, role, body, at) \
             VALUES (?, ?, ?, ?, ?)",
            [
                message.conversation_id.into(),
                format!("old:{}", message.part).into(),
                role.into(),
                message.body.into(),
                message.at.timestamp_millis().into(),
            ],
        ))
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
    use sea_orm_migration::{MigrationTrait, MigratorTrait, SchemaManager};

    use super::Migration;
    use crate::db::migration::Migrator;

    async fn rows(conn: &DatabaseConnection, sql: &str) -> Vec<String> {
        conn.query_all_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned()))
            .await
            .expect("query")
            .iter()
            .map(|row| row.try_get_by_index::<String>(0).expect("text"))
            .collect()
    }

    /// A database as the version before left it, with one conversation of
    /// each kind and what the assistants' index held of them.
    async fn before(long: &str) -> DatabaseConnection {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let steps = Migrator::migrations().len();
        let own = Migrator::migrations()
            .iter()
            .position(|m| m.name().contains("conversation_search"))
            .expect("registered");
        Migrator::up(&conn, Some(own as u32))
            .await
            .expect("migrate");
        assert!(own < steps);
        conn.execute_unprepared("PRAGMA foreign_keys = OFF")
            .await
            .expect("pragma");
        for (id, kind, deleted) in [
            (1, "regular", "NULL"),
            (2, "delegate", "NULL"),
            (3, "regular", "'2026-12-01T00:00:00Z'"),
            (4, "ask", "NULL"),
        ] {
            conn.execute_unprepared(&format!(
                "INSERT INTO conversation (id, folder_id, agent_type, status, kind, \
                 message_count, created_at, updated_at, deleted_at) VALUES ({id}, 1, 'codex', \
                 'completed', '{kind}', 0, '2026-11-20T00:00:00Z', '2026-11-20T00:00:00Z', {deleted})"
            ))
            .await
            .expect("conversation");
        }
        let chars: Vec<char> = long.chars().collect();
        let first: String = chars[..4000].iter().collect();
        let second: String = chars[3800..].iter().collect();
        for (source, id, part, role, body) in [
            ("session", 1, "title", "title", "a title"),
            ("session", 1, "0:turn-0", "prompt", "do the audit"),
            ("session", 1, "1:turn-1", "agent", first.as_str()),
            ("session", 1, "1:turn-1#1", "agent", second.as_str()),
            ("session", 2, "0:turn-0", "prompt", "a sub-agent's"),
            ("session", 3, "0:turn-0", "owner", "a deleted one's"),
            ("session", 4, "0:turn-0", "owner", "on the side"),
            ("timeline", 9, "body", "owner", "the quarterly invoice"),
        ] {
            conn.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO personal_agent_history_doc (source, ref_id, part, role, body, \
                 weight, at) VALUES (?, ?, ?, ?, ?, 1, '2026-11-20T00:00:01Z')",
                [
                    source.into(),
                    id.into(),
                    part.into(),
                    role.into(),
                    body.into(),
                ],
            ))
            .await
            .expect("doc");
        }
        conn
    }

    const MOVED: &str = "SELECT conversation_id || ' ' || item_id || ' ' || role || ' ' || at \
                         FROM conversation_search_doc ORDER BY conversation_id, id";

    #[tokio::test]
    async fn what_was_searched_moves_whole_and_a_second_run_changes_nothing() {
        let long: String = (0..6000)
            .map(|i| char::from_u32(0x4e00 + i % 5000).expect("char"))
            .collect();
        let conn = before(&long).await;
        let manager = SchemaManager::new(&conn);
        let at = "1795132801000";
        for run in 0..2 {
            Migration.up(&manager).await.expect("up");
            assert_eq!(
                rows(&conn, MOVED).await,
                [
                    format!("1 old:0:turn-0 user {at}"),
                    format!("1 old:1:turn-1 agent {at}"),
                    format!("4 old:0:turn-0 user {at}"),
                ],
                "run {run}"
            );
            let bodies = "SELECT body FROM conversation_search_doc WHERE role = 'agent'";
            assert_eq!(rows(&conn, bodies).await, [long.as_str()]);
            assert_eq!(
                rows(&conn, "SELECT source FROM personal_agent_history_doc").await,
                ["timeline"]
            );
            for fts in ["conversation_search_fts", "personal_agent_history_fts"] {
                conn.execute_unprepared(&format!(
                    "INSERT INTO {fts}({fts}, rank) VALUES ('integrity-check', 1)"
                ))
                .await
                .expect(fts);
            }
        }
        // Both indexes still follow their tables.
        conn.execute_unprepared(
            "UPDATE personal_agent_history_doc SET body = 'the yearly audit'; \
             UPDATE conversation_search_doc SET body = 'do the yearly review' WHERE item_id = 'old:0:turn-0' AND conversation_id = 1; \
             DELETE FROM conversation_search_doc WHERE conversation_id = 4;",
        )
        .await
        .expect("edit");
        let hits = |fts: &str| {
            format!("SELECT CAST(rowid AS TEXT) FROM {fts} WHERE {fts} MATCH '\"yea\" AND \"ear\"'")
        };
        assert_eq!(
            rows(&conn, &hits("personal_agent_history_fts")).await.len(),
            1
        );
        assert_eq!(rows(&conn, &hits("conversation_search_fts")).await.len(), 1);
    }
}
