//! Codeg's copies on disk: one folder per version, the active pointer, the
//! start record that drives rollback, and garbage collection.
//!
//! Write order: whatever can fail (reading and checking `state.json` and
//! `active.json`, writing `state.json`) happens before the pointer is
//! switched; replacing `active.json` (a temporary file renamed over it) is
//! always the last step. A crash or an error in between leaves the old
//! pointer in force, at worst with a state record that no longer applies,
//! which the readers check against the pointer
//! ([`RuntimeStore::last_rollback`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::cli::Cli;
use super::error::{io, StoreError};
use super::install::{hash_file, HeldBackReason};
use crate::agents::catalog::Version;

/// The folder under Codeg's data folder.
const RUNTIMES_DIR: &str = "agent-runtimes";
/// Written into a version folder before it is renamed into place: a version
/// folder without one is not installed.
pub(crate) const RECEIPT_FILE: &str = ".install-complete.json";
const ACTIVE_FILE: &str = "active.json";
const STATE_FILE: &str = "state.json";
const INSTALL_LOG_FILE: &str = "last-install.log";
const STAGING_PREFIX: &str = ".staging-";
const RETIRED_PREFIX: &str = ".retired-";
/// A version folder moved aside while its replacement is renamed in:
/// `.aside-<version>-<id>`. Deleted once the replacement is in place, put
/// back if it never got there.
const ASIDE_PREFIX: &str = ".aside-";
/// A staging folder this old belongs to an install that died.
const STALE_STAGING: Duration = Duration::from_secs(24 * 60 * 60);
/// How long GC keeps a version that is no longer active. The desktop app and
/// `codeg-server` may share a data folder and don't see each other's
/// sessions; a process of the other mode keeps running on such a version at
/// most until it restarts, and a week covers that.
const KEEP_INACTIVE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The waits, in milliseconds, for another program that holds on to a new
/// copy ([`held_open`]), twelve seconds in all: a scanner may take that long
/// over a package's files, and giving up throws the download away.
const COMMIT_WAITS: [u64; 10] = [100, 200, 400, 800, 1500, 1500, 1500, 2000, 2000, 2000];
/// How often and how far apart a staging folder is tried to be deleted.
const DISCARD_TRIES: u32 = 10;
const DISCARD_WAIT: Duration = Duration::from_millis(100);
/// Releases whose first-seen time is remembered.
const FIRST_SEEN_LIMIT: usize = 16;
/// Failed versions remembered.
const FAILED_LIMIT: usize = 32;

/// What an installed version folder holds, written last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub version: String,
    /// The executable, relative to the version folder, `/`-separated.
    pub entry: String,
    /// The sha256 of what was downloaded or adopted.
    pub sha256: String,
    /// The sha256 of the executable as installed, checked before an
    /// installed copy is used again.
    pub entry_sha256: String,
    /// The URL it was downloaded from, or the file it was adopted from.
    pub source: String,
    /// The build's platform key (`darwin-arm64`, `linux-x64-musl`, …).
    pub platform: String,
    #[serde(default)]
    pub signature: SignatureState,
    pub installed_at: DateTime<Utc>,
}

/// Whether the release manifest's signature was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureState {
    /// The manifest the checksum came from carries a valid signature by the
    /// catalog's key.
    Verified,
    /// Only the checksum was checked: no signature is published for this
    /// CLI, or no verifier was given.
    #[default]
    Unchecked,
}

/// `active.json`: the version new launches use, and the one a failed first
/// start rolls back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePointer {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedStart {
    pub version: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollBack {
    pub from: String,
    pub to: String,
    pub at: DateTime<Utc>,
}

/// `state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoreState {
    /// Versions that started at least once.
    #[serde(default)]
    started: Vec<String>,
    /// Versions whose first start failed: never auto-upgraded to again.
    #[serde(default)]
    failed: Vec<FailedStart>,
    /// The last rollback, until another version is activated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rolled_back: Option<RollBack>,
    /// When Codeg first saw a release offered, for the 24 h wait where the
    /// vendor gives no release time.
    #[serde(default)]
    first_seen: BTreeMap<String, DateTime<Utc>>,
    /// When a version stopped being active, or GC first found it installed
    /// without being active.
    #[serde(default)]
    inactive_since: BTreeMap<String, DateTime<Utc>>,
    /// The version the user last asked for by its number: auto-upgrade leaves
    /// it while it is the active one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked_for: Option<String>,
}

impl StoreState {
    /// The pointer is about to move from `from` to `to`.
    fn switch_active(&mut self, from: Option<&str>, to: &str, at: DateTime<Utc>) {
        if let Some(from) = from {
            self.inactive_since.insert(from.to_owned(), at);
        }
        self.inactive_since.remove(to);
    }

    fn push_failed(&mut self, version: &str, at: DateTime<Utc>) {
        self.failed.retain(|failed| failed.version != version);
        self.failed.push(FailedStart {
            version: version.to_owned(),
            at,
        });
        if self.failed.len() > FAILED_LIMIT {
            let excess = self.failed.len() - FAILED_LIMIT;
            self.failed.drain(..excess);
        }
    }
}

/// What [`RuntimeStore::report_start_failure`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartFailure {
    /// The version had never started: the pointer is back on `to`. Running
    /// sessions are untouched; the next launch uses `to`.
    RolledBack { from: String, to: String },
    /// It had never started and there is no earlier version to go back to.
    NoFallback,
    /// It started before: this failure isn't the install's; nothing changed.
    NotFirstStart,
    /// It isn't the active version: nothing changed.
    NotActive,
}

/// What [`RuntimeStore::gc`] did, versions in ascending order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    pub removed: Vec<String>,
    /// Kept: active, the rollback target, in use, not inactive for long
    /// enough, or couldn't be removed (Windows keeps a running program's
    /// folder).
    pub kept: Vec<String>,
}

/// When [`RuntimeStore::commit`] switches the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Activation {
    Always,
    /// Only when no version is active yet (adoption).
    IfNoneActive,
    /// The same for a download taken over without anybody asking: only while
    /// Codeg's copies weren't removed since [`RuntimeStore::removals`] was
    /// this; otherwise nothing is committed ([`StoreError::Superseded`]).
    TakeOver { removals: u64 },
    /// An automatic upgrade decided while `from` was active: only while it
    /// still is and the version hasn't failed since; otherwise nothing is
    /// committed ([`StoreError::Superseded`]).
    Upgrade { from: String },
}

impl Activation {
    /// Whether a version that is active already stays the active one.
    fn yields(&self) -> bool {
        matches!(self, Self::IfNoneActive | Self::TakeOver { .. })
    }
}

/// What [`RuntimeStore::commit`] left in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Committed {
    /// The receipt of the copy in place: this install's, or that of a copy
    /// a concurrent install committed first.
    pub receipt: Receipt,
    /// A verified copy was there already; the staged one was discarded.
    pub already_present: bool,
}

/// Codeg's managed copies under one root. One per process: its lock
/// serializes the pointer, state and version-folder changes, and guards
/// the versions running sessions use ([`RuntimeStore::set_in_use`]), so a
/// registration lands either before a commit or GC checks it or after the
/// folder change is done.
#[derive(Debug)]
pub struct RuntimeStore {
    root: PathBuf,
    lock: Mutex<InUse>,
    /// Programs that couldn't be taken over, not tried again by every
    /// detection until Codeg restarts.
    passed_over: Mutex<Vec<PathBuf>>,
    /// How often the copies of a CLI were removed since Codeg started.
    removals: Mutex<BTreeMap<Cli, u64>>,
}

/// The versions running sessions use, by CLI.
type InUse = Vec<(Cli, String)>;

/// Why an installed executable can't be used.
#[derive(Debug)]
pub(crate) enum Unusable {
    /// Definitely not usable: missing, a link where none may be, leading
    /// out of its folder, not a regular file, not executable.
    Damaged(String),
    /// It couldn't be checked (permissions, a failing disk): not evidence
    /// that it's damaged.
    Unreadable(StoreError),
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::Damaged(reason) => f.write_str(reason),
            Unusable::Unreadable(err) => write!(f, "{err}"),
        }
    }
}

/// An installed version's folder, checked against its receipt.
#[derive(Debug)]
pub(crate) enum CopyCheck {
    /// No receipt: not installed (the folder may still be there).
    Missing,
    /// The executable matches the receipt.
    Intact(Receipt),
    /// The receipt or the executable is definitely wrong: why.
    Damaged(String),
}

/// A copy [`RuntimeStore::installed_copy`] found and the caller hashed
/// outside the lock: the receipt it matched and the executable's
/// [`FileIdentity`] when it was hashed.
#[derive(Debug, Clone)]
pub(crate) struct CheckedCopy {
    pub receipt: Receipt,
    pub program: PathBuf,
    pub identity: FileIdentity,
}

/// What tells a file is unchanged without hashing it again: its size,
/// modification time and permission bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    len: u64,
    modified: Option<SystemTime>,
    mode: u32,
}

impl FileIdentity {
    fn is_executable(&self) -> bool {
        cfg!(not(unix)) || self.mode & 0o111 != 0
    }
}

impl RuntimeStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            lock: Mutex::new(Vec::new()),
            passed_over: Mutex::new(Vec::new()),
            removals: Mutex::new(BTreeMap::new()),
        }
    }

    /// `program` couldn't be made one of Codeg's copies.
    pub(crate) fn pass_over(&self, program: PathBuf) {
        self.passed_over().push(program);
    }

    pub(crate) fn is_passed_over(&self, program: &Path) -> bool {
        self.passed_over().iter().any(|path| path == program)
    }

    fn passed_over(&self) -> MutexGuard<'_, Vec<PathBuf>> {
        self.passed_over
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// How often Codeg's copies of `cli` were removed. A takeover reads it
    /// before it looks for what it takes over
    /// ([`RuntimeStore::adopt_opencode`]).
    pub fn removals(&self, cli: Cli) -> u64 {
        self.removed().get(&cli).copied().unwrap_or_default()
    }

    fn removed(&self) -> MutexGuard<'_, BTreeMap<Cli, u64>> {
        self.removals.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The versions of `cli` running sessions started from, replacing the
    /// last call's. The caller keeps it current (on session start and end).
    /// GC keeps them, and no copy of one is replaced while it is in use
    /// ([`StoreError::InUse`]). Waits for a commit or GC in progress.
    pub fn set_in_use(&self, cli: Cli, versions: &[String]) {
        let mut in_use = self.guard();
        in_use.retain(|(used_by, _)| *used_by != cli);
        in_use.extend(versions.iter().map(|version| (cli, version.clone())));
    }

    /// Whether a running session uses `version` ([`RuntimeStore::set_in_use`]).
    pub fn is_in_use(&self, cli: Cli, version: &str) -> bool {
        registered(&self.guard(), cli, version)
    }

    /// `agent-runtimes/` beside the ACP binary cache in Codeg's data folder
    /// (`$CODEG_HOME`, `$CODEG_DATA_DIR` or the platform's).
    pub fn default_root() -> Result<PathBuf, StoreError> {
        let cache = crate::acp::binary_cache::cache_dir()
            .map_err(|err| StoreError::Other(err.to_string()))?;
        let data = cache.parent().ok_or_else(|| {
            StoreError::Other(format!("{} has no parent folder", cache.display()))
        })?;
        Ok(data.join(RUNTIMES_DIR))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `agent-runtimes/<cli>`.
    pub fn cli_dir(&self, cli: Cli) -> PathBuf {
        self.root.join(cli.name())
    }

    /// `agent-runtimes/<cli>/<version>`; `None` unless `version` is a strict
    /// version (it becomes a folder name).
    pub fn version_dir(&self, cli: Cli, version: &str) -> Option<PathBuf> {
        Version::parse(version)?;
        Some(self.cli_dir(cli).join(version))
    }

    /// The receipt of an installed version; `None` also when it can't be
    /// read ([`RuntimeStore::installed_copy`] tells them apart).
    pub fn receipt(&self, cli: Cli, version: &str) -> Option<Receipt> {
        self.read_receipt(cli, version).ok().flatten()
    }

    /// `Ok(None)` when there is no receipt; a receipt that isn't valid JSON
    /// or names another version is damage, one that can't be read an error.
    fn read_receipt(&self, cli: Cli, version: &str) -> Result<Option<Receipt>, Unusable> {
        let Some(dir) = self.version_dir(cli, version) else {
            return Ok(None);
        };
        let path = dir.join(RECEIPT_FILE);
        match read_json::<Receipt>(&path) {
            Ok(None) => Ok(None),
            Ok(Some(receipt)) if receipt.version == version => Ok(Some(receipt)),
            Ok(Some(receipt)) => Err(Unusable::Damaged(format!(
                "{} is the receipt of {}",
                path.display(),
                receipt.version
            ))),
            Err(StoreError::Json { source, .. }) => Err(Unusable::Damaged(format!(
                "{} is not a receipt: {source}",
                path.display()
            ))),
            Err(err) => Err(Unusable::Unreadable(err)),
        }
    }

    /// The executable of an installed version: a file inside its folder.
    pub fn executable(&self, cli: Cli, version: &str) -> Option<PathBuf> {
        let receipt = self.receipt(cli, version)?;
        contained_file(&self.version_dir(cli, version)?, &receipt.entry, true).ok()
    }

    /// The installed copy of `version` and its receipt, checked without
    /// hashing: `Ok(None)` when there is no receipt, [`Unusable::Damaged`]
    /// when the receipt is wrong or the executable is missing, leads out of
    /// the folder or isn't executable, [`Unusable::Unreadable`] when either
    /// can't be read.
    pub(crate) fn installed_copy(
        &self,
        cli: Cli,
        version: &str,
    ) -> Result<Option<(Receipt, PathBuf)>, Unusable> {
        let Some(receipt) = self.read_receipt(cli, version)? else {
            return Ok(None);
        };
        let dir = self
            .version_dir(cli, version)
            .ok_or_else(|| Unusable::Damaged(format!("not a version: {version:?}")))?;
        let program = contained_file(&dir, &receipt.entry, true)?;
        let metadata = checked(&program, std::fs::metadata(&program))?;
        if !has_execute_bit(&metadata) {
            return Err(Unusable::Damaged(format!(
                "{} is not executable",
                program.display()
            )));
        }
        Ok(Some((receipt, program)))
    }

    /// [`RuntimeStore::installed_copy`] and the executable's sha256, under
    /// the lock. A check that fails for I/O reasons is an error, never a
    /// verdict of damage.
    fn check_copy_locked(&self, cli: Cli, version: &str) -> Result<CopyCheck, StoreError> {
        let (receipt, program) = match self.installed_copy(cli, version) {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(CopyCheck::Missing),
            Err(Unusable::Damaged(reason)) => return Ok(CopyCheck::Damaged(reason)),
            Err(Unusable::Unreadable(err)) => return Err(err),
        };
        let (sha256, _) = hash_file(&program)?;
        Ok(if sha256 == receipt.entry_sha256 {
            CopyCheck::Intact(receipt)
        } else {
            CopyCheck::Damaged(format!("{} changed since it was installed", program.display()))
        })
    }

    /// Uses a copy checked outside the lock: under the lock, its receipt
    /// must still be the one checked and its executable have the same
    /// [`FileIdentity`] and still be executable (GC or another install may
    /// have removed or replaced it, or its mode may have changed,
    /// meanwhile). `Ok(None)` when it changed: the caller
    /// installs normally. Otherwise activates as `activation` says (`None`:
    /// leaves the pointer) and returns the receipt of the copy in place.
    pub(crate) fn use_checked(
        &self,
        cli: Cli,
        copy: &CheckedCopy,
        activation: Option<&Activation>,
    ) -> Result<Option<Receipt>, StoreError> {
        let _guard = self.guard();
        let version = copy.receipt.version.as_str();
        match self.read_receipt(cli, version) {
            Ok(Some(receipt)) if receipt == copy.receipt => {}
            Ok(_) | Err(Unusable::Damaged(_)) => return Ok(None),
            Err(Unusable::Unreadable(err)) => return Err(err),
        }
        match file_identity(&copy.program) {
            Ok(identity) if identity == copy.identity && identity.is_executable() => {}
            Ok(_) => return Ok(None),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io(&copy.program, err)),
        }
        if let Some(activation) = activation {
            self.check_premise_locked(cli, version, activation)?;
            if !activation.yields() || self.active(cli).is_none() {
                self.activate_locked(cli, version)?;
            }
        }
        Ok(Some(copy.receipt.clone()))
    }

    /// The installed versions, oldest first.
    pub fn installed_versions(&self, cli: Cli) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.cli_dir(cli)) else {
            return Vec::new();
        };
        let mut versions: Vec<(Version, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                Some((Version::parse(&name)?, name))
            })
            .filter(|(_, name)| self.receipt(cli, name).is_some())
            .collect();
        versions.sort_by(|a, b| a.0.cmp(&b.0));
        versions.into_iter().map(|(_, name)| name).collect()
    }

    /// The pointer; `None` when there is none or it can't be read (see
    /// [`RuntimeStore::read_active`]).
    pub fn active(&self, cli: Cli) -> Option<ActivePointer> {
        self.read_active(cli).ok().flatten()
    }

    /// The pointer, `Ok(None)` when there is none; `Err` when `active.json`
    /// can't be read, doesn't parse or names something that isn't a
    /// version. Anything that deletes goes by this one.
    pub fn read_active(&self, cli: Cli) -> Result<Option<ActivePointer>, StoreError> {
        let path = self.cli_dir(cli).join(ACTIVE_FILE);
        let Some(pointer) = read_json::<ActivePointer>(&path)? else {
            return Ok(None);
        };
        let named = std::iter::once(&pointer.version).chain(pointer.previous.as_ref());
        for version in named {
            if Version::parse(version).is_none() {
                return Err(StoreError::Other(format!(
                    "{} names {version:?}, not a version",
                    path.display()
                )));
            }
        }
        Ok(Some(pointer))
    }

    /// The active version and its executable, when it is installed.
    pub fn active_executable(&self, cli: Cli) -> Option<(String, PathBuf)> {
        let active = self.active(cli)?;
        let program = self.executable(cli, &active.version)?;
        Some((active.version, program))
    }

    /// Points new launches at an installed `version`; the one active before
    /// becomes the rollback target. Running sessions keep theirs. A
    /// `state.json` that can't be read stops it before anything changes.
    pub fn activate(&self, cli: Cli, version: &str) -> Result<ActivePointer, StoreError> {
        let _guard = self.guard();
        self.activate_locked(cli, version)
    }

    /// The driver calls this when a managed copy started (a session came up).
    pub fn report_start_success(&self, cli: Cli, version: &str) -> Result<(), StoreError> {
        let _guard = self.guard();
        let mut state = self.state(cli)?;
        if state.started.iter().any(|started| started == version) {
            return Ok(());
        }
        state.started.push(version.to_owned());
        self.save_state(cli, &state)
    }

    /// The driver calls this when a managed copy failed to start. The very
    /// first start of the active version failing rolls the pointer back to
    /// the previous version, and the version is not offered by auto-upgrade
    /// again.
    pub fn report_start_failure(
        &self,
        cli: Cli,
        version: &str,
    ) -> Result<StartFailure, StoreError> {
        let _guard = self.guard();
        let Some(active) = self.active(cli) else {
            return Ok(StartFailure::NotActive);
        };
        if active.version != version {
            return Ok(StartFailure::NotActive);
        }
        let mut state = self.state(cli)?;
        if state.started.iter().any(|started| started == version) {
            return Ok(StartFailure::NotFirstStart);
        }
        let now = Utc::now();
        state.push_failed(version, now);
        let target = active
            .previous
            .filter(|previous| previous != version && self.executable(cli, previous).is_some());
        let Some(to) = target else {
            self.save_state(cli, &state)?;
            return Ok(StartFailure::NoFallback);
        };
        // The failure and the rollback are on disk before the pointer moves:
        // if the switch fails, the version is still held back from
        // auto-upgrade and `last_rollback` doesn't claim a rollback.
        state.rolled_back = Some(RollBack {
            from: version.to_owned(),
            to: to.clone(),
            at: now,
        });
        state.switch_active(Some(version), &to, now);
        self.save_state(cli, &state)?;
        write_json(
            &self.cli_dir(cli).join(ACTIVE_FILE),
            &ActivePointer {
                version: to.clone(),
                previous: None,
            },
        )?;
        tracing::warn!(
            target: "codeg_lib::runtime_store::store",
            cli = cli.name(),
            from = version,
            to = to.as_str(),
            "first start failed; rolled back"
        );
        Ok(StartFailure::RolledBack {
            from: version.to_owned(),
            to,
        })
    }

    /// The user installed a version. `left`: the newer one they went back
    /// from, not offered by auto-upgrade again. `asked_for`: the version, when
    /// they asked for it by its number.
    pub(crate) fn record_choice(
        &self,
        cli: Cli,
        left: Option<&str>,
        asked_for: Option<&str>,
    ) -> Result<(), StoreError> {
        let _guard = self.guard();
        let mut state = self.state(cli)?;
        if left.is_none() && state.asked_for.as_deref() == asked_for {
            return Ok(());
        }
        if let Some(left) = left {
            state.push_failed(left, Utc::now());
        }
        state.asked_for = asked_for.map(str::to_owned);
        self.save_state(cli, &state)
    }

    /// The version the user last asked for by its number.
    pub(crate) fn asked_for(&self, cli: Cli) -> Option<String> {
        self.state(cli).ok()?.asked_for
    }

    /// The newest release Codeg has seen offered.
    pub(crate) fn newest_seen(&self, cli: Cli) -> Option<String> {
        let seen = self.state(cli).ok()?.first_seen;
        seen.into_keys()
            .filter_map(|version| Some((Version::parse(&version)?, version)))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, version)| version)
    }

    /// Marks `version` failed without a start: installing it failed during
    /// auto-upgrade.
    pub(crate) fn record_failed(&self, cli: Cli, version: &str) -> Result<(), StoreError> {
        let _guard = self.guard();
        let mut state = self.state(cli)?;
        state.push_failed(version, Utc::now());
        self.save_state(cli, &state)
    }

    /// Versions whose first start (or auto-upgrade install) failed and those
    /// the user went back from, oldest first.
    pub fn failed_versions(&self, cli: Cli) -> Vec<String> {
        self.state(cli)
            .map(|state| state.failed.into_iter().map(|failed| failed.version).collect())
            .unwrap_or_default()
    }

    /// The last rollback, while the pointer is still on the version it went
    /// back to and until another version is activated (readiness shows it
    /// as `Advisory::RolledBack`).
    pub fn last_rollback(&self, cli: Cli) -> Option<RollBack> {
        let rolled_back = self.state(cli).ok()?.rolled_back?;
        let active = self.active(cli)?;
        (active.version == rolled_back.to).then_some(rolled_back)
    }

    /// Removes the versions that stopped being active more than 7 days ago
    /// (`KEEP_INACTIVE`), except the active one's rollback target and
    /// those in use: `in_use` (the caller's) and the ones registered with
    /// [`RuntimeStore::set_in_use`]. For a version with no such time on
    /// record it starts counting now. A version is renamed aside before it
    /// is deleted, so a half-deleted folder never looks installed. Also
    /// clears leftovers of earlier removals and of installs that died. A
    /// pointer or `state.json` that can't be read stops it before any
    /// version is deleted.
    pub fn gc(&self, cli: Cli, in_use: &[String]) -> Result<GcReport, StoreError> {
        self.gc_at(cli, in_use, Utc::now())
    }

    pub(crate) fn gc_at(
        &self,
        cli: Cli,
        in_use: &[String],
        now: DateTime<Utc>,
    ) -> Result<GcReport, StoreError> {
        let guard = self.guard();
        let dir = self.cli_dir(cli);
        self.recover_aside_locked(cli)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GcReport::default());
            }
            Err(err) => return Err(io(&dir, err)),
        };
        let active = self.read_active(cli)?;
        let mut keep: Vec<&str> = in_use.iter().map(String::as_str).collect();
        keep.extend(
            guard
                .iter()
                .filter(|(used_by, _)| *used_by == cli)
                .map(|(_, version)| version.as_str()),
        );
        if let Some(active) = &active {
            keep.push(active.version.as_str());
            if let Some(previous) = &active.previous {
                keep.push(previous.as_str());
            }
        }
        let mut state = self.state(cli)?;
        let recorded = state.inactive_since.clone();
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = entry.path();
            if name.starts_with(RETIRED_PREFIX) {
                let _ = std::fs::remove_dir_all(&path);
                continue;
            }
            if name.starts_with(STAGING_PREFIX) {
                if is_older_than(&path, STALE_STAGING) {
                    let _ = std::fs::remove_dir_all(&path);
                }
                continue;
            }
            let Some(version) = Version::parse(&name) else {
                continue;
            };
            if !path.is_dir() {
                continue;
            }
            let is_active = active.as_ref().is_some_and(|active| active.version == name);
            let expired = !is_active && {
                let since = *state.inactive_since.entry(name.clone()).or_insert(now);
                (now - since).to_std().is_ok_and(|age| age > KEEP_INACTIVE)
            };
            if !expired || keep.contains(&name.as_str()) {
                kept.push((version, name));
                continue;
            }
            match retire(&dir, &path, &name) {
                Ok(()) => removed.push((version, name)),
                Err(err) => {
                    tracing::warn!(
                        target: "codeg_lib::runtime_store::store",
                        cli = cli.name(),
                        version = name.as_str(),
                        "cannot remove an unused version: {err}"
                    );
                    kept.push((version, name));
                }
            }
        }
        state
            .inactive_since
            .retain(|version, _| kept.iter().any(|(_, name)| name == version));
        if state.inactive_since != recorded {
            self.save_state(cli, &state)?;
        }
        removed.sort_by(|a, b| a.0.cmp(&b.0));
        kept.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(GcReport {
            removed: removed.into_iter().map(|(_, name)| name).collect(),
            kept: kept.into_iter().map(|(_, name)| name).collect(),
        })
    }

    /// [`RuntimeStore::gc`] of `clis` in the background: after an install
    /// or an uninstall, and once at startup. Call it inside the tokio
    /// runtime.
    pub fn gc_in_background(self: &Arc<Self>, clis: impl IntoIterator<Item = Cli>) {
        let store = Arc::clone(self);
        let clis: Vec<Cli> = clis.into_iter().collect();
        tokio::task::spawn_blocking(move || {
            for cli in clis {
                match store.gc(cli, &[]) {
                    Ok(report) if report.removed.is_empty() => {}
                    Ok(report) => tracing::info!(
                        target: "codeg_lib::runtime_store::store",
                        cli = cli.name(),
                        removed = ?report.removed,
                        "removed versions nothing uses"
                    ),
                    Err(err) => tracing::warn!(
                        target: "codeg_lib::runtime_store::store",
                        cli = cli.name(),
                        "cannot look for unused versions: {err}"
                    ),
                }
            }
        });
    }

    /// Removes Codeg's copies of `cli`: the pointer first, so no launch
    /// starts one that is being deleted, then every version except those
    /// running sessions use, which stay until [`RuntimeStore::gc`]. The start
    /// record stays too: a version that failed before still did. Answers
    /// whether there was a copy. The user's own install is never touched, and
    /// a takeover that began before puts nothing in place
    /// ([`RuntimeStore::adopt_opencode`]).
    pub fn uninstall(&self, cli: Cli) -> Result<bool, StoreError> {
        let in_use = self.guard();
        *self.removed().entry(cli).or_default() += 1;
        let dir = self.cli_dir(cli);
        self.recover_aside_locked(cli)?;
        let had_copy = !self.installed_versions(cli).is_empty();
        let pointer = dir.join(ACTIVE_FILE);
        match std::fs::remove_file(&pointer) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(io(&pointer, err)),
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(io(&dir, err)),
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = entry.path();
            if Version::parse(&name).is_none()
                || !path.is_dir()
                || registered(&in_use, cli, &name)
            {
                continue;
            }
            if let Err(err) = retire(&dir, &path, &name) {
                tracing::warn!(
                    target: "codeg_lib::runtime_store::store",
                    cli = cli.name(),
                    version = name.as_str(),
                    "cannot remove an uninstalled version: {err}"
                );
            }
        }
        Ok(had_copy)
    }

    /// The log of the last install that failed, for "Copy log".
    pub fn last_install_log(&self, cli: Cli) -> Option<String> {
        std::fs::read_to_string(self.cli_dir(cli).join(INSTALL_LOG_FILE)).ok()
    }

    /// Keeps a failed install's log; a successful install clears it (`None`).
    pub(crate) fn record_install_log(&self, cli: Cli, log: Option<&str>) {
        let path = self.cli_dir(cli).join(INSTALL_LOG_FILE);
        let result = match log {
            Some(log) => std::fs::create_dir_all(self.cli_dir(cli))
                .and_then(|()| std::fs::write(&path, log)),
            None => match std::fs::remove_file(&path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
        };
        if let Err(err) = result {
            tracing::warn!(
                target: "codeg_lib::runtime_store::store",
                path = %path.display(),
                "cannot write the install log: {err}"
            );
        }
    }

    /// When Codeg first saw `version` offered, recording `now` the first
    /// time.
    pub(crate) fn first_seen(
        &self,
        cli: Cli,
        version: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, StoreError> {
        let _guard = self.guard();
        let mut state = self.state(cli)?;
        if let Some(seen) = state.first_seen.get(version) {
            return Ok(*seen);
        }
        state.first_seen.insert(version.to_owned(), now);
        while state.first_seen.len() > FIRST_SEEN_LIMIT {
            let Some(oldest) = state
                .first_seen
                .iter()
                .min_by_key(|(_, seen)| **seen)
                .map(|(version, _)| version.clone())
            else {
                break;
            };
            state.first_seen.remove(&oldest);
        }
        self.save_state(cli, &state)?;
        Ok(now)
    }

    /// A fresh staging folder for an install of `cli`, on the same volume as
    /// the version folders so the final rename is atomic.
    pub(crate) fn new_staging(&self, cli: Cli) -> Result<PathBuf, StoreError> {
        let path = self
            .cli_dir(cli)
            .join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path).map_err(|err| io(&path, err))?;
        Ok(path)
    }

    /// Finishes an install: writes the receipt into `tree` (a folder inside
    /// a staging folder), renames it to the version folder and switches the
    /// pointer as `activation` says. A verified copy already there (a
    /// concurrent install won) is kept and `tree` discarded. Anything else
    /// at `dest` (a damaged copy, a folder without its receipt) is replaced
    /// without ever being deleted first ([`publish`]), and not at all while
    /// a session uses that version ([`StoreError::InUse`]); a receipt or
    /// executable that can't be read stops the commit. An upgrade or a takeover
    /// whose premise no longer holds commits nothing
    /// ([`StoreError::Superseded`]). The caller discards `tree` in every case.
    pub(crate) fn commit(
        &self,
        cli: Cli,
        tree: &Path,
        receipt: &Receipt,
        activation: &Activation,
    ) -> Result<Committed, StoreError> {
        let guard = self.guard();
        self.check_premise_locked(cli, &receipt.version, activation)?;
        let dest = self
            .version_dir(cli, &receipt.version)
            .ok_or_else(|| StoreError::BadVersion(receipt.version.clone()))?;
        self.recover_aside_locked(cli)?;
        let committed = match self.check_copy_locked(cli, &receipt.version)? {
            CopyCheck::Intact(existing) => {
                let _ = std::fs::remove_dir_all(tree);
                Committed {
                    receipt: existing,
                    already_present: true,
                }
            }
            check => {
                // Whatever is at `dest` is replaced, so not while in use.
                // Decided once: publish acts on the same answer.
                let occupied = match std::fs::symlink_metadata(&dest) {
                    Ok(_) => true,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                    Err(err) => return Err(io(&dest, err)),
                };
                if occupied && registered(&guard, cli, &receipt.version) {
                    return Err(StoreError::InUse {
                        cli,
                        version: receipt.version.clone(),
                    });
                }
                if let CopyCheck::Damaged(reason) = &check {
                    tracing::warn!(
                        target: "codeg_lib::runtime_store::store",
                        cli = cli.name(),
                        version = receipt.version.as_str(),
                        "replacing a damaged copy: {reason}"
                    );
                }
                write_json(&tree.join(RECEIPT_FILE), receipt)?;
                // Whatever is at `dest` (a damaged copy, or a folder an
                // interrupted removal left without its receipt) is kept
                // until the new tree is in place.
                publish(&self.cli_dir(cli), tree, &dest, &receipt.version, occupied)?;
                Committed {
                    receipt: receipt.clone(),
                    already_present: false,
                }
            }
        };
        if !activation.yields() || self.active(cli).is_none() {
            self.activate_locked(cli, &receipt.version)?;
        }
        Ok(committed)
    }

    /// [`RuntimeStore::commit`], tried again while another program holds on
    /// to a file it renames ([`held_open`]). The whole step is repeated, not
    /// the one rename, so everything it checks before replacing a copy is
    /// checked again; the store's lock is free between the tries.
    pub(crate) async fn commit_patiently(
        &self,
        cli: Cli,
        tree: &Path,
        receipt: &Receipt,
        activation: &Activation,
    ) -> Result<Committed, StoreError> {
        let mut placed = false;
        for wait in COMMIT_WAITS {
            match self.commit(cli, tree, receipt, activation) {
                Err(StoreError::Io { path, source }) if held_open(&source) => {
                    tracing::debug!(
                        target: "codeg_lib::runtime_store::store",
                        path = %path.display(),
                        "in use by another program, trying again: {source}"
                    );
                    // Only switching to it was left: the copy the next try
                    // finds in place is this one.
                    placed |= !tree.exists();
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                Ok(mut committed) => {
                    committed.already_present &= !placed;
                    return Ok(committed);
                }
                Err(err) => return Err(err),
            }
        }
        self.commit(cli, tree, receipt, activation)
    }

    /// Finishes swaps an interruption left half done: a folder moved aside
    /// goes back when its version folder is missing, and is deleted when
    /// the replacement is in place.
    fn recover_aside_locked(&self, cli: Cli) -> Result<(), StoreError> {
        let dir = self.cli_dir(cli);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(io(&dir, err)),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(version) = name
                .strip_prefix(ASIDE_PREFIX)
                .and_then(|rest| rest.rsplit_once('-'))
                .map(|(version, _)| version)
                .filter(|version| Version::parse(version).is_some())
            else {
                continue;
            };
            let aside = entry.path();
            let dest = dir.join(version);
            if std::fs::symlink_metadata(&dest).is_ok() {
                let _ = std::fs::remove_dir_all(&aside);
            } else {
                std::fs::rename(&aside, &dest).map_err(|err| io(&dest, err))?;
            }
        }
        Ok(())
    }

    /// For [`Activation::Upgrade`]: the version the upgrade was decided on
    /// must still be active (no newer activation, no rollback since) and the
    /// target must not have failed in the meantime. For
    /// [`Activation::TakeOver`]: nothing was removed since.
    fn check_premise_locked(
        &self,
        cli: Cli,
        version: &str,
        activation: &Activation,
    ) -> Result<(), StoreError> {
        let superseded = |reason| StoreError::Superseded {
            cli,
            version: version.to_owned(),
            reason,
        };
        let from = match activation {
            Activation::Always | Activation::IfNoneActive => return Ok(()),
            Activation::TakeOver { removals } if *removals == self.removals(cli) => return Ok(()),
            Activation::TakeOver { .. } => return Err(superseded(HeldBackReason::Removed)),
            Activation::Upgrade { from } => from,
        };
        let active = self.read_active(cli)?;
        if active.map(|active| active.version).as_deref() != Some(from.as_str()) {
            return Err(superseded(HeldBackReason::ActiveChanged));
        }
        if self
            .state(cli)?
            .failed
            .iter()
            .any(|failed| failed.version == version)
        {
            return Err(superseded(HeldBackReason::FailedBefore));
        }
        Ok(())
    }

    /// Reads and updates `state.json` first, then replaces `active.json`:
    /// nothing that can fail comes after the switch.
    fn activate_locked(&self, cli: Cli, version: &str) -> Result<ActivePointer, StoreError> {
        if self.executable(cli, version).is_none() {
            return Err(StoreError::NotInstalled {
                cli,
                version: version.to_owned(),
            });
        }
        let previous = match self.active(cli) {
            Some(current) if current.version == version => return Ok(current),
            Some(current) => Some(current.version),
            None => None,
        };
        let mut state = self.state(cli)?;
        state.rolled_back = None;
        state.switch_active(previous.as_deref(), version, Utc::now());
        self.save_state(cli, &state)?;
        let pointer = ActivePointer {
            version: version.to_owned(),
            previous,
        };
        write_json(&self.cli_dir(cli).join(ACTIVE_FILE), &pointer)?;
        Ok(pointer)
    }

    fn state(&self, cli: Cli) -> Result<StoreState, StoreError> {
        Ok(read_json(&self.cli_dir(cli).join(STATE_FILE))?.unwrap_or_default())
    }

    fn save_state(&self, cli: Cli, state: &StoreState) -> Result<(), StoreError> {
        write_json(&self.cli_dir(cli).join(STATE_FILE), state)
    }

    /// The store lock, and with it the versions in use.
    fn guard(&self) -> MutexGuard<'_, InUse> {
        self.lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Puts `tree` at `dest` (a version folder in `dir`). When `occupied` (the
/// caller looked under the lock), whatever is at `dest` is renamed aside in
/// the same folder first, and deleted only once `tree` is in place; if
/// moving `tree` in fails, it is renamed back. An interruption in between
/// is finished by the next commit or GC.
fn publish(
    dir: &Path,
    tree: &Path,
    dest: &Path,
    version: &str,
    occupied: bool,
) -> Result<(), StoreError> {
    let aside = if occupied {
        let aside = dir.join(format!(
            "{ASIDE_PREFIX}{version}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::rename(dest, &aside).map_err(|err| io(dest, err))?;
        Some(aside)
    } else {
        None
    };
    if let Err(err) = rename_into_place(tree, dest) {
        if let Some(aside) = &aside {
            if let Err(back) = std::fs::rename(aside, dest) {
                tracing::error!(
                    target: "codeg_lib::runtime_store::store",
                    path = %aside.display(),
                    "cannot put the previous copy back yet: {back}"
                );
            }
        }
        return Err(io(dest, err));
    }
    if let Some(aside) = aside {
        if let Err(err) = std::fs::remove_dir_all(&aside) {
            // In place already; the next commit or GC deletes it.
            tracing::debug!(
                target: "codeg_lib::runtime_store::store",
                path = %aside.display(),
                "cannot delete the replaced copy yet: {err}"
            );
        }
    }
    Ok(())
}

fn rename_into_place(tree: &Path, dest: &Path) -> std::io::Result<()> {
    if write_refused(dest) {
        return Err(std::io::Error::other("refused by the test"));
    }
    if held_open_by_test() {
        return Err(std::io::Error::from_raw_os_error(32));
    }
    std::fs::rename(tree, dest)
}

/// Windows refuses to rename or delete what another program (an antivirus,
/// the search indexer) or one that just ended has open: access denied, a
/// sharing or a lock violation. It passes within moments.
fn held_open(err: &std::io::Error) -> bool {
    cfg!(any(windows, test)) && matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// Deletes the staging folder of an install that ended. What is left after
/// the last try, GC removes.
pub(crate) async fn discard(staging: &Path) {
    for _ in 0..DISCARD_TRIES {
        match std::fs::remove_dir_all(staging) {
            Err(err) if held_open(&err) => tokio::time::sleep(DISCARD_WAIT).await,
            _ => return,
        }
    }
}

/// Whether `in_use` lists `version` of `cli`.
fn registered(in_use: &[(Cli, String)], cli: Cli, version: &str) -> bool {
    in_use
        .iter()
        .any(|(used_by, used)| *used_by == cli && used == version)
}

/// A file's [`FileIdentity`].
pub(crate) fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    let metadata = std::fs::metadata(path)?;
    Ok(FileIdentity {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        mode: mode_bits(&metadata),
    })
}

#[cfg(unix)]
fn mode_bits(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode()
}

#[cfg(not(unix))]
fn mode_bits(metadata: &std::fs::Metadata) -> u32 {
    u32::from(metadata.permissions().readonly())
}

/// An execute bit (always, off Unix).
fn has_execute_bit(metadata: &std::fs::Metadata) -> bool {
    cfg!(not(unix)) || mode_bits(metadata) & 0o111 != 0
}

/// Renames `path` (in `dir`) aside, then deletes it.
fn retire(dir: &Path, path: &Path, name: &str) -> std::io::Result<()> {
    let retired = dir.join(format!(
        "{RETIRED_PREFIX}{name}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::rename(path, &retired)?;
    if let Err(err) = std::fs::remove_dir_all(&retired) {
        // Renamed aside already; the next GC tries again.
        tracing::debug!(
            target: "codeg_lib::runtime_store::store",
            path = %retired.display(),
            "cannot delete a retired version yet: {err}"
        );
    }
    Ok(())
}

fn is_older_than(path: &Path, age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|elapsed| elapsed > age)
}

/// `None` when the file doesn't exist.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io(path, err)),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| StoreError::Json {
            path: path.to_path_buf(),
            source,
        })
}

/// Writes through a temporary file and a rename, so a reader never sees half
/// a file.
pub(crate) fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), StoreError> {
    if write_refused(path) {
        return Err(io(path, std::io::Error::other("refused by the test")));
    }
    let parent = path
        .parent()
        .ok_or_else(|| StoreError::Other(format!("{} has no parent folder", path.display())))?;
    std::fs::create_dir_all(parent).map_err(|err| io(parent, err))?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|source| StoreError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&temp, bytes).map_err(|err| io(&temp, err))?;
    std::fs::rename(&temp, path).map_err(|err| {
        let _ = std::fs::remove_file(&temp);
        io(path, err)
    })
}

#[cfg(test)]
thread_local! {
    /// Tests: the file or folder name whose writes (and renames into
    /// place) fail on this thread.
    pub(crate) static REFUSE_WRITES_TO: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// Tests: how many more renames into place another program holds up on
    /// this thread.
    pub(crate) static HELD_OPEN_FOR: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn write_refused(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    REFUSE_WRITES_TO.with(|refused| refused.borrow().as_deref().is_some_and(|r| Some(r) == name))
}

#[cfg(not(test))]
fn write_refused(_path: &Path) -> bool {
    false
}

#[cfg(test)]
fn held_open_by_test() -> bool {
    HELD_OPEN_FOR.with(|tries| tries.replace(tries.get().saturating_sub(1))) > 0
}

#[cfg(not(test))]
fn held_open_by_test() -> bool {
    false
}

/// The file `entry` names inside `dir`, checked: inside `dir` once every
/// link is followed, a regular file, and (unless `links`) not a link
/// itself. Returns the path as joined. Something missing is damage; an I/O
/// error is [`Unusable::Unreadable`].
pub(crate) fn contained_file(dir: &Path, entry: &str, links: bool) -> Result<PathBuf, Unusable> {
    let path = join_relative(dir, entry)
        .ok_or_else(|| Unusable::Damaged(format!("bad entry {entry:?}")))?;
    let own = checked(&path, std::fs::symlink_metadata(&path))?;
    if own.file_type().is_symlink() && !links {
        return Err(Unusable::Damaged(format!("{} is a link", path.display())));
    }
    let root = checked(dir, std::fs::canonicalize(dir))?;
    let real = checked(&path, std::fs::canonicalize(&path))?;
    if !real.starts_with(&root) {
        return Err(Unusable::Damaged(format!(
            "{} leads to {}, outside {}",
            path.display(),
            real.display(),
            root.display()
        )));
    }
    if !checked(&path, std::fs::metadata(&real))?.is_file() {
        return Err(Unusable::Damaged(format!("{} is not a file", path.display())));
    }
    Ok(path)
}

/// Missing is damage, anything else couldn't be checked.
fn checked<T>(path: &Path, result: std::io::Result<T>) -> Result<T, Unusable> {
    result.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            Unusable::Damaged(format!("{} is missing", path.display()))
        } else {
            Unusable::Unreadable(io(path, err))
        }
    })
}

/// A file with an execute bit (any file off Unix).
pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && has_execute_bit(&metadata)
}

/// `dir` joined with a `/`-separated relative `entry`; `None` for anything
/// that could leave `dir` (absolute, `..`, a drive, `\`).
pub(crate) fn join_relative(dir: &Path, entry: &str) -> Option<PathBuf> {
    if entry.is_empty() || entry.contains('\\') || entry.starts_with('/') {
        return None;
    }
    let mut path = dir.to_path_buf();
    for part in entry.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return None;
        }
        path.push(part);
    }
    Some(path)
}
