//! The installer's side of backup and restore (extensions plan §10.3
//! "备份与恢复", §11.4.1 "备份接口"; plan deltas D26, D35). Stream I0.
//!
//! [`ExtensionsBackupStore`] implements `codeg_extension::install::ExtensionsBackup`
//! for stream BK. It needs only the layout and the secret backend: BK builds
//! it in the startup path before the database opens. Everything is
//! synchronous.
//!
//! - `lock_blocking` wraps a [`super::store::StoreGuard`] in the contract's
//!   `ExtensionsLockGuard`; BK holds it from listing the snapshot to the last
//!   move of its journaled swap. Lock order with the other Harness locks:
//!   plugins → skills → extensions (D35).
//! - `snapshot_manifest` lists `records.json`, the revision directory each
//!   record names (current and `previous`), every installed extension's
//!   `data/<id>/` (secret files marked `private`) and `settings/<id>/`;
//!   never `.staging/`, `.trash/`, `data/dev/`, `settings/dev/`, `agents/`,
//!   nor the secret key index (it lives outside the root). An unreadable or
//!   newer-format `records.json` lists nothing (`Unreadable`). The index
//!   list is in the database (D41), not here.
//! - `replay_cleanup` takes the lock itself and runs
//!   `secrets_index::replay_all`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::install::{
    BackupError, CleanupReplay, ExtensionsBackup, ExtensionsLockGuard, SnapshotManifest,
};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::ExtError;

use super::secrets_index::SecretBackend;

/// The installer's backup interface, over one extensions root.
pub struct ExtensionsBackupStore {
    /// The extensions root and the files beside it.
    pub layout: ExtensionsLayout,
    /// Where secret values live (the cleanup replay deletes from it).
    pub secrets: Arc<dyn SecretBackend>,
}

impl ExtensionsBackupStore {
    /// The backup interface of `layout`.
    pub fn new(layout: ExtensionsLayout, secrets: Arc<dyn SecretBackend>) -> Self {
        Self { layout, secrets }
    }
}

impl ExtensionsBackup for ExtensionsBackupStore {
    fn extensions_root(&self) -> PathBuf {
        self.layout.root().to_path_buf()
    }

    fn lock_blocking(&self, wait: Duration) -> Result<ExtensionsLockGuard, BackupError> {
        // NOT_IMPLEMENTED(I0)
        let _ = wait;
        Err(ExtError::not_implemented("I0").into())
    }

    fn snapshot_manifest(
        &self,
        guard: &ExtensionsLockGuard,
    ) -> Result<SnapshotManifest, BackupError> {
        // NOT_IMPLEMENTED(I0)
        let _ = guard;
        Err(ExtError::not_implemented("I0").into())
    }

    fn replay_cleanup(&self) -> Result<CleanupReplay, BackupError> {
        // NOT_IMPLEMENTED(I0)
        Err(ExtError::not_implemented("I0").into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "I0: pending"]
    fn backup_snapshot_lists_records_revisions_data_and_settings_only() {
        // A root with two installs (one with a `previous` revision), a dev
        // link's data, staging and trash: the manifest lists records.json,
        // the three revision dirs, data/<id>/ of both installs and their
        // settings dirs, and nothing else; secret files are `private: true`.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn backup_snapshot_refuses_unreadable_records() {
        // Corrupt or newer-format records.json: `Unreadable`, no partial
        // manifest.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn backup_lock_blocking_waits_and_times_out() {
        // With the async lock held by the installer, lock_blocking with a
        // short wait is `Busy`; after release it succeeds and drops cleanly.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn backup_replay_cleanup_takes_the_lock_and_reports_failures() {
        // Two pending instances, one whose keys MemorySecrets cannot delete:
        // `cleaned` has the first, `failed` the second, `blocks(id)` is true
        // for it.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn backup_restore_then_replay_then_activate_order() {
        // After a root swap that brings back a record with an Uninstall stop
        // intent: replay_cleanup, then the installer's startup finishes the
        // uninstall before anything is activated.
    }
}
