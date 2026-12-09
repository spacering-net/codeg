//! What backup and restore (stream BK, in the root crate) need from the
//! installer (stream I0, in `codeg-harness`) (plan §10.3 "备份与恢复",
//! §11.4.1 "备份接口", `plan/deltas.md` D26, D35).
//!
//! The installer implements [`ExtensionsBackup`]; BK holds an
//! [`ExtensionsLockGuard`] from taking the lock until its journaled swap of
//! the extensions root is done, builds the restore journal's swap unit itself
//! (that type is private to the root crate), and copies what
//! [`ExtensionsBackup::snapshot_manifest`] lists. Startup then runs, in this
//! order: apply a pending restore (before SQLite opens) → [`ExtensionsBackup::replay_cleanup`]
//! → activate.
//!
//! Lock order: `extensions.lock` is never nested inside another Harness
//! lock; restore, which needs several, takes plugins → skills → extensions.
//!
//! All functions are synchronous and never touch the database: they run in
//! the startup path before it is open.

use std::any::Any;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ExtError;
use crate::ids::{ExtensionId, InstanceId};

/// Holding `extensions.lock`, the cross-process lock of the extensions root.
/// Dropping it releases the lock. The installer wraps its own lock guard in
/// it, so this crate needs no lock implementation.
pub struct ExtensionsLockGuard {
    _held: Box<dyn Any + Send + Sync>,
}

impl ExtensionsLockGuard {
    /// Wraps whatever keeps the lock held until dropped.
    pub fn new<T: Send + Sync + 'static>(held: T) -> Self {
        Self {
            _held: Box::new(held),
        }
    }
}

impl fmt::Debug for ExtensionsLockGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExtensionsLockGuard")
    }
}

/// A file or directory to put in the backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SnapshotEntryKind {
    /// A file.
    File,
    /// A directory and everything below it.
    Directory,
}

/// One entry of a backup snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotEntry {
    /// Relative to the extensions root, `/`-separated.
    pub path: String,
    /// File or directory.
    pub kind: SnapshotEntryKind,
    /// Holds secrets (`data/<id>/secrets.json`, `settings-secrets.json` and
    /// the directories holding them): restore must create it owner-only from
    /// the start, through [`crate::platform`].
    pub private: bool,
}

/// What a backup of the extensions root copies, listed while holding the
/// lock: the records file, the revision directory each record names, every
/// installed extension's data directory and settings snapshots. Never the
/// staging and trash directories, development links' data, or the secret key
/// index (it lives outside the root and must survive a restore).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotManifest {
    /// The extensions root the paths are relative to.
    pub root: PathBuf,
    /// What to copy.
    pub entries: Vec<SnapshotEntry>,
}

/// An instance whose secret cleanup did not finish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CleanupFailure {
    /// The instance.
    pub instance: InstanceId,
    /// Why (never a secret).
    pub message: String,
}

/// The result of replaying the uninstall cleanup log.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReplay {
    /// Instances whose cleanup finished (their index entries are gone).
    pub cleaned: Vec<InstanceId>,
    /// Instances still pending: their id must not be installed, activated or
    /// linked until a later replay succeeds.
    pub failed: Vec<CleanupFailure>,
}

impl CleanupReplay {
    /// Whether every pending cleanup finished.
    pub fn is_clean(&self) -> bool {
        self.failed.is_empty()
    }

    /// Whether `id` (installed or linked) is still blocked by a pending
    /// cleanup.
    pub fn blocks(&self, id: &ExtensionId) -> bool {
        self.failed
            .iter()
            .any(|failure| failure.instance.extension_id() == id)
    }
}

/// Why a backup function failed.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The lock stayed held for the whole wait.
    #[error("extensions.lock is busy")]
    Busy,
    /// File I/O failed.
    #[error("cannot access {path}: {source}")]
    Io {
        /// The path.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The records file cannot be read, or is a newer Codeg's: nothing is
    /// listed rather than a partial snapshot.
    #[error("the extension records cannot be read: {message}")]
    Unreadable {
        /// Why.
        message: String,
    },
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<ExtError> for BackupError {
    fn from(error: ExtError) -> Self {
        BackupError::Ext(Box::new(error))
    }
}

/// The installer's side of backup and restore. Synchronous, database-free.
pub trait ExtensionsBackup: Send + Sync {
    /// The extensions root this process uses (the root crate computed it:
    /// `<data dir>/extensions`, or `extensions-dev` for the development
    /// desktop build, `plan/deltas.md` D25).
    fn extensions_root(&self) -> PathBuf;

    /// Takes `extensions.lock`, blocking this thread up to `wait`. Not to be
    /// called on an async worker thread, nor while already holding the lock
    /// (it is not reentrant).
    fn lock_blocking(&self, wait: Duration) -> Result<ExtensionsLockGuard, BackupError>;

    /// With the lock held (`guard` proves it), lists what a backup copies.
    fn snapshot_manifest(
        &self,
        guard: &ExtensionsLockGuard,
    ) -> Result<SnapshotManifest, BackupError>;

    /// Replays the uninstall cleanup log: deletes the listed secrets of every
    /// instance marked for cleanup, drops the entries whose keys are all
    /// confirmed gone. Takes `extensions.lock` itself; call it without
    /// holding the guard, after a pending restore and before any activation.
    fn replay_cleanup(&self) -> Result<CleanupReplay, BackupError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct Flag(Arc<AtomicBool>);

    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    #[test]
    fn backup_guard_releases_on_drop() {
        let held = Arc::new(AtomicBool::new(true));
        let guard = ExtensionsLockGuard::new(Flag(held.clone()));
        assert!(held.load(Ordering::SeqCst));
        assert_eq!(format!("{guard:?}"), "ExtensionsLockGuard");
        drop(guard);
        assert!(!held.load(Ordering::SeqCst));
    }

    #[test]
    fn backup_cleanup_replay_blocks_failed_ids() {
        let replay = CleanupReplay {
            cleaned: vec!["acme.done".parse().expect("instance")],
            failed: vec![CleanupFailure {
                instance: "dev:acme.board".parse().expect("instance"),
                message: "keyring locked".to_owned(),
            }],
        };
        assert!(!replay.is_clean());
        assert!(replay.blocks(&"acme.board".parse().expect("id")));
        assert!(!replay.blocks(&"acme.done".parse().expect("id")));
    }
}
