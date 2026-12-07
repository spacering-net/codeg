//! The installer's files and their lock (extensions plan §10.3 "存放",
//! v2.2 §6.1; plan deltas D25, D35, D36, D37). Stream I0.
//!
//! Rewritten after `harness/plugins/store.rs` (D36), not shared with it:
//!
//! - `extensions.lock` ([`lock`], [`lock_blocking`]): the two-layer lock of
//!   `commands::mcp_engine::lock` (a mutex in this process, then the lock
//!   file across processes) at `ExtensionsLayout::lock_file`. Never nested
//!   inside another Harness lock; restore takes plugins → skills →
//!   extensions (D35). Not re-entrant.
//! - `records.json` ([`load_records_blocking`], [`load_for_write`],
//!   [`save_records`]): written whole with `codeg_extension::atomic`, `format`
//!   checked (a newer Codeg's file is shown, never rewritten), unknown fields
//!   kept. Each committed change bumps the record's `generation`.
//! - Revision directories `installs/<id>/<contentSha256>/`
//!   ([`place_revision`]): immutable once placed; a directory already there
//!   is re-hashed and reused when it matches, replaced only after the checks
//!   of plan §10.3 step 5.
//! - Settings snapshots `settings/<id>/<generation>.json`
//!   ([`save_settings_snapshot`]).
//! - `.staging/<op>/` ([`new_staging`]) and `.trash/` ([`trash`]); startup
//!   [`recover`] empties both and removes revisions and snapshots no record
//!   names, only when `records.json` reads in a known format.
//!
//! Every function here is blocking file I/O except [`lock`],
//! [`load_records`] and [`locked`]; call the others off the async threads
//! (through [`locked`] when the lock is held).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::ids::{ContentSha256, ExtensionId, InstanceId};
use codeg_extension::install::InstallRecords;
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::settings::{SettingsGeneration, SettingsSnapshot};
use codeg_extension::ExtError;

use crate::commands::mcp_engine::lock::McpWriteGuard;

use super::{ExtensionsCtx, InstallError};

/// How long the startup sequence and a restore wait for `extensions.lock`.
pub const STARTUP_LOCK_WAIT: Duration = Duration::from_secs(30);

/// Holding `extensions.lock`; dropping it releases both layers. Functions
/// that must run under the lock take `&StoreGuard` as proof.
pub struct StoreGuard {
    _inner: McpWriteGuard,
}

/// What [`place_revision`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// The staged tree was moved into place.
    Moved,
    /// The directory was already there with the same tree hash; the staged
    /// tree was discarded.
    Reused,
    /// The directory was there but did not match (damaged); after the
    /// checks of §10.3 step 5 it was replaced by the staged tree.
    Replaced,
}

/// What [`recover`] removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// Staging directories removed.
    pub staging_removed: usize,
    /// Revision directories no record names (`<id>/<contentSha256>`).
    pub revisions_removed: Vec<String>,
    /// Settings snapshot files no record or link names.
    pub snapshots_removed: usize,
    /// Why nothing was removed, when the records could not be read or are
    /// a newer Codeg's.
    pub skipped: Option<String>,
}

/// Takes `extensions.lock`, waiting at most `wait` (usually
/// `ctx.lock_wait`). The guard may be held across awaits.
///
/// Errors: [`InstallError::Busy`] (held for the whole wait),
/// [`InstallError::Lock`].
pub async fn lock(layout: &ExtensionsLayout, wait: Duration) -> Result<StoreGuard, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, wait);
    Err(ExtError::not_implemented("I0").into())
}

/// [`lock`] for synchronous callers (backup, restore, the cleanup replay at
/// startup). Waits on this thread: never call it on an async worker thread.
pub fn lock_blocking(
    layout: &ExtensionsLayout,
    wait: Duration,
) -> Result<StoreGuard, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, wait);
    Err(ExtError::not_implemented("I0").into())
}

/// Runs blocking `work` on the blocking pool while `guard` stays held, even
/// when the caller stops waiting (the plugins store's `locked` pattern).
pub async fn locked<T, F>(guard: &Arc<StoreGuard>, work: F) -> Result<T, InstallError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, InstallError> + Send + 'static,
{
    // NOT_IMPLEMENTED(I0)
    let _ = (guard, work);
    Err(ExtError::not_implemented("I0").into())
}

/// `records.json` without the lock (atomic replace keeps reads whole): a
/// missing file is no extensions; a newer format is returned as read.
pub fn load_records_blocking(layout: &ExtensionsLayout) -> Result<InstallRecords, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = layout;
    Err(ExtError::not_implemented("I0").into())
}

/// [`load_records_blocking`] off the async threads.
pub async fn load_records(ctx: &Arc<ExtensionsCtx>) -> Result<InstallRecords, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Err(ExtError::not_implemented("I0").into())
}

/// `records.json` for a change, under the lock. A newer format is
/// [`InstallError::NewerRecords`].
pub fn load_for_write(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
) -> Result<InstallRecords, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard);
    Err(ExtError::not_implemented("I0").into())
}

/// Writes `records.json` whole and atomically, under the lock. Refuses to
/// replace a newer Codeg's file found on disk.
pub fn save_records(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    records: &InstallRecords,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, records);
    Err(ExtError::not_implemented("I0").into())
}

/// A fresh, empty `.staging/<op>/` on the extensions root's file system.
pub fn new_staging(layout: &ExtensionsLayout) -> Result<PathBuf, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = layout;
    Err(ExtError::not_implemented("I0").into())
}

/// Plan §10.3 step 5: puts the staged package root at
/// `installs/<id>/<content>/` under the lock. An existing directory is
/// re-hashed (`executables` gives the execute bits): equal → reused (the
/// staged tree goes to the trash); different → replaced, which the caller
/// may only ask for after draining the activations of that revision and
/// re-checking ownership and the record generation.
pub fn place_revision(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    id: &ExtensionId,
    staged_root: &Path,
    content: &ContentSha256,
    executables: &BTreeSet<String>,
) -> Result<Placement, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, id, staged_root, content, executables);
    Err(ExtError::not_implemented("I0").into())
}

/// Whether `installs/<id>/<content>/` is still the tree it was installed as
/// (its tree hash equals `content`). `Ok(false)` also when it is missing.
pub fn revision_intact(
    layout: &ExtensionsLayout,
    id: &ExtensionId,
    content: &ContentSha256,
    executables: &BTreeSet<String>,
) -> Result<bool, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, id, content, executables);
    Err(ExtError::not_implemented("I0").into())
}

/// Moves `path` (a staging or revision directory) into `.trash/` and
/// deletes it; a missing path is fine.
pub fn trash(layout: &ExtensionsLayout, path: &Path) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, path);
    Err(ExtError::not_implemented("I0").into())
}

/// Removes everything of an uninstalled extension under the lock: its
/// revision directories, data directory and settings snapshots.
pub fn remove_extension_files(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    id: &ExtensionId,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, id);
    Err(ExtError::not_implemented("I0").into())
}

/// Startup recovery under the lock: empties `.staging/` and `.trash/`,
/// removes revision directories and settings snapshots that no record
/// names (the current and the `previous` revision are kept). Removes
/// nothing when `records.json` cannot be read or is a newer Codeg's.
pub fn recover(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
) -> Result<RecoveryReport, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard);
    Err(ExtError::not_implemented("I0").into())
}

/// Writes one settings snapshot file under the lock (never referenced until
/// the record names its generation).
pub fn save_settings_snapshot(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
    generation: SettingsGeneration,
    snapshot: &SettingsSnapshot,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, instance, generation, snapshot);
    Err(ExtError::not_implemented("I0").into())
}

/// Reads one settings snapshot; `None` when the file is missing.
pub fn load_settings_snapshot(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
    generation: SettingsGeneration,
) -> Result<Option<SettingsSnapshot>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, instance, generation);
    Err(ExtError::not_implemented("I0").into())
}

/// The highest settings snapshot generation on disk for `instance` (the
/// next write uses the one after it, so an unreferenced snapshot from a
/// crash is never overwritten in place).
pub fn latest_settings_generation(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
) -> Result<Option<SettingsGeneration>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, instance);
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn store_lock_is_exclusive_across_callers_and_released_on_drop() {
        // Two `lock` calls on the same layout: the second waits, times out as
        // `Busy` with a short wait, and succeeds once the first guard drops.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn store_records_missing_file_reads_empty() {
        // No `records.json`: `load_records_blocking` returns an empty current
        // format; nothing is created on disk.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn store_records_round_trip_keeps_unknown_fields() {
        // save → load keeps `extra` at the file and record level; the file is
        // replaced atomically (no temp file left behind).
    }

    #[test]
    #[ignore = "I0: pending"]
    fn store_newer_records_format_is_read_but_never_rewritten() {
        // A `format: 2` file: `load_records_blocking` returns it,
        // `load_for_write` is `NewerRecords`, `save_records` refuses and the
        // file is byte-for-byte unchanged.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn store_place_revision_moves_reuses_and_replaces() {
        // Fresh target: `Moved`. Same tree already there: `Reused` and the
        // staged copy is gone. A damaged target (a file changed): `Replaced`,
        // and the result hashes to `content`.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn store_recover_clears_staging_trash_and_unreferenced_revisions() {
        // Records naming revision A (current) and B (previous); on disk A, B,
        // C, a staging dir, a trash dir and an unreferenced settings snapshot:
        // recover removes C, staging, trash and the snapshot, keeps A and B.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn store_recover_removes_nothing_when_records_are_unreadable() {
        // A corrupt or newer-format `records.json`: recover reports `skipped`
        // and every directory is still there.
    }
}
