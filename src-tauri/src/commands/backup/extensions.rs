//! The extensions' part of a backup and a restore (extensions plan §10.3
//! "备份与恢复", §11.4.1 "备份接口"; plan deltas D25, D26, D33, D35, D41).
//!
//! - **Backup** ([`pack_extensions`]): a snapshot of the extensions root taken
//!   while holding `extensions.lock`, through the installer's backup interface
//!   (`codeg_extension::install::ExtensionsBackup`, implemented in
//!   `codeg-harness`): lock → list the snapshot → copy what it lists into the
//!   archive under `extensions/` → let go. Never the unlocked walk every
//!   `sections::MANAGED_SECTIONS` entry gets, which could catch an install
//!   halfway. The list holds `records.json`, the revision directories the
//!   records name (`previous` included), and every installed extension's
//!   `data/<id>/` and `settings/<id>/`; never development links' data
//!   (plan §9.3: not backed up), staging, trash, `agents/`, nor the secret
//!   key index and its cleanup log (they sit beside the root, outside the
//!   tree a restore replaces). The index list is in the database (D41) and
//!   travels with `db/`.
//! - **Declaration**: the archive declares the part as
//!   [`EXTENSIONS_SECTION_ID`] in `managedSections`. It is not one of
//!   `sections::MANAGED_SECTIONS`, so a build without extensions still
//!   validates the archive (`archive::validate_manifest` matches the raw
//!   declaration) and simply never swaps the part in
//!   (`sections::normalize_section_ids` drops the id it does not know). While
//!   extensions were never used (no root) nothing is added or declared: the
//!   archive is what it was before extensions existed.
//! - **Restore, extraction and copy** ([`create_restored_file`],
//!   [`create_copied_file`], [`create_copied_dir`]): an extension's private
//!   data — the directory `data/<id>/` (or `data/dev/<id>/`) and everything
//!   below it, and in it the secret files `secrets.json` and
//!   `settings-secrets.json` — is created owner-only from the start (Unix
//!   0700 / 0600; Windows a protected DACL naming only the current user's
//!   SID, on a volume checked for persistent ACLs, read back before a byte is
//!   written), with `codeg_extension::platform`, never created by default and
//!   narrowed later. The archive only records 0755 / 0644, so this goes by
//!   path; the snapshot list's `private` flag marks the same entries.
//! - **Restore, swap**: the whole extensions root is one unit of the restore
//!   journal (`restore.rs`), staged and kept in the safety snapshot under
//!   [`EXTENSIONS_SECTION_ID`] like a section, resumable after a crash and
//!   rolled back like every other unit (a rollback to a state without a root
//!   removes the one the restore brought in). The swap takes
//!   `extensions.lock` and holds it until the last move.
//!
//! **Lock order** (D35): `extensions.lock` is never nested inside another
//! Harness lock. Only a restore holds several at once, and it takes them as
//! plugins → skills → extensions, releasing `extensions.lock` first.
//!
//! **Startup order**: a pending restore is applied before SQLite opens
//! (`db::init_database` → `restore::apply_pending_restore_on_startup`); the
//! installer's startup, run later by the extension host, recovers the store,
//! replays stop intents and the cleanup log, then activates.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::install::{BackupError, ExtensionsBackup, SnapshotEntryKind};
use codeg_extension::layout::{ExtensionsLayout, DATA_DIR_NAME, DEV_DIR_NAME, INSTALLS_DIR_NAME};
use codeg_extension::platform::{self, PlatformError};
use codeg_extension::settings::SecretStore;
use codeg_extension::tree_hash::{self, TreeEntry};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::app_error::AppCommandError;
use crate::extensions::{extensions_root, DEV_EXTENSIONS_DIR_NAME, EXTENSIONS_DIR_NAME};
use crate::harness::extensions::{default_secret_backend, ExtensionsBackupStore, LOCK_WAIT};

use super::archive::{ArchiveBuilder, ProgressFn};
use super::manifest::BackupManifest;
use super::sections;
use super::{cancelled_error, corrupted_error};

/// The id of the extensions' part: the archive path prefix, the declaration
/// in `managedSections` and the pending-restore marker, the restore
/// journal's unit id and its directory in staging and in a safety snapshot.
/// Never rename: archives, markers and snapshots are matched by it. Not a
/// `sections::MANAGED_SECTIONS` entry (see the module documentation).
pub(crate) const EXTENSIONS_SECTION_ID: &str = "extensions";

/// How long a backup waits for `extensions.lock`: the installer's own wait
/// for a write. A backup is started by the user and can simply be retried,
/// so it does not wait out a long install.
const BACKUP_LOCK_WAIT: Duration = LOCK_WAIT;

/// The two secret files of an instance, in its data directory
/// (`ExtensionsLayout::secrets_file`).
const SECRET_FILE_NAMES: [&str; 2] = [
    SecretStore::Secrets.file_name(),
    SecretStore::Settings.file_name(),
];

/// The names an extensions tree has: the live roots (release and debug
/// desktop builds, D25) and the unit's directory in staging and snapshots.
const TREE_ROOT_NAMES: [&str; 3] = [
    EXTENSIONS_SECTION_ID,
    EXTENSIONS_DIR_NAME,
    DEV_EXTENSIONS_DIR_NAME,
];

/// The archive entry (below `extensions/`) listing the symbolic links of the
/// installed revisions: the archive holds regular files only
/// (`ArchiveBuilder::add_dir` skips links), but a package may contain links
/// that stay inside it, and its tree hash covers them. Never a name in the
/// extensions root itself; staging removes it once the links are back.
const LINKS_ENTRY: &str = ".codeg-backup-links.json";

/// The most a link list may take, written or read: far above what the
/// installer allows (4096 links of at most 4096 bytes per package, D81) for
/// a few extensions, and bounded so a crafted archive cannot make a restore
/// read an arbitrary amount into memory.
const MAX_LINK_LIST_BYTES: u64 = 32 * 1024 * 1024;

/// The [`LINKS_ENTRY`] file.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkList {
    #[serde(default)]
    links: Vec<PackedLink>,
    /// Empty directories of the revisions, relative to the extensions root.
    #[serde(default)]
    empty_dirs: Vec<String>,
}

/// One symbolic link of an installed revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PackedLink {
    /// Relative to the extensions root, `/`-separated.
    path: String,
    /// The link's target text, `/`-separated (as the tree hash has it).
    target: String,
    /// Whether it names a directory (Windows makes the two kinds apart).
    #[serde(default)]
    dir: bool,
}

/// Asks whether the volume of a path keeps ACLs
/// (`platform::volume_supports_persistent_acls`; injectable for the test of
/// a volume that does not).
type VolumeCheck = dyn Fn(&Path) -> Result<bool, PlatformError>;

/// Gives the installer's backup side for a data directory (the live one in
/// production; tests inject a double rooted in a temp directory).
pub(crate) type ExtensionsSide = dyn Fn(&Path) -> Arc<dyn ExtensionsBackup>;

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

/// Adds the extensions' snapshot to a backup being assembled.
///
/// Called once by `core::create_backup_core`, on its blocking archive thread,
/// after the managed sections and before the external transcripts. While
/// the extensions root does not exist it adds and declares nothing.
/// Otherwise it takes `extensions.lock` (waiting the installer's
/// [`LOCK_WAIT`]), lists the snapshot, copies it under `extensions/`, lets go
/// of the lock and declares the part in `manifest`. Honors `cancel` and
/// reports through `progress` like `ArchiveBuilder::add_dir`. Never touches
/// the database.
///
/// Errors: the lock stayed busy (an install or update is running: the
/// message says to retry), the records cannot be read, or the copy failed;
/// the guard is released on every path.
pub(crate) fn pack_extensions(
    builder: &mut ArchiveBuilder,
    manifest: &mut BackupManifest,
    data_dir: &Path,
    cancel: &CancellationToken,
    progress: &mut ProgressFn<'_>,
) -> Result<(), AppCommandError> {
    // Checked before anything is built: a Codeg that never used extensions
    // makes exactly the archive it made before they existed.
    if !extensions_root(data_dir).is_dir() {
        return Ok(());
    }
    let backup = live_extensions(data_dir);
    pack_with(
        backup.as_ref(),
        BACKUP_LOCK_WAIT,
        builder,
        manifest,
        cancel,
        progress,
    )
}

/// The installer's backup side over the live extensions root of `data_dir`
/// (`<data_dir>/extensions`, or `extensions-dev` for a debug desktop build).
/// Builds no connection and touches no database: usable on the backup
/// thread and at startup before SQLite opens.
pub(crate) fn live_extensions(data_dir: &Path) -> Arc<dyn ExtensionsBackup> {
    let layout = ExtensionsLayout::new(extensions_root(data_dir));
    let secrets = default_secret_backend(&layout);
    Arc::new(ExtensionsBackupStore::new(layout, secrets))
}

/// [`pack_extensions`] over a given backup side and lock wait.
fn pack_with(
    backup: &dyn ExtensionsBackup,
    wait: Duration,
    builder: &mut ArchiveBuilder,
    manifest: &mut BackupManifest,
    cancel: &CancellationToken,
    progress: &mut ProgressFn<'_>,
) -> Result<(), AppCommandError> {
    if !backup.extensions_root().is_dir() {
        return Ok(());
    }
    if manifest.managed_sections.is_none() {
        // Every archive `create_backup_core` makes declares its sections; one
        // that does not could not declare this part either.
        tracing::warn!(
            target: "codeg_lib::commands::backup::extensions",
            "[BACKUP] the archive declares no sections; the extensions are left out"
        );
        return Ok(());
    }
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    // Held from listing to the last copied byte, so the snapshot never mixes
    // a record with a revision an install or a cleanup is changing. Dropped
    // on every return below.
    let guard = backup.lock_blocking(wait).map_err(backup_error)?;
    let snapshot = backup.snapshot_manifest(&guard).map_err(backup_error)?;
    if snapshot.entries.is_empty() {
        return Ok(());
    }
    let directories: Vec<&str> = snapshot
        .entries
        .iter()
        .filter(|entry| entry.kind == SnapshotEntryKind::Directory)
        .map(|entry| entry.path.as_str())
        .collect();
    // The list is curated by the installer: nothing in it is scaffolding to
    // skip (a revision missing a file would fail its tree hash on restore).
    let keep_all = |_: &Path| false;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut links = LinkList::default();
    let mut packed = 0usize;
    for entry in &snapshot.entries {
        // One archive entry per file: a repeated entry, or one inside a
        // listed directory, would be a duplicate the restore rejects.
        if !seen.insert(entry.path.as_str())
            || directories
                .iter()
                .any(|directory| is_strictly_inside(&entry.path, directory))
        {
            continue;
        }
        let Some(rel) = snapshot_rel_path(&entry.path) else {
            return Err(AppCommandError::task_execution_failed(
                "The extensions' backup list names an unsafe path",
            )
            .with_detail(entry.path.clone()));
        };
        let source = snapshot.root.join(&rel);
        let name = format!("{EXTENSIONS_SECTION_ID}/{}", entry.path);
        match entry.kind {
            SnapshotEntryKind::File => {
                let meta = fs::symlink_metadata(&source).map_err(AppCommandError::io)?;
                if meta.is_file() {
                    builder.add_file(&name, &source, cancel, progress)?;
                } else {
                    // Links are never followed out of the root (as
                    // `add_dir` skips them).
                    tracing::warn!(
                        target: "codeg_lib::commands::backup::extensions",
                        "[BACKUP] skipping {} (not a regular file)",
                        source.display()
                    );
                }
            }
            SnapshotEntryKind::Directory => {
                builder.add_dir(&name, &source, &keep_all, cancel, progress)?;
                if entry.path == INSTALLS_DIR_NAME
                    || entry.path.starts_with(&format!("{INSTALLS_DIR_NAME}/"))
                {
                    collect_links(&source, &entry.path, cancel, &mut links)?;
                }
            }
        }
        packed += 1;
    }
    if !links.links.is_empty() || !links.empty_dirs.is_empty() {
        add_links(builder, &links, cancel, progress)?;
    }
    drop(guard);
    if let Some(declared) = manifest.managed_sections.as_mut() {
        if !declared.iter().any(|id| id == EXTENSIONS_SECTION_ID) {
            declared.push(EXTENSIONS_SECTION_ID.to_owned());
        }
    }
    tracing::info!(
        target: "codeg_lib::commands::backup::extensions",
        "[BACKUP] extensions snapshot packed ({packed} entries from {})",
        snapshot.root.display()
    );
    Ok(())
}

/// Why the installer's backup side failed, for the user.
fn backup_error(error: BackupError) -> AppCommandError {
    match error {
        BackupError::Busy => AppCommandError::task_execution_failed(
            "Extensions are being installed or updated; try the backup again in a moment",
        )
        .with_detail(BackupError::Busy.to_string()),
        BackupError::Io { path, source } => {
            AppCommandError::io_error("Cannot read the extensions for the backup")
                .with_detail(format!("{}: {source}", path.display()))
        }
        unreadable @ BackupError::Unreadable { .. } => AppCommandError::io_error(
            "The extension records cannot be read, so the extensions cannot be backed up",
        )
        .with_detail(unreadable.to_string()),
        other => AppCommandError::task_execution_failed("Cannot back up the extensions")
            .with_detail(other.to_string()),
    }
}

/// `path` (`/`-separated, relative to the extensions root) as a relative
/// path, or `None` when it could leave the root.
fn snapshot_rel_path(path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.contains('\\') {
        return None;
    }
    let mut rel = PathBuf::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return None;
        }
        rel.push(part);
    }
    Some(rel)
}

/// Whether `path` lies below `directory` (both `/`-separated).
fn is_strictly_inside(path: &str, directory: &str) -> bool {
    path.len() > directory.len()
        && path.starts_with(directory)
        && path.as_bytes().get(directory.len()) == Some(&b'/')
}

/// Appends the symbolic links below the listed directory `dir` (whose path
/// relative to the extensions root is `prefix`), and its empty directories
/// (a link may name one, and the archive keeps no directories), to `list`.
/// Never follows a link.
fn collect_links(
    dir: &Path,
    prefix: &str,
    cancel: &CancellationToken,
    list: &mut LinkList,
) -> Result<(), AppCommandError> {
    for item in walkdir::WalkDir::new(dir).follow_links(false) {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let item = item.map_err(|e| {
            AppCommandError::io_error("Failed to walk directory").with_detail(e.to_string())
        })?;
        if item.depth() == 0 {
            continue;
        }
        let file_type = item.file_type();
        let is_link = file_type.is_symlink();
        let is_empty_dir = file_type.is_dir()
            && fs::read_dir(item.path())
                .map_err(AppCommandError::io)?
                .next()
                .is_none();
        if !is_link && !is_empty_dir {
            continue;
        }
        let Some(rel) = item.path().strip_prefix(dir).ok().and_then(Path::to_str) else {
            tracing::warn!(
                target: "codeg_lib::commands::backup::extensions",
                "[BACKUP] skipping {} (not UTF-8)",
                item.path().display()
            );
            continue;
        };
        let path = format!("{prefix}/{}", rel.replace('\\', "/"));
        if is_empty_dir {
            list.empty_dirs.push(path);
            continue;
        }
        let target = fs::read_link(item.path()).map_err(AppCommandError::io)?;
        let Some(target) = target.to_str() else {
            tracing::warn!(
                target: "codeg_lib::commands::backup::extensions",
                "[BACKUP] skipping the link {} (target not UTF-8)",
                item.path().display()
            );
            continue;
        };
        list.links.push(PackedLink {
            path,
            target: portable_link_text(target),
            dir: link_names_dir(item.path()),
        });
    }
    Ok(())
}

/// Adds `list` to the archive as `extensions/<LINKS_ENTRY>`.
fn add_links(
    builder: &mut ArchiveBuilder,
    list: &LinkList,
    cancel: &CancellationToken,
    progress: &mut ProgressFn<'_>,
) -> Result<(), AppCommandError> {
    let json = serde_json::to_vec(list).map_err(|e| {
        AppCommandError::task_execution_failed("Serialize the extensions' links")
            .with_detail(e.to_string())
    })?;
    if json.len() as u64 > MAX_LINK_LIST_BYTES {
        return Err(AppCommandError::task_execution_failed(
            "The extensions hold too many links to back up",
        )
        .with_detail(format!("{} bytes of links", json.len())));
    }
    // Small (bounded above): the system temp directory is fine for it.
    let mut scratch = tempfile::NamedTempFile::new().map_err(AppCommandError::io)?;
    scratch.write_all(&json).map_err(AppCommandError::io)?;
    scratch.flush().map_err(AppCommandError::io)?;
    builder.add_file(
        &format!("{EXTENSIONS_SECTION_ID}/{LINKS_ENTRY}"),
        scratch.path(),
        cancel,
        progress,
    )
}

/// One revision's share of a link list, relative to the revision directory.
#[derive(Default)]
struct RevisionLinks {
    /// (path, portable target, names a directory).
    links: Vec<(String, String, bool)>,
    empty_dirs: Vec<String>,
}

/// Puts back, in a staged restore at `staging_root`, the empty directories
/// and links of the installed revisions the archive listed
/// (`extensions/<LINKS_ENTRY>`), then removes the list. Nothing to do when
/// the archive has none.
///
/// The whole list is checked before anything is created: every entry lies
/// inside a revision directory (`installs/<id>/<revision>/…`), and each
/// revision — its extracted files plus its links — passes the installer's
/// package rules (`tree_hash::check_entries`: portable paths, nothing below
/// a file or a link, every link resolving inside the package without
/// passing through another link). So creating a directory or a link never
/// goes through a link. Anything else is a corrupted archive.
pub(crate) fn restore_links(staging_root: &Path) -> Result<(), AppCommandError> {
    let tree = staging_root.join(EXTENSIONS_SECTION_ID);
    let list_path = tree.join(LINKS_ENTRY);
    let size = match fs::symlink_metadata(&list_path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => return Err(corrupted_error()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(AppCommandError::io(error)),
    };
    if size > MAX_LINK_LIST_BYTES {
        return Err(corrupted_error());
    }
    let bytes = fs::read(&list_path).map_err(AppCommandError::io)?;
    let list: LinkList = serde_json::from_slice(&bytes).map_err(|_| corrupted_error())?;

    let mut revisions: BTreeMap<String, RevisionLinks> = BTreeMap::new();
    for link in &list.links {
        let (revision, inner) = split_revision(&link.path).ok_or_else(corrupted_error)?;
        revisions
            .entry(revision)
            .or_default()
            .links
            .push((inner, link.target.clone(), link.dir));
    }
    for dir in &list.empty_dirs {
        let (revision, inner) = split_revision(dir).ok_or_else(corrupted_error)?;
        revisions
            .entry(revision)
            .or_default()
            .empty_dirs
            .push(inner);
    }
    // Two spellings of one revision directory (a case-insensitive file
    // system) would be checked apart but land in one place.
    let keys: Vec<&String> = revisions.keys().collect();
    for (index, key) in keys.iter().enumerate() {
        if keys[index + 1..]
            .iter()
            .any(|other| tree_hash::paths_may_alias(key, other))
        {
            return Err(corrupted_error());
        }
    }
    for (revision, found) in &revisions {
        let revision_dir = tree.join(snapshot_rel_path(revision).ok_or_else(corrupted_error)?);
        let mut entries = revision_files(&revision_dir)?;
        entries.extend(
            found
                .links
                .iter()
                .map(|(path, target, _)| TreeEntry::Symlink {
                    path: path.clone(),
                    target: target.clone(),
                }),
        );
        tree_hash::check_entries(&entries).map_err(|_| corrupted_error())?;
        let taken: Vec<&str> = entries.iter().map(entry_path).collect();
        for dir in &found.empty_dirs {
            if !tree_hash::is_package_path(dir) || conflicts_with(dir, &taken) {
                return Err(corrupted_error());
            }
        }
    }
    // Every directory first, while no link exists yet, each level a real
    // directory; then the links, whose parents are now all in place (a link
    // cannot be made where a directory already is).
    for (revision, found) in &revisions {
        let revision_rel = snapshot_rel_path(revision).ok_or_else(corrupted_error)?;
        for dir in &found.empty_dirs {
            let rel = snapshot_rel_path(dir).ok_or_else(corrupted_error)?;
            create_real_dirs(&tree, &revision_rel.join(rel)).map_err(AppCommandError::io)?;
        }
        for (path, _, _) in &found.links {
            let rel = snapshot_rel_path(path).ok_or_else(corrupted_error)?;
            if let Some(parent) = rel.parent() {
                create_real_dirs(&tree, &revision_rel.join(parent)).map_err(AppCommandError::io)?;
            }
        }
    }
    for (revision, found) in &revisions {
        let revision_rel = snapshot_rel_path(revision).ok_or_else(corrupted_error)?;
        for (path, target, is_dir) in &found.links {
            let rel = snapshot_rel_path(path).ok_or_else(corrupted_error)?;
            if let Some(parent) = rel.parent() {
                // Still real directories all the way (checked, not trusted).
                create_real_dirs(&tree, &revision_rel.join(parent)).map_err(AppCommandError::io)?;
            }
            create_link(&tree.join(&revision_rel).join(&rel), target, *is_dir)
                .map_err(AppCommandError::io)?;
        }
    }
    // A declared empty directory must still be empty: a file system that
    // folds two spellings (case, Unicode normalization) together would
    // otherwise let it, and any link naming it, stand for a populated one.
    for (revision, found) in &revisions {
        let revision_rel = snapshot_rel_path(revision).ok_or_else(corrupted_error)?;
        for dir in &found.empty_dirs {
            let rel = snapshot_rel_path(dir).ok_or_else(corrupted_error)?;
            let mut listing =
                fs::read_dir(tree.join(&revision_rel).join(rel)).map_err(AppCommandError::io)?;
            if listing.next().is_some() {
                return Err(corrupted_error());
            }
        }
    }
    fs::remove_file(&list_path).map_err(AppCommandError::io)?;
    Ok(())
}

/// `installs/<id>/<revision>/<rest>` as (`installs/<id>/<revision>`,
/// `<rest>`), or `None` for any other path (or an unsafe one).
fn split_revision(path: &str) -> Option<(String, String)> {
    snapshot_rel_path(path)?;
    let mut parts = path.splitn(4, '/');
    let (installs, id, revision, rest) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if installs != INSTALLS_DIR_NAME {
        return None;
    }
    Some((format!("{installs}/{id}/{revision}"), rest.to_owned()))
}

/// The path of a tree entry.
fn entry_path(entry: &TreeEntry) -> &str {
    match entry {
        TreeEntry::File { path, .. } | TreeEntry::Symlink { path, .. } => path,
    }
}

/// Whether the empty directory `dir` (a revision-relative path) meets a
/// file or link of `taken`, compared ignoring case as the package rules do
/// (`tree_hash::check_entries`): names one of them, lies below one, or has
/// one below it (then it is not empty). Any other collision a file system
/// may make is caught when the directories are created level by level
/// (`create_real_dirs`), before any link exists.
fn conflicts_with(dir: &str, taken: &[&str]) -> bool {
    let dir = dir.to_lowercase();
    taken.iter().any(|path| {
        let path = path.to_lowercase();
        path == dir || is_strictly_inside(&path, &dir) || is_strictly_inside(&dir, &path)
    })
}

/// Creates `rel` below `base` level by level, each level a real directory:
/// an existing level that is a link (or a file) is an error, never
/// followed.
fn create_real_dirs(base: &Path, rel: &Path) -> io::Result<()> {
    let mut at = base.to_path_buf();
    for part in rel.components() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a directory", at.display()),
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&at)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The regular files extracted into a staged revision, as tree entries for
/// the package rules (only their paths matter there). Anything else in it
/// (the extraction writes files only) is a corrupted archive.
fn revision_files(revision_dir: &Path) -> Result<Vec<TreeEntry>, AppCommandError> {
    let mut entries = Vec::new();
    if !revision_dir.is_dir() {
        return Ok(entries);
    }
    for item in walkdir::WalkDir::new(revision_dir).follow_links(false) {
        let item = item.map_err(|e| {
            AppCommandError::io_error("Failed to walk directory").with_detail(e.to_string())
        })?;
        let file_type = item.file_type();
        if file_type.is_dir() {
            continue;
        }
        if !file_type.is_file() {
            return Err(corrupted_error());
        }
        let rel = item
            .path()
            .strip_prefix(revision_dir)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(corrupted_error)?;
        entries.push(TreeEntry::File {
            path: rel.replace('\\', "/"),
            sha256: [0u8; 32],
            size: 0,
            executable: false,
        });
    }
    Ok(entries)
}

/// A link's target in the archive's form: `/` separators (Windows reads
/// them as `\`), as the tree hash records it.
fn portable_link_text(target: &str) -> String {
    if cfg!(windows) {
        target.replace('\\', "/")
    } else {
        target.to_owned()
    }
}

/// Copies the symbolic link `src` to `dst` as a link with the same target
/// and kind (a move of the extensions root across filesystems: a package's
/// links are part of its revision). A leftover at `dst` from an interrupted
/// copy goes first.
pub(crate) fn copy_link(src: &Path, dst: &Path) -> io::Result<()> {
    let target = fs::read_link(src)?;
    let Some(target) = target.to_str() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the link {} has a target that is not UTF-8", src.display()),
        ));
    };
    let is_dir = link_names_dir(src);
    if fs::symlink_metadata(dst).is_ok() && fs::remove_file(dst).is_err() {
        // A directory link on Windows goes with `remove_dir`.
        fs::remove_dir(dst)?;
    }
    create_link(dst, &portable_link_text(target), is_dir)
}

/// Whether the link at `path` is a directory link: on Windows the link's own
/// kind (a dangling one keeps it); elsewhere links have no kind, so what it
/// names now.
#[cfg(windows)]
fn link_names_dir(path: &Path) -> bool {
    use std::os::windows::fs::FileTypeExt;
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink_dir())
}

#[cfg(not(windows))]
fn link_names_dir(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Makes the link `at` → `target` (`/`-separated).
#[cfg(unix)]
fn create_link(at: &Path, target: &str, _is_dir: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

/// Makes the link `at` → `target` (`/`-separated), as a directory link when
/// it was one (`is_dir`) or names a directory of the restored tree.
#[cfg(windows)]
fn create_link(at: &Path, target: &str, is_dir: bool) -> io::Result<()> {
    let native = target.replace('/', "\\");
    let is_dir = is_dir
        || at
            .parent()
            .is_some_and(|parent| parent.join(&native).is_dir());
    if is_dir {
        std::os::windows::fs::symlink_dir(&native, at)
    } else {
        std::os::windows::fs::symlink_file(&native, at)
    }
}

// ---------------------------------------------------------------------------
// Restore: the declaration
// ---------------------------------------------------------------------------

/// Whether a raw declaration (an archive's `managedSections`, a marker's
/// `managed_sections` or `absent_sections`) names the extensions' part.
pub(crate) fn declares_extensions(declared: &[String]) -> bool {
    declared.iter().any(|id| id == EXTENSIONS_SECTION_ID)
}

/// `declared` without the extensions' id, for the section table (which does
/// not know it, and would warn about an "unknown section").
pub(crate) fn without_extensions(declared: &[String]) -> Vec<String> {
    declared
        .iter()
        .filter(|id| id.as_str() != EXTENSIONS_SECTION_ID)
        .cloned()
        .collect()
}

/// A declaration normalized for a pending-restore marker: the sections this
/// binary knows, in table order (`sections::normalize_section_ids`), then the
/// extensions' id when `declared` has it. `PendingRestore::sections` strips
/// it again; the swap reads it from the raw list.
pub(crate) fn normalize_declaration(declared: &[String]) -> Vec<String> {
    let mut ids = sections::normalize_section_ids(&without_extensions(declared));
    if declares_extensions(declared) {
        ids.push(EXTENSIONS_SECTION_ID.to_owned());
    }
    ids
}

// ---------------------------------------------------------------------------
// Restore: private data created owner-only
// ---------------------------------------------------------------------------

/// The file a restore extracts the archive entry `rel` (`/`-separated, already
/// checked to stay inside the staging directory) into at `out`, when `rel` is
/// an extension's secret file: created owner-only, with its private data
/// directory. For any other entry inside a private data directory the
/// directory is created owner-only and `None` is returned, so
/// `archive::extract_all` creates the file in it as it always has; `None`
/// for every other entry too.
///
/// Errors (before any secret byte is written): the volume keeps no ACLs, or
/// a directory or the file cannot be created owner-only. A failed file system
/// call comes back as [`PlatformError::Io`] with its kind, so extraction can
/// skip a name this file system refuses like any other entry's; the rest go
/// through [`restored_file_error`].
pub(crate) fn create_restored_file(rel: &str, out: &Path) -> Result<Option<File>, PlatformError> {
    restored_file_with(rel, out, &platform::volume_supports_persistent_acls)
}

/// A [`create_restored_file`] failure as the restore reports it.
pub(crate) fn restored_file_error(error: PlatformError) -> AppCommandError {
    platform_command_error(error)
}

/// The file a restore's copy across filesystems (`restore::copy_durable`,
/// the fallback of a move that cannot rename) writes `src` into at `dst`,
/// when it is an extension's secret file (judged by the path below an
/// extensions tree, of `dst` or else `src`): created owner-only, any
/// leftover of an interrupted copy removed first. `None` for every other
/// file, which `copy_durable` creates as it always has.
pub(crate) fn create_copied_file(src: &Path, dst: &Path) -> io::Result<Option<File>> {
    copied_file_with(src, dst, &platform::volume_supports_persistent_acls)
        .map_err(platform_io_error)
}

/// Creates the directory `dst` a restore's copy across filesystems
/// (`restore::copy_recursive`) makes for `src`, when it is an extension's
/// private data directory or lies below one: owner-only, and `true`.
/// `false` for every other directory, which the copy creates as it always
/// has.
pub(crate) fn create_copied_dir(src: &Path, dst: &Path) -> io::Result<bool> {
    copied_dir_with(src, dst, &platform::volume_supports_persistent_acls).map_err(platform_io_error)
}

fn restored_file_with(
    rel: &str,
    out: &Path,
    volume: &VolumeCheck,
) -> Result<Option<File>, PlatformError> {
    let mut parts = rel.split('/');
    if parts.next() != Some(EXTENSIONS_SECTION_ID) {
        return Ok(None);
    }
    let inner: Vec<&str> = parts.collect();
    create_tree_file(&inner, out, volume)
}

fn copied_file_with(
    src: &Path,
    dst: &Path,
    volume: &VolumeCheck,
) -> Result<Option<File>, PlatformError> {
    let Some(inner) = tree_components(dst).or_else(|| tree_components(src)) else {
        return Ok(None);
    };
    let inner: Vec<&str> = inner.iter().map(String::as_str).collect();
    create_tree_file(&inner, dst, volume)
}

fn copied_dir_with(src: &Path, dst: &Path, volume: &VolumeCheck) -> Result<bool, PlatformError> {
    let Some(inner) = tree_components(dst).or_else(|| tree_components(src)) else {
        return Ok(false);
    };
    let inner: Vec<&str> = inner.iter().map(String::as_str).collect();
    let Some(depth) = private_dir_depth(&inner) else {
        return Ok(false);
    };
    // `dst` is the private data directory itself or a directory below it.
    let Some(private_dir) = dst.ancestors().nth(inner.len() - depth) else {
        return Ok(false);
    };
    require_acls(volume, dst, private_dir)?;
    if let Some(above) = private_dir.parent() {
        fs::create_dir_all(above)?;
    }
    platform::create_private_dir_all(dst)?;
    Ok(true)
}

/// Creates the file at `out`, whose path below an extensions tree is
/// `inner`: see [`create_restored_file`].
fn create_tree_file(
    inner: &[&str],
    out: &Path,
    volume: &VolumeCheck,
) -> Result<Option<File>, PlatformError> {
    let Some(depth) = private_dir_depth(inner) else {
        return Ok(None);
    };
    if inner.len() <= depth {
        // The private data directory's own name, not a file inside it.
        return Ok(None);
    }
    let (Some(private_dir), Some(parent)) =
        (out.ancestors().nth(inner.len() - depth), out.parent())
    else {
        return Ok(None);
    };
    require_acls(volume, out, private_dir)?;
    // Above the private data directory nothing is private (`data/`, the
    // root); from it down, every level is created owner-only.
    if let Some(above) = private_dir.parent() {
        fs::create_dir_all(above)?;
    }
    platform::create_private_dir_all(parent)?;
    if !is_secret_file(inner, depth) {
        return Ok(None);
    }
    // A copy interrupted by a crash may have left the file behind; the
    // private create never reopens one, so it goes first (as
    // `File::create` would have truncated it).
    if let Ok(meta) = fs::symlink_metadata(out) {
        if !meta.is_dir() {
            fs::remove_file(out)?;
        }
    }
    platform::create_private_file(out).map(Some)
}

/// Fails with `NoPersistentAcls` when the volume of `path` keeps no ACLs:
/// nothing private can be created there, so nothing is.
fn require_acls(
    volume: &VolumeCheck,
    path: &Path,
    private_dir: &Path,
) -> Result<(), PlatformError> {
    if volume(path)? {
        Ok(())
    } else {
        Err(PlatformError::NoPersistentAcls {
            path: private_dir.to_path_buf(),
        })
    }
}

/// How many leading components of `inner` (a path below an extensions root)
/// name an instance's private data directory: `data/<id>` → 2,
/// `data/dev/<id>` → 3 (development data is never in a backup, but a path
/// shaped like it is treated the same). `None` when `inner` is not that
/// directory nor below it.
fn private_dir_depth(inner: &[&str]) -> Option<usize> {
    if inner.first() != Some(&DATA_DIR_NAME) {
        return None;
    }
    match inner.get(1) {
        Some(second) if *second == DEV_DIR_NAME => (inner.len() >= 3).then_some(3),
        Some(_) => Some(2),
        None => None,
    }
}

/// Whether `inner` is a secret file directly in the private data directory
/// `depth` components deep.
fn is_secret_file(inner: &[&str], depth: usize) -> bool {
    inner.len() == depth + 1 && SECRET_FILE_NAMES.contains(&inner[depth])
}

/// The components of `path` below the last extensions tree root in it that
/// is followed by `data` (`…/extensions/data/acme.board/secrets.json` →
/// `data/acme.board/secrets.json`), or `None` when it has none.
fn tree_components(path: &Path) -> Option<Vec<String>> {
    let mut parts: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let root = (0..parts.len().saturating_sub(1)).rev().find(|&index| {
        TREE_ROOT_NAMES.contains(&parts[index].as_str()) && parts[index + 1] == DATA_DIR_NAME
    })?;
    Some(parts.split_off(root + 1))
}

/// A platform failure as a restore error (staging runs in a command).
fn platform_command_error(error: PlatformError) -> AppCommandError {
    match error {
        PlatformError::Io(error) => AppCommandError::io(error),
        other => AppCommandError::permission_denied(
            "An extension's private data cannot be restored accessible to this user only",
        )
        .with_detail(other.to_string()),
    }
}

/// A platform failure as an I/O error (the startup swap speaks `io`).
fn platform_io_error(error: PlatformError) -> io::Error {
    match error {
        PlatformError::Io(error) => error,
        other => {
            let kind = match &other {
                PlatformError::NoPersistentAcls { .. } => io::ErrorKind::Unsupported,
                PlatformError::NotPrivate { .. } => io::ErrorKind::PermissionDenied,
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, other.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use codeg_extension::install::{
        CleanupReplay, ExtensionsLockGuard, InstallRecords, SnapshotManifest,
    };
    use codeg_extension::layout::RECORDS_FILE_NAME;
    use codeg_extension::testing::install::{write_code_package, BackupCall, FakeExtensionsBackup};
    use sea_orm_migration::MigratorTrait;

    use crate::commands::backup::archive;
    use crate::commands::backup::manifest::{BACKUP_FORMAT_VERSION, BACKUP_KIND};
    use crate::commands::backup::restore::{
        apply_pending_restore_with, rollback_to_snapshot_core, stage_restore_core, test_access,
        PENDING_MARKER, SAFETY_DIR, STAGING_DIR,
    };
    use crate::commands::backup::sections::LiveRoots;
    use crate::web::event_bridge::EventEmitter;

    const ID: &str = "acme.board";
    const SHA: &str = "0f0e0d0c0b0a09080706050403020100f0e0d0c0b0a090807060504030201000";

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The manifest `create_backup_core` starts from.
    fn template() -> BackupManifest {
        BackupManifest {
            format_version: BACKUP_FORMAT_VERSION,
            kind: BACKUP_KIND.to_string(),
            created_at: "2026-12-07T00:00:00Z".to_string(),
            app_version: "0.50.0".to_string(),
            latest_migration: crate::db::migration::Migrator::migrations()
                .last()
                .map(|m| m.name().to_string())
                .unwrap_or_default(),
            runtime: "server".to_string(),
            includes_external_transcripts: false,
            includes_secrets: true,
            managed_sections: Some(sections::all_section_ids()),
            degraded_sqlite: Vec::new(),
            entries: Vec::new(),
        }
    }

    /// An extensions root with everything a live one may hold, `marker` in
    /// its `records.json` and the installed extension's files.
    fn write_root(root: &Path, marker: &str) {
        fs::create_dir_all(root).expect("root");
        fs::write(root.join(RECORDS_FILE_NAME), marker).expect("records");
        let revision = root.join("installs").join(ID).join(SHA);
        write_code_package(&revision, ID).expect("revision");
        // Links inside the package (its tree hash covers them), one to an
        // empty directory (the archive keeps no directories).
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("index.js", revision.join("dist/link.js")).expect("link");
            fs::create_dir_all(revision.join("empty")).expect("empty dir");
            std::os::unix::fs::symlink("../empty", revision.join("dist/to-empty"))
                .expect("dir link");
        }
        let data = root.join("data").join(ID);
        fs::create_dir_all(&data).expect("data");
        fs::write(data.join("secrets.json"), b"{\"token\":\"s3cret\"}").expect("secrets");
        fs::write(data.join("settings-secrets.json"), b"{\"apiKey\":\"k\"}").expect("settings");
        fs::write(data.join("state.json"), b"{}").expect("state");
        fs::create_dir_all(root.join("settings").join(ID)).expect("settings dir");
        fs::write(root.join("settings").join(ID).join("1.json"), b"{}").expect("snapshot");
        let dev = root.join("data").join("dev").join(ID);
        fs::create_dir_all(&dev).expect("dev data");
        fs::write(dev.join("secrets.json"), b"{}").expect("dev secrets");
        fs::create_dir_all(root.join("settings").join("dev").join(ID)).expect("dev settings");
        fs::write(root.join("settings/dev").join(ID).join("1.json"), b"{}").expect("dev snap");
        fs::create_dir_all(root.join(".staging/op")).expect("staging");
        fs::write(root.join(".staging/op/half"), b"x").expect("staged");
        fs::create_dir_all(root.join(".trash")).expect("trash");
        fs::write(root.join(".trash/old"), b"x").expect("trashed");
        fs::create_dir_all(root.join("agents").join(ID)).expect("agents");
        fs::write(root.join("agents").join(ID).join("bin"), b"x").expect("agent");
        // The secret key index and its cleanup log, beside the root.
        let layout = ExtensionsLayout::new(root);
        fs::write(layout.secret_key_index_file(), b"{\"cleanup\":[]}").expect("index");
    }

    /// An archive of a database stand-in plus the extensions' part.
    fn pack_archive(zip: &Path, backup: &dyn ExtensionsBackup) -> BackupManifest {
        let db = zip.with_extension("db");
        fs::write(&db, b"DB").expect("db");
        let cancel = CancellationToken::new();
        let mut prog = archive::null_progress();
        let mut builder = ArchiveBuilder::create(zip).expect("archive");
        builder
            .add_file("db/codeg.db", &db, &cancel, &mut prog)
            .expect("db entry");
        let mut manifest = template();
        pack_with(
            backup,
            LOCK_WAIT,
            &mut builder,
            &mut manifest,
            &cancel,
            &mut prog,
        )
        .expect("pack");
        builder.finish(manifest).expect("finish")
    }

    fn entry_paths(manifest: &BackupManifest) -> Vec<String> {
        manifest.entries.iter().map(|e| e.path.clone()).collect()
    }

    fn side(backup: &Arc<FakeExtensionsBackup>) -> impl Fn(&Path) -> Arc<dyn ExtensionsBackup> {
        let backup = backup.clone();
        move |_: &Path| -> Arc<dyn ExtensionsBackup> { backup.clone() }
    }

    /// Stages a restore of an archive whose extensions root holds `marker`
    /// into `data_dir`, as `op`.
    fn stage(dir: &Path, data_dir: &Path, op: &str, marker: &str) {
        let source = dir.join(format!("source-{op}"));
        write_root(&source, marker);
        let zip = dir.join(format!("{op}.zip"));
        pack_archive(&zip, &FakeExtensionsBackup::new(&source));
        fs::create_dir_all(data_dir).expect("data dir");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(stage_restore_core(
            &zip,
            data_dir,
            &EventEmitter::Noop,
            op,
            &CancellationToken::new(),
        ))
        .expect("stage");
    }

    fn marker_json(data_dir: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(data_dir.join(PENDING_MARKER)).expect("marker"))
            .expect("marker json")
    }

    fn safety_snapshots(data_dir: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(data_dir.join(SAFETY_DIR))
            .map(|listing| listing.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        found.sort();
        found
    }

    fn records(root: &Path) -> Option<String> {
        fs::read_to_string(root.join(RECORDS_FILE_NAME)).ok()
    }

    #[test]
    fn backup_extensions_snapshot_is_taken_under_the_extensions_lock() {
        // The installer's real backup side (stream I0): while another holder
        // keeps `extensions.lock`, the backup does not read the root; it
        // fails after its wait instead. Once the lock is free the snapshot
        // is taken and the lock is released before the archive is finished.
        use crate::harness::extensions::secrets_index::MemorySecrets;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("extensions");
        fs::create_dir_all(&root).expect("root");
        fs::write(
            root.join(RECORDS_FILE_NAME),
            serde_json::to_vec(&InstallRecords::empty()).expect("records"),
        )
        .expect("write records");
        let store = ExtensionsBackupStore::new(
            ExtensionsLayout::new(&root),
            Arc::new(MemorySecrets::default()),
        );
        let cancel = CancellationToken::new();
        let mut prog = archive::null_progress();
        let mut builder = ArchiveBuilder::create(&dir.path().join("a.zip")).expect("archive");
        let mut manifest = template();
        let before = serde_json::to_value(&manifest).expect("json");

        let held = store.lock_blocking(LOCK_WAIT).expect("another holder");
        let err = pack_with(
            &store,
            Duration::ZERO,
            &mut builder,
            &mut manifest,
            &cancel,
            &mut prog,
        )
        .expect_err("busy while held");
        assert!(
            err.message.contains("being installed or updated"),
            "{err:?}"
        );
        assert_eq!(builder.processed_bytes(), 0, "nothing read while held");
        assert_eq!(serde_json::to_value(&manifest).expect("json"), before);
        drop(held);

        pack_with(
            &store,
            LOCK_WAIT,
            &mut builder,
            &mut manifest,
            &cancel,
            &mut prog,
        )
        .expect("pack once free");
        // Released before the archive is finished.
        drop(
            store
                .lock_blocking(Duration::ZERO)
                .expect("released after the snapshot"),
        );
        let done = builder.finish(manifest).expect("finish");
        assert!(entry_paths(&done).contains(&"extensions/records.json".to_string()));
        assert!(declares_extensions(
            done.managed_sections.as_deref().expect("declared")
        ));
    }

    #[test]
    fn backup_extensions_snapshot_holds_installs_data_and_the_index_list_only() {
        // The skeleton's comment asked for `data/dev/<ext>/` and a local index
        // list in the archive. Plan §9.3 (development links are not backed
        // up), delta D41 (the index list lives in the database and travels
        // with `db/`) and the installer's snapshot contract say otherwise:
        // the part carries `records.json`, the revision directories,
        // `data/<ext>/` and `settings/<ext>/` only — never development data,
        // staging, trash, `agents/`, the secret key index or its cleanup log —
        // and the manifest declares it.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("extensions");
        write_root(&root, "NEW");
        let backup = FakeExtensionsBackup::new(&root);
        let manifest = pack_archive(&dir.path().join("a.zip"), &backup);
        let paths = entry_paths(&manifest);

        for expected in [
            "db/codeg.db".to_string(),
            "extensions/records.json".to_string(),
            format!("extensions/installs/{ID}/{SHA}/codeg-extension.json"),
            format!("extensions/installs/{ID}/{SHA}/dist/index.js"),
            format!("extensions/data/{ID}/secrets.json"),
            format!("extensions/data/{ID}/settings-secrets.json"),
            format!("extensions/data/{ID}/state.json"),
            format!("extensions/settings/{ID}/1.json"),
        ] {
            assert!(paths.contains(&expected), "missing {expected} in {paths:?}");
        }
        // The revision's link travels as a list, not as an entry.
        #[cfg(unix)]
        assert!(paths.contains(&format!("extensions/{LINKS_ENTRY}")));
        assert!(!paths.iter().any(|path| path.ends_with("dist/link.js")));
        for path in &paths {
            assert!(
                path == "db/codeg.db" || path.starts_with("extensions/"),
                "{path}: only the database and the extensions' part"
            );
            for left_out in [
                "extensions/data/dev/",
                "extensions/settings/dev/",
                "extensions/.staging/",
                "extensions/.trash/",
                "extensions/agents/",
            ] {
                assert!(!path.starts_with(left_out), "{path} must not be packed");
            }
            assert!(!path.contains("extension-secret-keys"), "{path}");
        }
        let declared = manifest.managed_sections.clone().expect("declared");
        let mut expected = sections::all_section_ids();
        expected.push(EXTENSIONS_SECTION_ID.to_string());
        assert_eq!(declared, expected);
        assert_eq!(backup.calls(), [BackupCall::Lock, BackupCall::Snapshot]);
        assert!(!backup.is_locked());
    }

    #[test]
    fn backup_extensions_archive_still_validates_on_a_build_without_extensions() {
        // A build without extensions validates against the raw declaration,
        // so it accepts the archive; its table has no such section, so the
        // id is dropped and the part never swapped in. Without the
        // declaration the same entries would be rejected.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("extensions");
        write_root(&root, "NEW");
        let manifest = pack_archive(&dir.path().join("a.zip"), &FakeExtensionsBackup::new(&root));
        archive::validate_manifest(&manifest).expect("valid");

        assert!(sections::find_section(EXTENSIONS_SECTION_ID).is_none());
        let declared = manifest.managed_sections.clone().expect("declared");
        assert_eq!(
            sections::normalize_section_ids(&declared),
            sections::all_section_ids(),
            "a build without the part normalizes it away"
        );
        let mut undeclared = manifest.clone();
        undeclared.managed_sections = Some(sections::all_section_ids());
        assert!(archive::validate_manifest(&undeclared).is_err());
    }

    #[test]
    fn backup_extensions_backup_is_unchanged_while_extensions_were_never_used() {
        // No extensions root at all (the experimental switch was never on):
        // nothing is locked, listed, added or declared, through the double
        // and through the production entry point alike.
        let dir = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let mut prog = archive::null_progress();
        let expected = serde_json::to_value(template()).expect("json");

        let backup = FakeExtensionsBackup::new(dir.path().join("extensions"));
        let mut builder = ArchiveBuilder::create(&dir.path().join("a.zip")).expect("archive");
        let mut manifest = template();
        pack_with(
            &backup,
            LOCK_WAIT,
            &mut builder,
            &mut manifest,
            &cancel,
            &mut prog,
        )
        .expect("pack");
        assert!(backup.calls().is_empty(), "the lock is never taken");
        assert_eq!(builder.processed_bytes(), 0);
        assert_eq!(serde_json::to_value(&manifest).expect("json"), expected);

        let data_dir = dir.path().join("data");
        fs::create_dir_all(&data_dir).expect("data dir");
        let mut builder = ArchiveBuilder::create(&dir.path().join("b.zip")).expect("archive");
        let mut manifest = template();
        pack_extensions(&mut builder, &mut manifest, &data_dir, &cancel, &mut prog).expect("pack");
        assert_eq!(builder.processed_bytes(), 0);
        let done = builder.finish(manifest).expect("finish");
        assert!(done.entries.is_empty());
        assert_eq!(done.managed_sections, Some(sections::all_section_ids()));
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path)
            .expect("stat")
            .permissions()
            .mode()
            & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn backup_extensions_restore_extracts_secret_files_owner_only() {
        // Extracting `data/<ext>/secrets.json` and `settings-secrets.json`
        // creates them 0600 and their directory 0700 from the first byte;
        // other entries keep what the umask gives an ordinary file.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("source");
        write_root(&root, "NEW");
        let zip = dir.path().join("a.zip");
        let manifest = pack_archive(&zip, &FakeExtensionsBackup::new(&root));
        let staging = dir.path().join("staging");
        fs::create_dir_all(&staging).expect("staging");
        let cancel = CancellationToken::new();
        let skipped = archive::extract_all(
            &zip,
            &staging,
            &manifest,
            &cancel,
            &mut archive::null_progress(),
        )
        .expect("extract");
        archive::verify_checksums(&staging, &manifest, &skipped, &cancel).expect("checksums");

        let reference = dir.path().join("reference");
        drop(File::create(&reference).expect("reference"));
        let ordinary = mode(&reference);
        let tree = staging.join(EXTENSIONS_SECTION_ID);
        let data = tree.join("data").join(ID);
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&data.join("secrets.json")), 0o600);
        assert_eq!(mode(&data.join("settings-secrets.json")), 0o600);
        assert_eq!(mode(&data.join("state.json")), ordinary);
        assert_eq!(mode(&tree.join(RECORDS_FILE_NAME)), ordinary);
        assert_eq!(
            fs::read(data.join("secrets.json")).expect("read"),
            b"{\"token\":\"s3cret\"}"
        );

        // A development link's data (never in a backup) is judged the same.
        let dev = staging
            .join("extensions/data/dev")
            .join(ID)
            .join("secrets.json");
        let file = create_restored_file(&format!("extensions/data/dev/{ID}/secrets.json"), &dev)
            .expect("create")
            .expect("private");
        drop(file);
        assert_eq!(mode(&dev), 0o600);
        assert_eq!(mode(dev.parent().expect("parent")), 0o700);
        // Not an extension's private data: left to the ordinary path.
        assert!(
            create_restored_file("uploads/data/x/secrets.json", &staging.join("u"))
                .expect("other")
                .is_none()
        );
        assert!(
            create_restored_file("extensions/records.json", &tree.join("records-again.json"))
                .expect("records")
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn backup_extensions_restore_copy_keeps_secret_files_owner_only() {
        // `copy_durable` across filesystems (`copy_recursive`, which a move
        // falls back to when the rename fails) creates the copied secret
        // files 0600 and their directory 0700 from the start, and keeps 0600
        // even when the source was wider; other files keep `copy_durable`'s
        // behavior, and the copy of any other unit is untouched.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("a").join("extensions");
        let data = src.join("data").join(ID);
        fs::create_dir_all(src.join("data")).expect("data");
        platform::create_private_dir_all(&data).expect("private dir");
        let mut file = platform::create_private_file(&data.join("secrets.json")).expect("secret");
        file.write_all(b"{\"k\":\"v\"}").expect("write");
        drop(file);
        // A secret file that ended up shared: the copy still makes it private.
        fs::write(data.join("settings-secrets.json"), b"{\"k\":\"v\"}").expect("shared");
        fs::set_permissions(
            data.join("settings-secrets.json"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        fs::write(data.join("state.json"), b"{}").expect("state");
        fs::set_permissions(data.join("state.json"), fs::Permissions::from_mode(0o640))
            .expect("chmod");
        fs::write(src.join(RECORDS_FILE_NAME), b"{}").expect("records");
        fs::set_permissions(
            src.join(RECORDS_FILE_NAME),
            fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");

        let dst = dir.path().join("b").join("extensions");
        test_access::copy_extensions_root(&src, &dst).expect("copy");
        let copied = dst.join("data").join(ID);
        assert_eq!(mode(&copied), 0o700);
        for name in SECRET_FILE_NAMES {
            assert_eq!(mode(&copied.join(name)), 0o600, "{name}");
            assert_eq!(fs::read(copied.join(name)).expect("read"), b"{\"k\":\"v\"}");
        }
        assert_eq!(mode(&copied.join("state.json")), 0o640);
        assert_eq!(mode(&dst.join(RECORDS_FILE_NAME)), 0o644);

        // Another unit's copy is plain, even where its paths look like an
        // extensions tree (a skill may hold an `extensions/data/` folder).
        let other = dir
            .path()
            .join("a/skills/s")
            .join(EXTENSIONS_SECTION_ID)
            .join("data")
            .join("x");
        fs::create_dir_all(&other).expect("other");
        fs::write(other.join("secrets.json"), b"{}").expect("other file");
        fs::set_permissions(
            other.join("secrets.json"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        let other_dst = dir.path().join("b").join("skills");
        test_access::copy_plain(&dir.path().join("a").join("skills"), &other_dst)
            .expect("copy other");
        let copied_other = other_dst.join("s/extensions/data/x");
        assert_eq!(mode(&copied_other.join("secrets.json")), 0o644);
    }

    #[cfg(windows)]
    #[test]
    fn backup_extensions_restore_gives_secret_files_an_owner_only_dacl() {
        // On Windows the extracted and the copied secret files, and their
        // directory, carry a protected DACL whose only grantee is the
        // current user's SID (`platform::verify_private` reads it back).
        use std::io::Write;
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        let out = staging
            .join("extensions/data")
            .join(ID)
            .join("secrets.json");
        let mut file = create_restored_file(&format!("extensions/data/{ID}/secrets.json"), &out)
            .expect("create")
            .expect("private");
        file.write_all(b"{\"token\":\"s3cret\"}").expect("write");
        file.sync_all().expect("sync");
        drop(file);
        platform::verify_private(&out).expect("extracted file private");
        platform::verify_private(out.parent().expect("dir")).expect("extracted dir private");

        let dst = dir.path().join("live").join("extensions");
        test_access::copy_extensions_root(&staging.join("extensions"), &dst).expect("copy");
        let copied = dst.join("data").join(ID);
        platform::verify_private(&copied).expect("copied dir private");
        platform::verify_private(&copied.join("secrets.json")).expect("copied file private");
        assert_eq!(
            fs::read(copied.join("secrets.json")).expect("read"),
            b"{\"token\":\"s3cret\"}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn backup_extensions_restore_refuses_secrets_on_a_volume_without_persistent_acls() {
        // A volume without `FILE_PERSISTENT_ACLS` cannot be made in a test,
        // so the volume check is injected: the restore fails before the
        // secret file (or its private directory) exists.
        let no_acls = |_: &Path| -> Result<bool, PlatformError> { Ok(false) };
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir
            .path()
            .join("staging/extensions/data")
            .join(ID)
            .join("secrets.json");
        let refused = restored_file_with(
            &format!("extensions/data/{ID}/secrets.json"),
            &out,
            &no_acls,
        );
        assert!(matches!(
            refused,
            Err(PlatformError::NoPersistentAcls { .. })
        ));
        assert!(!out.exists());
        assert!(!out.parent().expect("dir").exists());

        let src = dir
            .path()
            .join("a/extensions/data")
            .join(ID)
            .join("secrets.json");
        let dst = dir
            .path()
            .join("b/extensions/data")
            .join(ID)
            .join("secrets.json");
        assert!(matches!(
            copied_file_with(&src, &dst, &no_acls),
            Err(PlatformError::NoPersistentAcls { .. })
        ));
        assert!(!dst.exists());
        assert!(matches!(
            copied_dir_with(
                src.parent().expect("dir"),
                dst.parent().expect("dir"),
                &no_acls
            ),
            Err(PlatformError::NoPersistentAcls { .. })
        ));
        // Surfaced as a restore failure, not an ordinary I/O one.
        let error = platform_io_error(PlatformError::NoPersistentAcls { path: dst.clone() });
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn backup_extensions_restore_swaps_the_whole_root_as_one_unit() {
        // A staged extensions root replaces the live one wholesale (an
        // extension installed after the backup is gone afterwards); the old
        // root is in the safety snapshot under the unit's id, recorded as
        // present; the lock was taken once and let go.
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().join("data");
        let live_root = extensions_root(&data_dir);
        write_root(&live_root, "OLD");
        let later = live_root.join("installs/acme.later").join(SHA);
        write_code_package(&later, "acme.later").expect("later install");
        stage(dir.path(), &data_dir, "op1", "NEW");
        let declared = marker_json(&data_dir)["managed_sections"].clone();
        assert!(
            declared
                .as_array()
                .expect("list")
                .iter()
                .any(|id| id == EXTENSIONS_SECTION_ID),
            "{declared}"
        );

        let backup = Arc::new(FakeExtensionsBackup::new(&live_root));
        let roots = LiveRoots::rooted_at(&dir.path().join("live"));
        apply_pending_restore_with(&data_dir, &roots, &side(&backup)).expect("apply");

        assert_eq!(records(&live_root).as_deref(), Some("NEW"));
        assert!(!later.exists(), "the root is replaced, not merged");
        assert!(live_root
            .join("data")
            .join(ID)
            .join("secrets.json")
            .is_file());
        assert!(!live_root.join("data/dev").exists(), "never in the backup");
        let snapshots = safety_snapshots(&data_dir);
        assert_eq!(snapshots.len(), 1, "{snapshots:?}");
        let kept = snapshots[0].join(EXTENSIONS_SECTION_ID);
        assert_eq!(records(&kept).as_deref(), Some("OLD"));
        assert!(kept.join("installs/acme.later").join(SHA).is_dir());
        let snapshot_manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(snapshots[0].join(".codeg-snapshot.json")).expect("snapshot manifest"),
        )
        .expect("json");
        assert!(snapshot_manifest["present"]
            .as_array()
            .expect("present")
            .iter()
            .any(|id| id == EXTENSIONS_SECTION_ID));
        assert!(!data_dir.join(PENDING_MARKER).exists());
        assert!(!data_dir.join(STAGING_DIR).join("op1").exists());
        assert_eq!(backup.calls(), [BackupCall::Lock]);
        assert!(!backup.is_locked());
        #[cfg(unix)]
        {
            assert_eq!(
                mode(&live_root.join("data").join(ID).join("secrets.json")),
                0o600
            );
            // The package's link is back, and its list is gone.
            let link = live_root
                .join("installs")
                .join(ID)
                .join(SHA)
                .join("dist/link.js");
            assert_eq!(
                fs::read_link(&link).expect("link"),
                PathBuf::from("index.js")
            );
            let to_empty = link.with_file_name("to-empty");
            assert_eq!(
                fs::read_link(&to_empty).expect("dir link"),
                PathBuf::from("../empty")
            );
            assert!(to_empty.is_dir(), "the empty directory is back");
            restore_links_refuses_what_a_package_may_not_hold();
        }
        assert!(!live_root.join(LINKS_ENTRY).exists());
    }

    /// A link list is checked whole, with the installer's package rules,
    /// before anything is created.
    #[cfg(unix)]
    fn restore_links_refuses_what_a_package_may_not_hold() {
        let check = |links: serde_json::Value, empty_dirs: serde_json::Value| {
            let dir = tempfile::tempdir().expect("tempdir");
            let revision = dir.path().join("extensions/installs/a/r");
            fs::create_dir_all(revision.join("sub")).expect("revision");
            fs::write(revision.join("sub/f.txt"), b"x").expect("file");
            fs::write(
                dir.path().join("extensions").join(LINKS_ENTRY),
                serde_json::json!({ "links": links, "emptyDirs": empty_dirs }).to_string(),
            )
            .expect("list");
            let result = restore_links(dir.path());
            let created = fs::read_dir(&revision)
                .expect("listing")
                .flatten()
                .any(|item| item.file_type().is_ok_and(|kind| kind.is_symlink()));
            (result.is_ok(), created)
        };
        let link = |path: &str, target: &str| serde_json::json!({ "path": path, "target": target });
        let none = serde_json::json!([]);
        // Fine: a link to a file of the package.
        assert_eq!(
            check(
                serde_json::json!([link("installs/a/r/l", "sub/f.txt")]),
                none.clone()
            ),
            (true, true)
        );
        for links in [
            // Leaves the revision.
            serde_json::json!([link("installs/a/r/l", "../x")]),
            serde_json::json!([link("installs/a/r/l", "/etc/hosts")]),
            // Not inside a revision at all.
            serde_json::json!([link("data/a/r/l", "x")]),
            serde_json::json!([link("installs/a/l", "x")]),
            // Through another link: `a` names the revision itself.
            serde_json::json!([
                link("installs/a/r/a", "."),
                link("installs/a/r/b", "a/../x")
            ]),
            // Below another link.
            serde_json::json!([
                link("installs/a/r/a", "sub"),
                link("installs/a/r/a/b", "f.txt")
            ]),
        ] {
            assert_eq!(
                check(links.clone(), none.clone()),
                (false, false),
                "{links}"
            );
        }
        // An empty directory below a link.
        assert_eq!(
            check(
                serde_json::json!([link("installs/a/r/a", "sub")]),
                serde_json::json!(["installs/a/r/a/d"])
            ),
            (false, false)
        );
    }

    #[test]
    fn backup_extensions_restore_resumes_after_a_crash_mid_swap() {
        // A swap stopped after the unit's `backed-up` state, with a copy of
        // the restored root already at the live path (a move across
        // filesystems that copied but did not remove its source): the next
        // start finishes it without moving the restored root over the
        // safety snapshot.
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().join("data");
        let live_root = extensions_root(&data_dir);
        write_root(&live_root, "OLD");
        stage(dir.path(), &data_dir, "op1", "NEW");
        let staging = data_dir.join(STAGING_DIR).join("op1");
        let backup = Arc::new(FakeExtensionsBackup::new(&live_root));
        let roots = LiveRoots::rooted_at(&dir.path().join("live"));

        // Boot 1 cannot have the lock: nothing moved, and no rollback-capable
        // snapshot manifest was recorded.
        backup.set_busy(true);
        assert!(apply_pending_restore_with(&data_dir, &roots, &side(&backup)).is_err());
        assert_eq!(records(&live_root).as_deref(), Some("OLD"));
        // What a crash right after the unit's backup step and a half-done
        // publish leaves.
        let snapshots = safety_snapshots(&data_dir);
        assert_eq!(snapshots.len(), 1, "{snapshots:?}");
        assert!(!snapshots[0].join(".codeg-snapshot.json").exists());
        let kept = snapshots[0].join(EXTENSIONS_SECTION_ID);
        fs::rename(&live_root, &kept).expect("moved aside");
        test_access::mark_backed_up(&staging, EXTENSIONS_SECTION_ID).expect("state");
        test_access::copy_extensions_root(&staging.join(EXTENSIONS_SECTION_ID), &live_root)
            .expect("half publish");

        // Boot 2 resumes.
        backup.set_busy(false);
        apply_pending_restore_with(&data_dir, &roots, &side(&backup)).expect("resume");
        assert_eq!(
            records(&kept).as_deref(),
            Some("OLD"),
            "the snapshot survives"
        );
        assert_eq!(records(&live_root).as_deref(), Some("NEW"));
        assert!(live_root
            .join("data")
            .join(ID)
            .join("secrets.json")
            .is_file());
        assert!(!data_dir.join(PENDING_MARKER).exists());
        assert!(!backup.is_locked());
        // Copied as a link by the cross-filesystem fallback.
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(
                live_root
                    .join("installs")
                    .join(ID)
                    .join(SHA)
                    .join("dist/link.js")
            )
            .expect("link"),
            PathBuf::from("index.js")
        );
        #[cfg(unix)]
        assert_eq!(
            mode(&live_root.join("data").join(ID).join("secrets.json")),
            0o600
        );
    }

    #[test]
    fn backup_extensions_rollback_brings_the_previous_root_back() {
        // `rollback_to_snapshot_core` on a restore that replaced the
        // extensions root puts the previous root back, and removes a root
        // the restore introduced where there was none.
        for had_root in [true, false] {
            let dir = tempfile::tempdir().expect("tempdir");
            let data_dir = dir.path().join("data");
            let live_root = extensions_root(&data_dir);
            if had_root {
                write_root(&live_root, "OLD");
            }
            stage(dir.path(), &data_dir, "op1", "NEW");
            let backup = Arc::new(FakeExtensionsBackup::new(&live_root));
            let roots = LiveRoots::rooted_at(&dir.path().join("live"));
            apply_pending_restore_with(&data_dir, &roots, &side(&backup)).expect("restore");
            assert_eq!(records(&live_root).as_deref(), Some("NEW"));

            let snapshots = safety_snapshots(&data_dir);
            assert_eq!(snapshots.len(), 1, "{snapshots:?}");
            let id = snapshots[0]
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned();
            rollback_to_snapshot_core(&data_dir, &id).expect("rollback staged");
            let marker = marker_json(&data_dir);
            let listed = |field: &str| {
                marker[field]
                    .as_array()
                    .expect("list")
                    .iter()
                    .any(|value| value == EXTENSIONS_SECTION_ID)
            };
            assert!(listed("managed_sections"), "{marker}");
            assert_eq!(listed("absent_sections"), !had_root, "{marker}");

            apply_pending_restore_with(&data_dir, &roots, &side(&backup)).expect("rollback");
            if had_root {
                assert_eq!(records(&live_root).as_deref(), Some("OLD"));
            } else {
                assert!(!live_root.exists(), "the introduced root is removed");
            }
            // The root the rollback took away is kept in its own snapshot.
            let kept = safety_snapshots(&data_dir)
                .into_iter()
                .map(|snapshot| snapshot.join(EXTENSIONS_SECTION_ID))
                .find(|tree| records(tree).as_deref() == Some("NEW"));
            assert!(kept.is_some(), "the restored root survives in a snapshot");
            assert!(!backup.is_locked());
        }
    }

    /// The installer's backup side, watching the other locks when
    /// `extensions.lock` is taken and the live root when it is let go.
    struct OrderProbe {
        fake: Arc<FakeExtensionsBackup>,
        plugins_lock: PathBuf,
        live_root: PathBuf,
        /// (plugins lock held, skills lock held) at each `lock_blocking`.
        seen: Arc<Mutex<Vec<(bool, bool)>>>,
        /// The live root's records when the guard was dropped.
        at_release: Arc<Mutex<Vec<Option<String>>>>,
    }

    struct ReleaseProbe {
        _inner: ExtensionsLockGuard,
        live_root: PathBuf,
        at_release: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl Drop for ReleaseProbe {
        fn drop(&mut self) {
            lock(&self.at_release).push(records(&self.live_root));
        }
    }

    impl ExtensionsBackup for OrderProbe {
        fn extensions_root(&self) -> PathBuf {
            self.fake.extensions_root()
        }

        fn lock_blocking(&self, wait: Duration) -> Result<ExtensionsLockGuard, BackupError> {
            let plugins_held = crate::harness::plugins::lock::acquire_blocking_at(
                &self.plugins_lock,
                Duration::ZERO,
            )
            .is_err();
            let skills_held = crate::skills::lock::acquire_blocking_at(
                &crate::skills::lock::default_lock_path(),
                Duration::ZERO,
            )
            .is_err();
            lock(&self.seen).push((plugins_held, skills_held));
            let inner = self.fake.lock_blocking(wait)?;
            Ok(ExtensionsLockGuard::new(ReleaseProbe {
                _inner: inner,
                live_root: self.live_root.clone(),
                at_release: self.at_release.clone(),
            }))
        }

        fn snapshot_manifest(
            &self,
            guard: &ExtensionsLockGuard,
        ) -> Result<SnapshotManifest, BackupError> {
            self.fake.snapshot_manifest(guard)
        }

        fn replay_cleanup(&self) -> Result<CleanupReplay, BackupError> {
            self.fake.replay_cleanup()
        }
    }

    #[test]
    fn backup_extensions_restore_takes_locks_plugins_then_skills_then_extensions() {
        // A restore with plugin, skill and extension units takes
        // `extensions.lock` while it holds the plugins and skills locks (so
        // after them) and holds it until the root's last move; not had in
        // time, nothing moves and the marker stays for the next start.
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().join("data");
        let live_root = extensions_root(&data_dir);
        write_root(&live_root, "OLD");
        // The archive declares the whole table: plugins and skills units too.
        stage(dir.path(), &data_dir, "op1", "NEW");
        let live_base = dir.path().join("live");
        let roots = LiveRoots::rooted_at(&live_base);
        let plugins_lock = crate::harness::plugins::PluginsCtx::over(
            roots.path("plugins").expect("plugins"),
            roots.path("harness-plugins.json").expect("record"),
        )
        .lock_path;
        let fake = Arc::new(FakeExtensionsBackup::new(&live_root));
        let probe = Arc::new(OrderProbe {
            fake: fake.clone(),
            plugins_lock: plugins_lock.clone(),
            live_root: live_root.clone(),
            seen: Arc::new(Mutex::new(Vec::new())),
            at_release: Arc::new(Mutex::new(Vec::new())),
        });
        let probe_side = {
            let probe = probe.clone();
            move |_: &Path| -> Arc<dyn ExtensionsBackup> { probe.clone() }
        };

        fake.set_busy(true);
        assert!(apply_pending_restore_with(&data_dir, &roots, &probe_side).is_err());
        assert_eq!(lock(&probe.seen).as_slice(), [(true, true)]);
        assert!(data_dir.join(PENDING_MARKER).is_file(), "the marker stays");
        assert_eq!(records(&live_root).as_deref(), Some("OLD"), "nothing moved");
        assert!(data_dir
            .join(STAGING_DIR)
            .join("op1")
            .join(EXTENSIONS_SECTION_ID)
            .is_dir());
        drop(
            crate::harness::plugins::lock::acquire_blocking_at(&plugins_lock, Duration::ZERO)
                .expect("the plugins lock is let go"),
        );

        fake.set_busy(false);
        apply_pending_restore_with(&data_dir, &roots, &probe_side).expect("apply");
        assert_eq!(lock(&probe.seen).as_slice(), [(true, true), (true, true)]);
        assert_eq!(
            lock(&probe.at_release).as_slice(),
            [Some("NEW".to_string())],
            "held until the root was in place"
        );
        assert_eq!(fake.calls(), [BackupCall::Lock, BackupCall::Lock]);
        assert!(!fake.is_locked());
        assert!(!data_dir.join(PENDING_MARKER).exists());
    }

    #[test]
    fn backup_extensions_busy_lock_fails_the_backup_with_a_clear_message() {
        // An install or update holds the lock for the whole wait: the backup
        // fails before reading anything, says why, and declares nothing.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("extensions");
        write_root(&root, "NEW");
        let backup = FakeExtensionsBackup::new(&root);
        backup.set_busy(true);
        let cancel = CancellationToken::new();
        let mut prog = archive::null_progress();
        let mut builder = ArchiveBuilder::create(&dir.path().join("a.zip")).expect("archive");
        let mut manifest = template();
        let before = serde_json::to_value(&manifest).expect("json");
        let err = pack_with(
            &backup,
            LOCK_WAIT,
            &mut builder,
            &mut manifest,
            &cancel,
            &mut prog,
        )
        .expect_err("busy");
        assert!(
            err.message
                .contains("Extensions are being installed or updated; try the backup again"),
            "{err:?}"
        );
        assert_eq!(backup.calls(), [BackupCall::Lock]);
        assert!(!backup.is_locked());
        assert_eq!(builder.processed_bytes(), 0, "no half archive");
        assert_eq!(serde_json::to_value(&manifest).expect("json"), before);
    }

    #[test]
    fn backup_extensions_cancel_releases_the_lock() {
        // Cancelled while copying: the backup returns the cancellation, the
        // guard is dropped, and the part is not declared.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("extensions");
        write_root(&root, "NEW");
        let backup = FakeExtensionsBackup::new(&root);
        let cancel = CancellationToken::new();
        let mut prog = |_: &str, _: u64| cancel.cancel();
        let mut builder = ArchiveBuilder::create(&dir.path().join("a.zip")).expect("archive");
        let mut manifest = template();
        let err = pack_with(
            &backup,
            LOCK_WAIT,
            &mut builder,
            &mut manifest,
            &cancel,
            &mut prog,
        )
        .expect_err("cancelled");
        assert_eq!(err.message, cancelled_error().message);
        assert!(cancel.is_cancelled());
        assert_eq!(backup.calls(), [BackupCall::Lock, BackupCall::Snapshot]);
        assert!(!backup.is_locked(), "the guard is dropped");
        assert!(!declares_extensions(
            manifest.managed_sections.as_deref().expect("declared")
        ));
    }
}
