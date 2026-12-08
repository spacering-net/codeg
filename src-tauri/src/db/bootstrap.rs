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
    apply_pending_restore_on_startup, cleanup_transient_dirs, RestoreApplied,
};

pub async fn init_database(
    app_data_dir: impl AsRef<Path>,
    app_version: &str,
) -> Result<AppDatabase, DbError> {
    super::init_database_with(app_data_dir, app_version, |app_data_dir| {
        // Apply any pending restore BEFORE opening a connection — swapping
        // `codeg.db` under a live SQLite handle would corrupt it. A failure here
        // aborts startup loudly (leaving the safety snapshot intact) rather than
        // booting a half-restored data dir.
        match apply_pending_restore_on_startup(app_data_dir) {
            Ok(RestoreApplied::Applied { .. }) => {}
            Ok(RestoreApplied::None) => {}
            Err(e) => return Err(e),
        }
        cleanup_transient_dirs(app_data_dir);
        Ok(())
    })
    .await
}
