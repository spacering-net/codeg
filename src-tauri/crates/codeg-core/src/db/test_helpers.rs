//! Test scaffolding: fresh in-memory SQLite database + minimal seed helpers.
//! Used by manager + lifecycle tests that need a real DB without touching the
//! filesystem.

use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};

use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
use sea_orm_migration::MigratorTrait;

use crate::db::error::DbError;
use crate::db::migration::Migrator;
use crate::db::service::{conversation_service, folder_service};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;

/// On-disk SQLite DB mirroring `init_database` essentials. Backup tests need a
/// real file because `VACUUM INTO` against a `sqlite::memory:` pool routes the
/// snapshot to a separate, empty connection.
pub async fn fresh_disk_db(dir: &Path) -> AppDatabase {
    let path = dir.join("source.db");
    let url = format!("sqlite:{}?mode=rwc", path.to_string_lossy());
    let conn = Database::connect(url).await.expect("open disk db");
    conn.execute_raw(Statement::from_string(
        DbBackend::Sqlite,
        "PRAGMA journal_mode=WAL;".to_owned(),
    ))
    .await
    .expect("wal pragma");
    conn.execute_raw(Statement::from_string(
        DbBackend::Sqlite,
        "PRAGMA foreign_keys=ON;".to_owned(),
    ))
    .await
    .expect("foreign_keys pragma");
    Migrator::up(&conn, None)
        .await
        .map_err(|e| DbError::Migration(e.to_string()))
        .expect("run migrations");
    AppDatabase { conn }
}

pub async fn fresh_in_memory_db() -> AppDatabase {
    let conn = Database::connect("sqlite::memory:")
        .await
        .expect("open in-memory sqlite");
    // Match the production pragma set as closely as needed for migrations.
    conn.execute_raw(Statement::from_string(
        DbBackend::Sqlite,
        "PRAGMA foreign_keys=ON;".to_owned(),
    ))
    .await
    .expect("foreign_keys pragma");
    Migrator::up(&conn, None)
        .await
        .map_err(|e| DbError::Migration(e.to_string()))
        .expect("run migrations");
    AppDatabase { conn }
}

/// A database with every migration before `name`, as a version without it left
/// one. [`migrate`] brings it up to date.
pub async fn db_before(name: &str) -> AppDatabase {
    let conn = Database::connect("sqlite::memory:")
        .await
        .expect("open in-memory sqlite");
    conn.execute_raw(Statement::from_string(
        DbBackend::Sqlite,
        "PRAGMA foreign_keys=ON;".to_owned(),
    ))
    .await
    .expect("foreign_keys pragma");
    let before = <Migrator as MigratorTrait>::migrations()
        .iter()
        .position(|migration| migration.name() == name)
        .expect("a registered migration");
    Migrator::up(&conn, Some(before as u32))
        .await
        .expect("run the migrations before");
    AppDatabase { conn }
}

/// Run the migrations `db` doesn't have yet.
pub async fn migrate(db: &AppDatabase) {
    Migrator::up(&db.conn, None).await.expect("run migrations");
}

pub async fn seed_folder(db: &AppDatabase, path: &str) -> i32 {
    folder_service::add_folder(&db.conn, path)
        .await
        .expect("seed folder")
        .id
}

/// Conversations made in `db` from here on get ids no other test's database
/// has. What the process keeps by a conversation's id, locks above all, is then
/// this test's alone.
pub async fn own_conversation_ids(db: &AppDatabase) {
    static NEXT: AtomicI32 = AtomicI32::new(1_000_000);
    let before = NEXT.fetch_add(1_000, Ordering::Relaxed);
    for sql in [
        "DELETE FROM sqlite_sequence WHERE name = 'conversation'".to_owned(),
        format!("INSERT INTO sqlite_sequence (name, seq) VALUES ('conversation', {before})"),
    ] {
        db.conn
            .execute_raw(Statement::from_string(DbBackend::Sqlite, sql))
            .await
            .expect("set where the ids go on");
    }
}

pub async fn seed_conversation(db: &AppDatabase, folder_id: i32, agent_type: AgentType) -> i32 {
    conversation_service::create(&db.conn, folder_id, agent_type, None, None)
        .await
        .expect("seed conversation")
        .id
}
