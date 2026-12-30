//! The database around an upgrade that changed it.
//!
//! The version before an upgrade can't open a database with the upgrade's
//! migrations. An upgrade that fails its trial therefore hands back the copy
//! made before them (see [`crate::db::before_migration`]) along with the
//! program; once it has passed, there is no going back to that program.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sea_orm::DatabaseConnection;

use crate::db::before_migration::{changed_by, on_copy};
use crate::db::database_file_name;
use crate::db::error::DbError;
use crate::runtime_lock::{self, RuntimeLock};
use crate::update::install;

/// Whether this version ran migrations on the database, so that the one
/// before it can't be rolled back to.
pub async fn changed_by_this_version(conn: &DatabaseConnection) -> Result<bool, DbError> {
    changed_by(conn, env!("CARGO_PKG_VERSION")).await
}

/// The upgrade that made `copy` before it changed the database failed: the
/// database gets back what it held then, unless another program has it open,
/// or it is another directory's: this start may have been given another one.
pub fn put_back(data_dir: &Path, copy: &Path) {
    let real = |dir: &Path| dir.canonicalize().ok();
    if !copy.is_file() || copy.parent().and_then(real) != real(data_dir) {
        return;
    }
    // Held until it is done, so that none opens meanwhile either.
    let _alone = match runtime_lock::try_exclusive(data_dir) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            tracing::error!(
                "[update] the database is left as the upgrade changed it, since another codeg \
                 has it open; its copy is {}",
                copy.display()
            );
            return;
        }
        // Where files can't be locked, that was never told.
        Err(e) => {
            tracing::warn!("[update] could not lock the database to put it back: {e}");
            None
        }
    };
    if let Err(e) = restore(&data_dir.join(database_file_name()), copy) {
        tracing::error!(
            "[update] could not put the database back: {e}; its copy is {}",
            copy.display()
        );
        return;
    }
    tracing::info!("[update] put the database back as it was before the upgrade");
    // Once only: what the program before writes from here on is its own.
    if let Err(e) = std::fs::remove_file(copy) {
        tracing::warn!("[update] could not remove {}: {e}", copy.display());
    }
}

/// Into the database in place, as one transaction: a connection that is still
/// closing, or another program on the same data directory, never sees half of
/// it, and no write-ahead log is left that belongs to other contents.
fn restore(database: &Path, copy: &Path) -> rusqlite::Result<()> {
    let mut conn = rusqlite::Connection::open(database)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.restore(rusqlite::MAIN_DB, copy, rusqlite::backup::NO_PROGRESS)
}

/// A server's start, held from before it opens the database until it ends.
/// Dropped without [`Trial::passed`] while its upgrade is on trial, it puts
/// the database back: the supervisor that brings back the program may be the
/// earlier version's, which knows nothing of the database.
pub struct Trial {
    data_dir: PathBuf,
    /// Says which copy the upgrade made: none without a trial, or before it
    /// changed anything.
    marker: Option<PathBuf>,
    /// This server's own hold on the data directory.
    lock: Option<RuntimeLock>,
}

impl Trial {
    pub fn new(data_dir: &Path, lock: Option<RuntimeLock>) -> Self {
        on_copy(install::note_database_copy);
        Self {
            data_dir: data_dir.to_path_buf(),
            marker: install::upgrade_marker_path(),
            lock,
        }
    }

    /// The server ended as it was asked to. Its hold ends with the process.
    pub fn passed(self) {
        std::mem::forget(self);
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            lock.release();
        }
        if let Some(copy) = self.marker.as_deref().and_then(install::copy_noted_in) {
            put_back(&self.data_dir, &copy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database file with one row, in the journal mode the app uses.
    fn database(path: &Path, content: &str) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).expect("open");
        conn.execute_batch(&format!(
            "PRAGMA journal_mode=WAL; CREATE TABLE note (text TEXT);
             INSERT INTO note VALUES ('{content}');"
        ))
        .expect("seed");
        conn
    }

    fn content(path: &Path) -> String {
        rusqlite::Connection::open(path)
            .expect("open")
            .query_row("SELECT text FROM note", [], |row| row.get(0))
            .expect("read")
    }

    /// A data directory whose database an upgrade changed, with the copy
    /// made before.
    struct Changed {
        dir: tempfile::TempDir,
        live: PathBuf,
        copy: PathBuf,
    }

    fn changed() -> Changed {
        let dir = tempfile::tempdir().expect("tempdir");
        let live = dir.path().join(database_file_name());
        let copy = dir
            .path()
            .join(format!("{}.before-2.0.0", database_file_name()));
        drop(database(&live, "changed"));
        drop(database(&copy, "as it was"));
        Changed { dir, live, copy }
    }

    #[test]
    fn a_failed_upgrade_gives_the_database_back_once() {
        let Changed { dir, live, copy } = changed();
        // Still open somewhere, as a connection on its way out is.
        let lingering = rusqlite::Connection::open(&live).expect("open");

        put_back(dir.path(), &copy);
        assert_eq!(content(&live), "as it was");
        assert!(!copy.exists());
        drop(lingering);

        let conn = rusqlite::Connection::open(&live).expect("open");
        conn.execute("UPDATE note SET text = 'written since'", [])
            .expect("write");
        drop(conn);
        put_back(dir.path(), &copy);
        assert_eq!(content(&live), "written since");
    }

    #[test]
    fn the_copy_of_another_directory_is_not_put_back() {
        let first = changed();
        let second = changed();
        put_back(second.dir.path(), &first.copy);
        assert_eq!(content(&second.live), "changed");
        assert!(first.copy.exists());
    }

    #[test]
    fn a_database_another_program_has_open_is_left_as_it_is() {
        let Changed { dir, live, copy } = changed();
        let desktop = runtime_lock::try_shared(dir.path()).expect("lock").expect("free");
        put_back(dir.path(), &copy);
        assert_eq!(content(&live), "changed");
        assert!(copy.exists());
        drop(desktop);
    }

    /// The marker of an upgrade that was staged and changed nothing yet.
    fn staged(dir: &Path) -> PathBuf {
        let marker = dir.join("staged");
        std::fs::write(&marker, "staged\n").expect("marker");
        marker
    }

    /// A server starting, with its own hold on the directory.
    fn start(dir: &Path, marker: &Path) -> Trial {
        Trial {
            data_dir: dir.to_path_buf(),
            marker: Some(marker.to_path_buf()),
            lock: runtime_lock::try_shared(dir).expect("lock"),
        }
    }

    #[test]
    fn only_the_copy_the_failed_upgrade_made_is_put_back() {
        let Changed { dir, live, copy } = changed();
        let marker = staged(dir.path());
        drop(start(dir.path(), &marker));
        assert_eq!(content(&live), "changed", "the copy is another program's");

        // Its first launch made one and was cut short; the second one fails.
        install::note_copy_in(&marker, &copy).expect("note");
        drop(start(dir.path(), &marker));
        assert_eq!(content(&live), "as it was");
    }

    #[test]
    fn a_server_that_ends_as_asked_keeps_its_database() {
        let Changed { dir, live, copy } = changed();
        let marker = staged(dir.path());
        install::note_copy_in(&marker, &copy).expect("note");
        start(dir.path(), &marker).passed();
        assert_eq!(content(&live), "changed");
    }

    #[test]
    fn a_start_that_panics_on_trial_puts_the_database_back() {
        let Changed { dir, live, copy } = changed();
        let marker = staged(dir.path());
        install::note_copy_in(&marker, &copy).expect("note");
        let failing = start(dir.path(), &marker);
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _trial = failing;
            panic!("Failed to initialize database");
        }));
        assert!(ended.is_err());
        assert_eq!(content(&live), "as it was");
    }

    #[test]
    fn without_a_staged_upgrade_no_copy_is_noted() {
        let Changed { dir, copy, .. } = changed();
        let marker = dir.path().join("staged");
        install::note_copy_in(&marker, &copy).expect("note");
        assert!(!marker.exists());
    }
}
