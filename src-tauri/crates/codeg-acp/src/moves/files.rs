//! The file side of a `Transplant` (§5B step 3, "Rollback"): copy, never
//! move; write each file as `*.codeg-tmp`, verify it, then publish it without
//! replacing anything but an earlier version of itself; roll back only what
//! this move put there.
//!
//! What a move plans and publishes is kept on its row (`planned_files`, a
//! JSON array of [`PlannedFile`]) before each step that changes the disk, so
//! a rollback after a crash finds every temp file and knows which
//! destinations are this move's:
//!
//! 1. The row is written with every destination, whether something was there
//!    before, and the temp path of each file to copy.
//! 2. [`stage`] writes the temp files and records each one's identity and
//!    hash ([`Published`]). A hard link shares the temp file's identity, so
//!    the record holds for the destination before it exists.
//! 3. [`publish`] links each temp file to its destination, failing if
//!    something is there: a file that appeared meanwhile is reused when it is
//!    identical, and stops the transplant when it differs. Where hard links
//!    aren't supported it renames the temp file without replacing
//!    ([`rename_no_replace`]), which keeps its identity. The final name is
//!    never written to: a crash leaves either nothing there or the whole,
//!    synced file.
//!
//! A conversation that comes back to an account finds the copy it left there:
//! an earlier version of the same file, whose bytes are the start of the ones
//! it has now ([`DestinationState::Earlier`]). The whole file is renamed over
//! it, in one step, if it still is what it was when the move was planned. A
//! rollback leaves it: earlier or whole, it is a version of that session.
//!
//! A file the CLI writes anew each time (a plan) says nothing of the kind by
//! its bytes. It is an earlier version when it still is what an earlier move
//! of the conversation copied there or from there ([`Copied`]); one that
//! somebody changed since stays, and the session goes on with it.
//!
//! Every destination is under the target store: a path read from a record
//! or a database is taken only when all its components are plain names, and
//! a destination whose existing parent resolves outside the store's write
//! roots (`NativeStore::write_roots`, links followed) is refused
//! ([`MaterializeError::Outside`]).

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use codeg_history::models::{ContentBlock, TurnRole};
use codeg_history::parsers::{build_agent_parser, AgentParser};
use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{AgentEvent, DestinationState, Item, ItemBody, UserBlock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::handoff::without_handoff;
use super::plan::returns_to_sessions;
use super::remember::{Remembered, Stamp};
use crate::agents::history_group::normalized_real_path;
use crate::models::agent::AgentType;

/// What a temp file is called: next to its destination, named after it and
/// the move.
const TMP_SUFFIX: &str = "codeg-tmp";

/// One file a source session needs in the target store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedCopy {
    pub source: PathBuf,
    pub dest: PathBuf,
    /// The CLI writes it anew each time instead of adding to it (a task list,
    /// a plan), so an earlier version isn't its start.
    pub rewritten: bool,
}

/// One destination of a move, as its row keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedFile {
    /// The destination path.
    pub path: PathBuf,
    /// Where it is copied from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
    /// A file was there before this move (identical, so it is reused, or an
    /// earlier version), or one appeared while it ran. Never deleted.
    pub existed: bool,
    /// The hash of the earlier version that is there, which this move
    /// replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// This move's temp file for it; always cleaned up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp: Option<PathBuf>,
    /// What this move publishes (or published) there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<Published>,
}

/// The identity and content of a file a move published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    /// `unix:<dev>:<ino>`, else `stat:<len>:<mtime ns>`.
    pub identity: String,
    pub sha256: String,
}

/// Why materializing stopped.
#[derive(Debug)]
pub(crate) enum MaterializeError {
    /// A destination holds something else: the move starts fresh instead.
    Differs(PathBuf),
    /// A destination resolves outside the target store.
    Outside(PathBuf),
    Io { path: PathBuf, error: io::Error },
}

impl MaterializeError {
    fn io(path: &Path, error: io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            error,
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::Differs(path) => format!("{} already holds something else", path.display()),
            Self::Outside(path) => format!("{} is outside the target store", path.display()),
            Self::Io { path, error } => format!("copying {}: {error}", path.display()),
        }
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of a file's content, hex.
pub(crate) fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

/// A file's identity (see [`Published::identity`]).
pub(crate) fn identity_of(meta: &fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("unix:{}:{}", meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let modified = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_nanos())
            .unwrap_or_default();
        format!("stat:{}:{modified}", meta.len())
    }
}

/// A file whose bytes are hashed as they are read.
struct Hashed {
    file: File,
    hasher: Rc<RefCell<Sha256>>,
}

impl Read for Hashed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buf)?;
        self.hasher.borrow_mut().update(&buf[..read]);
        Ok(read)
    }
}

/// What is at a destination a move writes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub state: DestinationState,
    /// The hash of an earlier version, of the very bytes that made it one:
    /// what is added after they were read isn't in it. `None` from a plan.
    sha256: Option<String>,
}

impl From<DestinationState> for Found {
    fn from(state: DestinationState) -> Self {
        Self {
            state,
            sha256: None,
        }
    }
}

/// What is at `dest` compared with `source`: by content, a `.zst` file's
/// decoded.
fn compared(source: &Path, dest: &Path) -> io::Result<Found> {
    let dest_meta = match fs::symlink_metadata(dest) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(DestinationState::Absent.into())
        }
        Err(error) => return Err(error),
    };
    if !dest_meta.is_file() {
        return Ok(DestinationState::Different.into());
    }
    let plain = !is_compressed(source) && !is_compressed(dest);
    if plain && dest_meta.len() > fs::metadata(source)?.len() {
        return Ok(DestinationState::Different.into());
    }
    let hasher = Rc::new(RefCell::new(Sha256::new()));
    let hashed = Hashed {
        file: File::open(dest)?,
        hasher: Rc::clone(&hasher),
    };
    let (mut whole, mut start) = (open_decoded(source)?, decoded(hashed, is_compressed(dest))?);
    loop {
        let (left, right) = (whole.fill_buf()?, start.fill_buf()?);
        if right.is_empty() {
            if left.is_empty() {
                return Ok(DestinationState::Identical.into());
            }
            let read = hasher.borrow().clone();
            return Ok(Found {
                state: DestinationState::Earlier,
                sha256: Some(hex(&read.finalize())),
            });
        }
        let same = left.len().min(right.len());
        if same == 0 || left[..same] != right[..same] {
            return Ok(DestinationState::Different.into());
        }
        whole.consume(same);
        start.consume(same);
    }
}

/// [`compared`]'s state alone.
pub(crate) fn destination_state(source: &Path, dest: &Path) -> io::Result<DestinationState> {
    Ok(compared(source, dest)?.state)
}

/// Answers of [`destination_state`] by the two files they are about; `None`
/// for one that failed.
static COMPARED: LazyLock<Remembered<(Stamp, Stamp), Option<DestinationState>>> =
    LazyLock::new(Remembered::default);

/// [`destination_state`] for a plan, which only says what would happen: files
/// that didn't change since are not read again.
fn remembered_state(source: &Path, dest: &Path) -> io::Result<DestinationState> {
    let pair = Stamp::of(source).zip(Stamp::of(dest));
    match COMPARED.or_read(pair, || destination_state(source, dest).ok()) {
        Some(state) => Ok(state),
        None => destination_state(source, dest),
    }
}

/// The versions of its files that the moves of a conversation copied, at both
/// ends: either may be where the next one writes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Copied(HashSet<(PathBuf, String)>);

impl Copied {
    /// By `files`, whatever became of the moves that planned them (reads the
    /// disk).
    pub fn by(files: impl IntoIterator<Item = PlannedFile>) -> Self {
        let mut copied = HashSet::new();
        for file in files {
            let Some(published) = file.publish else {
                continue;
            };
            for path in [Some(file.path), file.source].into_iter().flatten() {
                copied.insert((resolved_name(&path), published.sha256.clone()));
            }
        }
        Self(copied)
    }

    fn holds(&self, path: &Path, sha256: &str) -> bool {
        self.0.contains(&(resolved_name(path), sha256.to_owned()))
    }
}

/// What is at each destination of `copies`; `None` for one that stays as it is:
/// a file the CLI writes anew ([`PlannedCopy::rewritten`]) that differs, and
/// isn't what an earlier move `copied`. `planning`: only to say what would
/// happen ([`remembered_state`]).
pub(crate) fn destinations(
    copies: &[PlannedCopy],
    copied: &Copied,
    planning: bool,
) -> Result<Vec<Option<Found>>, MaterializeError> {
    copies
        .iter()
        .map(|copy| {
            let found = if planning {
                remembered_state(&copy.source, &copy.dest).map(Found::from)
            } else {
                compared(&copy.source, &copy.dest)
            };
            let failed = |error| MaterializeError::io(&copy.dest, error);
            let found = found.map_err(failed)?;
            let settled = matches!(
                found.state,
                DestinationState::Absent | DestinationState::Identical
            );
            if settled || !copy.rewritten {
                return Ok(Some(found));
            }
            if !copy.dest.is_file() {
                return Ok(None);
            }
            let sha256 = sha256_file(&copy.dest).map_err(failed)?;
            Ok(copied.holds(&copy.dest, &sha256).then_some(Found {
                state: DestinationState::Earlier,
                sha256: Some(sha256),
            }))
        })
        .collect()
}

fn is_compressed(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "zst")
}

/// A file's bytes, a `.zst` file's decoded.
pub(crate) fn open_decoded(path: &Path) -> io::Result<Box<dyn BufRead>> {
    decoded(File::open(path)?, is_compressed(path))
}

fn decoded(file: impl Read + 'static, compressed: bool) -> io::Result<Box<dyn BufRead>> {
    Ok(if compressed {
        Box::new(BufReader::new(zstd::stream::read::Decoder::new(file)?))
    } else {
        Box::new(BufReader::with_capacity(64 * 1024, file))
    })
}

/// A file's lines, stopping at the first that isn't UTF-8; a `.zst` file
/// decoded. Reading a torn last line is fine: it fails to parse later.
pub(crate) fn read_lines(path: &Path, limit: Option<usize>) -> io::Result<Vec<String>> {
    let lines = open_decoded(path)?.lines().map_while(Result::ok);
    Ok(match limit {
        Some(limit) => lines.take(limit).collect(),
        None => lines.collect(),
    })
}

/// Every regular file under `dir`, recursively (symlinks are not followed);
/// nothing when it doesn't exist.
pub(crate) fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

// ---------------------------------------------------------------------------
// Materializing
// ---------------------------------------------------------------------------

/// The temp path of `dest` for move `move_id`.
pub(crate) fn tmp_path(dest: &Path, move_id: i32) -> PathBuf {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    dest.with_file_name(format!("{name}.{move_id}.{TMP_SUFFIX}"))
}

/// `path`'s parent, resolved (links followed), is under one of `roots`
/// (already resolved). A parent that doesn't exist yet is resolved from its
/// nearest existing ancestor.
pub(crate) fn contained(path: &Path, roots: &[PathBuf]) -> Result<(), MaterializeError> {
    let parent = path.parent().unwrap_or(path);
    let real = normalized_real_path(parent);
    if roots.iter().any(|root| real.starts_with(root)) {
        Ok(())
    } else {
        Err(MaterializeError::Outside(path.to_path_buf()))
    }
}

/// Step 1: what move `move_id` will do at each destination, as things are
/// now; one that stays as it is ([`destinations`]) has no part in it. A
/// destination that differs stops it; one outside `roots` (the target store's
/// write roots) fails it.
pub(crate) fn plan_files(
    copies: &[PlannedCopy],
    copied: &Copied,
    move_id: i32,
    roots: &[PathBuf],
) -> Result<Vec<PlannedFile>, MaterializeError> {
    for copy in copies {
        contained(&copy.dest, roots)?;
    }
    let found = destinations(copies, copied, false)?;
    copies
        .iter()
        .zip(found)
        .filter_map(|(copy, found)| Some((copy, found?)))
        .map(|(copy, Found { state, sha256 })| {
            if state == DestinationState::Different {
                return Err(MaterializeError::Differs(copy.dest.clone()));
            }
            let writes = state != DestinationState::Identical;
            Ok(PlannedFile {
                path: copy.dest.clone(),
                source: Some(copy.source.clone()),
                existed: state != DestinationState::Absent,
                replaces: sha256,
                tmp: writes.then(|| tmp_path(&copy.dest, move_id)),
                publish: None,
            })
        })
        .collect()
}

/// Copy `source` to a new `tmp`, hashing what was read, and flush it.
fn copy_new(source: &Path, tmp: &Path) -> io::Result<String> {
    let mut from = File::open(source)?;
    let mut to = OpenOptions::new().write(true).create_new(true).open(tmp)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = from.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        to.write_all(&buf[..read])?;
    }
    to.sync_all()?;
    Ok(hex(&hasher.finalize()))
}

/// Step 2: write and verify every temp file (next to its destination,
/// synced), recording what each publishes. The directories are checked
/// against `roots` before and after they are made.
pub(crate) fn stage(
    planned: &mut [PlannedFile],
    roots: &[PathBuf],
) -> Result<(), MaterializeError> {
    for file in planned.iter_mut() {
        let (Some(tmp), Some(source)) = (file.tmp.clone(), file.source.clone()) else {
            continue;
        };
        contained(&tmp, roots)?;
        if let Some(parent) = tmp.parent() {
            fs::create_dir_all(parent).map_err(|error| MaterializeError::io(parent, error))?;
        }
        contained(&tmp, roots)?;
        let copied = copy_new(&source, &tmp).map_err(|error| MaterializeError::io(&tmp, error))?;
        let written = sha256_file(&tmp).map_err(|error| MaterializeError::io(&tmp, error))?;
        if written != copied {
            return Err(MaterializeError::io(
                &tmp,
                io::Error::other("the copy doesn't match what was read"),
            ));
        }
        let meta = fs::metadata(&tmp).map_err(|error| MaterializeError::io(&tmp, error))?;
        file.publish = Some(Published {
            identity: identity_of(&meta),
            sha256: written,
        });
    }
    Ok(())
}

/// A destination that is already there: reused when it holds `sha256`.
fn existing_matches(dest: &Path, sha256: &str) -> Result<bool, MaterializeError> {
    let meta = fs::symlink_metadata(dest).map_err(|error| MaterializeError::io(dest, error))?;
    Ok(meta.is_file()
        && sha256_file(dest).map_err(|error| MaterializeError::io(dest, error))? == sha256)
}

fn remove_quietly(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!(target: "codeg_lib::moves::files",
                path = %path.display(),
                %error,
                "move: a file couldn't be removed"
            );
        }
    }
}

/// `from` renamed to `to`, failing with `AlreadyExists` when something is at
/// `to`: atomically where the platform can (`renameat2(RENAME_NOREPLACE)`,
/// `renamex_np(RENAME_EXCL)`, `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING`), else checked and then renamed, which the
/// caller makes safe by holding the store lock.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(done) = rename_exclusive(from, to) {
        return done;
    }
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(error) => Err(error),
    }
}

/// The platform's no-replace rename; `None` where there is none, or the
/// filesystem doesn't support it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_exclusive(from: &Path, to: &Path) -> Option<io::Result<()>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let invalid = || Some(Err(io::Error::from(io::ErrorKind::InvalidInput)));
    let Ok(from) = CString::new(from.as_os_str().as_bytes()) else {
        return invalid();
    };
    let Ok(to) = CString::new(to.as_os_str().as_bytes()) else {
        return invalid();
    };
    // SAFETY: both pointers are valid NUL-terminated C strings that outlive
    // the call; the kernel only reads them.
    let ret = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        }
        #[cfg(target_os = "macos")]
        {
            libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL)
        }
    };
    if ret == 0 {
        return Some(Ok(()));
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::EINVAL || code == libc::ENOSYS || code == libc::ENOTSUP => {
            None
        }
        _ => Some(Err(error)),
    }
}

#[cfg(windows)]
fn rename_exclusive(from: &Path, to: &Path) -> Option<io::Result<()>> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both pointers are valid NUL-terminated UTF-16 buffers alive
    // for the call. Without MOVEFILE_REPLACE_EXISTING it fails when `to`
    // exists.
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    Some(if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_exclusive(_from: &Path, _to: &Path) -> Option<io::Result<()>> {
    None
}

/// Step 3: put each staged file at its destination, replacing nothing but the
/// earlier version it was planned over. Stops at a destination that appeared,
/// or was written to, with other content ([`MaterializeError::Differs`]) or
/// that resolves outside `roots`; `planned` says what was done so far.
pub(crate) fn publish(
    planned: &mut [PlannedFile],
    roots: &[PathBuf],
) -> Result<(), MaterializeError> {
    publish_with(planned, roots, hard_link)
}

fn hard_link(tmp: &Path, dest: &Path) -> io::Result<()> {
    fs::hard_link(tmp, dest)
}

/// [`publish`] with `link` making the hard link.
fn publish_with(
    planned: &mut [PlannedFile],
    roots: &[PathBuf],
    link: fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), MaterializeError> {
    for file in planned.iter_mut() {
        let (Some(tmp), Some(published)) = (file.tmp.clone(), file.publish.clone()) else {
            continue;
        };
        contained(&file.path, roots)?;
        if let Some(earlier) = &file.replaces {
            // Still the version it was planned over? One that is gone, or was
            // brought up to date meanwhile, is dealt with below.
            if file.path.is_file() && existing_matches(&file.path, earlier)? {
                fs::rename(&tmp, &file.path)
                    .map_err(|error| MaterializeError::io(&file.path, error))?;
                file.tmp = None;
                continue;
            }
        }
        let placed = match link(&tmp, &file.path) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                // No hard links here: the temp file itself becomes the
                // destination, its identity (recorded at staging) kept.
                rename_no_replace(&tmp, &file.path)
            }
            linked => linked,
        };
        match placed {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !existing_matches(&file.path, &published.sha256)? {
                    return Err(MaterializeError::Differs(file.path.clone()));
                }
                file.existed = true;
                file.publish = None;
            }
            Err(error) => return Err(MaterializeError::io(&file.path, error)),
        }
        remove_quietly(&tmp);
        file.tmp = None;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rolling back
// ---------------------------------------------------------------------------

/// The destinations other committed or pending moves name, compared by what
/// they are rather than how they are spelled: each by its resolved path
/// (parent resolved, file name kept) and, where the platform has file ids and
/// the file exists, its `(device, inode)`. A Codex shadow's
/// `sessions/…/x.jsonl` and its base's are one file.
#[derive(Debug, Clone, Default)]
pub struct Referenced {
    names: HashSet<PathBuf>,
    ids: HashSet<(u64, u64)>,
}

/// `path` with its parent resolved.
fn resolved_name(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => normalized_real_path(parent).join(name),
        _ => normalized_real_path(path),
    }
}

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

impl Referenced {
    /// The referenced set of `paths` (reads the disk).
    pub fn of(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut referenced = Self::default();
        for path in paths {
            if let Some(id) = fs::metadata(&path).ok().as_ref().and_then(file_id) {
                referenced.ids.insert(id);
            }
            referenced.names.insert(resolved_name(&path));
        }
        referenced
    }

    /// Whether `path` (whose metadata is `meta`) is one of them.
    fn holds(&self, path: &Path, meta: &fs::Metadata) -> bool {
        file_id(meta).is_some_and(|id| self.ids.contains(&id))
            || self.names.contains(&resolved_name(path))
    }
}

/// Undo a move's files: its temp files always go; a destination goes only
/// when it wasn't there before, this move published it, it is unchanged
/// since (same identity, same hash) and `referenced` (what other committed
/// or pending moves name) doesn't hold it. Anything else is kept, including
/// files whose ownership can't be determined.
pub fn rollback(planned: &[PlannedFile], referenced: &Referenced) {
    for file in planned {
        if let Some(tmp) = &file.tmp {
            remove_quietly(tmp);
        }
        if file.existed {
            continue;
        }
        let Some(published) = &file.publish else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&file.path) else {
            continue;
        };
        if referenced.holds(&file.path, &meta) {
            continue;
        }
        let unchanged = meta.is_file()
            && identity_of(&meta) == published.identity
            && sha256_file(&file.path).is_ok_and(|sha256| sha256 == published.sha256);
        if unchanged {
            remove_quietly(&file.path);
        }
    }
}

// ---------------------------------------------------------------------------
// Confirming a fresh session
// ---------------------------------------------------------------------------

/// The text of the first user message of `session_id` in `store`, as the
/// kind's history parser reads it; `None` when it has none.
fn first_user_text(kind: AgentType, store: &SegmentStore, session_id: &str) -> Option<String> {
    let parser: Box<dyn AgentParser> = build_agent_parser(kind, &store.to_agent_env());
    let detail = parser.get_conversation(session_id).ok()?;
    let turn = detail
        .turns
        .iter()
        .find(|turn| matches!(turn.role, TurnRole::User))?;
    let texts: Vec<&str> = turn
        .blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Some(texts.join("\n"))
}

/// Whether `store` holds the native session `session_id` whose first user
/// message is the one the fresh session was sent: the handoff, `first_message`
/// and what Codeg adds after it (§5B step 4). Read through the history parser, so a
/// summary, a title or an assistant reply quoting the message never counts.
pub(crate) fn store_holds_message(
    kind: AgentType,
    store: &SegmentStore,
    session_id: &str,
    first_message: &str,
) -> bool {
    let wanted = first_message.trim();
    if wanted.is_empty() {
        return false;
    }
    first_user_text(kind, store, session_id)
        .is_some_and(|text| text.contains(wanted))
}

/// A message another agent was sent, as its own saved session would have it.
pub(super) struct SentMessage {
    /// All it says.
    pub text: String,
    /// The item of the session it came after, by its id in whatever segment;
    /// `None`: the session was new.
    pub after: Option<String>,
    /// When it went out. The agent's records go by the same clock.
    pub sent_at: DateTime<Utc>,
    /// It went behind a handoff.
    pub behind_handoff: bool,
}

impl SentMessage {
    /// Whether the session `session_id` in `store`, the part of it read as
    /// `segment`, proves that the message arrived: it has a message with exactly
    /// this text, written down after it went out, and behind a handoff if it went
    /// behind one: the same words may have been said there in a terminal, before
    /// or since. Whatever leaves a doubt proves nothing.
    ///
    /// Only for the kinds whose sessions say when each message was written.
    pub fn is_in(
        &self,
        kind: AgentType,
        store: &SegmentStore,
        session_id: &str,
        segment: &str,
    ) -> bool {
        if !returns_to_sessions(kind) || self.text.trim().is_empty() {
            return false;
        }
        let read_at = Utc::now();
        let parser: Box<dyn AgentParser> = build_agent_parser(kind, &store.to_agent_env());
        let Ok(events) = parser.read_events(session_id, segment) else {
            return false;
        };
        let mut items = events.iter().filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item),
            _ => None,
        });
        if let Some(after) = &self.after {
            // The segment an item is read in is ahead of the first `:`.
            let of_session = |id: &str| id.split_once(':').map(|(_, item)| item.to_owned());
            let after = of_session(after);
            if !items.any(|item| of_session(item.id.as_str()) == after) {
                return false;
            }
        }
        items.any(|item| self.is(item, read_at))
    }

    /// `read_at`: when the reading began. A record without a time of its own is
    /// given the one it is read at.
    fn is(&self, item: &Item, read_at: DateTime<Utc>) -> bool {
        let ItemBody::UserMessage { content, .. } = &item.body else {
            return false;
        };
        let since = item.at.is_some_and(|at| self.sent_at <= at && at < read_at);
        if !since || item.parent_id.is_some() {
            return false;
        }
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|block| match block {
                UserBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let all = texts.join("\n");
        let own = without_handoff(&all);
        // What stands around a text is the agent's: how it puts the handoff and
        // the message together, and what it trims.
        (own.len() < all.len()) == self.behind_handoff && own.trim() == self.text.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::super::remember::tests::settle;
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// The write roots of a store at `dir`.
    fn roots(dir: &Path) -> Vec<PathBuf> {
        vec![normalized_real_path(dir)]
    }

    fn none() -> Referenced {
        Referenced::default()
    }

    #[test]
    fn destination_states_compare_content() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "one\n");
        let dest = root.path().join("b/x.jsonl");
        assert_eq!(
            destination_state(&source, &dest).unwrap(),
            DestinationState::Absent
        );
        write(&dest, "one\n");
        assert_eq!(
            destination_state(&source, &dest).unwrap(),
            DestinationState::Identical
        );
        write(&dest, "two\n");
        assert_eq!(
            destination_state(&source, &dest).unwrap(),
            DestinationState::Different
        );
        // The source went on from there, or the other way round.
        write(&source, "two\nthree\n");
        assert_eq!(
            destination_state(&source, &dest).unwrap(),
            DestinationState::Earlier
        );
        assert_eq!(
            destination_state(&dest, &source).unwrap(),
            DestinationState::Different
        );
    }

    #[test]
    fn compressed_files_compare_by_what_they_hold() {
        let root = tempfile::tempdir().unwrap();
        let compressed = |name: &str, text: &str, level: i32| {
            let path = root.path().join(name);
            fs::write(&path, zstd::stream::encode_all(text.as_bytes(), level).unwrap()).unwrap();
            path
        };
        let text = "a line that goes on for a while\n".repeat(500);
        let whole = compressed("whole.jsonl.zst", &format!("{text}more\n"), 3);
        let same = compressed("same.jsonl.zst", &format!("{text}more\n"), 19);
        let start = compressed("start.jsonl.zst", &text, 3);
        for (source, dest, state) in [
            (&whole, &same, DestinationState::Identical),
            (&whole, &start, DestinationState::Earlier),
            (&start, &whole, DestinationState::Different),
        ] {
            assert_eq!(destination_state(source, dest).unwrap(), state);
        }
    }

    #[test]
    fn a_plan_remembers_what_it_compared_until_a_file_changes() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let dest = root.path().join("dest");
        write(&source, "one\n");
        write(&dest, "one\n");
        for path in [&source, &dest] {
            settle(path);
        }
        let state = || remembered_state(&source, &dest).unwrap();
        assert_eq!(state(), DestinationState::Identical);
        assert_eq!(state(), DestinationState::Identical);
        write(&dest, "two\n");
        assert_eq!(state(), DestinationState::Different);
    }

    /// A session's transcript and its task list, gone on with in `a` since
    /// they were copied to `b`; and what the move that did says of it.
    fn went_on(root: &Path) -> (Vec<PlannedCopy>, PathBuf, Copied) {
        let (a, b) = (root.join("a"), root.join("b"));
        write(&b.join("x.jsonl"), "one\n");
        write(&a.join("x.jsonl"), "one\ntwo\n");
        write(&b.join("tasks/1.json"), r#"{"status":"pending"}"#);
        write(&a.join("tasks/1.json"), r#"{"status":"completed"}"#);
        let copies = [("x.jsonl", false), ("tasks/1.json", true)]
            .map(|(name, rewritten)| PlannedCopy {
                source: a.join(name),
                dest: b.join(name),
                rewritten,
            })
            .to_vec();
        let copied = Copied::by(copies.iter().map(|copy| PlannedFile {
            path: copy.dest.clone(),
            source: Some(copy.source.clone()),
            existed: false,
            replaces: None,
            tmp: None,
            publish: Some(Published {
                identity: "unix:1:2".to_owned(),
                sha256: sha256_file(&copy.dest).unwrap(),
            }),
        }));
        (copies, b, copied)
    }

    fn states(copies: &[PlannedCopy], copied: &Copied) -> Vec<Option<DestinationState>> {
        let found = destinations(copies, copied, false).unwrap();
        // What a plan says is what then happens.
        let planned = destinations(copies, copied, true).unwrap();
        let states = |all: Vec<Option<Found>>| -> Vec<_> {
            all.into_iter().map(|found| found.map(|found| found.state)).collect()
        };
        let states = (states(found), states(planned));
        assert_eq!(states.0, states.1);
        states.0
    }

    #[test]
    fn an_earlier_version_is_replaced_in_one_step_and_survives_a_rollback() {
        let root = tempfile::tempdir().unwrap();
        let (copies, b, copied) = went_on(root.path());
        assert_eq!(states(&copies, &copied), [Some(DestinationState::Earlier); 2]);

        let mut planned = plan_files(&copies, &copied, 8, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        assert_eq!(fs::read_to_string(&copies[0].dest).unwrap(), "one\n");
        publish(&mut planned, &roots(&b)).unwrap();
        for copy in &copies {
            assert_eq!(
                fs::read_to_string(&copy.dest).unwrap(),
                fs::read_to_string(&copy.source).unwrap()
            );
            assert!(!tmp_path(&copy.dest, 8).exists());
        }
        rollback(&planned, &none());
        assert_eq!(fs::read_to_string(&copies[0].dest).unwrap(), "one\ntwo\n");
        assert!(copies[1].dest.exists());
    }

    #[test]
    fn a_file_written_to_since_it_was_planned_over_stays() {
        let root = tempfile::tempdir().unwrap();
        let (copies, b, copied) = went_on(root.path());
        let mut planned = plan_files(&copies, &copied, 8, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        write(&copies[0].dest, "one\nsomeone else's\n");
        assert!(matches!(
            publish(&mut planned, &roots(&b)),
            Err(MaterializeError::Differs(path)) if path == copies[0].dest
        ));
        rollback(&planned, &none());
        assert_eq!(
            fs::read_to_string(&copies[0].dest).unwrap(),
            "one\nsomeone else's\n"
        );
        assert!(!tmp_path(&copies[0].dest, 8).exists());
    }

    #[test]
    fn a_task_list_somebody_changed_since_it_was_copied_stays() {
        let root = tempfile::tempdir().unwrap();
        let (copies, b, copied) = went_on(root.path());
        let theirs = r#"{"status":"in_progress"}"#;
        write(&copies[1].dest, theirs);
        assert_eq!(
            states(&copies, &copied),
            [Some(DestinationState::Earlier), None]
        );
        let mut planned = plan_files(&copies, &copied, 8, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        publish(&mut planned, &roots(&b)).unwrap();
        // The session goes on there, with the list as it is.
        assert_eq!(fs::read_to_string(&copies[0].dest).unwrap(), "one\ntwo\n");
        assert_eq!(fs::read_to_string(&copies[1].dest).unwrap(), theirs);
        rollback(&planned, &none());
        assert_eq!(fs::read_to_string(&copies[1].dest).unwrap(), theirs);
    }

    #[test]
    fn a_task_list_goes_back_over_the_one_it_was_copied_from() {
        let root = tempfile::tempdir().unwrap();
        let (copies, _, copied) = went_on(root.path());
        let (a, b) = (&copies[1].source, &copies[1].dest);
        let back = [PlannedCopy {
            source: b.clone(),
            dest: a.clone(),
            rewritten: true,
        }];
        // It went on in `b`, and `a` still has what was copied from there.
        fs::copy(b, a).unwrap();
        write(b, r#"{"status":"completed"}"#);
        assert_eq!(states(&back, &copied), [Some(DestinationState::Earlier)]);
        // Nobody says that anything was copied.
        assert_eq!(states(&back, &Copied::default()), [None]);
    }

    #[test]
    fn a_task_list_cut_short_is_no_earlier_version_by_its_bytes() {
        let root = tempfile::tempdir().unwrap();
        let (copies, _, copied) = went_on(root.path());
        write(&copies[1].dest, r#"{"status":"#);
        assert_eq!(states(&copies, &copied)[1], None);
    }

    #[test]
    fn what_guards_an_earlier_version_is_the_hash_of_the_bytes_compared() {
        let root = tempfile::tempdir().unwrap();
        let compress = |text: &str| zstd::stream::encode_all(text.as_bytes(), 3).unwrap();
        let (whole, start) = ("one\ntwo\n", "one\n");
        for (ext, whole, start) in [
            ("jsonl", whole.as_bytes().to_vec(), start.as_bytes().to_vec()),
            ("jsonl.zst", compress(whole), compress(start)),
        ] {
            let source = root.path().join(format!("whole.{ext}"));
            let dest = root.path().join(format!("start.{ext}"));
            fs::write(&source, whole).unwrap();
            fs::write(&dest, start).unwrap();
            let found = compared(&source, &dest).unwrap();
            assert_eq!(found.state, DestinationState::Earlier);
            assert_eq!(found.sha256, Some(sha256_file(&dest).unwrap()));
        }
    }

    #[test]
    fn a_staged_file_is_published_and_its_temp_removed() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let b = root.path().join("b");
        let copies = vec![PlannedCopy {
            source: source.clone(),
            dest: b.join("deep/x.jsonl"),
            rewritten: false,
        }];
        let mut planned = plan_files(&copies, &Copied::default(), 7, &roots(&b)).unwrap();
        assert_eq!(planned[0].tmp, Some(b.join("deep/x.jsonl.7.codeg-tmp")));
        stage(&mut planned, &roots(&b)).unwrap();
        assert!(planned[0].tmp.as_ref().unwrap().exists());
        publish(&mut planned, &roots(&b)).unwrap();
        assert_eq!(
            fs::read_to_string(b.join("deep/x.jsonl")).unwrap(),
            "line\n"
        );
        assert_eq!(planned[0].tmp, None);
        assert!(!b.join("deep/x.jsonl.7.codeg-tmp").exists());
        assert!(!planned[0].existed);
        assert!(planned[0].publish.is_some());
    }

    #[test]
    fn a_destination_that_appears_meanwhile_is_reused_or_stops_the_move() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let b = root.path().join("b");
        let dest = b.join("x.jsonl");
        let copies = vec![PlannedCopy {
            source: source.clone(),
            dest: dest.clone(),
            rewritten: false,
        }];

        let mut planned = plan_files(&copies, &Copied::default(), 1, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        write(&dest, "line\n");
        publish(&mut planned, &roots(&b)).unwrap();
        assert!(planned[0].existed);
        assert_eq!(planned[0].publish, None);

        fs::remove_file(&dest).unwrap();
        let mut planned = plan_files(&copies, &Copied::default(), 2, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        write(&dest, "someone else's\n");
        assert!(matches!(
            publish(&mut planned, &roots(&b)),
            Err(MaterializeError::Differs(path)) if path == dest
        ));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "someone else's\n");
        rollback(&planned, &none());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "someone else's\n");
        assert!(!tmp_path(&dest, 2).exists());
    }

    #[test]
    fn a_differing_destination_is_never_planned_over() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "mine\n");
        let b = root.path().join("b");
        let dest = b.join("x.jsonl");
        write(&dest, "theirs\n");
        let copies = vec![PlannedCopy {
            source,
            dest: dest.clone(),
            rewritten: false,
        }];
        assert!(matches!(
            plan_files(&copies, &Copied::default(), 1, &roots(&b)),
            Err(MaterializeError::Differs(path)) if path == dest
        ));
    }

    #[test]
    fn rollback_deletes_only_what_this_move_published_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let b = root.path().join("b");
        let ours = b.join("ours.jsonl");
        let edited = b.join("edited.jsonl");
        let shared = b.join("shared.jsonl");
        let before = b.join("before.jsonl");
        write(&before, "line\n");
        let copies: Vec<PlannedCopy> = [&ours, &edited, &shared, &before]
            .into_iter()
            .map(|dest| PlannedCopy {
                source: source.clone(),
                dest: dest.clone(),
                rewritten: false,
            })
            .collect();
        let mut planned = plan_files(&copies, &Copied::default(), 3, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        publish(&mut planned, &roots(&b)).unwrap();
        // Someone wrote to one after it was published.
        fs::OpenOptions::new()
            .append(true)
            .open(&edited)
            .unwrap()
            .write_all(b"more\n")
            .unwrap();

        rollback(&planned, &Referenced::of([shared.clone()]));
        assert!(!ours.exists(), "published, unchanged, unreferenced");
        assert!(edited.exists(), "changed since it was published");
        assert!(shared.exists(), "another move refers to it");
        assert!(before.exists(), "it was there before");
    }

    #[test]
    fn rollback_after_a_crash_mid_copy_removes_the_temp_files() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let b = root.path().join("b");
        let dest = b.join("x.jsonl");
        let mut planned = plan_files(
            &[PlannedCopy {
                source,
                dest: dest.clone(),
                rewritten: false,
            }],
            &Copied::default(),
            9,
            &roots(&b),
        )
        .unwrap();
        // Crashed half-way through the copy: a partial temp file, nothing
        // recorded as published.
        write(planned[0].tmp.as_ref().unwrap(), "li");
        rollback(&planned, &none());
        assert!(!tmp_path(&dest, 9).exists());
        assert!(!dest.exists());
        // And one that crashed after staging, before publishing.
        stage(&mut planned, &roots(&b)).unwrap();
        assert!(tmp_path(&dest, 9).exists());
        rollback(&planned, &none());
        assert!(!tmp_path(&dest, 9).exists());
        assert!(!dest.exists());
    }

    // Review point 1: containment.

    #[cfg(unix)]
    #[test]
    fn a_destination_through_a_link_out_of_the_store_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let b = root.path().join("b");
        let outside = root.path().join("outside");
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, b.join("projects")).unwrap();
        let dest = b.join("projects/-w/x.jsonl");
        let copies = vec![PlannedCopy {
            source,
            dest: dest.clone(),
            rewritten: false,
        }];
        assert!(matches!(
            plan_files(&copies, &Copied::default(), 1, &roots(&b)),
            Err(MaterializeError::Outside(path)) if path == dest
        ));
        // A plan made before the link appeared is stopped at staging, with
        // nothing written outside.
        let mut planned = vec![PlannedFile {
            path: dest.clone(),
            source: copies[0].source.clone().into(),
            existed: false,
            replaces: None,
            tmp: Some(tmp_path(&dest, 1)),
            publish: None,
        }];
        assert!(matches!(
            stage(&mut planned, &roots(&b)),
            Err(MaterializeError::Outside(_))
        ));
        assert!(files_under(&outside).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_codex_shadows_linked_sessions_folder_is_inside_its_store() {
        use crate::moves::store::{CODEX_HOME, CODEX_ROLLOUT_DIRS};
        use crate::moves::NativeStore;

        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let base = root.path().join("base");
        let shadow = root.path().join("shadow");
        fs::create_dir_all(&shadow).unwrap();
        for dir in CODEX_ROLLOUT_DIRS {
            fs::create_dir_all(base.join(dir)).unwrap();
            std::os::unix::fs::symlink(base.join(dir), shadow.join(dir)).unwrap();
        }
        let instance: codeg_protocol::agent::AgentInstanceId = "codex@shadow".parse().unwrap();
        let store = NativeStore::of_launch(&crate::moves::store::tests::launch_of(
            &instance,
            &[(CODEX_HOME, shadow.as_path())],
            &[],
        ))
        .unwrap();
        let write_roots = store.write_roots();
        let dest = shadow.join("sessions/2026/12/20/x.jsonl");
        let mut planned = plan_files(
            &[PlannedCopy {
                source,
                dest: dest.clone(),
                rewritten: false,
            }],
            &Copied::default(),
            4,
            &write_roots,
        )
        .unwrap();
        stage(&mut planned, &write_roots).unwrap();
        publish(&mut planned, &write_roots).unwrap();
        assert_eq!(
            fs::read_to_string(base.join("sessions/2026/12/20/x.jsonl")).unwrap(),
            "line\n"
        );
        // Outside the rollout folders is outside the store.
        assert!(matches!(
            contained(&shadow.join("config.toml"), &write_roots),
            Err(MaterializeError::Outside(_))
        ));
    }

    // Review point 2: a shared file under another spelling.

    #[cfg(unix)]
    #[test]
    fn rollback_keeps_a_file_another_move_names_under_another_spelling() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let base = root.path().join("base");
        let shadow = root.path().join("shadow");
        fs::create_dir_all(base.join("sessions")).unwrap();
        fs::create_dir_all(&shadow).unwrap();
        std::os::unix::fs::symlink(base.join("sessions"), shadow.join("sessions")).unwrap();
        let write_roots = vec![normalized_real_path(&shadow.join("sessions"))];

        let dest = shadow.join("sessions/x.jsonl");
        let mut planned = plan_files(
            &[PlannedCopy {
                source: source.clone(),
                dest: dest.clone(),
                rewritten: false,
            }],
            &Copied::default(),
            5,
            &write_roots,
        )
        .unwrap();
        stage(&mut planned, &write_roots).unwrap();
        publish(&mut planned, &write_roots).unwrap();

        // A committed move names the same file through the base.
        rollback(&planned, &Referenced::of([base.join("sessions/x.jsonl")]));
        assert!(dest.exists(), "the base's spelling of the same file");

        // Another name for the same inode.
        let alias = base.join("sessions/alias.jsonl");
        fs::hard_link(&dest, &alias).unwrap();
        rollback(&planned, &Referenced::of([alias.clone()]));
        assert!(dest.exists(), "the same file under another name");

        rollback(&planned, &none());
        assert!(!dest.exists(), "named by nobody else");
    }

    // Review point 3: no partial file under the final name.

    #[test]
    fn a_no_replace_rename_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        write(&from, "new");
        write(&to, "old");
        let error = rename_no_replace(&from, &to).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&to).unwrap(), "old");
        assert!(from.exists());
        fs::remove_file(&to).unwrap();
        rename_no_replace(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "new");
        assert!(!from.exists());
    }

    fn no_hard_links(_tmp: &Path, _dest: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[test]
    fn without_hard_links_the_synced_temp_file_is_renamed_into_place() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("a/x.jsonl");
        write(&source, "line\n");
        let b = root.path().join("b");
        let dest = b.join("x.jsonl");
        let copies = vec![PlannedCopy {
            source: source.clone(),
            dest: dest.clone(),
            rewritten: false,
        }];
        let mut planned = plan_files(&copies, &Copied::default(), 6, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        // What the row holds when the publish starts.
        let recorded = planned.clone();
        let staged = planned[0].publish.clone().unwrap();
        publish_with(&mut planned, &roots(&b), no_hard_links).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "line\n");
        assert!(!tmp_path(&dest, 6).exists());
        assert_eq!(planned[0].publish.as_ref(), Some(&staged));
        assert_eq!(
            identity_of(&fs::metadata(&dest).unwrap()),
            staged.identity,
            "renamed, not rewritten"
        );
        // A crash before the row was written again: the rollback finds the
        // destination by the staged identity.
        rollback(&recorded, &none());
        assert!(!dest.exists());

        // A destination that appeared meanwhile is never replaced.
        let mut planned = plan_files(&copies, &Copied::default(), 7, &roots(&b)).unwrap();
        stage(&mut planned, &roots(&b)).unwrap();
        write(&dest, "someone else's\n");
        assert!(matches!(
            publish_with(&mut planned, &roots(&b), no_hard_links),
            Err(MaterializeError::Differs(_))
        ));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "someone else's\n");
    }

    // Review point 4: the first user message, not metadata.

    fn claude_record(value: serde_json::Value) -> String {
        format!("{value}\n")
    }

    #[test]
    fn a_fresh_session_is_confirmed_by_its_first_user_message_only() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("claude-b");
        let mut home = std::collections::BTreeMap::new();
        home.insert("CLAUDE_CONFIG_DIR".to_owned(), config.clone());
        let store = SegmentStore::from_home(
            AgentType::ClaudeCode,
            &home,
            &Default::default(),
            &[],
        )
        .unwrap();
        let session = "6a0f4c1e-0000-4000-8000-0000000000aa";
        let file = config.join(format!("projects/-w/{session}.jsonl"));
        let user = |text: &str| {
            claude_record(serde_json::json!({
                "type": "user", "timestamp": "2026-12-20T10:00:00.000Z", "uuid": "u1",
                "sessionId": session, "cwd": "/w",
                "message": {"role": "user", "content": [{"type": "text", "text": text}]}
            }))
        };
        let assistant = claude_record(serde_json::json!({
            "type": "assistant", "timestamp": "2026-12-20T10:00:01.000Z", "uuid": "a1",
            "parentUuid": "u1", "sessionId": session, "cwd": "/w",
            "message": {"id": "m1", "role": "assistant",
                        "content": [{"type": "text", "text": "ok"}]}
        }));
        let summary = claude_record(serde_json::json!({
            "type": "summary", "summary": "ok", "leafUuid": "a1"
        }));

        // The message is only in metadata and a reply: not confirmed.
        write(&file, &format!("{summary}{}{assistant}", user("something else")));
        assert!(!store_holds_message(AgentType::ClaudeCode, &store, session, "ok"));

        // The first user message is the handoff, then the message.
        write(
            &file,
            &format!("{}{assistant}", user("Earlier in this conversation: …\n\nok")),
        );
        assert!(store_holds_message(AgentType::ClaudeCode, &store, session, "ok"));
        assert!(!store_holds_message(AgentType::ClaudeCode, &store, session, ""));
        assert!(!store_holds_message(AgentType::ClaudeCode, &store, "nope", "ok"));
    }
}
