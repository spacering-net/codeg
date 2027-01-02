//! Agent readiness (DESIGN §8, §16.5; task B7): one [`ReadinessSnapshot`]
//! per source — can it launch, and if not, the one fix — kept current and
//! published as `agent-readiness-changed`.
//!
//! - **Which sources.** Every kind's own settings, whether or not they are in
//!   its list: their snapshot is also the agent's, with what is installed
//!   (the agent list's `ensure_defaults` set: the built-ins, then the custom
//!   agents). And the added sources that aren't deleted; one still being
//!   signed in to is checked when asked for, and in no list.
//! - **What is looked at.** For Claude Code, Codex, OpenCode and Pi, B6's
//!   runtime store and detection; for every other agent, the existing ACP status,
//!   preflight and install pipeline. The floor and tested versions come from
//!   the catalog and the compatibility manifest.
//! - **Launch state, in order:** disabled (only what is installed, or not
//!   looked at yet) → not installed → needs a runtime → too old → broken →
//!   needs sign-in (only when a probe answered `signed_out`, never for
//!   `unknown`) → ready; `checking` while a detection runs. Each blocked
//!   state carries one [`ReadinessFix`].
//! - **Installing turns an agent on** that wasn't there before, in the
//!   install job itself: a page closed meanwhile doesn't leave it installed
//!   and off.
//! - **Sign-in.** A source with a key is signed in while the key is there; no
//!   login is looked for ([`SourceAuth`]). A kind whose own settings hold
//!   nothing is signed out. The others are asked by their kind's probe.
//! - **Sign-in probes** run on demand only: an instance's first check, a
//!   refresh, after an install. An ACP agent with `auth/status` tells its
//!   sign-in whenever it is connected ([`report_auth`]); a probe can't ask it
//!   without starting it. Never on a timer, never on a manifest change:
//!   a manifest change classifies every instance again from what is known.
//! - **Order.** A check somebody waits for has slots of its own and doesn't
//!   queue behind the pass over all agents. Checks are numbered: what a newer
//!   one found stands when an older one takes longer.
//! - **Upgrades.** Codeg's own copies of the native CLIs follow their
//!   vendors' releases ([`ReadinessService::spawn_upgrade_loop`], DESIGN §4),
//!   while an agent that is on runs one. One that can't run any more (below
//!   this release's floor, or marked broken) is replaced by the recommended
//!   version: after the first pass, when the manifest changes, and with every
//!   look for upgrades.
//! - **Onboarding.** After the first complete pass (no built-in default
//!   instance still `checking`), onboarding's agent pass runs once.
//! - **Old adapters.** After that pass, once per installation, an agent that is
//!   on, has the npm package that earlier releases ran it through and no CLI
//!   that can run gets Codeg's copy by itself.
//!
//! The pieces it reads and drives are small traits ([`seams`]) so the tests
//! run on fakes; [`ReadinessService::production`] fills them for the app.

mod classify;
mod production;
mod seams;
mod service;
mod settings;
mod update_run;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use codeg_protocol::agent::AgentInstanceId;

use crate::agents::manifest::{ManifestStore, PINNED_KEYS};
use crate::db::error::DbError;

pub use classify::CREDENTIAL_EXPIRY_WARNING_DAYS;
pub use production::{
    DbLaunchResolver, DbSettler, ExistingAcp, GlobalSharedFolders, Inert, ManifestCompat,
    RuntimeNatives,
};
pub(crate) use production::detected_path;
pub use seams::{
    install_shared_folders, register_auth_probe, AcpRuntime, AgentSettler, AuthProbes,
    CompatView, Detected, InstallFailure, LaunchResolver, MissingRuntime, NativeRuntime,
    NoSharedFolders, SharedFolders, SourceAuth, UpdateRun, UpdateTerminal, UpgradeFailure,
    UsedCopy,
};
pub(crate) use service::{
    agent_installed, agent_removing, agent_replacing, credentials_saved, report_auth,
    settings_changed, switched, works_again,
};
pub use service::{
    default_copy, InstanceDiagnostics, InstanceInstallPlan, ReadinessDeps, ReadinessService,
    MAX_ASKED_EVALUATIONS, MAX_CONCURRENT_EVALUATIONS, READINESS_CHANGED_EVENT,
};
pub use settings::{load as load_binary_settings, BinarySettings, BINARY_SETTINGS_KEY};
pub use update_run::{update_terminal_id, PtyUpdateTerminal};

/// The compatibility manifest's cache, in Codeg's data folder.
pub const COMPAT_MANIFEST_FILE: &str = "agent-compat-manifest.json";

/// How often the compatibility manifest is fetched again.
pub const COMPAT_MANIFEST_REFRESH_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// When Codeg's copies of the native CLIs are first checked for a release to
/// upgrade to: once the first pass has had time to say which are in use.
pub const MANAGED_UPGRADE_FIRST_CHECK: Duration = Duration::from_secs(2 * 60);

/// How often they are checked after that.
pub const MANAGED_UPGRADE_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// What an install the user stopped answers. The settings page knows it by
/// this text (`isInstallCancelled`) and shows no failure.
pub const INSTALL_CANCELLED: &str = "the install was cancelled";

/// What a readiness call can fail with. Local paths stay in the messages.
#[derive(Debug, thiserror::Error)]
pub enum ReadinessError {
    #[error("there is no agent instance {0}")]
    UnknownInstance(AgentInstanceId),
    #[error("{0}")]
    Unsupported(String),
    /// A runtime Codeg doesn't install; the user installs it from `url`.
    #[error("Codeg doesn't install {runtime}; install it from {url}")]
    RuntimeInstallUnsupported { runtime: String, url: String },
    #[error("{} is not an executable file", .0.display())]
    NotExecutable(PathBuf),
    #[error("{0}")]
    Failed(String),
    /// The user stopped the install.
    #[error("{}", INSTALL_CANCELLED)]
    Cancelled,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The compatibility manifest in force: the cache in `data_dir` if it
/// verifies and is newer than the bundled one, else the bundled one. Reads
/// one file; never touches the network.
pub fn load_compat_manifest(data_dir: &Path) -> Arc<ManifestStore> {
    ManifestStore::load(data_dir.join(COMPAT_MANIFEST_FILE), PINNED_KEYS)
}

static RUNNING: OnceLock<Arc<ReadinessService>> = OnceLock::new();

/// The process's service, once [`start`] ran: what the agent commands
/// (install, uninstall, detection, status) go through for the native CLIs.
/// `None` in tests and in processes that run no agents.
pub fn running() -> Option<Arc<ReadinessService>> {
    RUNNING.get().cloned()
}

/// Startup, in both runtimes (inside the tokio runtime): fetch the manifest
/// in the background every [`COMPAT_MANIFEST_REFRESH_EVERY`], with a new
/// `client` each time, start the service's first pass, its manifest
/// subscription and the upgrades of Codeg's own copies (every
/// [`MANAGED_UPGRADE_EVERY`]), and make it onboarding's readiness source and
/// [`running`]. Returns at once: nothing here waits on the network.
pub fn start(
    service: &Arc<ReadinessService>,
    manifest: &Arc<ManifestStore>,
    client: fn() -> reqwest::Client,
) {
    let _ = RUNNING.set(Arc::clone(service));
    // The loop runs for the life of the process.
    drop(manifest.spawn_refresh_loop(client, COMPAT_MANIFEST_REFRESH_EVERY));
    service.start(Some(manifest.subscribe()));
    service.spawn_upgrade_loop(MANAGED_UPGRADE_FIRST_CHECK, MANAGED_UPGRADE_EVERY);
    crate::commands::onboarding::set_readiness_source(service.clone());
}

