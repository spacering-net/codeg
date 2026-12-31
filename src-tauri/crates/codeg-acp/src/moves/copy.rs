//! Copying a session to where another source of the same agent keeps its sessions,
//! so that it goes on there whole ([`super::plan_move`]'s `CopyThenResume`).
//!
//! What was said is in files the agent only ever adds to, and that decides
//! everything: a file at the destination is replaced only when what it holds is
//! the start of the source's. It is an earlier copy then that nobody went on
//! with, and any other stays, which ends the copy before anything is written.
//! No times are compared, which some disks keep to two seconds.
//!
//! | At the destination | |
//! |---|---|
//! | nothing | copied, never over something that appears meanwhile |
//! | the start of the source's | brought up to date |
//! | anything else | no copy |
//!
//! That goes for the transcripts of its sub-agents too, wherever they are. Beside
//! those files ([`Rule`]): what else is in directories named by the session is only
//! its own and goes along as it is; a plan the user may have changed is
//! copied where there is none; and what a fork goes on from is another session's,
//! which is used when it is there and holds what the fork needs, and never
//! replaced.
//!
//! # Steps
//!
//! [`hold`] keeps everybody else from writing the session, where the agent has a
//! way to: releasing it may leave it open in a process other conversations share,
//! and a terminal may have it. [`prepare`] looks and decides, [`Prepared::write`] writes each file next to its
//! destination (`*.codeg-tmp`), [`Prepared::publish`] renames them into place.
//! The directory's lock is the caller's to hold around `prepare` and `publish`,
//! which are short. Dropped at any point, a [`Prepared`] leaves none of its
//! temporary files; what a crash leaves is [`clear`]ed when the move is rolled
//! back. A copy that is in place already stays, also when the move fails after
//! all: it is whole, it hurts nobody, and the next copy finds it to be the start.
//!
//! Only copies: nothing of the source is moved or removed, and no login, setting or
//! command history goes along.
//!
//! Paths are plain names below the directories of either side, which hold with
//! links followed ([`Side`]).

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::files::files_under;
use super::session::{self, claude, codex, SessionFiles};
use super::store::NativeStore;
use crate::agents::catalog;
use crate::agents::history_group::normalized_real_path;
use crate::models::agent::AgentType;

const TMP_SUFFIX: &str = "codeg-tmp";

/// Says that a rewind took part of a Claude Code session back and nothing was said
/// since: how far the session is read. It changes nothing in the transcript.
const REWIND_MARKER: &str = "rewind.json";

/// How long whoever has the session open may take to let go of it: Codeg's own
/// process does a moment after it was told to.
const LET_GO: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 5_000 });

/// Whether Codeg can copy the sessions of `kind`.
pub(super) fn copies(kind: AgentType) -> bool {
    catalog::record(kind).is_some_and(|record| record.session_copy)
}

/// Why a session isn't copied.
#[derive(Debug, thiserror::Error)]
pub(super) enum CopyError {
    #[error("the session isn't there, or can't be read")]
    NoSession,
    #[error("{} went on there on its own", .0.display())]
    Differs(PathBuf),
    #[error("{} doesn't hold what the session goes on from", .0.display())]
    Lacks(PathBuf),
    #[error("the session is there a second time: {}", .0.display())]
    Twice(PathBuf),
    #[error("{} is open in another program", .0)]
    InUse(String),
    #[error("{} is outside of where the agent keeps its sessions", .0.display())]
    Outside(PathBuf),
    /// The work itself was cut off.
    #[error("{0}")]
    Stopped(String),
    #[error("{}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
}

impl CopyError {
    fn at(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |error| Self::Io {
            path: path.to_path_buf(),
            error,
        }
    }
}

/// What a file at the destination says to a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// The session's own record, or one of its sub-agents': replaced when it is the
    /// start.
    Record,
    /// Another session's, of which the first `until` records are needed: used, and
    /// never replaced.
    Ancestor { until: u64 },
    /// Anything else in a directory of the session's: goes along with the record.
    Beside,
    /// The user's to change: stays.
    Plan,
}

// ---------------------------------------------------------------------------
// The two sides
// ---------------------------------------------------------------------------

/// The directory a source keeps its sessions in.
struct Side {
    kind: AgentType,
    base: PathBuf,
}

impl Side {
    fn of(kind: AgentType, store: &NativeStore) -> Result<Self, CopyError> {
        let base = session::base_of(kind, store).ok_or(CopyError::NoSession)?;
        Ok(Self { kind, base })
    }

    /// The place of `path`, one of the agent's files here.
    fn place(&self, path: &Path) -> Result<PathBuf, CopyError> {
        session::place_under(self.kind, &self.base, path)
            .ok_or_else(|| CopyError::Outside(path.to_path_buf()))
    }

    /// `place` here. Its directory is, links followed, in the one of the agent's
    /// that the place names: `projects` may be a link, nothing below it that leads
    /// out of it.
    fn at(&self, place: &Path) -> Result<PathBuf, CopyError> {
        let top = match self.kind {
            // All of it holds sessions.
            AgentType::Pi => self.base.clone(),
            _ => self.base.join(place.iter().next().unwrap_or_default()),
        };
        let path = self.base.join(place);
        let parent = path.parent().unwrap_or(&path);
        if normalized_real_path(parent).starts_with(normalized_real_path(&top)) {
            Ok(path)
        } else {
            Err(CopyError::Outside(path))
        }
    }
}

/// A file as it is, not what a link names; `None`: nothing is there.
fn look_at(path: &Path) -> Result<Option<fs::Metadata>, CopyError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta)),
        Ok(_) => Err(CopyError::Differs(path.to_path_buf())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CopyError::at(path)(error)),
    }
}

// ---------------------------------------------------------------------------
// What a menu asks
// ---------------------------------------------------------------------------

/// Whether the session with `files` in `source` looks as if it could be copied to
/// `target`: whether anything is at the destinations, and not more than here. What
/// is in them is only compared by the copy itself ([`prepare`]).
pub(super) fn may_fit(
    kind: AgentType,
    source: &NativeStore,
    target: &NativeStore,
    files: &SessionFiles,
) -> bool {
    let fits = || -> Result<bool, CopyError> {
        let Some(records) = files.records.as_ref().filter(|_| copies(kind)) else {
            return Ok(false);
        };
        let (from, to) = (Side::of(kind, source)?, Side::of(kind, target)?);
        for path in &records.own {
            let place = from.place(path)?;
            let here = look_at(&from.at(&place)?)?.ok_or(CopyError::NoSession)?;
            let there = look_at(&to.at(&place)?)?;
            if there.is_some_and(|there| there.len() > here.len()) {
                return Ok(false);
            }
        }
        for ancestor in &records.ancestors {
            look_at(&to.at(&from.place(&ancestor.path)?)?)?;
        }
        Ok(!records.own.is_empty())
    };
    fits().unwrap_or(false)
}

// ---------------------------------------------------------------------------
// The copy
// ---------------------------------------------------------------------------

/// A session that was copied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Copied {
    /// Where the file is now that the driver opens by its path.
    pub current: Option<PathBuf>,
    /// The sessions it goes on from, the oldest first. Codex only knows their turns
    /// once it has opened them, and that one was there already doesn't say it has:
    /// a copy may have been cut off before.
    pub ancestors: Vec<String>,
}

/// Nobody else writes these while it is kept.
#[derive(Default)]
pub(super) struct Held {
    writers: Vec<File>,
    /// Which ones: a thread that shows up later is written to by its agent.
    threads: BTreeSet<String>,
}

/// Keep everybody else from writing the session `session_id` of `source`, and what
/// its sub-agents write; its own writer was told to stop. For the agents that have a
/// lock for it: Codex.
pub(super) fn hold(
    kind: AgentType,
    source: &NativeStore,
    session_id: &str,
) -> Result<Held, CopyError> {
    let mut held = Held::default();
    if kind != AgentType::Codex {
        return Ok(held);
    }
    let home = source.codex_home().map_err(|_| CopyError::NoSession)?;
    let until = Instant::now() + LET_GO;
    loop {
        let own = codex::by_thread(&home).remove(session_id).unwrap_or_default();
        let started = codex::of_sub_agents(source, session_id, &own);
        let mut found: BTreeSet<String> = started.into_iter().map(|(thread, _)| thread).collect();
        found.insert(session_id.to_owned());
        let new: Vec<String> = found.difference(&held.threads).cloned().collect();
        // One that isn't held yet may still start another.
        if new.is_empty() {
            return Ok(held);
        }
        for thread in new {
            let lock = loop {
                match codex::lock_writer(&home, &thread).map_err(CopyError::at(&home))? {
                    Some(lock) => break lock,
                    None if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    None => return Err(CopyError::InUse(thread)),
                }
            };
            held.writers.push(lock);
            held.threads.insert(thread);
        }
    }
}

/// One file to write.
struct Step {
    source: PathBuf,
    dest: PathBuf,
    rule: Rule,
    /// How long the one there is that it takes the place of.
    replaces: Option<u64>,
    /// Written, and not in place yet.
    tmp: Option<PathBuf>,
}

/// A copy that can be made.
pub(super) struct Prepared {
    steps: Vec<Step>,
    copied: Copied,
    move_id: i32,
    /// Nobody writes the Codex threads that are brought up to date while these are
    /// held, nor what is copied.
    _writers: Vec<File>,
    _source: Vec<File>,
}

/// Whether the copy of the session `session_id` in `source`, which is `held`, to
/// `target` can be made, for the move `move_id`. Writes nothing.
pub(super) fn prepare(
    kind: AgentType,
    source: &NativeStore,
    target: &NativeStore,
    session_id: &str,
    move_id: i32,
    held: Held,
) -> Result<Prepared, CopyError> {
    if !copies(kind) {
        return Err(CopyError::NoSession);
    }
    let files = session::find(kind, source, session_id).ok_or(CopyError::NoSession)?;
    let records = files.records.ok_or(CopyError::NoSession)?;
    let sides = (Side::of(kind, source)?, Side::of(kind, target)?);
    let (from, to) = &sides;
    let mut plan = Plan {
        from,
        to,
        steps: Vec::new(),
    };
    let mut writers = Vec::new();
    let mut ancestors: Vec<String> = Vec::new();

    for ancestor in &records.ancestors {
        let until = ancestor.until;
        plan.add(&ancestor.path, Rule::Ancestor { until })?;
        if !ancestors.contains(&ancestor.session_id) {
            ancestors.push(ancestor.session_id.clone());
        }
    }
    // What goes along with the session, where the transcripts of its sub-agents are
    // too: those are records.
    let mut beside: Vec<PathBuf> = Vec::new();
    let mut plans: Vec<PathBuf> = Vec::new();
    match kind {
        AgentType::Codex => {
            let there = codex::by_thread(&to.base);
            let started = codex::of_sub_agents(source, session_id, &records.own);
            let mut threads = vec![session_id];
            threads.extend(started.iter().map(|(thread, _)| thread.as_str()));
            threads.sort_unstable();
            threads.dedup();
            for thread in threads {
                if !held.threads.contains(thread) {
                    return Err(CopyError::InUse(thread.to_owned()));
                }
                let Some(rollouts) = there.get(thread) else {
                    continue;
                };
                let lock = codex::lock_writer(&to.base, thread);
                let lock = lock.map_err(CopyError::at(&to.base))?;
                writers.push(lock.ok_or_else(|| CopyError::InUse(thread.to_owned()))?);
                plan.has_no_more(rollouts, &from.base)?;
            }
            // The thread's own come after, so that what it needs is there first.
            for (_, path) in &started {
                plan.add(path, Rule::Record)?;
            }
        }
        AgentType::ClaudeCode => {
            for transcript in &records.own {
                let bucket = transcript.parent().unwrap_or(transcript);
                if claude::is_in_another_bucket(&to.base, bucket, session_id) {
                    return Err(CopyError::Twice(to.base.join("projects")));
                }
                let marker = transcript.with_extension("").join(REWIND_MARKER);
                let there = to.at(&from.place(&marker)?)?;
                if look_at(&there)?.is_some() && !same_bytes(&marker, &there) {
                    return Err(CopyError::Differs(there));
                }
                let found = claude::beside(&from.base, transcript, session_id);
                for path in &found.transcripts {
                    plan.add(path, Rule::Record)?;
                }
                beside.extend(found.of_session);
                plans.extend(found.plans);
            }
        }
        AgentType::Pi => {
            // Under another name, it would be there twice.
            let there = session::find(kind, target, session_id).and_then(|files| files.current);
            if let Some(there) = there {
                if to.place(&there)? != from.place(&records.own[0])? {
                    return Err(CopyError::Twice(there));
                }
            }
        }
        _ => {}
    }
    for path in &records.own {
        plan.add(path, Rule::Record)?;
    }
    for path in &beside {
        plan.add(path, Rule::Beside)?;
    }
    for path in &plans {
        plan.add(path, Rule::Plan)?;
    }

    let current = match &files.current {
        Some(current) => Some(to.at(&from.place(current)?)?),
        None => None,
    };
    let steps = plan.steps;
    Ok(Prepared {
        steps,
        copied: Copied { current, ancestors },
        move_id,
        _writers: writers,
        _source: held.writers,
    })
}

/// The steps of a copy, as they are decided on.
struct Plan<'a> {
    from: &'a Side,
    to: &'a Side,
    steps: Vec<Step>,
}

impl Plan<'_> {
    /// What becomes of the file `path` of the source.
    fn add(&mut self, path: &Path, rule: Rule) -> Result<(), CopyError> {
        let place = self.from.place(path)?;
        let (source, dest) = (self.from.at(&place)?, self.to.at(&place)?);
        let goes_along = matches!(rule, Rule::Beside | Rule::Plan);
        let Some(here) = look_at(&source)? else {
            // What goes along may be gone by now.
            return if goes_along {
                Ok(())
            } else {
                Err(CopyError::NoSession)
            };
        };
        if normalized_real_path(&source) == normalized_real_path(&dest) {
            // A directory both have by a link.
            return Ok(());
        }
        let replaces = match look_at(&dest)? {
            None => None,
            Some(there) => {
                match rule {
                    Rule::Plan => return Ok(()),
                    Rule::Beside if same_bytes(&source, &dest) => return Ok(()),
                    Rule::Beside => {}
                    Rule::Ancestor { until } => {
                        let holds = holds(&source, &dest, until);
                        return if holds.map_err(CopyError::at(&dest))? {
                            Ok(())
                        } else {
                            Err(CopyError::Lacks(dest))
                        };
                    }
                    Rule::Record => {
                        let is_start = there.len() <= here.len()
                            && starts_alike(&source, &dest, there.len())
                                .map_err(CopyError::at(&dest))?;
                        if !is_start {
                            return Err(CopyError::Differs(dest));
                        }
                        if there.len() == here.len() {
                            return Ok(());
                        }
                    }
                }
                Some(there.len())
            }
        };
        self.steps.push(Step {
            source,
            dest,
            rule,
            replaces,
            tmp: None,
        });
        Ok(())
    }

    /// Every one of `there`, a Codex thread's rollouts at the destination, is one of
    /// the source's: any other says that the thread went on there, or is in another
    /// form.
    fn has_no_more(&self, there: &[PathBuf], home: &Path) -> Result<(), CopyError> {
        for path in there {
            if look_at(&home.join(self.to.place(path)?))?.is_none() {
                return Err(CopyError::Differs(path.clone()));
            }
        }
        Ok(())
    }
}

/// Whether the first `length` bytes of both files are the same, and there.
fn starts_alike(one: &Path, other: &Path, length: u64) -> io::Result<bool> {
    let open = |path: &Path| -> io::Result<_> {
        Ok(BufReader::with_capacity(256 * 1024, File::open(path)?).take(length))
    };
    let (mut one, mut other) = (open(one)?, open(other)?);
    let (mut left, mut right) = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    let mut same = 0u64;
    loop {
        let read = fill(&mut one, &mut left)?;
        if read != fill(&mut other, &mut right)? || left[..read] != right[..read] {
            return Ok(false);
        }
        if read == 0 {
            return Ok(same == length);
        }
        same += read as u64;
    }
}

/// Read until `buffer` is full or the file is over; how much that was.
fn fill(from: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match from.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Whether both files are there and the same.
fn same_bytes(one: &Path, other: &Path) -> bool {
    let length = |path: &Path| fs::metadata(path).map(|meta| meta.len());
    match (length(one), length(other)) {
        (Ok(left), Ok(right)) if left == right => {
            starts_alike(one, other, left).unwrap_or(false)
        }
        _ => false,
    }
}

/// Whether the rollout `dest` begins with the records of `source` before the one
/// numbered `until`. Of a compressed one only the whole can be compared.
fn holds(source: &Path, dest: &Path, until: u64) -> io::Result<bool> {
    if source.extension().is_some_and(|ext| ext == "zst") {
        return Ok(same_bytes(source, dest));
    }
    match codex::length_until(source, until)? {
        Some(length) => starts_alike(source, dest, length),
        None => Ok(false),
    }
}

/// The temporary file of `dest` for the move `move_id`.
fn tmp_of(dest: &Path, move_id: i32) -> PathBuf {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    dest.with_file_name(format!("{name}.{move_id}.{TMP_SUFFIX}"))
}

fn remove_quietly(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!(target: "codeg_lib::moves::copy",
                path = %path.display(), %error, "a copy's temporary file is left");
        }
    }
}

impl Prepared {
    /// Write every file next to its destination.
    pub fn write(&mut self) -> Result<(), CopyError> {
        let move_id = self.move_id;
        for step in &mut self.steps {
            let tmp = tmp_of(&step.dest, move_id);
            if let Some(parent) = tmp.parent() {
                fs::create_dir_all(parent).map_err(CopyError::at(parent))?;
            }
            // Of an attempt that was cut off.
            remove_quietly(&tmp);
            step.tmp = Some(tmp.clone());
            match copy_whole(&step.source, &tmp) {
                Ok(()) => {}
                Err(error)
                    if matches!(step.rule, Rule::Beside | Rule::Plan)
                        && error.kind() == io::ErrorKind::NotFound =>
                {
                    step.tmp = None;
                }
                Err(error) => return Err(CopyError::at(&step.source)(error)),
            }
        }
        Ok(())
    }

    /// Put them in place, where things are as [`prepare`] found them.
    pub fn publish(mut self) -> Result<Copied, CopyError> {
        for step in &mut self.steps {
            let Some(tmp) = step.tmp.clone() else {
                continue;
            };
            let placed = match step.replaces {
                Some(length) => match look_at(&step.dest)? {
                    Some(there) if there.len() == length => fs::rename(&tmp, &step.dest),
                    _ => return Err(CopyError::Differs(step.dest.clone())),
                },
                None => rename_no_replace(&tmp, &step.dest),
            };
            match placed {
                Ok(()) => step.tmp = None,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another session that goes on from the same one was copied
                    // meanwhile; what else appeared is the user's.
                    let is_theirs = match step.rule {
                        Rule::Ancestor { until } => holds(&step.source, &step.dest, until)
                            .map_err(CopyError::at(&step.dest))?,
                        Rule::Plan => true,
                        Rule::Record | Rule::Beside => false,
                    };
                    if !is_theirs {
                        return Err(CopyError::Differs(step.dest.clone()));
                    }
                }
                Err(error) => return Err(CopyError::at(&step.dest)(error)),
            }
        }
        Ok(std::mem::take(&mut self.copied))
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        for tmp in self.steps.iter().filter_map(|step| step.tmp.as_deref()) {
            remove_quietly(tmp);
        }
    }
}

/// Copy `source` to `tmp`, which is new, and have it on the disk. On a disk that
/// can, the two share their content. The copy is as old as the source, which Linux
/// doesn't see to: Claude Code takes a file for unchanged when what it kept of it is
/// as long and newer, and wouldn't put it back.
fn copy_whole(source: &Path, tmp: &Path) -> io::Result<()> {
    fs::copy(source, tmp)?;
    let mut open = OpenOptions::new();
    // Windows only flushes a file that is open for writing.
    open.read(true).write(cfg!(windows));
    let copy = open.open(tmp)?;
    copy.set_modified(fs::metadata(source)?.modified()?)?;
    copy.sync_all()
}

/// Remove what the move `move_id`, which was cut off, had written in `store` and
/// not put in place.
pub(super) fn clear(kind: AgentType, store: &NativeStore, move_id: i32) {
    let Some(base) = session::base_of(kind, store) else {
        return;
    };
    let dirs: Vec<PathBuf> = match kind {
        AgentType::ClaudeCode => ["projects", "file-history", "tasks", "plans"]
            .map(|dir| base.join(dir))
            .into(),
        AgentType::Codex => super::store::CODEX_ROLLOUT_DIRS.map(|dir| base.join(dir)).into(),
        _ => vec![base],
    };
    let suffix = format!(".{move_id}.{TMP_SUFFIX}");
    for path in dirs.iter().flat_map(|dir| files_under(dir)) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(&suffix) {
            remove_quietly(&path);
        }
    }
}

/// `from` renamed to `to`, failing with `AlreadyExists` when something is at
/// `to`: atomically where the platform can, else looked at and then renamed,
/// which the caller makes safe by holding the directory's lock.
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(done) = rename_exclusive(from, to) {
        return done;
    }
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(error) => Err(error),
    }
}

/// The platform's rename that replaces nothing; `None` where there is none, or the
/// filesystem doesn't have it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_exclusive(from: &Path, to: &Path) -> Option<io::Result<()>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let name = |path: &Path| CString::new(path.as_os_str().as_bytes());
    let (Ok(from), Ok(to)) = (name(from), name(to)) else {
        return Some(Err(io::Error::from(io::ErrorKind::InvalidInput)));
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

#[cfg(test)]
mod tests;
