//! What the service reads and drives, as small traits: the production
//! implementations are in [`super::production`], the tests' fakes in
//! `readiness::tests`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use async_trait::async_trait;
use codeg_protocol::agent::{AgentInstanceId, BinarySource, ResolvedLaunch};
use tokio_util::sync::CancellationToken;

use crate::agents::manifest::Compat;
use crate::db::error::DbError;
use crate::db::service::onboarding_service::{AgentFact, AgentPlan};
use crate::driver::{AuthProbe, AuthReport};
use crate::models::agent::AgentType;
use crate::runtime_store::{Cli, CliCandidate, CliVerdict, InstallPhase, InstallPlan};

use super::settings::BinarySettings;
use super::ReadinessError;

/// What detection found for one instance, the same shape for the three
/// native CLIs (B6's detection) and the ACP agents (the existing status and
/// preflight probes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detected {
    /// The copy a launch runs; `None` when nothing usable was found.
    pub used: Option<UsedCopy>,
    /// With nothing used: a copy that runs but is below the catalog floor.
    pub too_old: Option<String>,
    /// With nothing used: a copy whose version the manifest marks broken.
    pub broken: Option<String>,
    /// An explicit program (the "Program" setting or a path variable) decides
    /// alone: nothing else is looked for.
    pub explicit: bool,
    /// A runtime the install route or the launch needs and doesn't find.
    pub missing_runtime: Option<MissingRuntime>,
    /// Codeg can install its own copy (natives: the managed download; ACP:
    /// the existing install pipeline, which a vendor-only agent lacks).
    pub managed_available: bool,
    /// A newer release the user's copy could update to (natives only).
    pub update_available: Option<String>,
    /// A newer release auto-upgrade doesn't take: broken or outside the
    /// supported range.
    pub held_back: Option<String>,
    /// Codeg's copy was rolled back `(from, to)`.
    pub rolled_back: Option<(String, String)>,
    /// The copyable "update mine" command.
    pub update_command: Option<String>,
    /// The version of npm's install, where `used` is an older program that is
    /// found before it (npm agents only).
    pub unused_install: Option<String>,
    /// Every candidate looked at, in detection order (the diagnostics panel).
    pub candidates: Vec<CliCandidate>,
}

impl Detected {
    /// Whether the agent is there at all, whether or not it can be used.
    pub fn installed(&self) -> bool {
        self.used.is_some() || self.too_old.is_some() || self.broken.is_some()
    }

    /// Whether there is anything of the agent on this computer, a program that
    /// couldn't be run or read included: it may only have been slow.
    pub fn anything_there(&self) -> bool {
        self.installed()
            || self.candidates.iter().any(|candidate| {
                matches!(
                    candidate.verdict,
                    CliVerdict::UnreadableVersion | CliVerdict::NotExecutable
                ) && Path::new(&candidate.path).is_file()
            })
    }
}

/// The copy a launch runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedCopy {
    /// What a launch starts (and what an auth probe runs under).
    pub program: PathBuf,
    pub version: Option<String>,
    pub source: BinarySource,
    /// Variables the program needs besides the instance's (B6's npm
    /// `codex.js` replacement, the self-updater switches).
    pub extra_env: Vec<(String, String)>,
}

impl UsedCopy {
    /// Have `launch` start this copy.
    pub fn start_with(&self, launch: &mut ResolvedLaunch) {
        launch.program = self.program.clone();
        for (name, value) in &self.extra_env {
            launch.env_remove.retain(|removed| removed != name);
            launch.env_set.insert(name.clone(), value.clone());
        }
    }
}

/// How the sign-in of a source is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceAuth {
    /// By its kind's probe.
    Probe,
    /// Without it: a key is there or missing, or what the CLI is set up with
    /// was looked at already.
    Known {
        report: AuthReport,
        /// What it runs on instead of a login, as a fingerprint: a key that
        /// was refused stays refused until another one is there. `None` for a
        /// login.
        credential: Option<String>,
    },
}

/// A prerequisite runtime that isn't there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MissingRuntime {
    /// Node.js (or npm) for an npm route. Codeg doesn't install it.
    Node,
    /// `uv` for a `uvx` agent. Codeg installs it (`acp_install_uv_tool`).
    Uv,
}

impl MissingRuntime {
    /// What people know it by.
    pub fn name(self) -> &'static str {
        match self {
            Self::Node => "Node.js",
            Self::Uv => "uv",
        }
    }
}

/// Why Codeg's copy of a native CLI could not be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFailure {
    /// The one-line reason.
    pub reason: String,
    /// The whole log, what "Copy log" copies.
    pub log: String,
}

/// Why the version that is there could not be replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeFailure {
    /// The readable reason.
    pub log: String,
    /// The new version was not downloaded: nothing was changed, and another
    /// agent's download would fare no better.
    pub not_downloaded: bool,
}

/// Claude Code, Codex, OpenCode and Pi through the runtime store (B6).
#[async_trait]
pub trait NativeRuntime: Send + Sync {
    /// Detection in the §4 order under the instance's binary settings.
    async fn detect(&self, cli: Cli, settings: &BinarySettings) -> Detected;

    /// The copy [`NativeRuntime::detect`] would use, without asking the
    /// vendor for a newer release.
    async fn locate(&self, cli: Cli, settings: &BinarySettings) -> Option<UsedCopy>;

    /// Install Codeg's copy (`version`, by default the manifest's tested
    /// one), activate it and answer its version. `cancel` ends it with
    /// nothing left behind, unless the new version is being put in place
    /// already: then it finishes.
    async fn install(
        &self,
        cli: Cli,
        version: Option<&str>,
        progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<String, InstallFailure>;

    /// Whether Codeg's copy should move to a newer release now (§4: out for
    /// 24 h, not broken, inside the range). Reads the vendor's channel,
    /// installs nothing.
    async fn upgrade_due(&self, cli: Cli) -> Result<bool, String>;

    /// Move Codeg's copy to that release; `None` when none is due any more.
    /// `cancel` as for [`NativeRuntime::install`].
    async fn upgrade(
        &self,
        cli: Cli,
        progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<Option<String>, String>;

    /// Remove Codeg's copies; whether there was one. The user's own copy
    /// stays.
    async fn uninstall(&self, cli: Cli) -> Result<bool, String>;

    /// The vendor's newest release, when an install would take it.
    async fn latest(&self, cli: Cli) -> Result<Option<String>, String>;

    async fn install_plan(&self, cli: Cli) -> Result<InstallPlan, ReadinessError>;

    /// Whether the npm package that earlier releases ran `cli` through, and
    /// that brought the CLI along, is on this computer.
    async fn has_old_adapter(&self, cli: Cli) -> bool;

    /// The last failed install's log, kept by the store.
    fn last_install_log(&self, cli: Cli) -> Option<String>;
}

/// Every other agent through the existing ACP detection, preflight and
/// install pipeline (`commands::acp`).
#[async_trait]
pub trait AcpRuntime: Send + Sync {
    async fn detect(&self, kind: AgentType) -> Detected;

    /// The existing install pipeline for the kind's distribution. `Err`
    /// carries the readable reason.
    async fn install(&self, kind: AgentType) -> Result<(), String>;

    /// The same in place of the version that is there, which stays until the
    /// new one is downloaded.
    async fn upgrade(&self, kind: AgentType) -> Result<(), UpgradeFailure>;

    /// Install `uv` into Codeg's cache (the preflight's runtime fix).
    async fn install_uv(&self, kind: AgentType) -> Result<(), String>;

    async fn install_plan(&self, kind: AgentType) -> Result<InstallPlan, ReadinessError>;
}

/// The instance's launch, from B2's instance-aware resolver.
#[async_trait]
pub trait LaunchResolver: Send + Sync {
    /// `program` with no arguments; disabled instances resolve too (a read
    /// that starts no session).
    async fn resolve(
        &self,
        instance: &AgentInstanceId,
        program: PathBuf,
    ) -> Result<ResolvedLaunch, String>;

    /// How `instance`'s sign-in is told; `used` is the copy its agent runs.
    async fn auth(&self, _instance: &AgentInstanceId, _used: &UsedCopy) -> SourceAuth {
        SourceAuth::Probe
    }
}

/// What the compatibility manifest (B10) says, read at classification time so
/// a manifest change re-evaluates without re-probing.
pub trait CompatView: Send + Sync {
    fn compat(&self, kind: AgentType, version: &str) -> Compat;
    /// The manifest's tested version, else the catalog's.
    fn tested_version(&self, kind: AgentType) -> Option<String>;
}

/// "Update mine" → "Run in terminal": a Codeg terminal running a program the
/// backend computed. No shell text from the client crosses into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRun {
    pub terminal_id: String,
    pub program: String,
    pub args: Vec<String>,
    /// From the resolver: set on top of the inherited environment.
    pub env_set: BTreeMap<String, String>,
    /// From the resolver: removed from the inherited environment.
    pub env_remove: Vec<String>,
    pub working_dir: PathBuf,
}

/// Codeg's terminals, as "Run in terminal" uses them.
pub trait UpdateTerminal: Send + Sync {
    fn is_running(&self, terminal_id: &str) -> bool;
    fn spawn(&self, run: &UpdateRun) -> Result<(), String>;
}

/// Shared-folder checks of Codex shadow homes and the Pi shared session dir
/// (B4, `agents::shadow_home`). Installed with [`install_shared_folders`].
#[async_trait]
pub trait SharedFolders: Send + Sync {
    /// Whether the instance's shared folder is in conflict.
    async fn has_conflict(&self, instance: &AgentInstanceId) -> bool;
    async fn repair(&self, instance: &AgentInstanceId) -> Result<(), String>;
}

static SHARED_FOLDERS: OnceLock<Arc<dyn SharedFolders>> = OnceLock::new();

/// Install the shared-folder checks, once at startup. `false` when they are
/// installed already.
// B4: `agents::shadow_home` installs its conflict check and repair here once
// it merges; until then no instance is in conflict and repair is refused.
pub fn install_shared_folders(folders: Arc<dyn SharedFolders>) -> bool {
    SHARED_FOLDERS.set(folders).is_ok()
}

/// The installed shared-folder checks, else [`NoSharedFolders`].
pub(crate) fn shared_folders() -> Arc<dyn SharedFolders> {
    SHARED_FOLDERS
        .get()
        .cloned()
        .unwrap_or_else(|| Arc::new(NoSharedFolders))
}

/// No shared-folder checks: nothing is in conflict, repair is unavailable.
pub struct NoSharedFolders;

#[async_trait]
impl SharedFolders for NoSharedFolders {
    async fn has_conflict(&self, _instance: &AgentInstanceId) -> bool {
        false
    }

    async fn repair(&self, instance: &AgentInstanceId) -> Result<(), String> {
        Err(format!(
            "repairing the shared folder of {instance} is not available in this build"
        ))
    }
}

/// Onboarding's agent pass, once for each agent
/// (`onboarding_service::settle_agents`).
#[async_trait]
pub trait AgentSettler: Send + Sync {
    async fn settle(&self, facts: &[AgentFact]) -> Result<Option<AgentPlan>, DbError>;
}

/// The sign-in probes by kind (`AuthProbe`): the drivers register theirs, and
/// every other built-in kind gets the one that reads its files
/// (`sources::own::FilesAuthProbe`). A kind without one reads `unknown`.
#[derive(Default)]
pub struct AuthProbes {
    probes: RwLock<HashMap<AgentType, Arc<dyn AuthProbe>>>,
}

/// The default probe: `unknown`, what an ACP agent without `auth/status`
/// reports.
struct UnknownProbe;

impl AuthProbe for UnknownProbe {}

impl AuthProbes {
    pub fn new() -> Self {
        Self::default()
    }

    /// The process's registry, the one the service reads in the app.
    pub fn global() -> Arc<AuthProbes> {
        static GLOBAL: OnceLock<Arc<AuthProbes>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(AuthProbes::new())).clone()
    }

    /// The probe of `kind`; the last registration wins.
    pub fn register(&self, kind: AgentType, probe: Arc<dyn AuthProbe>) {
        self.probes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(kind, probe);
    }

    /// The probe of `kind`, or the `unknown` one.
    pub fn get(&self, kind: AgentType) -> Arc<dyn AuthProbe> {
        self.probes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&kind)
            .cloned()
            .unwrap_or_else(|| Arc::new(UnknownProbe))
    }
}

/// Register the sign-in probe of `kind` in the process's registry.
pub fn register_auth_probe(kind: AgentType, probe: Arc<dyn AuthProbe>) {
    AuthProbes::global().register(kind, probe);
}
