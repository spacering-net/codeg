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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::atomic;
use codeg_extension::ids::{ContentSha256, ExtensionId, InstanceId, RecordGeneration};
use codeg_extension::install::{
    now_ms, InstallRecord, InstallRecords, SourceError, RECORDS_FORMAT,
};
use codeg_extension::layout::{new_op_id, ExtensionsLayout, DEV_DIR_NAME};
use codeg_extension::manifest::{parse_manifest, Manifest, MANIFEST_FILE_NAME};
#[cfg(unix)]
use codeg_extension::manifest::{AgentDistribution, PackagePath, RuntimeSpec};
use codeg_extension::settings::{SettingsGeneration, SettingsSnapshot};
use codeg_extension::tree_hash::{digest_tree, ExecutableBits, TreeHashError};

use crate::commands::mcp_engine::lock::{
    acquire_at, acquire_blocking_at, McpLockError, McpWriteGuard,
};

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

/// The `InstallError` of a failed file operation on `path`.
pub(super) fn io_at(path: &Path) -> impl FnOnce(io::Error) -> InstallError + '_ {
    move |error| InstallError::Io {
        path: path.to_path_buf(),
        error,
    }
}

fn lock_error(error: McpLockError) -> InstallError {
    match error {
        McpLockError::Busy => InstallError::Busy {
            instance: "extensions.lock".to_owned(),
        },
        other => InstallError::Lock {
            message: other.to_string(),
        },
    }
}

/// Takes `extensions.lock`, waiting at most `wait` (usually
/// `ctx.lock_wait`). The guard may be held across awaits.
///
/// Errors: [`InstallError::Busy`] (held for the whole wait),
/// [`InstallError::Lock`].
pub async fn lock(layout: &ExtensionsLayout, wait: Duration) -> Result<StoreGuard, InstallError> {
    acquire_at(layout.lock_file(), wait)
        .await
        .map(|inner| StoreGuard { _inner: inner })
        .map_err(lock_error)
}

/// [`lock`] for synchronous callers (backup, restore, the cleanup replay at
/// startup). Waits on this thread: never call it on an async worker thread.
pub fn lock_blocking(
    layout: &ExtensionsLayout,
    wait: Duration,
) -> Result<StoreGuard, InstallError> {
    acquire_blocking_at(layout.lock_file(), wait)
        .map(|inner| StoreGuard { _inner: inner })
        .map_err(lock_error)
}

/// Runs blocking `work` on the blocking pool (no lock involved).
pub(super) async fn off_thread<T, F>(work: F) -> Result<T, InstallError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, InstallError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| InstallError::Storage {
            message: format!("a blocking task of the extension installer failed: {error}"),
        })?
}

/// Runs blocking `work` on the blocking pool while `guard` stays held, even
/// when the caller stops waiting (the plugins store's `locked` pattern).
pub async fn locked<T, F>(guard: &Arc<StoreGuard>, work: F) -> Result<T, InstallError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, InstallError> + Send + 'static,
{
    let held = Arc::clone(guard);
    off_thread(move || {
        let _held = held;
        work()
    })
    .await
}

/// Reads, changes and (when changed) writes `records.json` under
/// `extensions.lock` (waiting `ctx.lock_wait`), off the async threads.
/// `work` gets the layout and the guard for other writes under the same
/// lock. The lock is released when this returns; a committed change
/// refreshes the in-memory view of the records
/// (`transition::remember_records`) before the lock is released.
pub(super) async fn update_records<T, F>(
    ctx: &Arc<ExtensionsCtx>,
    work: F,
) -> Result<T, InstallError>
where
    T: Send + 'static,
    F: FnOnce(&ExtensionsLayout, &StoreGuard, &mut InstallRecords) -> Result<T, InstallError>
        + Send
        + 'static,
{
    let guard = Arc::new(lock(&ctx.layout, ctx.lock_wait).await?);
    update_records_locked(ctx, &guard, work).await
}

/// [`update_records`] under a `guard` the caller already holds (and keeps
/// holding afterwards).
pub(super) async fn update_records_locked<T, F>(
    ctx: &Arc<ExtensionsCtx>,
    guard: &Arc<StoreGuard>,
    work: F,
) -> Result<T, InstallError>
where
    T: Send + 'static,
    F: FnOnce(&ExtensionsLayout, &StoreGuard, &mut InstallRecords) -> Result<T, InstallError>
        + Send
        + 'static,
{
    let held = Arc::clone(guard);
    let layout = ctx.layout.clone();
    let owner = Arc::clone(ctx);
    locked(guard, move || {
        let guard: &StoreGuard = &held;
        let mut records = load_for_write(&layout, guard)?;
        let before = records.clone();
        let out = work(&layout, guard, &mut records)?;
        if records != before {
            // A record removed by `work` still counts for the high-water
            // mark (a file without one, from an older Codeg, gets it here).
            let high_water = generation_high_water(&before).max(generation_high_water(&records));
            records.extra.insert(
                GENERATION_HIGH_WATER.to_owned(),
                serde_json::Value::from(high_water.get()),
            );
            save_records(&layout, guard, &records)?;
            // Published while the lock still orders the writers, so two
            // commits never refresh the memory in the reverse order.
            super::transition::remember_records(&owner, &records);
        }
        Ok(out)
    })
    .await
}

/// Reads the records under the lock and publishes them to memory
/// (`transition::remember_records`) while it is held, so the publication is
/// ordered with every commit (startup).
pub(super) async fn refresh_memory(
    ctx: &Arc<ExtensionsCtx>,
) -> Result<InstallRecords, InstallError> {
    let guard = Arc::new(lock(&ctx.layout, ctx.lock_wait).await?);
    let layout = ctx.layout.clone();
    let owner = Arc::clone(ctx);
    locked(&guard, move || {
        let records = load_records_blocking(&layout)?;
        super::transition::remember_records(&owner, &records);
        Ok(records)
    })
    .await
}

/// Changes the record of `id` with `change` and commits it (generation
/// bumped, `updatedAtMs` set) under the lock. Returns the new record.
///
/// Errors: [`InstallError::NotFound`], those of the lock and the records.
pub(super) async fn modify_record<F>(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    change: F,
) -> Result<InstallRecord, InstallError>
where
    F: FnOnce(&mut InstallRecord) -> Result<(), InstallError> + Send + 'static,
{
    let id = id.clone();
    update_records(ctx, move |_layout, _guard, records| {
        let record = records
            .extensions
            .get_mut(&id)
            .ok_or_else(|| InstallError::NotFound {
                instance: id.to_string(),
            })?;
        let before = record.clone();
        change(record)?;
        if *record != before {
            commit_change(record);
        }
        Ok(record.clone())
    })
    .await
}

/// Marks `record` as changed: the next generation, now as its change time.
pub(super) fn commit_change(record: &mut InstallRecord) {
    record.generation = record.generation.next();
    record.updated_at_ms = now_ms();
}

/// The key in `records.json` (beside `format` and `extensions`) of the
/// highest record generation ever written to the file; kept when records
/// are deleted, so a reinstall never repeats a generation.
const GENERATION_HIGH_WATER: &str = "generationHighWater";

/// The highest generation `records` names or has named.
fn generation_high_water(records: &InstallRecords) -> RecordGeneration {
    let named = records
        .extensions
        .values()
        .map(|record| record.generation)
        .max()
        .unwrap_or_default();
    let kept = records
        .extra
        .get(GENERATION_HIGH_WATER)
        .and_then(serde_json::Value::as_u64)
        .map(RecordGeneration::new)
        .unwrap_or_default();
    named.max(kept)
}

/// The generation of a fresh record of `records` (computed under the lock
/// that writes it): past every generation the file has ever named (its
/// high-water mark survives deletions, see [`save_records`]), and at least
/// the clock in microseconds (so a restored older file is unlikely to hand
/// out a generation a removed install had: a generation grows by one per
/// committed change, each an atomic file write, far slower than one per
/// microsecond). Microseconds stay below 2^53 (JSON numbers in the
/// interface) for centuries. A preview or settings form of a removed install
/// therefore never matches a new install of the id.
pub(super) fn fresh_generation(records: &InstallRecords) -> RecordGeneration {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    RecordGeneration::new(now)
        .max(generation_high_water(records).next())
        .max(RecordGeneration::new(1))
}

/// The manifest in the package root `dir`, parsed (not validated against
/// this Codeg: the eligibility check does that).
pub fn read_manifest(dir: &Path) -> Result<Manifest, InstallError> {
    let path = dir.join(MANIFEST_FILE_NAME);
    let bytes = fs::read(&path).map_err(io_at(&path))?;
    parse_manifest(&bytes).map_err(|error| InstallError::from(SourceError::Manifest(error)))
}

fn parse_records(bytes: &[u8], path: &Path) -> Result<InstallRecords, InstallError> {
    serde_json::from_slice(bytes).map_err(|error| InstallError::Storage {
        message: format!("{} cannot be read: {error}", path.display()),
    })
}

/// `records.json` without the lock (atomic replace keeps reads whole): a
/// missing file is no extensions; a newer format is returned as read.
pub fn load_records_blocking(layout: &ExtensionsLayout) -> Result<InstallRecords, InstallError> {
    let path = layout.records_file();
    match atomic::read_if_exists(&path).map_err(io_at(&path))? {
        None => Ok(InstallRecords::empty()),
        Some(bytes) => parse_records(&bytes, &path),
    }
}

/// [`load_records_blocking`] off the async threads.
pub async fn load_records(ctx: &Arc<ExtensionsCtx>) -> Result<InstallRecords, InstallError> {
    let layout = ctx.layout.clone();
    off_thread(move || load_records_blocking(&layout)).await
}

/// `records.json` for a change, under the lock. A newer format is
/// [`InstallError::NewerRecords`].
pub fn load_for_write(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
) -> Result<InstallRecords, InstallError> {
    let _ = guard;
    let records = load_records_blocking(layout)?;
    if records.is_newer_format() {
        return Err(InstallError::NewerRecords);
    }
    Ok(records)
}

/// Writes `records.json` whole and atomically, under the lock. Refuses to
/// replace a newer Codeg's file found on disk.
pub fn save_records(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    records: &InstallRecords,
) -> Result<(), InstallError> {
    let _ = guard;
    if records.is_newer_format() {
        return Err(InstallError::NewerRecords);
    }
    let path = layout.records_file();
    // What is on disk now decides too: a newer Codeg may have written it
    // since it was read, and an unreadable file is not replaced blindly.
    if let Some(bytes) = atomic::read_if_exists(&path).map_err(io_at(&path))? {
        if parse_records(&bytes, &path)?.is_newer_format() {
            return Err(InstallError::NewerRecords);
        }
    }
    let root = layout.root();
    atomic::create_dir_all_durable(root).map_err(io_at(root))?;
    let mut out = records.clone();
    out.format = RECORDS_FORMAT;
    let high_water = generation_high_water(records);
    if high_water > RecordGeneration::default() {
        out.extra.insert(
            GENERATION_HIGH_WATER.to_owned(),
            serde_json::Value::from(high_water.get()),
        );
    }
    atomic::write_json(&path, &out).map_err(io_at(&path))
}

/// A fresh, empty `.staging/<op>/` on the extensions root's file system.
pub fn new_staging(layout: &ExtensionsLayout) -> Result<PathBuf, InstallError> {
    let dir = layout.staging_dir(&new_op_id());
    atomic::create_dir_all_durable(&dir).map_err(io_at(&dir))?;
    Ok(dir)
}

/// The tree hash of `dir` as installed (execute bits from `executables`).
/// `Ok(None)` when it is missing or not a valid package tree.
fn installed_hash(
    dir: &Path,
    executables: &BTreeSet<String>,
) -> Result<Option<ContentSha256>, InstallError> {
    match digest_tree(dir, ExecutableBits::Listed(executables)) {
        Ok(digest) => Ok(Some(digest.content_sha256)),
        Err(TreeHashError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(TreeHashError::Io { path, source }) => Err(InstallError::Io {
            path,
            error: source,
        }),
        Err(_) => Ok(None),
    }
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
    let _ = guard;
    let parent = layout.install_dir(id);
    atomic::create_dir_all_durable(&parent).map_err(io_at(&parent))?;
    let target = layout.revision_dir(id, content);
    let placement = if fs::symlink_metadata(&target).is_ok() {
        if installed_hash(&target, executables)?.as_ref() == Some(content) {
            trash(layout, staged_root)?;
            return Ok(Placement::Reused);
        }
        trash(layout, &target)?;
        Placement::Replaced
    } else {
        Placement::Moved
    };
    atomic::move_dir(staged_root, &target).map_err(io_at(&target))?;
    Ok(placement)
}

/// Unix: gives the files `manifest` starts as programs (every platform's
/// `runtime.binary`, its bundled agents' binaries, its MCP servers' command
/// files) an execute bit, on disk, in the revision `dir` just placed. A
/// package zipped on Windows, or by a tool that drops the modes, has none,
/// and the system would refuse to start them (E2E-E L-1).
///
/// The tree hash is not touched: it keeps the execute bits as the package
/// had them (the record's `executables`), so the same package hashes the
/// same on every platform and from every source, and the eligibility check
/// (which hashes with those recorded bits) still finds it intact. A file
/// that cannot be changed is logged; starting it then fails with the
/// system's reason. No-op elsewhere.
pub fn make_entry_points_executable(dir: &Path, manifest: &Manifest) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for entry in program_entries(manifest) {
            let path = entry.to_path(dir);
            // A link is left alone: only a regular file of the package.
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_file() || meta.permissions().mode() & 0o111 == 0o111 {
                continue;
            }
            if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o755)) {
                tracing::warn!(
                    target: "codeg_lib::harness::extensions::store",
                    "[extensions] {} could not be made executable: {error}",
                    path.display()
                );
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, manifest);
    }
}

/// The package files `manifest` starts as programs, for every platform.
#[cfg(unix)]
fn program_entries(manifest: &Manifest) -> Vec<&PackagePath> {
    let mut entries: Vec<&PackagePath> = Vec::new();
    if let Some(RuntimeSpec::Binary { binary }) = &manifest.runtime {
        entries.extend(binary.values());
    }
    for server in &manifest.contributes.mcp {
        entries.extend(server.command.file());
    }
    for agent in &manifest.contributes.agents {
        if let AgentDistribution::Bundled(bundled) = &agent.distribution {
            entries.extend(bundled.binary.values());
        }
    }
    entries
}

/// Whether `installs/<id>/<content>/` is still the tree it was installed as
/// (its tree hash equals `content`). `Ok(false)` also when it is missing.
pub fn revision_intact(
    layout: &ExtensionsLayout,
    id: &ExtensionId,
    content: &ContentSha256,
    executables: &BTreeSet<String>,
) -> Result<bool, InstallError> {
    let dir = layout.revision_dir(id, content);
    Ok(installed_hash(&dir, executables)?.as_ref() == Some(content))
}

/// Moves `path` (a staging or revision directory) into `.trash/` and
/// deletes it; a missing path is fine.
pub fn trash(layout: &ExtensionsLayout, path: &Path) -> Result<(), InstallError> {
    atomic::discard_dir(path, &layout.trash_dir()).map_err(io_at(path))
}

/// Moves `dir` into `.trash/` (out of sight in one step) and returns where
/// it went (`None` when it does not exist). Deleting it there is the
/// caller's ([`delete_trashed`]), once `extensions.lock` is released: a
/// large tree takes a while, and every other user of the lock would wait
/// (and give up) behind it. What is not deleted (a crash in between, a
/// failed delete) the next startup empties with `.trash/`. `Err` when it
/// cannot be looked at or moved: on Windows, while another program has a
/// file in it open without sharing its deletion (an editor, a terminal
/// working in it, a virus scanner; `atomic::rename` already retries a few
/// times).
pub fn put_away(layout: &ExtensionsLayout, dir: &Path) -> io::Result<Option<PathBuf>> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let trash_dir = layout.trash_dir();
    atomic::create_dir_all_durable(&trash_dir)?;
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dir".to_owned());
    let aside = trash_dir.join(format!("{name}-{}", new_op_id()));
    atomic::rename(dir, &aside)?;
    if let Some(parent) = dir.parent() {
        let _ = atomic::sync_dir(parent);
    }
    Ok(Some(aside))
}

/// Deletes what [`put_away`] moved into `.trash/`. Blocking; call it with
/// `extensions.lock` released. A delete that fails is logged, and the next
/// startup empties `.trash/`.
pub fn delete_trashed(trashed: &[PathBuf]) {
    for aside in trashed {
        if let Err(error) = atomic::remove_dir_all_if_exists(aside) {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::store",
                "[extensions] {} stays in the trash until the next startup: {error}",
                aside.display()
            );
        }
    }
}

/// [`put_away`], a failure logged; where it went is added to `trashed`.
/// Returns whether it is out of sight.
fn put_away_or_keep(layout: &ExtensionsLayout, dir: &Path, trashed: &mut Vec<PathBuf>) -> bool {
    match put_away(layout, dir) {
        Ok(aside) => {
            trashed.extend(aside);
            true
        }
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::store",
                "[extensions] {} stays until the next startup: {error}",
                dir.display()
            );
            false
        }
    }
}

/// The file, in the extensions root, listing the directories uninstalls
/// left behind ([`remove_extension_files`]). Only what it lists is removed
/// later: a directory is never deleted for merely having no record (a lost
/// or unreadable `records.json` must not cost the extensions' data).
const LEFTOVERS_FILE_NAME: &str = "uninstall-leftovers.json";

/// The format [`Leftovers`] is written in.
const LEFTOVERS_FORMAT: u32 = 1;

/// [`LEFTOVERS_FILE_NAME`]: directories an uninstall could not remove, each
/// written `<kind>/<id>` ([`Leftover::name`]).
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Leftovers {
    format: u32,
    #[serde(default)]
    dirs: BTreeSet<String>,
}

/// Which directory of an installed extension a list entry names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftoverKind {
    Install,
    Data,
    Settings,
}

impl LeftoverKind {
    const ALL: [LeftoverKind; 3] = [
        LeftoverKind::Install,
        LeftoverKind::Data,
        LeftoverKind::Settings,
    ];

    fn as_str(self) -> &'static str {
        match self {
            LeftoverKind::Install => "installs",
            LeftoverKind::Data => "data",
            LeftoverKind::Settings => "settings",
        }
    }

    /// The directory itself, always built by the layout (never from the
    /// file's text): nothing outside these three can be named.
    fn dir(self, layout: &ExtensionsLayout, id: &ExtensionId) -> PathBuf {
        let instance = InstanceId::installed(id.clone());
        match self {
            LeftoverKind::Install => layout.install_dir(id),
            LeftoverKind::Data => layout.data_dir(&instance),
            LeftoverKind::Settings => layout.settings_dir(&instance),
        }
    }

    fn name(self, id: &ExtensionId) -> String {
        format!("{}/{}", self.as_str(), id.as_str())
    }

    /// An entry of the file: exactly `<kind>/<valid extension id>`;
    /// anything else (a path, `..`, a drive) is `None` and is dropped.
    fn parse(name: &str) -> Option<(LeftoverKind, ExtensionId)> {
        let (kind, id) = name.split_once('/')?;
        let kind = LeftoverKind::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == kind)?;
        // A valid id has no separator, `..` or drive in it.
        let id = ExtensionId::new(id).ok()?;
        Some((kind, id))
    }
}

fn leftovers_file(layout: &ExtensionsLayout) -> PathBuf {
    layout.root().join(LEFTOVERS_FILE_NAME)
}

/// The list as it is (missing: empty). Errors: it cannot be read, or a
/// newer Codeg wrote it.
fn read_leftovers(layout: &ExtensionsLayout) -> Result<Leftovers, InstallError> {
    let path = leftovers_file(layout);
    let storage = |message: String| InstallError::Storage {
        message: format!("{}: {message}", path.display()),
    };
    let list = match atomic::read_if_exists(&path).map_err(io_at(&path))? {
        None => Leftovers {
            format: LEFTOVERS_FORMAT,
            dirs: BTreeSet::new(),
        },
        Some(bytes) => serde_json::from_slice::<Leftovers>(&bytes)
            .map_err(|error| storage(format!("cannot be read: {error}")))?,
    };
    if list.format > LEFTOVERS_FORMAT {
        return Err(storage("was written by a newer Codeg".to_owned()));
    }
    Ok(list)
}

/// Writes the list durably (removes the file when it is empty). Under the
/// lock.
fn write_leftovers(layout: &ExtensionsLayout, list: &Leftovers) -> Result<(), InstallError> {
    let path = leftovers_file(layout);
    if list.dirs.is_empty() {
        return match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(InstallError::Io { path, error })
            }
            _ => Ok(()),
        };
    }
    atomic::write_json(
        &path,
        &Leftovers {
            format: LEFTOVERS_FORMAT,
            dirs: list.dirs.clone(),
        },
    )
    .map_err(io_at(&path))
}

/// Startup recovery, under the lock: puts away every listed directory that
/// is still there; what is gone (or put away now) leaves the list. One whose
/// id a record names again (a backup restored meanwhile) only leaves the
/// list: it is that install's now. An entry that is not `<kind>/<id>` is
/// dropped untouched. Never fails: what cannot be done is logged and tried
/// at the next startup. What it moves into the trash is added to `trashed`.
fn remove_leftovers(
    layout: &ExtensionsLayout,
    records: &InstallRecords,
    trashed: &mut Vec<PathBuf>,
) {
    let mut list = match read_leftovers(layout) {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::store",
                "[extensions] what uninstalls left behind is not removed: {error}"
            );
            return;
        }
    };
    if list.dirs.is_empty() {
        return;
    }
    list.dirs.retain(|name| match LeftoverKind::parse(name) {
        None => false,
        Some((_, id)) if records.get(&id).is_some() => false,
        Some((kind, id)) => !put_away_or_keep(layout, &kind.dir(layout, &id), trashed),
    });
    if let Err(error) = write_leftovers(layout, &list) {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::store",
            "[extensions] the list of what uninstalls left behind is not updated: {error}"
        );
    }
}

/// Removes everything of an uninstalled extension under the lock: its
/// revision directories, data directory and settings snapshots, moved into
/// the trash ([`put_away`]). Returns what was moved, for the caller to
/// delete ([`delete_trashed`]) once the lock is released.
///
/// A directory another program holds open (Windows) does not fail it (E2E-E
/// W-1): it stays where it is, logged and listed in [`LEFTOVERS_FILE_NAME`].
/// The next startup's [`recover`] removes what is listed, as it removes an
/// old revision an update could not; a fresh install of the id before that
/// removes it first ([`discard_leftovers`]).
///
/// Errors: only when the list cannot be read or written while something
/// was left behind. The caller then keeps the record (and its uninstall
/// intent, which the next uninstall or startup finishes): an uninstall is
/// committed only with what it left behind on the list.
pub fn remove_extension_files(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    id: &ExtensionId,
) -> Result<Vec<PathBuf>, InstallError> {
    let _ = guard;
    let mut trashed = Vec::new();
    let left: Vec<String> = LeftoverKind::ALL
        .into_iter()
        .filter(|kind| !put_away_or_keep(layout, &kind.dir(layout, id), &mut trashed))
        .map(|kind| kind.name(id))
        .collect();
    if left.is_empty() {
        return Ok(trashed);
    }
    let mut list = read_leftovers(layout)?;
    list.dirs.extend(left);
    write_leftovers(layout, &list)?;
    Ok(trashed)
}

/// A fresh install of `id` (no record names it), under the lock: removes the
/// data directory and settings snapshots an earlier uninstall left behind
/// (listed by [`remove_extension_files`]), and takes them off the list,
/// before the new record is written, so the new install neither inherits
/// them nor has its own removed later. Directories not on the list are left
/// alone.
///
/// Errors: [`InstallError::Io`] when a listed one still cannot be moved
/// (another program has a file in it open: close it and install again), or
/// when the list cannot be read or updated.
pub fn discard_leftovers(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    id: &ExtensionId,
) -> Result<(), InstallError> {
    let _ = guard;
    let mut list = read_leftovers(layout)?;
    let mut changed = false;
    for kind in LeftoverKind::ALL {
        let name = kind.name(id);
        if !list.dirs.contains(&name) {
            continue;
        }
        // The revision directory is the placement's to replace or reuse.
        if kind != LeftoverKind::Install {
            let dir = kind.dir(layout, id);
            let trashed = put_away(layout, &dir).map_err(|error| InstallError::Io {
                path: dir.clone(),
                error: leftover_move_error(error, cfg!(windows)),
            })?;
            // Deleted here, under the lock: only after an uninstall left it
            // behind, which is rare.
            delete_trashed(trashed.as_slice());
        }
        list.dirs.remove(&name);
        changed = true;
    }
    if changed {
        write_leftovers(layout, &list)?;
    }
    Ok(())
}

/// `error` from moving a leftover directory aside, saying what to do when
/// it is the usual cause on Windows (E2E-R-vm N-3): a file in it that
/// another program holds open, which Windows reports as "access denied" (or
/// a sharing violation). Elsewhere, and for any other error, `error` as it
/// is.
fn leftover_move_error(error: io::Error, windows: bool) -> io::Error {
    /// `ERROR_SHARING_VIOLATION`.
    const SHARING_VIOLATION: i32 = 32;
    let held_open = error.kind() == io::ErrorKind::PermissionDenied
        || error.raw_os_error() == Some(SHARING_VIOLATION);
    if !windows || !held_open {
        return error;
    }
    io::Error::new(
        error.kind(),
        format!(
            "{error} (a program may have a file in this directory open: close it, then install \
             again)"
        ),
    )
}

/// The names of the entries of `dir` (none when it is missing).
fn child_names(dir: &Path) -> Result<Vec<String>, InstallError> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(InstallError::Io {
                path: dir.to_path_buf(),
                error,
            })
        }
    };
    let mut names = Vec::new();
    for entry in listing {
        let entry = entry.map_err(io_at(dir))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// The generation a snapshot file name stands for (`<n>.json`).
fn snapshot_generation(name: &str) -> Option<SettingsGeneration> {
    name.strip_suffix(".json")?
        .parse::<u64>()
        .ok()
        .map(SettingsGeneration)
}

/// Startup recovery under the lock: empties `.staging/` and `.trash/`,
/// removes revision directories and settings snapshots that no record
/// names (the current and the `previous` revision are kept). Removes
/// nothing when `records.json` cannot be read or is a newer Codeg's.
///
/// Development links' snapshots (`settings/dev/`) are kept: a link made
/// again picks its settings up.
pub fn recover(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
) -> Result<RecoveryReport, InstallError> {
    let _ = guard;
    let mut report = RecoveryReport::default();
    // What is moved into the trash below goes with it at the end.
    let mut trashed = Vec::new();
    let records = match load_records_blocking(layout) {
        Ok(records) if records.is_newer_format() => {
            report.skipped = Some("the records were written by a newer Codeg".to_owned());
            return Ok(report);
        }
        Ok(records) => records,
        Err(error) => {
            report.skipped = Some(error.to_string());
            return Ok(report);
        }
    };

    let staging = layout.staging_root();
    report.staging_removed = child_names(&staging)?.len();
    atomic::remove_dir_all_if_exists(&staging).map_err(io_at(&staging))?;

    // Revisions: keep what each record names (current and previous).
    let mut kept: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, record) in &records.extensions {
        let revisions = kept.entry(id.as_str().to_owned()).or_default();
        revisions.insert(record.content_sha256.as_str().to_owned());
        if let Some(previous) = &record.previous {
            revisions.insert(previous.content_sha256.as_str().to_owned());
        }
    }
    // A directory another program still holds (Windows) stays for the next
    // startup rather than keeping this one from starting any extension.
    let installs = layout.installs_dir();
    for id in child_names(&installs)? {
        let dir = installs.join(&id);
        let revisions = child_names(&dir)?;
        match kept.get(&id) {
            None => {
                if put_away_or_keep(layout, &dir, &mut trashed) {
                    for revision in &revisions {
                        report.revisions_removed.push(format!("{id}/{revision}"));
                    }
                }
            }
            Some(names) => {
                for revision in revisions.iter().filter(|name| !names.contains(*name)) {
                    if put_away_or_keep(layout, &dir.join(revision), &mut trashed) {
                        report.revisions_removed.push(format!("{id}/{revision}"));
                    }
                }
            }
        }
    }

    // What uninstalls could not remove (E2E-E W-1), as they listed it.
    remove_leftovers(layout, &records, &mut trashed);

    // Settings snapshots: keep the one each record names.
    let settings = layout
        .root()
        .join(codeg_extension::layout::SETTINGS_DIR_NAME);
    for name in child_names(&settings)? {
        if name == DEV_DIR_NAME {
            continue;
        }
        let dir = settings.join(&name);
        let files = child_names(&dir)?;
        let record = ExtensionId::new(&name)
            .ok()
            .and_then(|id| records.get(&id).cloned());
        let Some(record) = record else {
            if put_away_or_keep(layout, &dir, &mut trashed) {
                report.snapshots_removed += files.len();
            }
            continue;
        };
        let current = record.settings.map(|binding| binding.generation);
        report.snapshots_removed += prune_snapshot_files(&dir, files, current.as_slice());
    }

    // Last: putting revisions and snapshots away above goes through the
    // trash too. Out of sight already: what another program still holds
    // (Windows) is tried again at the next startup instead of keeping this
    // one from starting any extension.
    let trash_dir = layout.trash_dir();
    if let Err(error) = atomic::remove_dir_all_if_exists(&trash_dir) {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::store",
            "[extensions] the trash {} is not empty yet: {error}",
            trash_dir.display()
        );
    }
    Ok(report)
}

/// Deletes the files `files` (names in the settings snapshot directory
/// `dir`) but the snapshots of the generations in `keep`; a name that is
/// not a snapshot's goes too. Returns how many went. One that cannot be
/// deleted is logged and stays for the next startup (never a reason to
/// start no extension at all). Under the lock.
fn prune_snapshot_files(dir: &Path, files: Vec<String>, keep: &[SettingsGeneration]) -> usize {
    let mut removed = 0;
    for file in files {
        if snapshot_generation(&file).is_some_and(|generation| keep.contains(&generation)) {
            continue;
        }
        let path = dir.join(&file);
        match fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                target: "codeg_lib::harness::extensions::store",
                "[extensions] the old settings snapshot {} stays until the next startup: {error}",
                path.display()
            ),
        }
    }
    removed
}

/// After a settings write committed `written` for `instance` (its record or
/// link names it now), under the same lock: deletes the instance's other
/// snapshot files by [`recover`]'s rule (only what a record names stays), so
/// they do not pile up until the next startup (a link's, never pruned at
/// startup, not at all) and the next write's listing
/// ([`latest_settings_generation`]) stays short. `replaced`, the one named
/// until this write, stays too: a reader that read the binding just before
/// the commit (a settings view, an extension's `settings/get`, which take
/// no lock) still finds its file; the next write removes it. Never fails:
/// what cannot be deleted is logged and left for later.
pub(super) fn prune_settings_snapshots(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
    written: SettingsGeneration,
    replaced: Option<SettingsGeneration>,
) {
    let _ = guard;
    let dir = layout.settings_dir(instance);
    let files = match child_names(&dir) {
        Ok(files) => files,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::store",
                %instance,
                "[extensions] the old settings snapshots stay until the next startup: {error}"
            );
            return;
        }
    };
    let mut keep = vec![written];
    keep.extend(replaced);
    prune_snapshot_files(&dir, files, &keep);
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
    let _ = guard;
    let dir = layout.settings_dir(instance);
    atomic::create_dir_all_durable(&dir).map_err(io_at(&dir))?;
    let path = layout.settings_snapshot_file(instance, generation);
    atomic::write_json(&path, snapshot).map_err(io_at(&path))
}

/// Deletes one settings snapshot file under the lock (one written for a
/// write that was then refused); a missing file is fine.
pub(super) fn remove_settings_snapshot(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
    generation: SettingsGeneration,
) -> Result<(), InstallError> {
    let _ = guard;
    let path = layout.settings_snapshot_file(instance, generation);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(InstallError::Io { path, error }),
    }
}

/// Reads one settings snapshot; `None` when the file is missing.
pub fn load_settings_snapshot(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
    generation: SettingsGeneration,
) -> Result<Option<SettingsSnapshot>, InstallError> {
    let path = layout.settings_snapshot_file(instance, generation);
    match atomic::read_if_exists(&path).map_err(io_at(&path))? {
        None => Ok(None),
        Some(bytes) => {
            serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| InstallError::Storage {
                    message: format!("{} cannot be read: {error}", path.display()),
                })
        }
    }
}

/// The highest settings snapshot generation on disk for `instance` (the
/// next write uses the one after it, so an unreferenced snapshot from a
/// crash is never overwritten in place).
pub fn latest_settings_generation(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
) -> Result<Option<SettingsGeneration>, InstallError> {
    Ok(child_names(&layout.settings_dir(instance))?
        .iter()
        .filter_map(|name| snapshot_generation(name))
        .max())
}

/// The generation the next snapshot of `instance` is written as: after the
/// highest on disk and after `bound` (the one a record or link names).
pub(super) fn next_settings_generation(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
    bound: Option<SettingsGeneration>,
) -> Result<SettingsGeneration, InstallError> {
    let latest = latest_settings_generation(layout, instance)?;
    Ok(latest.max(bound).unwrap_or_default().next())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use codeg_extension::install::PreviousRevision;
    use codeg_extension::testing::install::write_code_package;
    use serde_json::{json, Value};

    use super::super::transition::test_kit::sample_record;
    use super::*;

    fn layout_in(dir: &tempfile::TempDir) -> ExtensionsLayout {
        ExtensionsLayout::new(dir.path().join("data").join("extensions"))
    }

    fn names(dir: &Path) -> Vec<String> {
        child_names(dir).expect("list")
    }

    #[tokio::test]
    async fn store_lock_is_exclusive_across_callers_and_released_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let first = lock(&layout, Duration::from_secs(1))
            .await
            .expect("first holder");
        let second = lock(&layout, Duration::from_millis(50)).await;
        assert!(matches!(second, Err(InstallError::Busy { .. })));
        drop(first);
        let third = lock(&layout, Duration::from_secs(1)).await;
        assert!(third.is_ok(), "released on drop");
    }

    #[test]
    fn store_records_missing_file_reads_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let records = load_records_blocking(&layout).expect("records");
        assert!(records.extensions.is_empty());
        assert_eq!(records.format, RECORDS_FORMAT);
        assert!(!layout.root().exists(), "reading creates nothing");
    }

    #[test]
    fn store_records_round_trip_keeps_unknown_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
        let mut records = InstallRecords::empty();
        let record = sample_record("acme.board", &"c".repeat(64));
        records.extensions.insert(record.id.clone(), record);
        save_records(&layout, &guard, &records).expect("save");

        let mut wire: Value =
            serde_json::from_slice(&fs::read(layout.records_file()).expect("read")).expect("json");
        wire["futureField"] = json!({ "kept": true });
        wire["extensions"]["acme.board"]["futureRecordField"] = json!(7);
        fs::write(
            layout.records_file(),
            serde_json::to_vec(&wire).expect("bytes"),
        )
        .expect("write");

        let read = load_for_write(&layout, &guard).expect("load");
        save_records(&layout, &guard, &read).expect("save again");
        let back: Value =
            serde_json::from_slice(&fs::read(layout.records_file()).expect("read")).expect("json");
        assert_eq!(back["futureField"], json!({ "kept": true }));
        assert_eq!(
            back["extensions"]["acme.board"]["futureRecordField"],
            json!(7)
        );
        assert_eq!(
            names(layout.root()),
            ["records.json"],
            "no temporary file left"
        );
    }

    #[test]
    fn store_newer_records_format_is_read_but_never_rewritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        fs::create_dir_all(layout.root()).expect("root");
        let bytes = br#"{"format":2,"extensions":{},"somethingNew":1}"#;
        fs::write(layout.records_file(), bytes).expect("write");
        let read = load_records_blocking(&layout).expect("read for showing");
        assert_eq!(read.format, 2);
        let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
        assert!(matches!(
            load_for_write(&layout, &guard),
            Err(InstallError::NewerRecords)
        ));
        assert!(save_records(&layout, &guard, &InstallRecords::empty()).is_err());
        assert_eq!(fs::read(layout.records_file()).expect("read"), bytes);
    }

    // E2Efix6 (Codex round 4): the list of what uninstalls left behind can
    // only ever name an installed extension's own three directories; any
    // other text (a path, `..`, a drive) is dropped, never followed.
    #[test]
    fn store_leftover_entries_name_only_an_extensions_own_directories() {
        let (kind, id) = LeftoverKind::parse("data/acme.board").expect("an entry");
        assert_eq!(kind, LeftoverKind::Data);
        assert_eq!(id.as_str(), "acme.board");
        assert!(LeftoverKind::parse("installs/acme.board").is_some());
        assert!(LeftoverKind::parse("settings/acme.board").is_some());
        for refused in [
            "data/../outside",
            "data/acme.board/../../etc",
            "../data/acme.board",
            "data/C:\\Windows",
            "data//acme.board",
            "data/dev/acme.board",
            "trash/acme.board",
            "data",
            "data/",
        ] {
            assert!(LeftoverKind::parse(refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn store_place_revision_moves_reuses_and_replaces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
        let id: ExtensionId = "acme.board".parse().expect("id");
        let staged = |layout: &ExtensionsLayout| {
            let staging = new_staging(layout).expect("staging");
            write_code_package(&staging, "acme.board").expect("package");
            staging
        };

        let first = staged(&layout);
        let digest = digest_tree(&first, ExecutableBits::FromDisk).expect("digest");
        let content = digest.content_sha256.clone();
        let executables = digest.executables();
        let placed = place_revision(&layout, &guard, &id, &first, &content, &executables);
        assert_eq!(placed.expect("place"), Placement::Moved);
        assert!(!first.exists());

        let second = staged(&layout);
        let placed = place_revision(&layout, &guard, &id, &second, &content, &executables);
        assert_eq!(placed.expect("place"), Placement::Reused);
        assert!(!second.exists(), "the staged copy is gone");

        let target = layout.revision_dir(&id, &content);
        fs::write(target.join("dist/index.js"), b"damaged").expect("damage");
        assert!(!revision_intact(&layout, &id, &content, &executables).expect("check"));
        let third = staged(&layout);
        let placed = place_revision(&layout, &guard, &id, &third, &content, &executables);
        assert_eq!(placed.expect("place"), Placement::Replaced);
        assert!(revision_intact(&layout, &id, &content, &executables).expect("check"));
    }

    #[test]
    fn store_recover_clears_staging_trash_and_unreferenced_revisions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let mut record = sample_record("acme.board", &a);
        record.previous = Some(PreviousRevision {
            content_sha256: ContentSha256::new(&b).expect("hash"),
            version: codeg_extension::manifest::PackageVersion::new(0, 9, 0),
        });
        let mut records = InstallRecords::empty();
        records.extensions.insert(record.id.clone(), record);
        save_records(&layout, &guard, &records).expect("save");
        let installs = layout.installs_dir().join("acme.board");
        for revision in [&a, &b, &c] {
            fs::create_dir_all(installs.join(revision)).expect("revision");
        }
        fs::create_dir_all(layout.staging_dir("op").join("pkg")).expect("staging");
        fs::create_dir_all(layout.trash_dir().join("old")).expect("trash");
        let snapshots = layout.root().join("settings").join("acme.board");
        fs::create_dir_all(&snapshots).expect("settings");
        fs::write(snapshots.join("5.json"), b"{}").expect("snapshot");

        let report = recover(&layout, &guard).expect("recover");
        assert_eq!(report.skipped, None);
        assert_eq!(report.staging_removed, 1);
        assert_eq!(report.revisions_removed, [format!("acme.board/{c}")]);
        assert_eq!(report.snapshots_removed, 1);
        assert!(installs.join(&a).is_dir());
        assert!(installs.join(&b).is_dir());
        assert!(!installs.join(&c).exists());
        assert!(!layout.staging_root().exists());
        assert!(!layout.trash_dir().exists());
        assert!(!snapshots.join("5.json").exists());
    }

    #[test]
    fn store_recover_removes_nothing_when_records_are_unreadable() {
        for contents in [&b"not json"[..], &br#"{"format":2,"extensions":{}}"#[..]] {
            let dir = tempfile::tempdir().expect("tempdir");
            let layout = layout_in(&dir);
            let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
            let revision = layout
                .installs_dir()
                .join("acme.board")
                .join("a".repeat(64));
            fs::create_dir_all(&revision).expect("revision");
            fs::create_dir_all(layout.staging_dir("op")).expect("staging");
            fs::create_dir_all(layout.trash_dir().join("x")).expect("trash");
            fs::write(layout.records_file(), contents).expect("records");

            let report = recover(&layout, &guard).expect("recover");
            assert!(report.skipped.is_some());
            assert_eq!(report.revisions_removed, Vec::<String>::new());
            assert!(revision.is_dir());
            assert!(layout.staging_dir("op").is_dir());
            assert!(layout.trash_dir().join("x").is_dir());
        }
    }

    // E2Efix7 (E2E-R-vm N-3): a leftover directory a program still holds a
    // file in says so on Windows, with its path, rather than only "access
    // denied".
    #[test]
    fn store_leftover_held_open_says_to_close_the_program() {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let error = InstallError::Io {
            path: PathBuf::from(r"C:\data\extensions\data\e2e.bin"),
            error: leftover_move_error(denied(), true),
        };
        let message = error.to_string();
        assert!(
            message.contains(r"C:\data\extensions\data\e2e.bin"),
            "{message}"
        );
        assert!(
            message.contains("close it, then install again"),
            "{message}"
        );
        let held = leftover_move_error(denied(), true);
        assert_eq!(held.kind(), io::ErrorKind::PermissionDenied);

        // Elsewhere a refusal is a permission problem: left as it is.
        let unix = leftover_move_error(denied(), false);
        assert!(!unix.to_string().contains("install again"), "{unix}");
        // Any other failure is left as it is.
        let other = leftover_move_error(io::Error::from(io::ErrorKind::NotFound), true);
        assert!(!other.to_string().contains("install again"), "{other}");
    }

    #[test]
    fn store_uninstall_files_are_put_aside_and_deleted_later() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let id = ExtensionId::new("acme.board").expect("id");
        let instance = InstanceId::installed(id.clone());
        for kept in [
            layout.install_dir(&id).join("c".repeat(64)),
            layout.data_dir(&instance),
            layout.settings_dir(&instance),
        ] {
            fs::create_dir_all(&kept).expect("dir");
            fs::write(kept.join("file"), b"x").expect("file");
        }
        let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
        let trashed = remove_extension_files(&layout, &guard, &id).expect("removed");
        drop(guard);
        assert_eq!(trashed.len(), 3);
        assert!(!layout.install_dir(&id).exists());
        assert!(!layout.data_dir(&instance).exists());
        assert!(!layout.settings_dir(&instance).exists());
        // Out of sight, in the trash, until deleted with the lock released.
        assert!(trashed
            .iter()
            .all(|path| path.starts_with(layout.trash_dir()) && path.exists()));
        delete_trashed(&trashed);
        assert!(trashed.iter().all(|path| !path.exists()));
    }

    #[test]
    fn store_settings_prune_keeps_the_written_and_the_replaced_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let guard = lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
        let board = InstanceId::installed(ExtensionId::new("acme.board").expect("id"));
        for generation in 1..=4 {
            save_settings_snapshot(
                &layout,
                &guard,
                &board,
                SettingsGeneration(generation),
                &SettingsSnapshot::new(1, serde_json::Map::new()),
            )
            .expect("snapshot");
        }
        prune_settings_snapshots(
            &layout,
            &guard,
            &board,
            SettingsGeneration(4),
            Some(SettingsGeneration(3)),
        );
        assert_eq!(
            names(&layout.settings_dir(&board)),
            ["3.json".to_owned(), "4.json".to_owned()]
        );
        // The first write of an instance replaces nothing.
        prune_settings_snapshots(&layout, &guard, &board, SettingsGeneration(4), None);
        assert_eq!(names(&layout.settings_dir(&board)), ["4.json".to_owned()]);
    }
}
