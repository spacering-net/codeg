//! Codex shadow homes (DESIGN §5A, §16.6; live checks X8, X10, X12 in
//! §16.9), and what deleting an account does to a home Codeg made for it.
//!
//! A shadow home is an added Codex account that shares its base's history
//! and settings: its own `CODEX_HOME` (`<data_dir>/agent-homes/codex@<slug>`,
//! mode 0700, the same folder the resolver gives an added instance with no
//! home of its own, `resolver::managed_home_dir`), in which the entries the
//! catalog lists as shared ([`ShadowLayout`], `catalog/data/codex.json`) are
//! links to the same entries of the base. Every other entry is the shadow's
//! own, unknown ones included: sharing by mistake can attach to another
//! login's daemon or keyring. The databases are not linked: the launch points
//! `CODEX_SQLITE_HOME` at the base (the resolver's).
//!
//! **Link maintenance is deterministic** and runs before every launch
//! ([`ensure_layout`]; the resolver's caller or the driver runs it, nothing
//! here launches). Codeg never merges files: external Codex processes and
//! editors don't take Codeg's lock, so a merge could bring back deleted
//! settings, duplicate history or reverse a title.
//!
//! - A missing link is made; a link of a shared entry that leads elsewhere
//!   is pointed back at the base.
//! - A real file or directory where a shared entry belongs (an editor's
//!   atomic save replaces a link with a file) is a **conflict**: left as it
//!   is and reported, so the instance is `broken` until the user runs
//!   [`repair`], which renames it to `<name>.codeg-conflict-<time>` (kept,
//!   never deleted) and makes the link.
//! - Live locks (`thread-writer-locks`, `mcp-oauth-locks`, `*.lock`) are
//!   never replaced or moved: anything in the way of one is a conflict that
//!   [`repair`] leaves too.
//! - A private entry that became a link is unlinked, except a lock
//!   (`auth.lock`, `auth.json.lock`, any `*.lock`): a lock is never
//!   unlinked, link or not, and one that is a link is a conflict.
//!   `auth.json` must be a regular file of the shadow's own (on Unix, no
//!   other hard link to it). A shadow that is its own base is refused.
//! - Every unlink and repoint re-reads the entry first: one that became a
//!   real file since it was planned (an atomic save) is a conflict, left as
//!   it is.
//!
//! **Windows:** links are symlinks only, with no junction, hardlink or copy
//! fallback (it would break the guarantee that trust and settings are
//! shared, §16.6). This build makes no directory link there, so
//! [`supports_shadow_homes`] is false and only "Separate folder" is offered;
//! it is false too for a base on another volume or a network share.
//!
//! Which homes are the base of a live shadow group comes from the accounts in
//! the database (`agents::history_group`), never from the files.
//!
//! **Deleting an account** never walks a home ([`managed_home`],
//! [`remove_login`], [`trash_home`]): only a home Codeg made, a real
//! directory under `<data_dir>/agent-homes`, is touched at all; its sign-in
//! files at the top go, and the whole folder is renamed into the trash in one
//! step once nothing references it. A home the user named is never touched.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::agents::catalog::{self, ShadowLayout};
use crate::agents::history_group::{normalized_real_path, store_identity};
use crate::agents::resolver::AGENT_HOMES_DIR;
use crate::models::agent::AgentType;

/// Put between a conflicting entry's name and the time it was moved aside.
pub const CONFLICT_MARK: &str = ".codeg-conflict-";
/// Where deleted homes go, under `<data_dir>/agent-homes`.
pub const TRASH_DIR: &str = ".trash";
pub const AUTH_FILE: &str = "auth.json";

const PROBE_PREFIX: &str = ".codeg-link-probe-";

/// The Codex record's shadow layout.
pub fn codex_layout() -> Option<&'static ShadowLayout> {
    catalog::record(AgentType::Codex)?.shadow_layout.as_ref()
}

#[derive(Debug, thiserror::Error)]
pub enum ShadowError {
    #[error("the shadow home {shadow} is the Codex home it shares with")]
    ShadowIsBase { shadow: PathBuf },
    #[error("the shadow home {path} is a link or not a directory; it is left as it is")]
    ShadowNotDir { path: PathBuf },
    #[error("the Codex home {base} a shadow home shares with does not exist")]
    BaseMissing { base: PathBuf },
    #[error("{dir} is not a directory Codeg made for an account")]
    NotManaged { dir: PathBuf },
    #[error("{path} is already there")]
    Exists { path: PathBuf },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> ShadowError + '_ {
    move |source| ShadowError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Why an entry is a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictReason {
    /// A real file or directory where a link to the base belongs, or in the
    /// way of one.
    Unexpected,
    /// A live lock, or something in a lock's place: never touched.
    Lock,
    /// `auth.json` is there but not a regular file.
    AuthNotFile,
    /// `auth.json` has another hard link: it is some other home's login too.
    AuthShared,
}

/// An entry the layout leaves as it is, which makes the instance `broken`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: PathBuf,
    pub reason: ConflictReason,
}

/// One change [`ensure_layout`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutAction {
    /// A private directory a shared entry lives in.
    MadeDir { dir: PathBuf },
    Linked { link: PathBuf, target: PathBuf },
    /// A shared link that led elsewhere, pointed back at the base.
    Repointed { link: PathBuf, target: PathBuf },
    /// A private entry that became a link, or a link to a matched shared
    /// file (`AGENTS*.md`) the base no longer has.
    Unlinked { link: PathBuf },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutReport {
    pub actions: Vec<LayoutAction>,
    pub conflicts: Vec<Conflict>,
}

/// A conflicting entry [`repair`] renamed, for the notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedAside {
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
}

/// One shared entry, its name resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SharedEntry {
    rel: String,
    kind: EntryKind,
    lock: bool,
    /// Matched by a pattern (`AGENTS*.md`): there only while a side has it.
    glob: bool,
}

/// What is at a path, links not followed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Missing,
    /// A symlink, with what it says it leads to.
    Link(PathBuf),
    Real { dir: bool, file: bool },
}

/// Whether the regular file at `path` has other hard links (Unix).
#[cfg(unix)]
fn hard_linked(path: &Path) -> Result<bool, ShadowError> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).map_err(io_at(path))?;
    Ok(meta.is_file() && meta.nlink() > 1)
}

#[cfg(not(unix))]
fn hard_linked(_path: &Path) -> Result<bool, ShadowError> {
    Ok(false)
}

fn state_of(path: &Path) -> Result<State, ShadowError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(State::Missing),
        Err(error) => return Err(io_at(path)(error)),
    };
    if meta.file_type().is_symlink() {
        let raw = fs::read_link(path).map_err(io_at(path))?;
        return Ok(State::Link(raw));
    }
    Ok(State::Real {
        dir: meta.is_dir(),
        file: meta.is_file(),
    })
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `path` relative to `root`, `/`-separated.
fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|rel| {
            rel.components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

/// `rel` (`/`-separated) under `root`.
fn rel_path(root: &Path, rel: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for part in rel.split('/').filter(|part| !part.is_empty()) {
        out.push(part);
    }
    out
}

/// `*` matches any run of characters; everything else itself.
fn glob_match(pattern: &str, name: &str) -> bool {
    let Some((head, tail)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(rest) = name.strip_prefix(head) else {
        return false;
    };
    if !tail.contains('*') {
        return rest.ends_with(tail);
    }
    (0..=rest.len())
        .filter(|at| rest.is_char_boundary(*at))
        .any(|at| glob_match(tail, &rest[at..]))
}

/// Whether the entry `rel` of a shadow home (relative, `/`-separated) is a
/// link to its base under `layout`; everything else is the shadow's own.
pub fn is_shared(layout: &ShadowLayout, rel: &str) -> bool {
    layout.shared_dirs.iter().any(|dir| dir == rel)
        || layout.shared_files.iter().any(|file| {
            if !file.contains('*') {
                return file == rel;
            }
            let (pattern_parent, pattern) = split_parent(file);
            let (parent, name) = split_parent(rel);
            pattern_parent == parent && glob_match(pattern, name)
        })
}

fn split_parent(rel: &str) -> (Option<&str>, &str) {
    match rel.rsplit_once('/') {
        Some((parent, name)) => (Some(parent), name),
        None => (None, rel),
    }
}

/// The names in `dir`; none when it doesn't exist. A name that isn't UTF-8
/// is no shared entry's, so it is left out.
fn list_names(dir: &Path) -> Result<Vec<String>, ShadowError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_at(dir)(error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io_at(dir))?;
        if let Ok(name) = entry.file_name().into_string() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// The shared entries of this shadow and base: the layout's, its patterns
/// matched against the names on both sides.
fn shared_entries(
    layout: &ShadowLayout,
    shadow: &Path,
    base: &Path,
) -> Result<Vec<SharedEntry>, ShadowError> {
    let mut out: Vec<SharedEntry> = layout
        .shared_dirs
        .iter()
        .map(|rel| SharedEntry {
            rel: rel.clone(),
            kind: EntryKind::Dir,
            lock: layout.is_lock(rel),
            glob: false,
        })
        .collect();
    for file in &layout.shared_files {
        if !file.contains('*') {
            out.push(SharedEntry {
                rel: file.clone(),
                kind: EntryKind::File,
                lock: layout.is_lock(file),
                glob: false,
            });
            continue;
        }
        let (parent, pattern) = split_parent(file);
        let mut names = BTreeSet::new();
        for root in [base, shadow] {
            let dir = parent.map_or_else(|| root.to_path_buf(), |parent| rel_path(root, parent));
            names.extend(
                list_names(&dir)?
                    .into_iter()
                    .filter(|name| glob_match(pattern, name)),
            );
        }
        for name in names {
            let rel = match parent {
                Some(parent) => format!("{parent}/{name}"),
                None => name,
            };
            out.push(SharedEntry {
                lock: layout.is_lock(&rel),
                rel,
                kind: EntryKind::File,
                glob: true,
            });
        }
    }
    Ok(out)
}

/// Whether the link at `link`, saying `raw`, leads to `target`.
fn points_to(link: &Path, raw: &Path, target: &Path) -> bool {
    let raw = if raw.is_relative() {
        link.parent().map_or_else(|| raw.to_path_buf(), |dir| dir.join(raw))
    } else {
        raw.to_path_buf()
    };
    raw == target || normalized_real_path(&raw) == normalized_real_path(target)
}

#[derive(Debug, Default)]
struct Plan {
    steps: Vec<LayoutAction>,
    conflicts: Vec<Conflict>,
}

impl Plan {
    fn conflict(&mut self, path: PathBuf, reason: ConflictReason) {
        if !self.conflicts.iter().any(|known| known.path == path) {
            self.conflicts.push(Conflict { path, reason });
        }
    }

    fn step(&mut self, step: LayoutAction) {
        if !self.steps.contains(&step) {
            self.steps.push(step);
        }
    }
}

/// What [`ensure_layout`] would do to an existing shadow, read-only:
/// private links first, then each shared entry.
fn plan(shadow: &Path, base: &Path, layout: &ShadowLayout) -> Result<Plan, ShadowError> {
    let mut plan = Plan::default();
    for name in list_names(shadow)? {
        if is_shared(layout, &name) {
            continue;
        }
        let path = shadow.join(&name);
        match state_of(&path)? {
            // A lock is never unlinked: whoever holds it decides.
            State::Link(_) if layout.is_lock(&name) => plan.conflict(path, ConflictReason::Lock),
            State::Link(_) => plan.step(LayoutAction::Unlinked { link: path }),
            State::Real { file: false, .. } if name == AUTH_FILE => {
                plan.conflict(path, ConflictReason::AuthNotFile);
            }
            State::Real { file: true, .. } if name == AUTH_FILE && hard_linked(&path)? => {
                plan.conflict(path, ConflictReason::AuthShared);
            }
            State::Real { .. } | State::Missing => {}
        }
    }
    for entry in shared_entries(layout, shadow, base)? {
        let link = rel_path(shadow, &entry.rel);
        let target = rel_path(base, &entry.rel);
        // An entry under a private directory: that directory is the
        // shadow's own, real.
        if let (Some(parent), _) = split_parent(&entry.rel) {
            let dir = rel_path(shadow, parent);
            match state_of(&dir)? {
                State::Real { dir: true, .. } => {}
                State::Real { .. } => {
                    plan.conflict(dir, ConflictReason::Unexpected);
                    continue;
                }
                State::Missing | State::Link(_) => {
                    plan.step(LayoutAction::MadeDir { dir });
                    plan.step(LayoutAction::Linked { link, target });
                    continue;
                }
            }
        }
        match state_of(&link)? {
            State::Missing => plan.step(LayoutAction::Linked { link, target }),
            State::Link(raw) if points_to(&link, &raw, &target) => {
                if entry.glob && !exists(&target) {
                    plan.step(LayoutAction::Unlinked { link });
                }
            }
            State::Link(_) if entry.lock => plan.conflict(link, ConflictReason::Lock),
            State::Link(_) => plan.step(LayoutAction::Repointed { link, target }),
            State::Real { .. } if entry.lock => plan.conflict(link, ConflictReason::Lock),
            State::Real { .. } => plan.conflict(link, ConflictReason::Unexpected),
        }
    }
    Ok(plan)
}

/// The shadow itself is missing (it gets made) or a real directory, never a
/// link (wherever it leads) or anything else: checked before anything is
/// made, changed or moved in it. Links inside it are its layout's own. The
/// base exists, and the shadow isn't it.
fn check_pair(shadow: &Path, base: &Path) -> Result<(), ShadowError> {
    match state_of(shadow)? {
        State::Missing | State::Real { dir: true, .. } => {}
        State::Link(_) | State::Real { .. } => {
            return Err(ShadowError::ShadowNotDir {
                path: shadow.to_path_buf(),
            });
        }
    }
    if !base.is_dir() {
        return Err(ShadowError::BaseMissing {
            base: base.to_path_buf(),
        });
    }
    if store_identity(shadow) == store_identity(base) {
        return Err(ShadowError::ShadowIsBase {
            shadow: shadow.to_path_buf(),
        });
    }
    Ok(())
}

/// Lay out `shadow` over `base`: make the shadow (mode 0700 on Unix) if it
/// isn't there, then make, repoint and remove links as the module docs say.
/// A shadow path that is a link or not a directory is refused first
/// ([`ShadowError::ShadowNotDir`]), as by [`conflicts`] and [`repair`].
/// Run before every launch of the shadow. Conflicts are left as they are and
/// reported; the launch should not go ahead while there are any (readiness
/// reads them as `broken`, fix "Repair shared folder").
pub fn ensure_layout(
    shadow: &Path,
    base: &Path,
    layout: &ShadowLayout,
) -> Result<LayoutReport, ShadowError> {
    check_pair(shadow, base)?;
    fs::create_dir_all(shadow).map_err(io_at(shadow))?;
    make_private(shadow).map_err(io_at(shadow))?;
    let Plan { steps, conflicts } = plan(shadow, base, layout)?;
    let dirs: BTreeSet<PathBuf> = layout
        .shared_dirs
        .iter()
        .map(|rel| rel_path(shadow, rel))
        .collect();
    let mut report = LayoutReport {
        actions: Vec::new(),
        conflicts,
    };
    for step in steps {
        match apply(&step, shadow, layout, &dirs)? {
            Applied::Done => report.actions.push(step),
            Applied::Skipped => {}
            Applied::Conflict(path) => {
                if !report.conflicts.iter().any(|known| known.path == path) {
                    report.conflicts.push(Conflict {
                        path,
                        reason: ConflictReason::Unexpected,
                    });
                }
            }
        }
    }
    Ok(report)
}

/// How one planned step went.
#[derive(Debug, PartialEq, Eq)]
enum Applied {
    Done,
    /// Nothing was left to do (the link went meanwhile).
    Skipped,
    /// A real entry is where the link was planned: left as it is.
    Conflict(PathBuf),
}

/// One step, the entry re-read first: what was a link when planned may be a
/// real file now (an editor's atomic save), and is then never removed.
fn apply(
    step: &LayoutAction,
    shadow: &Path,
    layout: &ShadowLayout,
    shared_dirs: &BTreeSet<PathBuf>,
) -> Result<Applied, ShadowError> {
    match step {
        LayoutAction::MadeDir { dir } => {
            fs::create_dir_all(dir).map_err(io_at(dir))?;
            Ok(Applied::Done)
        }
        LayoutAction::Unlinked { link } => match state_of(link)? {
            State::Link(_) => {
                remove_link(link).map_err(io_at(link))?;
                Ok(Applied::Done)
            }
            State::Missing => Ok(Applied::Skipped),
            // A private entry that is real again is as it should be; a
            // shared one (a pattern's file only the shadow has) is a
            // conflict.
            State::Real { .. } if is_shared(layout, &rel_of(shadow, link)) => {
                Ok(Applied::Conflict(link.clone()))
            }
            State::Real { .. } => Ok(Applied::Skipped),
        },
        LayoutAction::Linked { link, target } | LayoutAction::Repointed { link, target } => {
            match state_of(link)? {
                State::Missing => {}
                State::Link(raw) if points_to(link, &raw, target) => return Ok(Applied::Skipped),
                State::Link(_) if matches!(step, LayoutAction::Repointed { .. }) => {
                    remove_link(link).map_err(io_at(link))?;
                }
                State::Link(_) | State::Real { .. } => return Ok(Applied::Conflict(link.clone())),
            }
            let dir = shared_dirs.contains(link);
            if dir {
                // The base's own directory, as Codex would make it.
                fs::create_dir_all(target).map_err(io_at(target))?;
            }
            if let Some(parent) = link.parent() {
                fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
            let made = if dir {
                create_dir_link(target, link)
            } else {
                create_file_link(target, link)
            };
            match made {
                Ok(()) => Ok(Applied::Done),
                // Something got there first.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    Ok(Applied::Conflict(link.clone()))
                }
                Err(error) => Err(io_at(link)(error)),
            }
        }
    }
}

/// The conflicts of `shadow` over `base`, read-only and cheap: what
/// readiness maps to `broken`. None for a shadow not laid out yet.
pub fn conflicts(
    shadow: &Path,
    base: &Path,
    layout: &ShadowLayout,
) -> Result<Vec<Conflict>, ShadowError> {
    check_pair(shadow, base)?;
    if !shadow.is_dir() {
        return Ok(Vec::new());
    }
    Ok(plan(shadow, base, layout)?.conflicts)
}

/// "Repair shared folder": rename each conflicting entry to
/// `<name>.codeg-conflict-<time>` beside it (kept, never deleted), then lay
/// the shadow out again. Live locks stay conflicts: nothing here touches
/// them, so the instance stays `broken` until the Codex holding one is
/// stopped and the entry cleared. Returns what was moved aside, for the
/// notice.
pub fn repair(
    shadow: &Path,
    base: &Path,
    layout: &ShadowLayout,
) -> Result<Vec<MovedAside>, ShadowError> {
    let mut moved = Vec::new();
    for conflict in conflicts(shadow, base, layout)? {
        if conflict.reason == ConflictReason::Lock {
            continue;
        }
        let to = aside_path(&conflict.path, CONFLICT_MARK);
        fs::rename(&conflict.path, &to).map_err(io_at(&conflict.path))?;
        moved.push(MovedAside {
            from: conflict.path,
            to,
        });
    }
    ensure_layout(shadow, base, layout)?;
    Ok(moved)
}

/// `<path><mark><time>` beside `path`, made unique.
pub(super) fn aside_path(path: &Path, mark: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let first = path.with_file_name(format!("{name}{mark}{stamp}"));
    if !exists(&first) {
        return first;
    }
    (2u32..)
        .map(|n| path.with_file_name(format!("{name}{mark}{stamp}-{n}")))
        .find(|candidate| !exists(candidate))
        .unwrap_or(first)
}

// ─── Deleting an account ───────────────────────────────────────────────

/// Where deleted homes go: `<data_dir>/agent-homes/.trash`.
pub fn trash_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(AGENT_HOMES_DIR).join(TRASH_DIR)
}

/// Whether `dir` is a home Codeg made for an account: a direct child of
/// `<data_dir>/agent-homes` (not the trash or a probe) that is a real
/// directory, not a link. Anything else is never touched when an account is
/// deleted.
pub fn managed_home(dir: &Path, data_dir: &Path) -> bool {
    let homes = data_dir.join(AGENT_HOMES_DIR);
    let name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
    if dir.parent() != Some(homes.as_path()) || name.is_empty() || name.starts_with('.') {
        return false;
    }
    fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir())
}

/// Remove a deleted account's sign-in from its home: each of `files` (paths
/// below `home` with `/`, the catalog's `login_files` and `secret_files`) that
/// is a regular file. A link, a directory and whatever is behind a link are
/// left as they are: nothing is followed or walked. Returns what was removed.
/// The caller checks [`managed_home`] first.
pub fn remove_login<'a>(
    home: &Path,
    files: impl IntoIterator<Item = &'a String>,
) -> Result<Vec<PathBuf>, ShadowError> {
    let mut removed = Vec::new();
    for file in files {
        let Some(path) = below(home, file)? else {
            continue;
        };
        if matches!(state_of(&path)?, State::Real { file: true, .. }) {
            fs::remove_file(&path).map_err(io_at(&path))?;
            removed.push(path);
        }
    }
    Ok(removed)
}

/// Where `file`, a path with `/`, is below `home`; `None` when it would lead
/// out of it or through a link.
fn below(home: &Path, file: &str) -> Result<Option<PathBuf>, ShadowError> {
    let mut path = home.to_path_buf();
    let mut parts = file.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..") || part.contains('\\') {
            return Ok(None);
        }
        path.push(part);
        if parts.peek().is_some() && !matches!(state_of(&path)?, State::Real { dir: true, .. }) {
            return Ok(None);
        }
    }
    Ok(Some(path))
}

/// Move a home Codeg made into the trash in one rename, nothing in it read
/// or changed: `<data_dir>/agent-homes/.trash/<name>-<time>`. Only once
/// nothing references it, which is the caller's to know. Returns where it
/// went. Anything but a [`managed_home`] is refused.
pub fn trash_home(dir: &Path, data_dir: &Path) -> Result<PathBuf, ShadowError> {
    if !managed_home(dir, data_dir) {
        return Err(ShadowError::NotManaged {
            dir: dir.to_path_buf(),
        });
    }
    let trash = trash_dir(data_dir);
    fs::create_dir_all(&trash).map_err(io_at(&trash))?;
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let to = aside_path(&trash.join(name), "-");
    if exists(&to) {
        return Err(ShadowError::Exists { path: to });
    }
    fs::rename(dir, &to).map_err(io_at(dir))?;
    Ok(to)
}

// ─── Platform ──────────────────────────────────────────────────────────

/// Whether shadow homes over `base` can be offered (Windows rules in the
/// module docs): links can be made under the data dir (probed once per
/// process: a directory link and a file link in a scratch folder under
/// `<data_dir>/agent-homes`, removed afterwards) and, on Windows, `base` is
/// on the data dir's volume and not on a network share (best-effort: both
/// paths' drive letters after resolving them, and the drive type of that
/// letter; a UNC path is a share). When false, "add account" offers only
/// "Separate folder" for Codex.
pub fn supports_shadow_homes(base: &Path, data_dir: &Path) -> bool {
    same_local_volume(base, data_dir) && links_work(data_dir)
}

fn links_work(data_dir: &Path) -> bool {
    static PROBED: OnceLock<bool> = OnceLock::new();
    *PROBED.get_or_init(|| probe_links(data_dir))
}

fn probe_links(data_dir: &Path) -> bool {
    let dir = data_dir.join(AGENT_HOMES_DIR).join(format!(
        "{PROBE_PREFIX}{}",
        uuid::Uuid::new_v4().simple()
    ));
    let probe = || -> io::Result<()> {
        let target_dir = dir.join("dir");
        let target_file = dir.join("file");
        fs::create_dir_all(&target_dir)?;
        fs::write(&target_file, b"")?;
        create_dir_link(&target_dir, &dir.join("dir-link"))?;
        create_file_link(&target_file, &dir.join("file-link"))?;
        fs::read_link(dir.join("dir-link"))?;
        fs::read_link(dir.join("file-link"))?;
        Ok(())
    };
    let works = probe();
    if let Err(error) = &works {
        tracing::info!(target: "codeg_lib::agents::shadow_home",
            dir = %dir.display(),
            %error,
            "shadow homes: links can't be made under the data dir; not offered"
        );
    }
    let _ = fs::remove_dir_all(&dir);
    works.is_ok()
}

#[cfg(windows)]
fn same_local_volume(base: &Path, data_dir: &Path) -> bool {
    use std::path::{Component, Prefix};
    let drive = |path: &Path| -> Option<u8> {
        let real = fs::canonicalize(path).ok()?;
        match real.components().next()? {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => {
                    Some(letter.to_ascii_uppercase())
                }
                // UNC: a network share.
                _ => None,
            },
            _ => None,
        }
    };
    match (drive(base), drive(data_dir)) {
        (Some(a), Some(b)) => a == b && !is_remote_drive(a),
        _ => false,
    }
}

#[cfg(windows)]
fn is_remote_drive(letter: u8) -> bool {
    // `DRIVE_REMOTE` (WinBase.h); its windows-sys module isn't enabled.
    const DRIVE_REMOTE: u32 = 4;
    let root: Vec<u16> = format!("{}:\\", letter as char)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
    let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
    kind == DRIVE_REMOTE
}

/// Links work across volumes and on network filesystems alike off Windows.
#[cfg(not(windows))]
fn same_local_volume(_base: &Path, _data_dir: &Path) -> bool {
    true
}

#[cfg(unix)]
fn create_dir_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(unix)]
fn create_file_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// No directory link is made on Windows (§16.6: symlinks only, no junction
/// fallback, and this build makes no directory symlink there), so the probe
/// fails and shadow homes aren't offered on Windows.
#[cfg(windows)]
fn create_dir_link(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "directory links are not made on Windows",
    ))
}

#[cfg(windows)]
fn create_file_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(any(unix, windows)))]
fn create_dir_link(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no links here"))
}

#[cfg(not(any(unix, windows)))]
fn create_file_link(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no links here"))
}

/// Remove the link at `path` itself, never what it leads to. On Windows a
/// directory symlink is removed as a directory.
pub(super) fn remove_link(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

#[cfg(unix)]
pub(super) fn make_private(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(super) fn make_private(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
