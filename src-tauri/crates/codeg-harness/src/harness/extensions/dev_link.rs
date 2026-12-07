//! Local development links (extensions plan §9.3, §3.2 "本地开发链接用单独的
//! 命名空间", §3.3 "本地开发"; §11.4.1 `DevLinkReload`). Stream I0.
//!
//! A linked folder runs as `dev:<id>` with its own data, settings and
//! secrets. Links live in memory only ([`DevLinks`]): they do not survive a
//! restart, are not checked for updates and are not backed up.
//!
//! - [`link`]: inspects the folder (a valid package); without consent, or
//!   when the consent sent is not the folder's grant fingerprint
//!   (`codeg_extension::grants::grants_sha256`: code changes need no new
//!   consent, grant changes do), answers `ConsentRequired`. With it: refuses
//!   an id pending cleanup; takes switch ownership of `dev:<id>`; pauses an
//!   enabled installed copy of the id (its `PauseForDevLink` stop intent is
//!   written first, then it is drained); bumps the link generation; runs
//!   the activation entry point. The coordinator starts R1's folder watcher
//!   when it starts a `Revision::Dev` activation.
//! - [`queue_reload`] / [`run_reload_worker`] / [`handle_reload`]: R1's
//!   watcher only sends requests. Each is handled under switch ownership of
//!   `dev:<id>`: a request for another link generation is dropped; changed
//!   grants drain the activation and wait for the user's confirmation
//!   (`consent_required` on the row); otherwise the old activation is
//!   drained and a new one started with a fresh token.
//! - [`unlink`]: takes ownership over, drains `dev:<id>`, forgets the link,
//!   resumes the paused installed copy (clears its intent, activates it).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use codeg_extension::cli_wire::{DevLinkResponse, DevUnlinkResponse};
use codeg_extension::grants::GrantDiff;
use codeg_extension::ids::{ActivationRef, ConsentSha256, ExtensionId};
use codeg_extension::install::DevLinkRecord;
use codeg_extension::manifest::{HostCompat, LoadedPackage};
use codeg_extension::runtime::DevLinkReloadRequest;
use codeg_extension::ExtError;
use tokio::sync::mpsc;

use super::{ExtensionsCtx, InstallError};

/// One development link.
#[derive(Debug, Clone, PartialEq)]
pub struct DevLinkState {
    /// The link (generation, confirmed grants, paused copy, settings).
    pub record: DevLinkRecord,
    /// The grants changed in a reload; stopped until the user confirms.
    pub consent_required: bool,
    /// When it last reloaded (ms since the epoch).
    pub reloaded_at_ms: Option<u64>,
    /// The "answer permissions automatically" switch of `dev:<id>`.
    pub auto_answer_permissions: bool,
}

/// Every development link, by extension id.
#[derive(Debug, Default)]
pub struct DevLinks {
    /// The links.
    pub links: Mutex<BTreeMap<ExtensionId, DevLinkState>>,
    /// The last link generation handed out (generations never repeat in a
    /// process, across ids).
    pub last_generation: AtomicU64,
}

/// Reload requests from R1's watcher, waiting for the worker.
#[derive(Debug)]
pub struct ReloadQueue {
    /// Where [`queue_reload`] puts requests.
    pub sender: mpsc::UnboundedSender<DevLinkReloadRequest>,
    /// Taken by [`run_reload_worker`] when it starts.
    pub receiver: Mutex<Option<mpsc::UnboundedReceiver<DevLinkReloadRequest>>>,
}

impl Default for ReloadQueue {
    fn default() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender,
            receiver: Mutex::new(Some(receiver)),
        }
    }
}

/// What a reload did.
#[derive(Debug, Clone, PartialEq)]
pub enum ReloadOutcome {
    /// Restarted with a new activation.
    Restarted {
        /// The new activation.
        activation: ActivationRef,
    },
    /// The request was for another link generation (re-linked or
    /// unlinked); dropped.
    Stale,
    /// The grants changed: drained, waiting for the user to confirm.
    ConsentRequired {
        /// What changed.
        changes: GrantDiff,
    },
    /// The folder is no longer a valid package, or the start failed:
    /// drained and stopped.
    Stopped {
        /// Why.
        message: String,
    },
}

/// The current links.
pub fn records(ctx: &Arc<ExtensionsCtx>) -> Vec<DevLinkRecord> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Vec::new()
}

/// Reads and checks the folder as a package (execute bits from disk, no
/// size limits). Blocking.
pub fn inspect_folder(host: &HostCompat, path: &Path) -> Result<LoadedPackage, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (host, path);
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::dev_link`.
pub async fn link(
    ctx: &Arc<ExtensionsCtx>,
    path: &Path,
    consent: Option<&ConsentSha256>,
) -> Result<DevLinkResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, path, consent);
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::dev_unlink`.
pub async fn unlink(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Result<DevUnlinkResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, id);
    Err(ExtError::not_implemented("I0").into())
}

/// Queues a reload request (the `DevLinkReload` implementation).
/// Synchronous, never blocks; bursts may be coalesced by the worker.
pub fn queue_reload(ctx: &Arc<ExtensionsCtx>, request: DevLinkReloadRequest) {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, request);
}

/// Handles queued reloads one at a time until `ctx.shutdown` fires.
/// Spawned by `transition::startup`.
pub async fn run_reload_worker(ctx: Arc<ExtensionsCtx>) {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
}

/// One reload, under switch ownership of `dev:<extension>`.
pub async fn handle_reload(
    ctx: &Arc<ExtensionsCtx>,
    request: DevLinkReloadRequest,
) -> Result<ReloadOutcome, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, request);
    Err(ExtError::not_implemented("I0").into())
}

/// The folder of a link, absolute and canonical; refuses a relative path
/// or one that is not a directory ([`InstallError::InvalidRequest`]).
pub fn checked_folder(path: &Path) -> Result<PathBuf, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = path;
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_first_link_needs_consent() {
        // link without consent: ConsentRequired with a preview whose
        // consentSha256 is the grants fingerprint; link again with it:
        // Linked { instance: dev:<id>, generation 1 }.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_hot_reload_restarts_without_new_consent() {
        // §11.10 本地开发 "热重载生效": change dist/index.js and send a
        // reload for the current generation: the old activation is drained,
        // FakeLifecycle.start is called again with a new token, no consent
        // asked.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_grant_change_on_reload_needs_confirmation() {
        // §11.10 指纹 "本地开发…授权变化要": add a capability and reload:
        // ConsentRequired, the activation drained, the row shows
        // consent_required; linking again with the new consent restarts it.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_stale_generation_reload_is_dropped() {
        // Re-link (generation 2), then a reload for generation 1: Stale;
        // nothing restarts.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_pauses_and_resumes_the_installed_copy() {
        // An enabled installed acme.board: linking writes PauseForDevLink
        // then drains it; unlink clears the intent and starts it again.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_uses_its_own_namespace() {
        // dev:<id> data, settings and secrets are separate from the
        // installed copy's (layout data/dev/<id>, settings/dev/<id>, secret
        // accounts `dev:<id>:<key>`).
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_unlink_during_reload_never_restarts() {
        // A reload in progress when unlink takes ownership over: the reload
        // gives up (token revoked) and nothing runs for dev:<id> afterwards.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn dev_link_relative_or_missing_folder_is_refused() {
        // A relative path or a missing directory: InvalidRequest.
    }
}
