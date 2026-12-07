//! The extensions' part of a backup and a restore (extensions plan §10.3
//! "备份与恢复", §11.4.1 "备份接口"; plan deltas D25, D26, D35). Stream BK.
//!
//! What it is to do:
//!
//! - **Backup**: a snapshot of the extension root — `installs/`, `data/<ext>/`
//!   and the locally written index list — taken while holding
//!   `extensions.lock`, through the installer's backup interface
//!   (`codeg_extension::install`, implemented by I0): never the unlocked walk
//!   every `sections::MANAGED_SECTIONS` entry gets. Neither the secret-key
//!   index nor the cleanup journal goes in.
//! - **Restore, extraction and copy**: an extension's private data
//!   (`data/<ext>/secrets.json`, `settings-secrets.json` and the directories
//!   holding them) is created owner-only from the start — 0600 / 0700 on
//!   Unix, a protected DACL naming only the current user's SID on Windows,
//!   on a volume checked for persistent ACLs — with the primitives of
//!   `codeg_extension::platform`, never created by default and narrowed later.
//!   The archive only records 0755 / 0644, so this goes by path.
//! - **Restore, swap**: the whole extension root replaced as one unit of the
//!   restore journal (`restore.rs`), with its safety snapshot and resumable
//!   after a crash like every other unit, the lock held from taking the
//!   snapshot list to the last move. With the plugins and skills locks the
//!   order is plugins → skills → extensions (D35).
//!
//! Until BK fills them, the three seams below answer "not mine" and every
//! backup and restore is exactly what it was before extensions existed.

use std::fs::File;
use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::app_error::AppCommandError;

use super::archive::{ArchiveBuilder, ProgressFn};
use super::manifest::BackupManifest;

/// Adds the extensions' snapshot to a backup being assembled.
///
/// Called once by `core::create_backup_core`, on its blocking archive thread,
/// after the managed sections and before the external transcripts. Declares
/// what it adds in `manifest` (so a restore swaps it in, and an older build
/// that does not know it still validates the archive). Takes
/// `extensions.lock` itself and holds it only while it reads; honors
/// `cancel` and reports through `progress` like `ArchiveBuilder::add_dir`.
pub(crate) fn pack_extensions(
    builder: &mut ArchiveBuilder,
    manifest: &mut BackupManifest,
    data_dir: &Path,
    cancel: &CancellationToken,
    progress: &mut ProgressFn<'_>,
) -> Result<(), AppCommandError> {
    // NOT_IMPLEMENTED(BK)
    let _ = (builder, manifest, data_dir, cancel, progress);
    Ok(())
}

/// The file a restore extracts the archive entry `rel` (`/`-separated, already
/// checked to stay inside the staging directory) into at `out`, when `rel` is
/// an extension's private data: created owner-only, its missing directories
/// too. `None` for every other entry, which `archive::extract_all` creates
/// as it always has.
pub(crate) fn create_restored_file(rel: &str, out: &Path) -> Result<Option<File>, AppCommandError> {
    // NOT_IMPLEMENTED(BK)
    let _ = (rel, out);
    Ok(None)
}

/// The file a restore's copy across filesystems (`restore::copy_durable`,
/// the fallback of a move that cannot rename) writes `src` into at `dst`,
/// when `src` is an extension's private data: created owner-only. `None` for
/// every other file, which `copy_durable` creates as it always has.
pub(crate) fn create_copied_file(src: &Path, dst: &Path) -> std::io::Result<Option<File>> {
    // NOT_IMPLEMENTED(BK)
    let _ = (src, dst);
    Ok(None)
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_snapshot_is_taken_under_the_extensions_lock() {
        // With another holder keeping `extensions.lock`, a backup waits for
        // it (or fails after the installer's lock wait) instead of reading a
        // half-written install; once the lock is free the snapshot is taken
        // and the lock released before the archive is finished.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_snapshot_holds_installs_data_and_the_index_list_only() {
        // A root with `installs/<ext>/<sha>/`, `data/<ext>/`, `data/dev/<ext>/`,
        // the local index list, `extension-secret-keys.json` and a cleanup
        // journal: the archive carries the first four, not the secret-key
        // index nor the journal, and the manifest declares the part.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_archive_still_validates_on_a_build_without_extensions() {
        // `archive::validate_manifest` of a build that does not know the
        // extensions part accepts the archive (the part is declared the way
        // unknown sections are) and leaves it out of the swap.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_backup_is_unchanged_while_extensions_were_never_used() {
        // No extension root at all (the experimental switch was never on):
        // the archive's entries and manifest are exactly what the same data
        // directory gave before extensions existed.
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_extracts_secret_files_owner_only() {
        // Extracting `data/<ext>/secrets.json` and `settings-secrets.json`
        // creates them 0600 and their directories 0700 from the first byte
        // (no window with the umask's mode); other entries keep the umask.
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_copy_keeps_secret_files_owner_only() {
        // `copy_durable` across filesystems (forced by making `rename` fail)
        // creates the copied secret files 0600 from the start; other files
        // keep `copy_durable`'s behavior.
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_gives_secret_files_an_owner_only_dacl() {
        // On Windows the extracted and the copied secret files carry a
        // protected DACL whose owner and only grantee is the current user's
        // SID, read back after writing.
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_refuses_secrets_on_a_volume_without_persistent_acls() {
        // A target volume without `FILE_PERSISTENT_ACLS`: the restore fails
        // before any secret byte is written.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_swaps_the_whole_root_as_one_unit() {
        // A staged extension root replaces the live one wholesale (an
        // extension installed after the backup is gone afterwards); the old
        // root is in the safety snapshot under the unit's id.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_resumes_after_a_crash_mid_swap() {
        // A swap stopped after the unit's `backed-up` state: the next start
        // finishes it without moving the restored root over the safety
        // snapshot.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_rollback_brings_the_previous_root_back() {
        // `rollback_to_snapshot_core` on a restore that replaced the
        // extension root puts the previous root back, and removes a root the
        // restore introduced where there was none.
    }

    #[test]
    #[ignore = "BK: pending"]
    fn backup_extensions_restore_takes_locks_plugins_then_skills_then_extensions() {
        // A restore with plugin, skill and extension units takes the three
        // locks in that order and holds the extensions lock from the
        // snapshot list to the last move; not had in time, nothing moves and
        // the marker stays for the next start.
    }
}
