//! Watching linked development folders (extensions plan §9.3, §11.4.1
//! `DevLinkReload`).
//!
//! Owner after wave 0: R1.
//!
//! The watcher never restarts anything itself: when a linked folder changes
//! it only sends a [`DevLinkReloadRequest`] for the link generation it was
//! started for. The installer (I0) handles the request under the instance's
//! switch ownership: it checks the generation and the grants, then restarts
//! through `ExtensionLifecycle` with a switch token, or drains the old
//! activation and keeps it stopped until the user confirms changed grants.
//!
//! Uses the `notify` crate the root crate already depends on (precedent:
//! `code-map/root.md` §12.5). Changes are debounced ([`DEBOUNCE`]) and paths
//! under [`IGNORED_DIRS`] are ignored, so `npm install` or `git` activity in
//! the folder does not cause a storm of reloads.
//!
//! The folder itself is watched without recursion, and each of its
//! subdirectories recursively, except the ignored ones. On Linux a recursive
//! watch adds one inotify watch per directory, and a `node_modules` tree alone
//! can exhaust the user's limit, so there every directory is watched on its
//! own and ignored names are left out at any depth ([`PER_DIRECTORY`]);
//! elsewhere a recursive watch is cheap (one FSEvents stream on macOS) and a
//! nested ignored directory only has its events dropped. A subdirectory
//! created later is added when its creation is seen (at the top, or on
//! Linux at any depth).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codeg_extension::ids::{ExtensionId, LinkGeneration};
use codeg_extension::runtime::{DevLinkReload, DevLinkReloadRequest};
use codeg_extension::ExtError;
use notify::event::{MetadataKind, ModifyKind};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// Changes closer together than this become one reload request.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// Directory names whose contents never trigger a reload.
pub const IGNORED_DIRS: &[&str] = &["node_modules", ".git", ".hg", ".svn", ".DS_Store"];

/// However busy the folder, a request goes out at least this often while it
/// keeps changing.
const DEBOUNCE_MAX: Duration = Duration::from_secs(3);

/// Events buffered between the platform watcher and the debounce task. When
/// it is full events are dropped, and the next request goes out anyway.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Most changed paths one request carries (they are only for logs).
const MAX_CHANGED_PATHS: usize = 64;

/// Whether the platform watcher costs one watch per directory (inotify):
/// there a recursive watch would also watch every nested ignored directory
/// (`ui/node_modules`), so each directory is watched on its own instead.
const PER_DIRECTORY: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// Most directories one registration reports as not watched: once the
/// system's watches are used up every further one fails, and the rest are
/// only counted.
const MAX_UNWATCHED_NOTED: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a folder could not be watched.
#[derive(Debug, thiserror::Error)]
pub enum DevWatchError {
    /// The folder does not exist or is not a directory.
    #[error("{0} is not a directory")]
    NotADirectory(PathBuf),
    /// The platform watcher failed.
    #[error("watching {path} failed: {message}")]
    Watch {
        /// The folder.
        path: PathBuf,
        /// What went wrong.
        message: String,
    },
    /// Anything else (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(#[from] ExtError),
}

/// Where a watch reports what it could not watch once it is under way (the
/// folder or one of its subdirectories, e.g. the system's inotify watches
/// used up): the coordinator writes it into the extension's log, the one
/// `codeg-cli extension dev` follows (E2E-E L-4), so the developer learns
/// that changes will not reload. Called from the watch's task: must not
/// block.
pub type WatchProblems = Arc<dyn Fn(&str) + Send + Sync>;

/// One watched folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedFolder {
    /// The linked extension.
    pub extension: ExtensionId,
    /// The link generation the watch was started for.
    pub generation: LinkGeneration,
    /// The folder.
    pub folder: PathBuf,
}

/// One running watch.
struct Watch {
    info: WatchedFolder,
    /// Ends its task (and with it the platform watcher).
    stop: CancellationToken,
    /// `true` once the platform watcher is registered.
    ready: watch::Receiver<bool>,
}

/// The watchers of every linked development folder. One per host.
pub struct DevWatcher {
    reload: Arc<dyn DevLinkReload>,
    watched: Mutex<BTreeMap<ExtensionId, Watch>>,
}

impl DevWatcher {
    /// A watcher sending its requests to `reload` (the installer, through the
    /// host's late-bound relay).
    pub fn new(reload: Arc<dyn DevLinkReload>) -> Arc<Self> {
        Arc::new(Self {
            reload,
            watched: Mutex::new(BTreeMap::new()),
        })
    }

    /// Starts watching `folder` for the link of `extension` at `generation`,
    /// replacing an earlier watch of the same extension (a registered one
    /// for the same generation and folder is kept). Called by the
    /// coordinator when it starts a `Revision::Dev` activation. Must run inside
    /// a Tokio runtime (the debounce task).
    ///
    /// Registering the platform watcher walks the folder (blocking I/O), so
    /// it happens on a blocking thread after this returns; a failure there is
    /// logged.
    ///
    /// Errors: [`DevWatchError::NotADirectory`], [`DevWatchError::Watch`].
    pub fn watch(
        &self,
        extension: &ExtensionId,
        generation: LinkGeneration,
        folder: &Path,
    ) -> Result<(), DevWatchError> {
        self.watch_while(
            extension,
            generation,
            folder,
            || true,
            Arc::new(|_: &str| {}),
        )
        .map(|_| ())
    }

    /// [`DevWatcher::watch`], registered only if `still_wanted` (called under
    /// the lock [`DevWatcher::unwatch`] takes) says so; returns whether it
    /// was. The coordinator passes "the activation is still current": an
    /// unlink revokes in the gate before it unwatches, so a start that
    /// overlaps it either sees the revocation here and registers nothing, or
    /// registers first and is then unwatched.
    ///
    /// What cannot be watched once the registration runs goes to `problems`
    /// as well as to Codeg's log (a failure before, the returned error).
    pub fn watch_while(
        &self,
        extension: &ExtensionId,
        generation: LinkGeneration,
        folder: &Path,
        still_wanted: impl FnOnce() -> bool,
        problems: WatchProblems,
    ) -> Result<bool, DevWatchError> {
        if !folder.is_dir() {
            return Err(DevWatchError::NotADirectory(folder.to_path_buf()));
        }
        // A restart of the same link (a reload) keeps the registered watch:
        // walking and registering the folder again would gain nothing.
        {
            let watched = lock(&self.watched);
            if watched.get(extension).is_some_and(|watch| {
                watch.info.generation == generation
                    && watch.info.folder == folder
                    && *watch.ready.borrow()
            }) {
                return Ok(still_wanted());
            }
        }
        // Some platforms (macOS) report the resolved path of a change.
        let canonical = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        let (events_tx, events_rx) = mpsc::channel::<notify::Event>(EVENT_CHANNEL_CAPACITY);
        let overflowed = Arc::new(AtomicBool::new(false));
        let overflow_flag = Arc::clone(&overflowed);
        let shown = folder.display().to_string();
        // The callback runs on the watcher's own thread: it only hands the
        // event over (precedent: `workspace_state`).
        let watcher =
            notify::recommended_watcher(move |result: Result<notify::Event, notify::Error>| {
                match result {
                    Ok(event) => {
                        if let Err(mpsc::error::TrySendError::Full(_)) = events_tx.try_send(event) {
                            overflow_flag.store(true, Ordering::Release);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: "codeg_lib::extensions::runtime",
                            "[extensions] watching the development folder {shown}: {error}"
                        );
                    }
                }
            })
            .map_err(|error| DevWatchError::Watch {
                path: folder.to_path_buf(),
                message: error.to_string(),
            })?;

        let stop = CancellationToken::new();
        let (ready_tx, ready_rx) = watch::channel(false);
        let debounce = Debounce {
            extension: extension.clone(),
            generation,
            roots: vec![canonical.clone(), folder.to_path_buf()],
            reload: Arc::clone(&self.reload),
            overflowed,
        };
        let task_stop = stop.clone();
        tokio::spawn(async move {
            let watcher = Arc::new(Mutex::new(watcher));
            let registering = Arc::clone(&watcher);
            let root = canonical.clone();
            let registered =
                tokio::task::spawn_blocking(move || register(&mut lock(&*registering), &root))
                    .await;
            match registered {
                Ok(Ok(unwatched)) => {
                    for problem in unwatched {
                        (*problems)(&format!(
                            "changes there will not reload the extension: {problem}"
                        ));
                    }
                }
                Ok(Err(error)) => {
                    tracing::warn!(
                        target: "codeg_lib::extensions::runtime",
                        "[extensions] cannot watch the development folder {}: {error}",
                        canonical.display()
                    );
                    (*problems)(&format!(
                        "the development folder {} is not watched, so changes will not \
                         reload the extension: {error}",
                        canonical.display()
                    ));
                    return;
                }
                Err(error) => {
                    tracing::warn!(
                        target: "codeg_lib::extensions::runtime",
                        "[extensions] registering the watch of {} failed: {error}",
                        canonical.display()
                    );
                    return;
                }
            }
            if task_stop.is_cancelled() {
                return;
            }
            let _ = ready_tx.send(true);
            debounce
                .run(events_rx, task_stop, Some(&watcher), &canonical)
                .await;
            // The platform watcher stops when `watcher` is dropped here.
        });

        let previous = {
            let mut watched = lock(&self.watched);
            if !still_wanted() {
                drop(watched);
                // The debounce task (and with it the platform watcher) ends.
                stop.cancel();
                return Ok(false);
            }
            watched.insert(
                extension.clone(),
                Watch {
                    info: WatchedFolder {
                        extension: extension.clone(),
                        generation,
                        folder: folder.to_path_buf(),
                    },
                    stop,
                    ready: ready_rx,
                },
            )
        };
        if let Some(previous) = previous {
            previous.stop.cancel();
        }
        Ok(true)
    }

    /// Stops watching `extension`'s folder (the link was removed or
    /// replaced). A no-op when it is not watched.
    pub fn unwatch(&self, extension: &ExtensionId) {
        let removed = lock(&self.watched).remove(extension);
        if let Some(removed) = removed {
            removed.stop.cancel();
        }
    }

    /// Whether `extension`'s folder is watched (shown on its list row).
    pub fn is_watching(&self, extension: &ExtensionId) -> bool {
        lock(&self.watched).contains_key(extension)
    }

    /// Whether `extension`'s folder is watched and its platform watcher is
    /// registered (changes are seen from then on).
    pub fn is_registered(&self, extension: &ExtensionId) -> bool {
        lock(&self.watched)
            .get(extension)
            .is_some_and(|watch| *watch.ready.borrow())
    }

    /// Every watched folder.
    pub fn watched(&self) -> Vec<WatchedFolder> {
        lock(&self.watched)
            .values()
            .map(|watch| watch.info.clone())
            .collect()
    }

    /// Stops every watch (shutdown, the experimental switch turned off).
    pub fn stop_all(&self) {
        let all = std::mem::take(&mut *lock(&self.watched));
        for watch in all.into_values() {
            watch.stop.cancel();
        }
    }

    /// Whether a change of `path` (inside a watched folder) should trigger a
    /// reload: not under one of [`IGNORED_DIRS`].
    pub fn is_relevant_change(folder: &Path, path: &Path) -> bool {
        let relative = path.strip_prefix(folder).unwrap_or(path);
        !relative.components().any(|component| match component {
            Component::Normal(name) => IGNORED_DIRS
                .iter()
                .any(|ignored| name == OsStr::new(ignored)),
            _ => false,
        })
    }

    /// Sends one reload request (after the debounce). Exposed for tests of
    /// the debounce task.
    pub fn send_reload(&self, request: DevLinkReloadRequest) {
        self.reload.request_reload(request);
    }

    /// Waits until `extension`'s platform watcher is registered; `false` when
    /// it is not watched or registering failed.
    #[cfg(test)]
    async fn wait_ready(&self, extension: &ExtensionId) -> bool {
        let ready = lock(&self.watched)
            .get(extension)
            .map(|watch| watch.ready.clone());
        match ready {
            Some(mut ready) => ready.wait_for(|ready| *ready).await.is_ok(),
            None => false,
        }
    }
}

/// Registers `root` without recursion and each of its subdirectories (not
/// ignored, not a symbolic link) with [`watch_subtree`]. Blocking. Returns,
/// for the directories that could not be watched, what went wrong (logged
/// too).
fn register(watcher: &mut RecommendedWatcher, root: &Path) -> notify::Result<Vec<String>> {
    watcher.watch(root, RecursiveMode::NonRecursive)?;
    let mut unwatched = Unwatched::default();
    for dir in child_dirs(root) {
        watch_subtree(watcher, &dir, &mut unwatched);
    }
    Ok(unwatched.into_problems())
}

/// Watches `top` with everything under it: one recursive watch, or with
/// [`PER_DIRECTORY`] each directory on its own, ignored names left out at
/// any depth ([`watch_tree`]).
fn watch_subtree(watcher: &mut RecommendedWatcher, top: &Path, unwatched: &mut Unwatched) {
    if PER_DIRECTORY {
        watch_tree(
            &mut |dir| watcher.watch(dir, RecursiveMode::NonRecursive),
            top,
            unwatched,
        );
    } else if let Err(error) = watcher.watch(top, RecursiveMode::Recursive) {
        unwatched.note(top, &error);
    }
}

/// Calls `watch` for `top` and each directory under it (not ignored, not a
/// symbolic link). One that fails is noted and its contents are skipped.
/// Blocking.
fn watch_tree(
    watch: &mut dyn FnMut(&Path) -> notify::Result<()>,
    top: &Path,
    unwatched: &mut Unwatched,
) {
    let mut pending = vec![top.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if let Err(error) = watch(&dir) {
            unwatched.note(&dir, &error);
            continue;
        }
        pending.extend(child_dirs(&dir));
    }
}

/// The subdirectories of `dir` that are watched: not ignored, not a
/// symbolic link. Blocking.
fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !is_ignored_name(&entry.file_name())
        })
        .map(|entry| entry.path())
        .collect()
}

/// The directories a registration could not watch (the first
/// [`MAX_UNWATCHED_NOTED`], logged), and how many more.
#[derive(Default)]
struct Unwatched {
    noted: Vec<String>,
    more: usize,
}

impl Unwatched {
    fn note(&mut self, dir: &Path, error: &notify::Error) {
        if self.noted.len() >= MAX_UNWATCHED_NOTED {
            self.more += 1;
            return;
        }
        tracing::warn!(
            target: "codeg_lib::extensions::runtime",
            "[extensions] cannot watch {}: {error}",
            dir.display()
        );
        self.noted
            .push(format!("cannot watch {}: {error}", dir.display()));
    }

    fn into_problems(mut self) -> Vec<String> {
        if self.more > 0 {
            self.noted
                .push(format!("{} more directories cannot be watched", self.more));
        }
        self.noted
    }
}

fn is_ignored_name(name: &OsStr) -> bool {
    IGNORED_DIRS
        .iter()
        .any(|ignored| name == OsStr::new(ignored))
}

/// Whether an event of this kind may bring a directory that is not watched
/// yet: a creation, or a rename (one moved in arrives as its new name; a
/// path that is not a directory, such as the old name, is skipped).
fn may_add_dir(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
    )
}

/// Whether an event of this kind is a change at all (opening or reading a
/// file is not).
fn is_change(kind: &EventKind) -> bool {
    !matches!(
        kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime))
    )
}

/// The debounce task of one watch.
struct Debounce {
    extension: ExtensionId,
    generation: LinkGeneration,
    /// The folder as resolved and as given: event paths start with one.
    roots: Vec<PathBuf>,
    reload: Arc<dyn DevLinkReload>,
    /// Set by the watcher's callback when the channel was full.
    overflowed: Arc<AtomicBool>,
}

impl Debounce {
    /// Collects relevant changes until the folder has been quiet for
    /// [`DEBOUNCE`] (or at most [`DEBOUNCE_MAX`] after the first), then sends
    /// one request with them. Ends when `stop` fires or the watcher is gone.
    /// With `watcher`, a directory created at the top of `root` is added to
    /// the watch.
    async fn run(
        self,
        mut events: mpsc::Receiver<notify::Event>,
        stop: CancellationToken,
        watcher: Option<&Arc<Mutex<RecommendedWatcher>>>,
        root: &Path,
    ) {
        let mut changed: Vec<PathBuf> = Vec::new();
        let mut pending = false;
        let mut quiet_at: Option<tokio::time::Instant> = None;
        let mut flush_by: Option<tokio::time::Instant> = None;
        loop {
            let due = match (quiet_at, flush_by) {
                (Some(quiet), Some(latest)) => Some(quiet.min(latest)),
                (quiet, latest) => quiet.or(latest),
            };
            tokio::select! {
                () = stop.cancelled() => break,
                event = events.recv() => {
                    let Some(event) = event else {
                        break;
                    };
                    if let Some(watcher) = watcher {
                        watch_new_dirs(watcher, root, &event);
                    }
                    let lost_some = self.overflowed.swap(false, Ordering::AcqRel);
                    let relevant: Vec<PathBuf> = if is_change(&event.kind) {
                        event
                            .paths
                            .into_iter()
                            .filter(|path| self.is_relevant(path))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    if relevant.is_empty() && !lost_some {
                        continue;
                    }
                    for path in relevant {
                        if changed.len() < MAX_CHANGED_PATHS && !changed.contains(&path) {
                            changed.push(path);
                        }
                    }
                    pending = true;
                    let now = tokio::time::Instant::now();
                    quiet_at = Some(now + DEBOUNCE);
                    if flush_by.is_none() {
                        flush_by = Some(now + DEBOUNCE_MAX);
                    }
                }
                () = sleep_until(due), if pending => {
                    pending = false;
                    quiet_at = None;
                    flush_by = None;
                    if stop.is_cancelled() {
                        break;
                    }
                    self.reload.request_reload(DevLinkReloadRequest {
                        extension: self.extension.clone(),
                        generation: self.generation,
                        changed: std::mem::take(&mut changed),
                    });
                }
            }
        }
    }

    fn is_relevant(&self, path: &Path) -> bool {
        let root = self
            .roots
            .iter()
            .find(|root| path.starts_with(root))
            .or_else(|| self.roots.first());
        match root {
            Some(root) => DevWatcher::is_relevant_change(root, path),
            None => true,
        }
    }
}

/// Adds a directory just created or moved in under `root` to the watch
/// (the registration only covered the ones that existed): one at the top,
/// or with [`PER_DIRECTORY`] one at any depth (only watched directories
/// report it), with what it already holds. Nothing under an ignored name.
/// Its registration is blocking I/O, so it runs on a blocking thread.
fn watch_new_dirs(watcher: &Arc<Mutex<RecommendedWatcher>>, root: &Path, event: &notify::Event) {
    if !may_add_dir(&event.kind) {
        return;
    }
    for path in &event.paths {
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let depth = relative.components().count();
        let wanted = if PER_DIRECTORY {
            depth >= 1
        } else {
            depth == 1
        };
        if !wanted || !DevWatcher::is_relevant_change(root, path) || !path.is_dir() {
            continue;
        }
        let watcher = Arc::clone(watcher);
        let path = path.clone();
        tokio::task::spawn_blocking(move || {
            // Only logged: the registration's report went out already.
            watch_subtree(&mut lock(&*watcher), &path, &mut Unwatched::default());
        });
    }
}

/// Sleeps until `at`; pending forever without one.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_extension::testing::{ext_id, FakeDevLinkReload, FakeLifecycle};
    use notify::event::{CreateKind, DataChange};

    use super::*;

    /// How long a test waits for the platform watcher before failing.
    const PATIENCE: Duration = Duration::from_secs(20);

    /// Records every request and wakes the test that waits for one.
    struct Requests {
        recorded: Arc<FakeDevLinkReload>,
        arrived: mpsc::UnboundedSender<DevLinkReloadRequest>,
    }

    impl DevLinkReload for Requests {
        fn request_reload(&self, request: DevLinkReloadRequest) {
            self.recorded.request_reload(request.clone());
            let _ = self.arrived.send(request);
        }
    }

    fn watcher_with_requests() -> (
        Arc<DevWatcher>,
        Arc<FakeDevLinkReload>,
        mpsc::UnboundedReceiver<DevLinkReloadRequest>,
    ) {
        let recorded = FakeDevLinkReload::new();
        let (arrived, requests) = mpsc::unbounded_channel();
        let watcher = DevWatcher::new(Arc::new(Requests {
            recorded: Arc::clone(&recorded),
            arrived,
        }));
        (watcher, recorded, requests)
    }

    async fn next_request(
        requests: &mut mpsc::UnboundedReceiver<DevLinkReloadRequest>,
    ) -> DevLinkReloadRequest {
        tokio::time::timeout(PATIENCE, requests.recv())
            .await
            .expect("a reload request")
            .expect("the watcher is alive")
    }

    fn written(path: PathBuf) -> notify::Event {
        notify::Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
    }

    #[tokio::test]
    async fn runtime_dev_watch_change_requests_a_reload_for_the_watched_generation() {
        let (watcher, _recorded, mut requests) = watcher_with_requests();
        let folder = tempfile::tempdir().expect("tempdir");
        let board = ext_id("acme.board");
        watcher
            .watch(&board, LinkGeneration::new(3), folder.path())
            .expect("watch");
        assert!(watcher.wait_ready(&board).await);
        assert_eq!(
            watcher.watched(),
            [WatchedFolder {
                extension: board.clone(),
                generation: LinkGeneration::new(3),
                folder: folder.path().to_path_buf(),
            }]
        );

        std::fs::write(folder.path().join("index.js"), "export {}").expect("write");
        let request = next_request(&mut requests).await;
        assert_eq!(request.extension, board);
        assert_eq!(request.generation, LinkGeneration::new(3));
        assert!(
            request
                .changed
                .iter()
                .any(|path| path.file_name() == Some(OsStr::new("index.js"))),
            "{:?}",
            request.changed
        );
        watcher.stop_all();
        assert!(!watcher.is_watching(&board));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_dev_watch_bursts_are_debounced_into_one_request() {
        let recorded = FakeDevLinkReload::new();
        let root = PathBuf::from("/links/acme.board");
        let debounce = Debounce {
            extension: ext_id("acme.board"),
            generation: LinkGeneration::new(3),
            roots: vec![root.clone()],
            reload: recorded.clone(),
            overflowed: Arc::new(AtomicBool::new(false)),
        };
        let (events, receiver) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let stop = CancellationToken::new();
        let task_stop = stop.clone();
        let task_root = root.clone();
        let task = tokio::spawn(async move {
            debounce.run(receiver, task_stop, None, &task_root).await;
        });

        // Ten writes within 100 ms, one of them under node_modules.
        for n in 0..10 {
            let path = if n == 5 {
                root.join("node_modules").join("dep.js")
            } else {
                root.join("dist").join(format!("chunk{n}.js"))
            };
            events.send(written(path)).await.expect("send");
            tokio::time::advance(Duration::from_millis(10)).await;
        }
        tokio::task::yield_now().await;
        assert!(recorded.requests().is_empty(), "still within the debounce");

        tokio::time::advance(DEBOUNCE + Duration::from_millis(10)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        let sent = recorded.requests();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].generation, LinkGeneration::new(3));
        assert_eq!(sent[0].changed.len(), 9);
        assert!(sent[0]
            .changed
            .iter()
            .all(|path| !path.starts_with(root.join("node_modules"))));

        stop.cancel();
        task.await.expect("the debounce task ends");
    }

    #[test]
    fn runtime_dev_watch_ignores_node_modules_and_git() {
        let folder = Path::new("/links/acme.board");
        assert!(!DevWatcher::is_relevant_change(
            folder,
            &folder
                .join("node_modules")
                .join("left-pad")
                .join("index.js")
        ));
        assert!(!DevWatcher::is_relevant_change(
            folder,
            &folder.join(".git").join("HEAD")
        ));
        assert!(!DevWatcher::is_relevant_change(
            folder,
            &folder.join("dist").join("node_modules").join("x.js")
        ));
        assert!(DevWatcher::is_relevant_change(
            folder,
            &folder.join("dist").join("index.js")
        ));
        assert!(DevWatcher::is_relevant_change(
            folder,
            &folder.join("codeg-extension.json")
        ));
        // A folder that itself lives under `node_modules` is watched as usual.
        let nested = Path::new("/work/node_modules/acme-board");
        assert!(DevWatcher::is_relevant_change(
            nested,
            &nested.join("index.js")
        ));
        assert!(!is_change(&EventKind::Access(
            notify::event::AccessKind::Any
        )));
        assert!(is_change(&EventKind::Create(CreateKind::File)));
        // A directory moved in is added like a created one.
        assert!(may_add_dir(&EventKind::Create(CreateKind::Folder)));
        assert!(may_add_dir(&EventKind::Modify(ModifyKind::Name(
            notify::event::RenameMode::To
        ))));
        assert!(may_add_dir(&EventKind::Modify(ModifyKind::Name(
            notify::event::RenameMode::Both
        ))));
        assert!(!may_add_dir(&EventKind::Modify(ModifyKind::Data(
            DataChange::Content
        ))));
    }

    #[tokio::test]
    async fn runtime_dev_watch_unwatch_and_rewatch_use_the_new_generation() {
        let (watcher, recorded, mut requests) = watcher_with_requests();
        let folder = tempfile::tempdir().expect("tempdir");
        let board = ext_id("acme.board");
        watcher
            .watch(&board, LinkGeneration::new(3), folder.path())
            .expect("watch");
        assert!(watcher.wait_ready(&board).await);

        watcher.unwatch(&board);
        assert!(!watcher.is_watching(&board));
        assert!(watcher.watched().is_empty());
        std::fs::write(folder.path().join("before.js"), "1").expect("write");

        watcher
            .watch(&board, LinkGeneration::new(4), folder.path())
            .expect("watch again");
        assert!(watcher.wait_ready(&board).await);
        std::fs::write(folder.path().join("after.js"), "2").expect("write");
        let request = next_request(&mut requests).await;
        assert_eq!(request.generation, LinkGeneration::new(4));
        assert!(recorded
            .requests()
            .iter()
            .all(|request| request.generation == LinkGeneration::new(4)));
        watcher.stop_all();
    }

    #[tokio::test]
    async fn runtime_dev_watch_never_restarts_processes_itself() {
        // The lifecycle is wired nowhere: the watcher has no way to it, and
        // only the reload request comes out of a change.
        let lifecycle = FakeLifecycle::new();
        let (watcher, recorded, mut requests) = watcher_with_requests();
        let folder = tempfile::tempdir().expect("tempdir");
        let board = ext_id("acme.board");
        watcher
            .watch(&board, LinkGeneration::new(1), folder.path())
            .expect("watch");
        assert!(watcher.wait_ready(&board).await);

        std::fs::create_dir(folder.path().join("dist")).expect("mkdir");
        std::fs::write(folder.path().join("dist").join("index.js"), "x").expect("write");
        let request = next_request(&mut requests).await;
        assert_eq!(request.extension, board);
        assert!(!recorded.requests().is_empty());
        assert!(lifecycle.calls().is_empty());

        // `send_reload` is the same request path, and nothing else.
        watcher.send_reload(DevLinkReloadRequest {
            extension: board.clone(),
            generation: LinkGeneration::new(1),
            changed: Vec::new(),
        });
        let sent = next_request(&mut requests).await;
        assert!(sent.changed.is_empty());
        assert!(lifecycle.calls().is_empty());
        watcher.stop_all();
    }

    #[test]
    fn runtime_dev_watch_tree_leaves_out_ignored_directories_at_any_depth() {
        let folder = tempfile::tempdir().expect("tempdir");
        let root = folder.path();
        for dir in [
            "src/lib",
            "ui/node_modules/react",
            "ui/src",
            ".git/objects",
            "broken/deep",
        ] {
            std::fs::create_dir_all(root.join(dir)).expect("mkdir");
        }
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut unwatched = Unwatched::default();
        for top in child_dirs(root) {
            watch_tree(
                &mut |dir| {
                    seen.push(dir.to_path_buf());
                    if dir.ends_with("broken") {
                        Err(notify::Error::generic("no watches left"))
                    } else {
                        Ok(())
                    }
                },
                &top,
                &mut unwatched,
            );
        }
        seen.sort();
        let expected: Vec<PathBuf> = ["broken", "src", "src/lib", "ui", "ui/src"]
            .iter()
            .map(|dir| root.join(dir))
            .collect();
        // Not `ui/node_modules` nor `.git`, and nothing under the directory
        // that could not be watched.
        assert_eq!(seen, expected);
        let problems = unwatched.into_problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("broken"), "{problems:?}");
    }

    #[test]
    fn runtime_dev_watch_reports_only_the_first_unwatched_directories() {
        let mut unwatched = Unwatched::default();
        let error = notify::Error::generic("no watches left");
        for n in 0..MAX_UNWATCHED_NOTED + 3 {
            unwatched.note(Path::new(&format!("/links/acme/d{n}")), &error);
        }
        let problems = unwatched.into_problems();
        assert_eq!(problems.len(), MAX_UNWATCHED_NOTED + 1);
        assert_eq!(
            problems.last().map(String::as_str),
            Some("3 more directories cannot be watched")
        );
    }

    #[tokio::test]
    async fn runtime_dev_watch_restart_of_the_same_link_keeps_the_watch() {
        let (watcher, _recorded, mut requests) = watcher_with_requests();
        let folder = tempfile::tempdir().expect("tempdir");
        let board = ext_id("acme.board");
        let stop_of = |watcher: &DevWatcher| {
            lock(&watcher.watched)
                .get(&board)
                .map(|watch| watch.stop.clone())
                .expect("watched")
        };
        watcher
            .watch(&board, LinkGeneration::new(3), folder.path())
            .expect("watch");
        assert!(watcher.wait_ready(&board).await);
        let first = stop_of(&watcher);

        // The same generation and folder: kept as it is.
        assert!(watcher
            .watch_while(
                &board,
                LinkGeneration::new(3),
                folder.path(),
                || true,
                Arc::new(|_: &str| {}),
            )
            .expect("watch again"));
        assert!(!first.is_cancelled());
        assert!(watcher.is_registered(&board));
        std::fs::write(folder.path().join("index.js"), "1").expect("write");
        assert_eq!(
            next_request(&mut requests).await.generation,
            LinkGeneration::new(3)
        );

        // A new generation replaces it.
        watcher
            .watch(&board, LinkGeneration::new(4), folder.path())
            .expect("watch the new link");
        assert!(first.is_cancelled());
        watcher.stop_all();
    }

    /// With per-directory watches, a directory moved in from elsewhere is
    /// registered like a created one: changes inside it reload.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[tokio::test]
    async fn runtime_dev_watch_sees_changes_in_a_directory_moved_in() {
        let (watcher, _recorded, mut requests) = watcher_with_requests();
        let folder = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(folder.path().join("src")).expect("mkdir");
        std::fs::create_dir_all(outside.path().join("lib").join("deep")).expect("mkdir");
        let board = ext_id("acme.board");
        watcher
            .watch(&board, LinkGeneration::new(1), folder.path())
            .expect("watch");
        assert!(watcher.wait_ready(&board).await);

        std::fs::rename(
            outside.path().join("lib"),
            folder.path().join("src").join("lib"),
        )
        .expect("move in");
        // Its registration runs on a blocking thread: write until a change
        // inside it is reported.
        let target = folder
            .path()
            .join("src")
            .join("lib")
            .join("deep")
            .join("x.js");
        let seen = tokio::time::timeout(PATIENCE, async {
            loop {
                std::fs::write(&target, "x").expect("write");
                let Ok(request) =
                    tokio::time::timeout(Duration::from_secs(1), requests.recv()).await
                else {
                    continue;
                };
                let request = request.expect("the watcher is alive");
                if request
                    .changed
                    .iter()
                    .any(|path| path.file_name() == Some(OsStr::new("x.js")))
                {
                    break;
                }
            }
        })
        .await;
        assert!(seen.is_ok(), "a change inside the moved-in directory");
        watcher.stop_all();
    }

    #[test]
    fn runtime_dev_watch_missing_folder_is_not_a_directory() {
        let (watcher, _recorded, _requests) = watcher_with_requests();
        let folder = tempfile::tempdir().expect("tempdir");
        let missing = folder.path().join("missing");
        let error = watcher
            .watch(&ext_id("acme.board"), LinkGeneration::new(1), &missing)
            .expect_err("no such folder");
        assert!(
            matches!(&error, DevWatchError::NotADirectory(path) if path == &missing),
            "{error:?}"
        );
        let file = folder.path().join("file.txt");
        std::fs::write(&file, "x").expect("write");
        let error = watcher
            .watch(&ext_id("acme.board"), LinkGeneration::new(1), &file)
            .expect_err("a file");
        assert!(
            matches!(error, DevWatchError::NotADirectory(_)),
            "{error:?}"
        );
        assert!(!watcher.is_watching(&ext_id("acme.board")));
    }
}
