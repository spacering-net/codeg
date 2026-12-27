//! The copy of the database made before a new version changes it.
//!
//! An older program refuses a database with migrations it doesn't know, so
//! going back to one takes the database it left. A server whose upgrade
//! fails gets this copy put back; everywhere else it lies beside the
//! database for whoever needs it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sea_orm::{ConnectionTrait, DatabaseConnection};
use sea_orm_migration::MigratorTrait;

use super::database_file_name;
use super::error::DbError;
use super::migration::Migrator;
use super::service::app_metadata_service::{delete_value, get_value, upsert_value};

/// There while migrations run on a database that existed before. Still there
/// at the next start, an attempt was cut short: the database is no longer as
/// the older version left it, and the copy made then is the one to keep.
const MIGRATING_KEY: &str = "migrating_to";

/// The version that last ran migrations on this database.
const MIGRATED_BY_KEY: &str = "migrated_by";

/// What a copy is called while it is written.
const PART: &str = ".part";

static ON_COPY: OnceLock<fn(&Path) -> io::Result<()>> = OnceLock::new();

/// Have `tell` told of every copy this process makes, once it is whole and
/// before anything changes: which one is its own, a file doesn't say. Nothing
/// changes if `tell` fails.
pub fn on_copy(tell: fn(&Path) -> io::Result<()>) {
    let _ = ON_COPY.set(tell);
}

/// Run the migrations this database doesn't have yet, `version`'s, after a
/// copy of a database that existed before.
pub(super) async fn migrate(
    conn: &DatabaseConnection,
    data_dir: &Path,
    version: &str,
) -> Result<(), DbError> {
    // A list that can't be read is an error `up` meets too, and reports.
    let applied = Migrator::get_applied_migrations_read_only(conn)
        .await
        .map_or(0, |applied| applied.len());
    let pending = Migrator::get_pending_migrations_read_only(conn)
        .await
        .map_or(0, |pending| pending.len());

    if applied > 0 && pending > 0 {
        if get_value(conn, MIGRATING_KEY).await?.is_none() {
            match copy_database(conn, data_dir, version).await {
                Ok(copy) => {
                    tracing::info!(
                        target: "codeg_lib::db",
                        "[db] copied the database to {} before {pending} migration(s)",
                        copy.display()
                    );
                    if let Some(tell) = ON_COPY.get() {
                        tell(&copy)?;
                    }
                }
                Err(e) => tracing::warn!(
                    target: "codeg_lib::db",
                    "[db] could not copy the database before {pending} migration(s): {e}"
                ),
            }
        }
        upsert_value(conn, MIGRATING_KEY, version).await?;
    }

    Migrator::up(conn, None)
        .await
        .map_err(|e| DbError::Migration(e.to_string()))?;

    if pending > 0 {
        upsert_value(conn, MIGRATED_BY_KEY, version).await?;
        delete_value(conn, MIGRATING_KEY).await?;
    }
    Ok(())
}

/// Whether `version` ran migrations on this database, so that the program
/// before it can no longer open it.
#[codeg_macros::boxed_async]
pub async fn changed_by(conn: &DatabaseConnection, version: &str) -> Result<bool, DbError> {
    let migrated_by = get_value(conn, MIGRATED_BY_KEY).await?;
    Ok(migrated_by.as_deref() == Some(version))
}

fn copy_prefix() -> String {
    format!("{}.before-", database_file_name())
}

/// Every copy in `data_dir`, unfinished ones too.
fn copies(data_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let prefix = copy_prefix();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(data_dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Copy the database beside itself and drop the copies made before it. The
/// copy has its name only once it is whole and on disk.
async fn copy_database(
    conn: &DatabaseConnection,
    data_dir: &Path,
    version: &str,
) -> Result<PathBuf, DbError> {
    let copy = data_dir.join(format!("{}{version}", copy_prefix()));
    let part = data_dir.join(format!("{}{version}{PART}", copy_prefix()));
    remove_if_there(&part)?;

    let written = write_copy(conn, data_dir, &part).await;
    let placed = written.and_then(|()| std::fs::rename(&part, &copy).map_err(DbError::from));
    if let Err(e) = placed {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }

    for older in copies(data_dir)?.into_iter().filter(|path| *path != copy) {
        if let Err(e) = std::fs::remove_file(&older) {
            tracing::warn!(
                target: "codeg_lib::db",
                "[db] could not remove the older copy {}: {e}",
                older.display()
            );
        }
    }
    Ok(copy)
}

async fn write_copy(
    conn: &DatabaseConnection,
    data_dir: &Path,
    part: &Path,
) -> Result<(), DbError> {
    // One consistent snapshot, whatever is still in the write-ahead log.
    let quoted = part.to_string_lossy().replace('\'', "''");
    conn.execute_unprepared(&format!("VACUUM INTO '{quoted}'"))
        .await?;
    let live = std::fs::metadata(data_dir.join(database_file_name()))?;
    std::fs::set_permissions(part, live.permissions())?;
    // Windows flushes only a file open for writing.
    std::fs::OpenOptions::new()
        .write(true)
        .open(part)?
        .sync_all()?;
    Ok(())
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_database_with;
    use sea_orm::{ConnectOptions, Database};

    /// A database file as it is, over one connection, as migrations need it.
    async fn open(path: &Path) -> DatabaseConnection {
        let path = path.to_string_lossy();
        let url = format!("sqlite:{}?mode=rwc", urlencoding::encode(&path));
        let mut options = ConnectOptions::new(url);
        options.max_connections(1);
        Database::connect(options).await.expect("open")
    }

    fn all_but_the_last() -> usize {
        <Migrator as MigratorTrait>::migrations().len() - 1
    }

    /// The database an older version left in `dir`: the newest migration is
    /// not in it yet.
    async fn older_database(dir: &Path) -> DatabaseConnection {
        let conn = open(&dir.join(database_file_name())).await;
        Migrator::up(&conn, Some(all_but_the_last() as u32))
            .await
            .expect("the older version's migrations");
        conn
    }

    async fn start(dir: &Path, version: &str) -> DatabaseConnection {
        init_database_with(dir, version, |_| Ok(()))
            .await
            .expect("start")
            .conn
    }

    fn copy_of(dir: &Path, version: &str) -> PathBuf {
        dir.join(format!("{}{version}", copy_prefix()))
    }

    /// The finished ones.
    fn whole_copies(dir: &Path) -> Vec<PathBuf> {
        let mut found = copies(dir).expect("copies");
        found.retain(|path| !path.to_string_lossy().ends_with(PART));
        found
    }

    static TOLD: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    /// What every test here is told through; it can't take in one of these.
    const REFUSED: &str = "3.0.0";

    fn tell(copy: &Path) -> io::Result<()> {
        if copy.to_string_lossy().ends_with(REFUSED) {
            return Err(io::Error::other("no space left"));
        }
        TOLD.lock().expect("told").push(copy.to_path_buf());
        Ok(())
    }

    #[tokio::test]
    async fn a_database_is_copied_before_a_new_version_changes_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        let older = older_database(dir).await;
        upsert_value(&older, "kept", "yes").await.expect("seed");
        older.close().await.expect("close");
        // What earlier upgrades left behind, one of them unfinished.
        std::fs::write(copy_of(dir, "1.0.0"), "old").expect("older copy");
        std::fs::write(copy_of(dir, "1.0.0.part"), "old").expect("unfinished copy");

        on_copy(tell);
        let db = start(dir, "2.0.0").await;

        let copy = copy_of(dir, "2.0.0");
        assert_eq!(copies(dir).expect("copies"), vec![copy.clone()]);
        assert!(TOLD.lock().expect("told").contains(&copy));
        let copied = open(&copy).await;
        let applied = Migrator::get_applied_migrations_read_only(&copied)
            .await
            .expect("the copy's migrations");
        assert_eq!(applied.len(), all_but_the_last());
        let kept = get_value(&copied, "kept").await.expect("read");
        assert_eq!(kept.as_deref(), Some("yes"));
        let cut_short = get_value(&copied, MIGRATING_KEY).await.expect("read");
        assert_eq!(cut_short, None);

        assert!(changed_by(&db, "2.0.0").await.expect("read"));
        let cut_short = get_value(&db, MIGRATING_KEY).await.expect("read");
        assert_eq!(cut_short, None);
    }

    #[tokio::test]
    async fn nothing_changes_when_the_copy_can_not_be_noted() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        older_database(dir).await.close().await.expect("close");

        on_copy(tell);
        let started = init_database_with(dir, REFUSED, |_| Ok(())).await;

        assert!(matches!(started, Err(DbError::Io(_))));
        let left = open(&dir.join(database_file_name())).await;
        let applied = Migrator::get_applied_migrations_read_only(&left)
            .await
            .expect("its migrations");
        assert_eq!(applied.len(), all_but_the_last());
    }

    #[tokio::test]
    async fn nothing_is_copied_when_nothing_older_changes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();

        let created = start(dir, "2.0.0").await;
        assert!(whole_copies(dir).is_empty(), "there was nothing to copy");
        assert!(changed_by(&created, "2.0.0").await.expect("read"));
        created.close().await.expect("close");

        let next = start(dir, "2.0.1").await;
        assert!(whole_copies(dir).is_empty(), "no migration was pending");
        assert!(!changed_by(&next, "2.0.1").await.expect("read"));
    }

    #[tokio::test]
    async fn the_copy_made_before_an_attempt_cut_short_stays() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        let half_way = older_database(dir).await;
        upsert_value(&half_way, MIGRATING_KEY, "2.0.0")
            .await
            .expect("cut short");
        half_way.close().await.expect("close");
        std::fs::write(copy_of(dir, "2.0.0"), "as it was").expect("its copy");

        let db = start(dir, "2.0.1").await;

        assert_eq!(copies(dir).expect("copies"), vec![copy_of(dir, "2.0.0")]);
        let copy = std::fs::read_to_string(copy_of(dir, "2.0.0")).expect("read");
        assert_eq!(copy, "as it was");
        assert!(changed_by(&db, "2.0.1").await.expect("read"));
        let cut_short = get_value(&db, MIGRATING_KEY).await.expect("read");
        assert_eq!(cut_short, None);
    }

    #[tokio::test]
    async fn a_copy_that_fails_does_not_stop_the_start() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        older_database(dir).await.close().await.expect("close");
        // No file can be written under this name.
        std::fs::create_dir(copy_of(dir, "2.0.0.part")).expect("in the way");

        let db = start(dir, "2.0.0").await;

        assert!(whole_copies(dir).is_empty());
        assert!(changed_by(&db, "2.0.0").await.expect("read"));
    }
}
