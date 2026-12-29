//! `init_database`: the database open both runtimes start with, which applies
//! a pending backup restore first.
//!
//! Split out of `db` for the crate layering: the database layer goes to a lower
//! crate than `commands::backup::restore` (which reaches the agents, skills and
//! Harness), so `db` itself only offers `init_database_with`, and this root-side
//! wrapper passes the restore in. `db` re-exports it, so the path
//! `crate::db::init_database` is unchanged.

use std::path::Path;

use super::error::DbError;
use super::AppDatabase;
use crate::commands::backup::restore::{
    apply_pending_restore_on_startup, cleanup_transient_dirs, finish_restored_access,
    RestoreApplied,
};

pub async fn init_database(
    app_data_dir: impl AsRef<Path>,
    app_version: &str,
) -> Result<AppDatabase, DbError> {
    let app_data_dir = app_data_dir.as_ref();
    let mut restored = false;
    let db = super::init_database_with(app_data_dir, app_version, |app_data_dir| {
        // Apply any pending restore BEFORE opening a connection — swapping
        // `codeg.db` under a live SQLite handle would corrupt it. A failure here
        // aborts startup loudly (leaving the safety snapshot intact) rather than
        // booting a half-restored data dir.
        match apply_pending_restore_on_startup(app_data_dir) {
            Ok(RestoreApplied::Applied { .. }) => restored = true,
            Ok(RestoreApplied::None) => {}
            Err(e) => return Err(e),
        }
        cleanup_transient_dirs(app_data_dir);
        Ok(())
    })
    .await?;
    // A restore keeps this computer's access settings (devices, tokens):
    // they go into the restored database once the migrations have made the
    // tables they belong in, before anything reads them. What cannot be
    // kept is dropped, never taken from the backup.
    finish_restored_access(app_data_dir)?;
    // The transcripts here need not be those the restored search was read from.
    if restored {
        if let Err(e) =
            super::service::conversation_search_service::mark_stale(&db.conn, None).await
        {
            tracing::warn!("[db] the search is not read again after the restore: {e}");
        }
    }
    // Moves between sources that didn't commit before the last exit roll back
    // (DESIGN §5B); switches to another agent are settled further on, once it is
    // known that no other runtime is at them.
    crate::moves::recover_pending_moves(&db.conn).await;
    Ok(db)
}
