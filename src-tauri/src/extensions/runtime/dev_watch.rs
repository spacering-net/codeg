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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_extension::ids::{ExtensionId, LinkGeneration};
use codeg_extension::runtime::{DevLinkReload, DevLinkReloadRequest};
use codeg_extension::ExtError;

/// Changes closer together than this become one reload request.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// Directory names whose contents never trigger a reload.
pub const IGNORED_DIRS: &[&str] = &["node_modules", ".git", ".hg", ".svn", ".DS_Store"];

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

/// The watchers of every linked development folder. One per host.
pub struct DevWatcher {
    // Skeleton (R1): read once watching is implemented.
    #[allow(dead_code)]
    reload: Arc<dyn DevLinkReload>,
    #[allow(dead_code)]
    watched: Mutex<BTreeMap<ExtensionId, WatchedFolder>>,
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
    /// replacing an earlier watch of the same extension. Called by the
    /// coordinator when it starts a `Revision::Dev` activation. Must run inside
    /// a Tokio runtime (the debounce task).
    ///
    /// Errors: [`DevWatchError::NotADirectory`], [`DevWatchError::Watch`].
    pub fn watch(
        &self,
        extension: &ExtensionId,
        generation: LinkGeneration,
        folder: &Path,
    ) -> Result<(), DevWatchError> {
        // NOT_IMPLEMENTED(R1)
        let _ = (extension, generation, folder);
        Err(ExtError::not_implemented("R1").into())
    }

    /// Stops watching `extension`'s folder (the link was removed or
    /// replaced). A no-op when it is not watched.
    pub fn unwatch(&self, extension: &ExtensionId) {
        // NOT_IMPLEMENTED(R1)
        let _ = extension;
    }

    /// Whether `extension`'s folder is watched (shown on its list row).
    pub fn is_watching(&self, extension: &ExtensionId) -> bool {
        // NOT_IMPLEMENTED(R1)
        let _ = extension;
        false
    }

    /// Every watched folder.
    pub fn watched(&self) -> Vec<WatchedFolder> {
        // NOT_IMPLEMENTED(R1)
        Vec::new()
    }

    /// Stops every watch (shutdown, the experimental switch turned off).
    pub fn stop_all(&self) {
        // NOT_IMPLEMENTED(R1)
    }

    /// Whether a change of `path` (inside a watched folder) should trigger a
    /// reload: not under one of [`IGNORED_DIRS`].
    pub fn is_relevant_change(folder: &Path, path: &Path) -> bool {
        // NOT_IMPLEMENTED(R1)
        let _ = (folder, path);
        false
    }

    /// Sends one reload request (after the debounce). Exposed for tests of
    /// the debounce task.
    pub fn send_reload(&self, request: DevLinkReloadRequest) {
        // NOT_IMPLEMENTED(R1)
        let _ = request;
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_dev_watch_change_requests_a_reload_for_the_watched_generation() {
        // watch(acme.board, generation 3, tempdir); write a file: the
        // FakeDevLinkReload records one request { extension: acme.board,
        // generation: 3, changed: [that file] }.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_dev_watch_bursts_are_debounced_into_one_request() {
        // Ten writes within 100 ms: exactly one request (paused time past
        // DEBOUNCE).
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_dev_watch_ignores_node_modules_and_git() {
        // is_relevant_change is false under node_modules/ and .git/, true for
        // dist/index.js and codeg-extension.json.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_dev_watch_unwatch_and_rewatch_use_the_new_generation() {
        // unwatch: later writes send nothing; watch again with generation 4:
        // requests carry 4.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_dev_watch_never_restarts_processes_itself() {
        // With a FakeLifecycle wired nowhere: a change produces a
        // DevLinkReload request only; no start or revoke is called.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_dev_watch_missing_folder_is_not_a_directory() {
        // watch on a path that does not exist: NotADirectory.
    }
}
