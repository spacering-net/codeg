//! The update check: whether what was installed from Harness has news — a
//! newer version, a version withdrawn, the item stopped by its author,
//! taken down by Harness, no longer on SRN, or (a plugin installed whole)
//! no longer approved (plan §7.7; docs/harness-plugins.md §7 「更新」).
//!
//! It reads the three records of what was installed (H4's
//! `~/.codeg/harness/mcp.json`, H3's `~/.codeg/skills/.manifest.harness.json`,
//! the plugins record `~/.codeg/harness/plugins.json`), asks `POST /resolve`
//! about each installed `(item, revision)` — in batches of at most
//! [`MAX_RESOLVE_ITEMS`](super::MAX_RESOLVE_ITEMS), through the one client
//! and its rules — and keeps the answers in
//! `<data dir>/cache/harness/updates.json` (`store.rs`). What the answers
//! come to per item is `model::derive`; a plugin any agent has whole is
//! measured against `full` (the revision to install whole), else against
//! the latest.
//!
//! **It tells, and acts in one case only.** Nothing here installs, updates
//! or removes anything, or writes a skill or an MCP entry. The one thing it
//! does: right after a check that got an answer, and on that answer only,
//! the plugins guard (`plugins::guard::enforce`) switches off — never on —
//! what runs on its own in a plugin some agent has whole when SRN no longer
//! vouches for the installed revision (the item gone, stopped or taken
//! down; the revision withdrawn, blocked or no longer approved; an advisory
//! asking for it). Files stay; the agent is `Suspended`, and only an update
//! the user agrees to turns it on again. `full` moving on to a newer
//! approved revision is an update to offer, never a reason to switch off.
//! A check that failed, or an answer that does not tell, switches nothing
//! off; nor does the server's adapter switch (only new installs and updates
//! follow it). Official extensions are never switched off: what the answers
//! say of them is only shown (the extensions view reads the cache).
//! Otherwise the records are read, never written, and the one file written
//! is the cache.
//!
//! # When it asks
//!
//! - **The scheduler** (one per process, started by the desktop app and by
//!   `codeg-server`; under `CODEG_HARNESS=off` it asks SRN nothing and only
//!   runs the self-installed extensions' own checks, D39 as revised): first a minute
//!   after start, then whenever a check is due — a day after the last one
//!   that got an answer, at once for a revision installed since (nothing
//!   known of it yet), and after a failure at 5 min, 30 min, 2 h, then
//!   every 6 h (or later, if a 429 asked for longer). It looks at least
//!   hourly, and at once when an install, update or uninstall changed the
//!   records ([`records_changed`]). After a guard that could not act yet
//!   (the plugins lock held, the record not readable or writable) it checks
//!   again at its next look, and the guard acts on that newer answer.
//! - **A section opening** (`harness_check_updates` without `explicit`): runs
//!   only if no check was tried in the last hour.
//! - **The user asking** (`explicit: true`): runs now, whatever the time
//!   since the last; a check already running is waited for and counts as
//!   this one. SpaceRing's pause after a 429 still holds (the client's).
//!
//! A check that fails keeps the last answers it got, and says so (`error`,
//! with `checked_at` still the time of those answers). Only one check runs
//! at a time in a process; what two processes on one data directory found
//! is merged under a file lock, so an earlier check never overwrites a
//! later one and a failure never takes back another's answers
//! (`store::record`).
//!
//! # What it announces
//!
//! [`UPDATES_CHANGED_EVENT`] with `{ count, item_ids }` — the number of
//! items with an update and which items changed — after a check that
//! changed what the check says, and after the records changed it. The
//! guard announces what it switched off as the plugin operations do.

pub mod model;
pub mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, SubsecRound, Utc};
use tokio::sync::mpsc;

use crate::web::event_bridge::{emit_event, EventEmitter};

use super::extensions::SrnAnswer;
use super::plugins::guard::{self, Guard};
use super::plugins::PluginsCtx;
use super::types::Installed;
use super::Harness;

pub use model::Answer;
pub use model::{
    CheckError, HarnessUpdates, LatestRevision, UnknownReason, UpdateItem, UpdatePlugin,
    UpdateState, UpdatesChanged, UPDATES_CHANGED_EVENT,
};
use model::{InstalledRevisions, PluginModes, PluginsModes, Summary};
use store::{Kept, Outcome};

/// The scheduler's first look after the process starts.
const FIRST_WAIT: Duration = Duration::from_secs(60);
/// A check that got an answer is good for this long.
const DAILY: chrono::Duration = chrono::Duration::hours(24);
/// A check asked for without insisting (a section opening) runs only this
/// long after the last try.
pub const MIN_INTERVAL: chrono::Duration = chrono::Duration::hours(1);
/// The scheduler looks at least this often.
const MAX_SLEEP: chrono::Duration = chrono::Duration::hours(1);
/// After 1, 2, 3, 4+ failures in a row, the scheduler tries again after this
/// many minutes.
const BACKOFF_MINUTES: [i64; 4] = [5, 30, 120, 360];
/// A date this far ahead of the clock was not written by this clock.
const CLOCK_SLACK: chrono::Duration = chrono::Duration::minutes(1);

/// Where the check reads and writes.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `updates.json`.
    pub cache: PathBuf,
    /// H4's record.
    pub mcp_record: PathBuf,
    /// The skill store, where H3's manifest is.
    pub skills_store: PathBuf,
    /// Where the plugins record is.
    pub plugins: PluginsCtx,
}

impl Paths {
    /// This machine's records, and the cache under `data_dir`.
    fn here(data_dir: &Path) -> Self {
        Self {
            cache: store::path_in(data_dir),
            mcp_record: super::mcp::record::default_record_path(),
            skills_store: crate::commands::experts::central_experts_dir(),
            plugins: PluginsCtx::user(),
        }
    }
}

/// The update check of one process: what it reads and writes, the catalog
/// it asks, and where it announces.
pub struct UpdateChecker {
    paths: Paths,
    harness: Box<dyn Fn() -> Harness + Send + Sync>,
    emitter: EventEmitter,
    /// One check at a time.
    gate: tokio::sync::Mutex<()>,
    checking: AtomicBool,
    /// Checks finished: a request that waited for one to finish takes its
    /// answer rather than asking again.
    finished: AtomicU64,
    /// What was last announced, or taken as the baseline.
    announced: Mutex<Option<Summary>>,
    /// The plugins guard: what a check that got an answer switches off.
    /// `None`: a checker that only tells (one built on request).
    guard: Option<Guard>,
    /// The guard could not act on a check's answer (all of it) yet: the
    /// scheduler's next look checks again, and the guard acts on that newer
    /// answer — never on an older one, which an update the user agreed to
    /// since may have answered already.
    guard_again: AtomicBool,
    kicks: Option<mpsc::UnboundedSender<()>>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<()>>>,
    /// This checker's own extension side (tests); otherwise the one
    /// installed for the process ([`install_extension_updates`]).
    extensions: Option<Arc<dyn ExtensionUpdates>>,
    /// The self-installed extensions' checks, while they run (a look that
    /// finds them still running starts no second round).
    self_checks: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

static CHECKER: OnceLock<Arc<UpdateChecker>> = OnceLock::new();

/// What the update check asks of the extension installer (D30). Installed
/// by the root crate once the installer exists; absent = no extensions.
///
/// Official extensions are asked about with the other categories, in the
/// same `/resolve` batches; once a check that got an answer has kept it,
/// the extension side is told which ones it was about (it only shows what
/// SRN said). Self-installed extensions are checked by their own sources at
/// the scheduler's looks, in a task of their own (the installer keeps each
/// one to a day).
#[async_trait::async_trait]
pub trait ExtensionUpdates: Send + Sync {
    /// The official installs, `(SRN item id, revision)`. A failure is
    /// logged and reads as none.
    async fn official_installs(&self) -> Vec<Installed>;

    /// This check's answers about them, already kept in the cache.
    async fn apply_answers(&self, answers: Vec<SrnAnswer>);

    /// The checks of the self-installed extensions that are due.
    async fn check_self_installed(&self);
}

static EXTENSION_UPDATES: OnceLock<Arc<dyn ExtensionUpdates>> = OnceLock::new();

/// Installs the extension side of the check (once per process; a second
/// call is ignored). Before it is called, and in a process that never calls
/// it, the check asks and announces exactly what it did without extensions.
pub fn install_extension_updates(hook: Arc<dyn ExtensionUpdates>) {
    if EXTENSION_UPDATES.set(hook).is_err() {
        tracing::debug!(target: "codeg_lib::harness::updates", "[harness] the extension update hook was already installed");
    }
}

/// Builds this process's checker and publishes it; spawn [`run`] with it.
/// The desktop app and `codeg-server` each do this once. `None` on a second
/// call. Built under `CODEG_HARNESS=off` too: nothing is asked of SRN then
/// (every look, command and check below answers "switched off" for it), but
/// the scheduler still runs the self-installed extensions' checks (D39 as
/// the user revised it: the switch closes the official center only).
/// `db`: where each agent's launch environment is read from (the plugins
/// guard switches a plugin off in the host the agent's sessions run).
pub fn build(
    data_dir: &Path,
    emitter: EventEmitter,
    db: &crate::db::AppDatabase,
) -> Option<Arc<UpdateChecker>> {
    if !super::enabled() {
        tracing::info!(target: "codeg_lib::harness::updates", "[harness] update check of SRN items off ({}=off); self-installed extensions are still checked", super::SWITCH_ENV);
    }
    let (kicks, receiver) = mpsc::unbounded_channel();
    let data_dir = data_dir.to_path_buf();
    let guard = guard::here(db, &data_dir);
    let checker = Arc::new(UpdateChecker {
        paths: Paths::here(&data_dir),
        harness: Box::new(move || Harness::from_env(&data_dir)),
        emitter,
        gate: tokio::sync::Mutex::new(()),
        checking: AtomicBool::new(false),
        finished: AtomicU64::new(0),
        announced: Mutex::new(None),
        guard: Some(guard),
        guard_again: AtomicBool::new(false),
        kicks: Some(kicks),
        receiver: Mutex::new(Some(receiver)),
        extensions: None,
        self_checks: Mutex::new(None),
    });
    CHECKER.set(checker.clone()).ok()?;
    Some(checker)
}

/// The checker the commands use: the process's own when it was built for
/// `data_dir`; otherwise (a process without one) one that reads and checks
/// on request only, and never switches anything off.
pub fn checker_for(data_dir: &Path, emitter: &EventEmitter) -> Arc<UpdateChecker> {
    let paths = Paths::here(data_dir);
    if let Some(checker) = CHECKER.get() {
        if checker.paths.cache == paths.cache {
            return checker.clone();
        }
    }
    let data_dir = data_dir.to_path_buf();
    Arc::new(UpdateChecker::unscheduled(
        paths,
        Box::new(move || Harness::from_env(&data_dir)),
        emitter.clone(),
    ))
}

/// An install, update or uninstall changed a record: the scheduler looks
/// now (announces what that changed, and asks about a new revision). A
/// process without a scheduler ignores it.
pub fn records_changed() {
    if let Some(checker) = CHECKER.get() {
        checker.kick();
    }
}

/// Now, to the millisecond (what the file and the wire carry).
fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(3)
}

/// A date ahead of the clock is not trusted to space anything out.
fn trusted(at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    at.filter(|at| *at <= now + CLOCK_SLACK)
}

/// When the scheduler may try again after a failure: the backoff step, or
/// the pause a 429 asked for if that is later. `None` when the last try got
/// an answer.
fn retry_at(kept: &Kept, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let error = kept.error.as_ref()?;
    let at = trusted(kept.attempted_at, now)?;
    let step = (kept.failures.max(1) as usize - 1).min(BACKOFF_MINUTES.len() - 1);
    let backoff = at + chrono::Duration::minutes(BACKOFF_MINUTES[step]);
    let asked = error
        .seconds
        .map(|seconds| at + chrono::Duration::seconds(seconds.min(i64::MAX as u64) as i64));
    Some(asked.map_or(backoff, |asked| asked.max(backoff)))
}

/// Whether the scheduler should ask now.
fn scheduled_due(installed: &InstalledRevisions, kept: &Kept, now: DateTime<Utc>) -> bool {
    if model::pairs(installed).is_empty() {
        return false;
    }
    if retry_at(kept, now).is_some_and(|at| at > now) {
        return false;
    }
    kept.error.is_some()
        || trusted(kept.checked_at, now).is_none_or(|at| now - at >= DAILY)
        || model::unanswered(installed, &kept.answers)
}

/// When the scheduler looks next.
fn next_look(kept: &Kept, now: DateTime<Utc>) -> DateTime<Utc> {
    [
        Some(now + MAX_SLEEP),
        trusted(kept.checked_at, now).map(|at| at + DAILY),
        retry_at(kept, now),
    ]
    .into_iter()
    .flatten()
    .filter(|at| *at > now)
    .min()
    .unwrap_or(now + MAX_SLEEP)
}

/// Whether a check someone asked for runs: an explicit one always, one that
/// does not insist only an hour after the last try.
fn asked_due(kept: &Kept, now: DateTime<Utc>, explicit: bool) -> bool {
    explicit || trusted(kept.attempted_at, now).is_none_or(|at| now - at >= MIN_INTERVAL)
}

/// The records as they are now. One that cannot be read adds nothing: its
/// part of `harness_installed` says why, and the check asks about the rest.
fn read_installed(paths: &Paths) -> (InstalledRevisions, PluginsModes) {
    let mut installed = InstalledRevisions::new();
    let mut plugins = PluginsModes::new();
    match super::mcp::record::load(&paths.mcp_record) {
        Ok(record) => {
            for (id, item) in record.items {
                let revisions = installed.entry(id).or_default();
                revisions.extend(item.agents.values().map(|agent| agent.revision));
            }
        }
        Err(error) => tracing::debug!(target: "codeg_lib::harness::updates", "[harness] update check: {}", error.detail()),
    }
    match super::skills::manifest::load(&paths.skills_store) {
        Ok(manifest) => {
            // A plugin's member skill is the plugin's: its record is what
            // the plugin's update goes by.
            for entry in manifest.skills.into_values().filter(|e| e.plugin.is_none()) {
                installed
                    .entry(entry.item_id)
                    .or_default()
                    .insert(entry.revision);
            }
        }
        Err(error) => tracing::debug!(target: "codeg_lib::harness::updates", "[harness] update check: {}", error.detail()),
    }
    match super::plugins::record::load(&paths.plugins) {
        Ok(record) => {
            for entry in record.plugins.into_values() {
                installed
                    .entry(entry.item_id.clone())
                    .or_default()
                    .insert(entry.revision);
                plugins.insert(entry.item_id.clone(), PluginModes::of(&entry));
            }
        }
        Err(error) => tracing::debug!(target: "codeg_lib::harness::updates", "[harness] update check: {}", error.detail()),
    }
    installed.retain(|_, revisions| !revisions.is_empty());
    (installed, plugins)
}

struct Read {
    installed: InstalledRevisions,
    plugins: PluginsModes,
    kept: Kept,
    /// The official extension installs among `installed` (the extension
    /// side is told about their answers).
    extensions: Vec<Installed>,
}

impl Read {
    fn items(&self) -> Vec<UpdateItem> {
        model::derive(&self.installed, &self.plugins, &self.kept.answers)
    }
}

impl UpdateChecker {
    /// A checker without a scheduler: reads, and checks when asked.
    pub fn unscheduled(
        paths: Paths,
        harness: Box<dyn Fn() -> Harness + Send + Sync>,
        emitter: EventEmitter,
    ) -> Self {
        Self {
            paths,
            harness,
            emitter,
            gate: tokio::sync::Mutex::new(()),
            checking: AtomicBool::new(false),
            finished: AtomicU64::new(0),
            announced: Mutex::new(None),
            guard: None,
            guard_again: AtomicBool::new(false),
            kicks: None,
            receiver: Mutex::new(None),
            extensions: None,
            self_checks: Mutex::new(None),
        }
    }

    /// With the extension side `hook` (tests: a stand-in installer).
    #[cfg(test)]
    pub fn with_extension_updates(mut self, hook: Arc<dyn ExtensionUpdates>) -> Self {
        self.extensions = Some(hook);
        self
    }

    /// The extension side this checker asks: its own, else the process's.
    fn extension_updates(&self) -> Option<Arc<dyn ExtensionUpdates>> {
        self.extensions
            .clone()
            .or_else(|| EXTENSION_UPDATES.get().cloned())
    }

    /// Adds the official extension installs to what `read` asks about.
    async fn add_extensions(&self, read: &mut Read) {
        let Some(hook) = self.extension_updates() else {
            return;
        };
        let items = hook.official_installs().await;
        for item in &items {
            read.installed
                .entry(item.id.clone())
                .or_default()
                .insert(item.revision);
        }
        read.extensions = items;
    }

    /// Tells the extension side which official extensions this check's
    /// (kept) answers are about.
    async fn tell_extensions(&self, answers: Vec<SrnAnswer>) {
        if answers.is_empty() {
            return;
        }
        if let Some(hook) = self.extension_updates() {
            hook.apply_answers(answers).await;
        }
    }

    /// Starts the self-installed extensions' checks in a task of their own,
    /// unless a round is still running: a slow registry or host holds no
    /// check of SRN, and no look of the scheduler.
    fn spawn_self_checks(&self) {
        let Some(hook) = self.extension_updates() else {
            return;
        };
        let mut running = self
            .self_checks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if running.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        *running = Some(tokio::spawn(async move {
            hook.check_self_installed().await;
        }));
    }

    /// With the plugins guard `guard` (tests: stand-in hosts).
    #[cfg(all(test, unix))]
    pub fn with_guard(mut self, guard: Guard) -> Self {
        self.guard = Some(guard);
        self
    }

    fn kick(&self) {
        if let Some(kicks) = &self.kicks {
            let _ = kicks.send(());
        }
    }

    async fn read(&self) -> Option<Read> {
        let paths = self.paths.clone();
        let mut read = tokio::task::spawn_blocking(move || {
            let (installed, plugins) = read_installed(&paths);
            Read {
                installed,
                plugins,
                kept: store::load(&paths.cache),
                extensions: Vec::new(),
            }
        })
        .await
        .ok()?;
        self.add_extensions(&mut read).await;
        Some(read)
    }

    fn view(&self, read: &Read) -> HarnessUpdates {
        let items = read.items();
        HarnessUpdates {
            enabled: true,
            checking: self.checking.load(Ordering::SeqCst),
            checked_at: read.kept.checked_at,
            attempted_at: read.kept.attempted_at,
            error: read.kept.error.clone(),
            count: model::count(&items),
            items,
        }
    }

    /// `harness_updates`: what the last check says of what is installed now.
    /// No request.
    pub async fn updates(&self) -> Option<HarnessUpdates> {
        if !(self.harness)().enabled() {
            return Some(HarnessUpdates::switched_off());
        }
        let read = self.read().await?;
        Some(self.view(&read))
    }

    /// `harness_check_updates`: check if it is due (see the module docs),
    /// then answer as [`Self::updates`].
    pub async fn check_now(&self, explicit: bool) -> Option<HarnessUpdates> {
        if !(self.harness)().enabled() {
            return Some(HarnessUpdates::switched_off());
        }
        let finished = self.finished.load(Ordering::SeqCst);
        let _gate = self.gate.lock().await;
        let read = self.read().await?;
        let now = now();
        // a check that was running when this was asked for answers it
        let answered_meanwhile = self.finished.load(Ordering::SeqCst) != finished;
        if answered_meanwhile || !asked_due(&read.kept, now, explicit) {
            return Some(self.view(&read));
        }
        let read = self.check(read, now).await?;
        Some(self.view(&read))
    }

    /// Asks about every installed pair, keeps what came of it, lets the
    /// plugins guard act on an answer, and announces what changed. With
    /// nothing installed, asks nothing.
    async fn check(&self, read: Read, now: DateTime<Utc>) -> Option<Read> {
        self.settle(&read);
        let asked = model::pairs(&read.installed);
        if asked.is_empty() {
            return Some(read);
        }
        let harness = (self.harness)();
        if !harness.enabled() {
            return Some(read);
        }
        self.checking.store(true, Ordering::SeqCst);
        let answer = harness.resolve(&asked).await;
        self.checking.store(false, Ordering::SeqCst);
        self.finished.fetch_add(1, Ordering::SeqCst);
        let (outcome, answers) = match answer {
            Ok(resolved) => {
                let mut extension_answers = Vec::new();
                let answers: Vec<Answer> = asked
                    .iter()
                    .zip(resolved)
                    .map(|(asked, resolved)| {
                        if read.extensions.contains(asked) {
                            extension_answers.push(SrnAnswer {
                                asked: asked.clone(),
                                resolved: resolved.clone(),
                            });
                        }
                        Answer::of(asked, resolved)
                    })
                    .collect();
                (
                    Outcome::Answered(answers.clone()),
                    Some((answers, extension_answers)),
                )
            }
            Err(error) => {
                tracing::info!(target: "codeg_lib::harness::updates", "[harness] update check got no answer: {error}");
                (Outcome::Failed(CheckError::from(&error)), None)
            }
        };
        // Merged into the file as it is by now, under its lock: another
        // Codeg on this data directory may have checked meanwhile.
        let path = self.paths.cache.clone();
        let kept = tokio::task::spawn_blocking(move || store::record(&path, now, outcome))
            .await
            .ok()?;
        let mut read = Read { kept, ..read };
        // This check's own answer, and only one that came: a failed check
        // switches nothing off.
        if let Some((answers, extension_answers)) = answers {
            if self.enforce(answers).await {
                read = self.reread(read).await;
            }
            self.tell_extensions(extension_answers).await;
        }
        self.announce(&read);
        Some(read)
    }

    /// The plugins guard on a check's answer. Whether it may have changed
    /// the record. When it could not act on all of it, the scheduler's next
    /// look checks again.
    async fn enforce(&self, answers: Vec<Answer>) -> bool {
        let Some(guard) = &self.guard else {
            return false;
        };
        match guard.enforce(&self.emitter, &answers).await {
            Ok(disabled) => {
                self.guard_again.store(false, Ordering::SeqCst);
                !disabled.is_empty()
            }
            Err(deferred) => {
                tracing::info!(target: "codeg_lib::harness::updates", "[harness] plugins guard deferred: {deferred}");
                self.guard_again.store(true, Ordering::SeqCst);
                true
            }
        }
    }

    /// The records read again, with the answers kept as they are.
    async fn reread(&self, read: Read) -> Read {
        let paths = self.paths.clone();
        match tokio::task::spawn_blocking(move || read_installed(&paths)).await {
            Ok((installed, plugins)) => {
                let mut read = Read {
                    installed,
                    plugins,
                    extensions: Vec::new(),
                    ..read
                };
                self.add_extensions(&mut read).await;
                read
            }
            Err(_) => read,
        }
    }

    /// Takes what the files say now as the baseline, if there is none yet:
    /// the first announcement is measured against it.
    fn settle(&self, read: &Read) {
        let mut announced = self
            .announced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if announced.is_none() {
            *announced = Some(model::summary(&read.items()));
        }
    }

    /// Announces the items whose state changed since the last announcement.
    fn announce(&self, read: &Read) {
        let items = read.items();
        let now = model::summary(&items);
        let before = self
            .announced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .replace(now.clone())
            .unwrap_or_default();
        let item_ids = model::changed_ids(&before, &now);
        if !item_ids.is_empty() {
            emit_event(
                &self.emitter,
                UPDATES_CHANGED_EVENT,
                UpdatesChanged {
                    count: model::count(&items),
                    item_ids,
                },
            );
        }
    }

    /// One look of the scheduler now, and the self-installed extensions'
    /// checks it started, to their end (tests).
    #[cfg(test)]
    pub async fn look(&self) -> DateTime<Utc> {
        let next = self.turn_now().await;
        let started = self
            .self_checks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(task) = started {
            let _ = task.await;
        }
        next
    }

    /// One look of the scheduler, at the moment it gets its turn: a check
    /// that ran while it waited for the gate is earlier than this look, so
    /// what this look asks is never taken for an older answer.
    async fn turn_now(&self) -> DateTime<Utc> {
        // Self-installed extensions follow their own sources, at the same
        // looks (each due once a day, or at once when installed since); in
        // their own task, so a slow registry holds no check of SRN. Also
        // under `CODEG_HARNESS=off`, which closes SRN only (D39 as revised).
        self.spawn_self_checks();
        if !(self.harness)().enabled() {
            return now() + MAX_SLEEP;
        }
        let _gate = self.gate.lock().await;
        self.turn_locked(now()).await
    }

    /// One look of the scheduler at `now` (tests: a moment of their own).
    #[cfg(test)]
    async fn turn(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        if !(self.harness)().enabled() {
            return now + MAX_SLEEP;
        }
        let _gate = self.gate.lock().await;
        self.turn_locked(now).await
    }

    /// One look of the scheduler at `now`, holding the gate: announce what
    /// the records changed, check if due (or if the plugins guard could not
    /// act on the last answer), and say when to look next.
    async fn turn_locked(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let Some(read) = self.read().await else {
            return now + MAX_SLEEP;
        };
        self.settle(&read);
        self.announce(&read);
        // The guard could not act on the last answer: ask again (a pause
        // SpaceRing asked for still holds).
        let guard_again = self.guard_again.load(Ordering::SeqCst)
            && !model::pairs(&read.installed).is_empty()
            && retry_at(&read.kept, now).is_none_or(|at| at <= now);
        if !guard_again && !scheduled_due(&read.installed, &read.kept, now) {
            return next_look(&read.kept, now);
        }
        match self.check(read, now).await {
            Some(read) => next_look(&read.kept, now),
            None => now + MAX_SLEEP,
        }
    }
}

/// The scheduler: a minute after start, then whenever
/// [`UpdateChecker::turn_now`] says, or at once when the records change.
#[codeg_macros::boxed_async]
pub async fn run(checker: Arc<UpdateChecker>) {
    let Some(mut receiver) = checker
        .receiver
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    else {
        return;
    };
    // Switched off, the records of SRN items are not even read (the looks
    // only run the self-installed extensions' checks).
    if (checker.harness)().enabled() {
        if let Some(read) = checker.read().await {
            checker.settle(&read);
        }
    }
    let mut wake = tokio::time::Instant::now() + FIRST_WAIT;
    loop {
        tokio::select! {
            kick = receiver.recv() => if kick.is_none() { return },
            _ = tokio::time::sleep_until(wake) => {}
        }
        while receiver.try_recv().is_ok() {}
        let next = checker.turn_now().await;
        let sleep = (next - Utc::now())
            .to_std()
            .unwrap_or(Duration::ZERO)
            .max(Duration::from_secs(1));
        wake = tokio::time::Instant::now() + sleep;
    }
}
