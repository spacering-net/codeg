pub mod error;
pub mod service;
// The schema lives in its own crate; its modules keep their paths here.
pub use codeg_db_schema::db::{entities, migration};

#[cfg(any(test, feature = "test-utils"))]
pub mod test_helpers;

#[cfg(test)]
mod frozen_migration_tests;

use std::path::Path;
use std::time::Duration;

use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement,
};
use sea_orm_migration::MigratorTrait;

use error::DbError;
use migration::Migrator;

pub struct AppDatabase {
    pub conn: DatabaseConnection,
}

/// A debug desktop build: it shares the installed app's data directory, so
/// what it keeps there under fixed names gets names of its own — its
/// database, and its assistants' directories.
pub const DEV_DATA: bool = cfg!(all(debug_assertions, feature = "tauri-runtime"));

pub fn database_file_name() -> &'static str {
    if DEV_DATA {
        "codeg-dev.db"
    } else {
        "codeg.db"
    }
}

/// Open (creating if needed) the database in `app_data_dir`, migrate it and
/// load what the process needs from it before anything else runs.
///
/// `before_open` runs once the data directory exists and before any
/// connection to the database is opened; its error aborts the open as
/// `DbError::Io`. The app's startup passes the pending-backup restore here (see
/// `init_database`, the entry point both runtimes use); a caller with nothing
/// to do first passes `|_| Ok(())`.
pub async fn init_database_with(
    app_data_dir: impl AsRef<Path>,
    app_version: &str,
    before_open: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<AppDatabase, DbError> {
    let app_data_dir = app_data_dir.as_ref();
    std::fs::create_dir_all(app_data_dir)?;

    before_open(app_data_dir).map_err(DbError::Io)?;

    let db_path = app_data_dir.join(database_file_name());
    let db_url = format!(
        "sqlite:{}?mode=rwc",
        urlencoding::encode(&db_path.to_string_lossy())
    );

    // Two processes opening one database at once (the desktop app and a
    // server on the same data dir) can both read the same list of pending
    // migrations before either registers what it ran: the second then fails
    // to register one the first did, and its start aborts. One at a time —
    // held from the read of the pending list until the last registration is
    // written, so the one that waited finds nothing left to run.
    let migrate_lock = migrate_lock(app_data_dir).await?;

    // Apply migrations on a dedicated single connection. The runtime pool below
    // keeps several connections open for read concurrency, but sea-orm spreads a
    // migration's statements across whichever pooled connections are free. A
    // statement that references a column an earlier migration just added (e.g.
    // the `is_chat` → `kind` backfill) can then land on a connection whose
    // cached SQLite schema predates the `ALTER TABLE`, producing a flaky
    // `no such column: "is_chat"` under load. One connection observes every DDL
    // change in order, so the schema it compiles against is always current.
    let mut migrate_opts = ConnectOptions::new(db_url.clone());
    migrate_opts
        .max_connections(1)
        .min_connections(1)
        .connect_timeout(Duration::from_secs(10))
        .sqlx_logging(false);
    let migrate_conn = Database::connect(migrate_opts).await?;
    apply_sqlite_pragmas(&migrate_conn).await?;
    Migrator::up(&migrate_conn, None)
        .await
        .map_err(|e| DbError::Migration(e.to_string()))?;
    migrate_conn.close().await?;
    drop(migrate_lock);

    // Runtime connection pool. Migrations are already applied above, so the
    // schema is stable and spreading queries across pooled connections is safe.
    // Three connections, not five: each SQLite connection carries its own
    // page cache (see `cache_size` below), and the desktop app's DB work is
    // short, WAL-serialized queries. The pool is a steady resident cost in the
    // app process; three is the concurrency the UI, token sync and history
    // paths actually use.
    let mut opts = ConnectOptions::new(db_url);
    opts.max_connections(3)
        .min_connections(1)
        .connect_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(120))
        .sqlx_logging(false);
    let conn = Database::connect(opts).await?;
    apply_sqlite_pragmas(&conn).await?;

    service::app_metadata_service::update_app_version(&conn, app_version).await?;

    // Publish user-registered ACP agents into the process-global launch
    // registry before anything can ask for agent metadata. This is the single
    // chokepoint every runtime (desktop, server) goes through, so custom agents
    // are live from the first `all_acp_agents()` / `get_agent_meta()` call.
    // A failure here must not block startup — the built-in agents still work.
    if let Err(e) = service::custom_agent_service::hydrate_registry(&conn).await {
        tracing::warn!(target: "codeg_lib::db", "[custom-agent] failed to hydrate custom agent registry: {e}");
    }

    // Load user-authorized workspace links before any file command can run, so
    // the workspace path guard follows exactly the symlinks the user created
    // and nothing else. A failure here fails *closed* (registry stays empty:
    // linked subtrees look unreadable) rather than blocking startup.
    match crate::folder_links::hydrate(&conn).await {
        Ok(count) if count > 0 => {
            tracing::info!(target: "codeg_lib::db", "[folder-link] hydrated {count} workspace link(s)");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(target: "codeg_lib::db", "[folder-link] failed to hydrate workspace links: {e}"),
    }

    Ok(AppDatabase { conn })
}

/// `<db file>.migrate.lock` next to the database, held exclusively: waits
/// while another process runs the migrations.
async fn migrate_lock(app_data_dir: &Path) -> Result<std::fs::File, DbError> {
    let path = app_data_dir.join(format!("{}.migrate.lock", database_file_name()));
    let locked = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.lock()?;
        Ok(file)
    })
    .await
    .map_err(|e| DbError::Io(std::io::Error::other(e.to_string())))?;
    Ok(locked?)
}

/// Apply SQLite performance and reliability pragmas to a freshly opened
/// connection. `journal_mode=WAL` persists in the database header; the rest are
/// per-connection settings that must be re-applied every time a connection opens.
async fn apply_sqlite_pragmas(conn: &DatabaseConnection) -> Result<(), DbError> {
    for pragma in [
        "PRAGMA journal_mode=WAL;",
        "PRAGMA busy_timeout=5000;",
        "PRAGMA synchronous=NORMAL;",
        "PRAGMA foreign_keys=ON;",
        // 4 MiB per connection (was 8). The pool is three, so this is ~12 MiB
        // of page cache instead of ~40 MiB; SQLite's WAL and OS page cache
        // still absorb the hot pages.
        "PRAGMA cache_size=-4000;",
    ] {
        conn.execute_raw(Statement::from_string(DbBackend::Sqlite, pragma.to_owned()))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `before_open` runs once the data directory exists and before the
    /// database file is created; its error aborts the open as `DbError::Io`,
    /// with no database left behind.
    #[tokio::test]
    async fn before_open_runs_first_and_its_error_aborts_the_open() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("data");
        let opened = init_database_with(&dir, "test", |data_dir| {
            assert!(data_dir.is_dir(), "the data directory exists by now");
            assert!(!data_dir.join(database_file_name()).exists());
            Err(std::io::Error::other("refused"))
        })
        .await;
        let Err(err) = opened else {
            panic!("an error from before_open must abort the open");
        };
        assert!(matches!(err, DbError::Io(_)), "{err}");
        assert!(!dir.join(database_file_name()).exists());
    }
}
