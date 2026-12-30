//! The seams as the app fills them: B6's runtime store for the native CLIs,
//! the existing ACP detection / preflight / install pipeline for the rest,
//! B2's resolver, B10's manifest and onboarding's agent pass.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, BinaryOrigin, BinarySource, OwnSettings, ReadinessFix,
    ResolvedLaunch, SourceType,
};
use tokio_util::sync::CancellationToken;

use crate::acp::binary_cache;
use crate::acp::error::AcpError;
use crate::acp::preflight::{CheckItem, CheckStatus};
use crate::acp::registry::{self, AgentDistribution};
use crate::agents::catalog;
use crate::agents::manifest::{Compat, ManifestStore};
use crate::agents::resolver::LaunchCommand;
use crate::commands::acp::{
    acp_download_agent_binary_core, acp_get_agent_status_core, acp_install_uv_tool_core,
    acp_preflight_core, acp_prepare_npx_agent_core, cached_npm_global_prefix,
    resolve_launch_for_instance, resolve_launchable_binary_for, resolve_npx_command_for,
    resolve_system_agent_program, resolve_uvx_command, slow_to_answer, unused_npm_install,
    uvx_own_program,
};
use crate::db::entities::agent_instance;
use crate::db::error::DbError;
use crate::db::service::onboarding_service::{self, AgentFact, AgentPlan};
use crate::db::service::{agent_instance_service, model_provider_service};
use crate::db::AppDatabase;
use crate::driver::AuthReport;
use crate::models::agent::AgentType;
use crate::runtime_store::{
    self, claude_adapter_binaries, has_old_adapter, login_shell_path, ClaudeChannel, Cli,
    CliCandidate, CliOrigin, CliVerdict, CompatPolicy, DetectRequest, Detection, Fetch, HostEnv,
    HttpFetch, InstallContext, InstallPhase, InstallPlan, InstallPlanRoute, InstallPrerequisite,
    Platform, ReleaseKey, Remembered, Resolved, RuntimeStore, UpgradeDecision,
};
use crate::sources::{credential_fingerprint, own};
use crate::web::event_bridge::EventEmitter;

use super::seams::{
    shared_folders, AcpRuntime, AgentSettler, CompatView, Detected, InstallFailure,
    LaunchResolver, MissingRuntime, NativeRuntime, SharedFolders, SourceAuth, UpdateRun,
    UpdateTerminal, UpgradeFailure, UsedCopy,
};
use super::settings::BinarySettings;
use super::ReadinessError;

// ---------------------------------------------------------------------------
// The compatibility manifest (B10)
// ---------------------------------------------------------------------------

/// The manifest in force, as readiness reads it ([`CompatView`]) and as B6's
/// detection, install and auto-upgrade take it ([`CompatPolicy`]: its
/// "is broken" input).
#[derive(Clone)]
pub struct ManifestCompat(pub Arc<ManifestStore>);

impl CompatView for ManifestCompat {
    fn compat(&self, kind: AgentType, version: &str) -> Compat {
        self.0.current().compat(kind, version)
    }

    fn tested_version(&self, kind: AgentType) -> Option<String> {
        self.0.current().tested_version(kind)
    }
}

impl CompatPolicy for ManifestCompat {
    fn is_broken(&self, cli: Cli, version: &str) -> bool {
        self.0.current().is_broken(cli.agent_type(), version)
    }

    fn is_supported(&self, cli: Cli, version: &str) -> Option<bool> {
        match self.0.current().compat(cli.agent_type(), version) {
            Compat::Supported => Some(true),
            Compat::Unsupported | Compat::Broken => Some(false),
            Compat::Unknown => None,
        }
    }

    fn tested_version(&self, cli: Cli) -> Option<String> {
        self.0.current().tested_version(cli.agent_type())
    }
}

// ---------------------------------------------------------------------------
// Native CLIs (B6)
// ---------------------------------------------------------------------------

/// What one B6 detection gives readiness.
pub(crate) struct NativeParts<'a> {
    pub candidates: &'a [CliCandidate],
    pub chosen: Option<&'a Resolved>,
    pub update_command: Option<String>,
    pub managed_available: bool,
    pub update_available: Option<String>,
    pub held_back: Option<String>,
    pub rolled_back: Option<(String, String)>,
}

/// The copy detection chose, as a launch runs it.
fn used_copy(chosen: &Resolved) -> UsedCopy {
    UsedCopy {
        program: chosen.program.clone(),
        version: Some(chosen.version.clone()),
        source: chosen.binary_source(),
        extra_env: chosen
            .env
            .iter()
            .cloned()
            .chain(
                chosen
                    .cli
                    .launch_env()
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
            )
            .collect(),
    }
}

/// B6's detection as [`Detected`]: the chosen copy, else why none was (the
/// first too-old or broken candidate).
pub(crate) fn native_detected(parts: NativeParts<'_>) -> Detected {
    let used = parts.chosen.map(used_copy);
    let first = |verdict: CliVerdict| {
        parts
            .candidates
            .iter()
            .find(|candidate| candidate.verdict == verdict)
            .map(|candidate| candidate.version.clone().unwrap_or_default())
    };
    let nothing_used = used.is_none();
    Detected {
        too_old: first(CliVerdict::TooOld).filter(|_| nothing_used),
        broken: first(CliVerdict::Broken).filter(|_| nothing_used),
        explicit: parts
            .candidates
            .first()
            .is_some_and(|candidate| candidate.origin == CliOrigin::Explicit),
        used,
        // Codeg's copies are standalone builds; Pi's npm route (musl) shows
        // its Node.js prerequisite in the install plan instead.
        missing_runtime: None,
        managed_available: parts.managed_available,
        update_available: parts.update_available,
        held_back: parts.held_back,
        rolled_back: parts.rolled_back,
        update_command: parts.update_command,
        unused_install: None,
        candidates: parts.candidates.to_vec(),
    }
}

/// B6's runtime store and detection.
pub struct RuntimeNatives {
    store: Arc<RuntimeStore>,
    fetch: Arc<dyn Fetch>,
    /// The same for [`RuntimeNatives::update_hint`]: every connection's check
    /// asks what is new.
    news: Remembered,
    compat: ManifestCompat,
}

/// How long detection waits for the vendor's word on a newer release: a
/// network that drops packets must not keep an installed agent on "checking".
/// The checks of a CLI's connections wait for it together.
const UPDATE_HINT_TIMEOUT: Duration = Duration::from_secs(4);

impl RuntimeNatives {
    pub fn new(store: Arc<RuntimeStore>, compat: ManifestCompat) -> Self {
        let fetch: Arc<dyn Fetch> = Arc::new(HttpFetch::default());
        Self {
            store,
            news: Remembered::new(Arc::clone(&fetch), UPDATE_HINT_TIMEOUT),
            fetch,
            compat,
        }
    }

    /// The Claude binary an old claude-agent-acp install carries, as Codeg's
    /// copy: who ran Claude through the adapter needn't download the same
    /// release again. `None` when there is none to take over.
    async fn adopt_old_adapter(&self, ctx: &InstallContext<'_>) -> Option<String> {
        if self.store.active(Cli::Claude).is_some() {
            return None;
        }
        for binary in claude_adapter_binaries(&npm_prefixes().await, ctx.platform) {
            // Why one is not taken over is in the install log.
            if let Ok(installed) = self.store.adopt_claude(&binary, ctx).await {
                return Some(installed.version);
            }
        }
        None
    }

    /// The OpenCode downloaded to run it over ACP, as Codeg's copy. `None`
    /// when there is none to take over.
    async fn adopt_opencode(&self, ctx: &InstallContext<'_>) -> Option<String> {
        if self.store.active(Cli::OpenCode).is_some() {
            return None;
        }
        let removals = self.store.removals(Cli::OpenCode);
        let binary = tokio::task::spawn_blocking(runtime_store::downloaded_opencode)
            .await
            .ok()
            .flatten()?;
        let installed = self.store.adopt_opencode(&binary, removals, ctx).await;
        Some(installed.ok()?.version)
    }

    /// B6's detection; `None` on a platform no vendor builds for.
    async fn detection(&self, cli: Cli, settings: &BinarySettings) -> Option<Detection> {
        let host = HostEnv::from_process(login_shell_path().await)?;
        let request = DetectRequest {
            cli,
            source: settings.source,
            explicit_path: settings.explicit_path.as_deref(),
            host: &host,
            store: &self.store,
            compat: &self.compat,
            cwd: None,
        };
        Some(runtime_store::detect_or_adopt(&request).await)
    }

    /// For the user's copy, a newer release it could update to; for Codeg's,
    /// a newer one auto-upgrade holds back. Reads the vendor's channel.
    async fn update_hint(&self, chosen: Option<&Resolved>) -> (Option<String>, Option<String>) {
        let Some(chosen) = chosen else {
            return (None, None);
        };
        let cli = chosen.cli;
        if chosen.is_managed() {
            let decision = self
                .store
                .check_auto_upgrade(cli, &self.news, &self.compat, ClaudeChannel::Latest)
                .await;
            return match decision {
                Ok(UpgradeDecision::HeldBack { version, .. }) => (None, Some(version)),
                Ok(_) => (None, None),
                Err(error) => {
                    tracing::debug!(target: "codeg_lib::readiness::production",
                        %cli, %error, "could not check for an upgrade of Codeg's copy");
                    (None, None)
                }
            };
        }
        let update = self
            .store
            .available_update(
                cli,
                &chosen.version,
                &self.news,
                &self.compat,
                ClaudeChannel::Latest,
            )
            .await;
        match update {
            Ok(version) => (version, None),
            Err(error) => {
                tracing::debug!(target: "codeg_lib::readiness::production",
                    %cli, %error, "could not check for an update of the user's copy");
                (None, None)
            }
        }
    }
}

#[async_trait]
impl NativeRuntime for RuntimeNatives {
    async fn detect(&self, cli: Cli, settings: &BinarySettings) -> Detected {
        let Some(detection) = self.detection(cli, settings).await else {
            return Detected::default();
        };
        let (update_available, held_back) = tokio::time::timeout(
            UPDATE_HINT_TIMEOUT,
            self.update_hint(detection.chosen.as_ref()),
        )
        .await
        .unwrap_or_default();
        native_detected(NativeParts {
            candidates: &detection.candidates,
            chosen: detection.chosen.as_ref(),
            update_command: detection.update_command(),
            managed_available: Platform::current().is_some(),
            update_available,
            held_back,
            rolled_back: self
                .store
                .last_rollback(cli)
                .map(|rollback| (rollback.from, rollback.to)),
        })
    }

    async fn locate(&self, cli: Cli, settings: &BinarySettings) -> Option<UsedCopy> {
        let detection = self.detection(cli, settings).await?;
        detection.chosen.as_ref().map(used_copy)
    }

    async fn install(
        &self,
        cli: Cli,
        version: Option<&str>,
        progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<String, InstallFailure> {
        let Some(platform) = Platform::current() else {
            let reason = format!("{cli} has no build for this computer");
            return Err(InstallFailure {
                log: reason.clone(),
                reason,
            });
        };
        let ctx = InstallContext {
            fetch: self.fetch.as_ref(),
            compat: &self.compat,
            platform,
            signature: Some(&ReleaseKey::CLAUDE),
            progress: progress.as_ref(),
            cancel,
        };
        if version.is_none() {
            let adopted = match cli {
                Cli::Claude => self.adopt_old_adapter(&ctx).await,
                Cli::OpenCode => self.adopt_opencode(&ctx).await,
                Cli::Codex | Cli::Pi => None,
            };
            if let Some(version) = adopted {
                return Ok(version);
            }
        }
        match self.store.install(cli, version, &ctx).await {
            Ok(installed) => {
                self.store.gc_in_background([cli]);
                Ok(installed.version)
            }
            Err(error) => {
                let reason = error.to_string();
                Err(InstallFailure {
                    log: self
                        .store
                        .last_install_log(cli)
                        .unwrap_or_else(|| reason.clone()),
                    reason,
                })
            }
        }
    }

    async fn upgrade_due(&self, cli: Cli) -> Result<bool, String> {
        let decision = self
            .store
            .check_auto_upgrade(cli, self.fetch.as_ref(), &self.compat, ClaudeChannel::Latest)
            .await
            .map_err(|error| error.to_string())?;
        Ok(matches!(decision, UpgradeDecision::Upgrade { .. }))
    }

    async fn upgrade(
        &self,
        cli: Cli,
        progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<Option<String>, String> {
        let platform = Platform::current()
            .ok_or_else(|| format!("{cli} has no build for this computer"))?;
        let ctx = InstallContext {
            fetch: self.fetch.as_ref(),
            compat: &self.compat,
            platform,
            signature: Some(&ReleaseKey::CLAUDE),
            progress: progress.as_ref(),
            cancel,
        };
        let decision = self
            .store
            .auto_upgrade(cli, &ctx, ClaudeChannel::Latest)
            .await
            .map_err(|error| error.to_string())?;
        let UpgradeDecision::Upgrade { to, .. } = decision else {
            return Ok(None);
        };
        self.store.gc_in_background([cli]);
        Ok(Some(to))
    }

    async fn uninstall(&self, cli: Cli) -> Result<bool, String> {
        let store = Arc::clone(&self.store);
        let had_copy = tokio::task::spawn_blocking(move || {
            let mut had_download = false;
            if cli == Cli::OpenCode {
                // What it was taken over from: the next launch would take it
                // over again. It goes before the copies do: a takeover that
                // has found it by then puts nothing in place.
                had_download = runtime_store::downloaded_opencode().is_some();
                binary_cache::clear_agent_cache(cli.agent_type())
                    .map_err(|error| error.to_string())?;
            }
            let had_copy = store.uninstall(cli).map_err(|error| error.to_string())?;
            Ok::<_, String>(had_copy || had_download)
        })
        .await
        .map_err(|error| error.to_string())??;
        self.store.gc_in_background([cli]);
        Ok(had_copy)
    }

    async fn latest(&self, cli: Cli) -> Result<Option<String>, String> {
        self.store
            .latest_installable(
                cli,
                self.fetch.as_ref(),
                &self.compat,
                ClaudeChannel::Latest,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn install_plan(&self, cli: Cli) -> Result<InstallPlan, ReadinessError> {
        let platform = Platform::current().ok_or_else(|| {
            ReadinessError::Unsupported(format!("{cli} has no build for this computer"))
        })?;
        let node = if platform.musl && cli == Cli::Pi {
            node_version().await
        } else {
            None
        };
        let report = |_: InstallPhase| {};
        let ctx = InstallContext {
            fetch: self.fetch.as_ref(),
            compat: &self.compat,
            platform,
            signature: Some(&ReleaseKey::CLAUDE),
            progress: &report,
            cancel: CancellationToken::new(),
        };
        self.store
            .install_plan(cli, None, &ctx, node.as_deref())
            .await
            .map_err(|error| ReadinessError::Failed(error.to_string()))
    }

    async fn has_old_adapter(&self, cli: Cli) -> bool {
        has_old_adapter(cli, &npm_prefixes().await)
    }

    fn last_install_log(&self, cli: Cli) -> Option<String> {
        self.store.last_install_log(cli)
    }
}

/// Where the agents' npm packages are installed: npm's own folder, and the
/// user's where that one can't be written.
async fn npm_prefixes() -> Vec<PathBuf> {
    let own = cached_npm_global_prefix().await;
    own.into_iter().chain(crate::process::user_npm_prefix()).collect()
}

/// The installed Node.js's `--version`, if any answers within 5 s.
async fn node_version() -> Option<String> {
    let node = which::which("node").ok()?;
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        crate::process::tokio_command(&node).arg("--version").output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|version| !version.is_empty())
}

// ---------------------------------------------------------------------------
// ACP agents (the existing detection, preflight and install pipeline)
// ---------------------------------------------------------------------------

/// What the existing ACP probes give readiness.
pub(crate) struct AcpParts<'a> {
    pub kind: AgentType,
    /// Whether it is there.
    pub installed: bool,
    /// `acp_get_agent_status`'s installed version.
    pub version: Option<String>,
    /// Where the launch finds the CLI.
    pub path: Option<PathBuf>,
    /// The command name, when no path was found.
    pub command: &'a str,
    /// The preflight's checks.
    pub checks: &'a [CheckItem],
    /// Folders Codeg installs into: a CLI under one of them is Codeg's.
    pub codeg_roots: &'a [PathBuf],
    /// Codeg can install it (not a vendor-only agent, the platform has a
    /// build).
    pub installable: bool,
}

fn check_failed(checks: &[CheckItem], ids: &[&str]) -> bool {
    checks.iter().any(|check| {
        ids.contains(&check.check_id.as_str()) && matches!(check.status, CheckStatus::Fail)
    })
}

/// The runtime the preflight says is missing: Node.js for an npm agent, `uv`
/// for a `uvx` one.
pub(crate) fn missing_runtime(checks: &[CheckItem]) -> Option<MissingRuntime> {
    if check_failed(checks, &["node_available", "node_version"]) {
        Some(MissingRuntime::Node)
    } else if check_failed(checks, &["uv_available", "uv_version"]) {
        Some(MissingRuntime::Uv)
    } else {
        None
    }
}

/// The ACP probes as [`Detected`]: the one detected copy, Codeg's when it
/// lies under one of Codeg's install folders.
pub(crate) fn acp_detected(parts: AcpParts<'_>) -> Detected {
    let codeg = parts
        .path
        .as_ref()
        .is_some_and(|path| parts.codeg_roots.iter().any(|root| path.starts_with(root)));
    let used = parts.installed.then(|| {
        let program = parts
            .path
            .clone()
            .unwrap_or_else(|| PathBuf::from(parts.command));
        let source = if codeg {
            BinarySource {
                origin: BinaryOrigin::Codeg,
                path: None,
            }
        } else {
            BinarySource {
                origin: BinaryOrigin::Mine,
                path: parts
                    .path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
            }
        };
        UsedCopy {
            program,
            version: parts.version,
            source,
            extra_env: Vec::new(),
        }
    });
    // A program that said no version isn't used, but it is there.
    let (program, verdict) = match &used {
        Some(used) => (Some(&used.program), CliVerdict::Used),
        None => (parts.path.as_ref(), CliVerdict::UnreadableVersion),
    };
    let candidates = program
        .map(|program| CliCandidate {
            path: program.to_string_lossy().into_owned(),
            version: used.as_ref().and_then(|used| used.version.clone()),
            origin: if codeg {
                CliOrigin::Managed
            } else {
                CliOrigin::Path
            },
            verdict,
            detail: None,
        })
        .into_iter()
        .collect();
    // "Update mine" is for the user's own copy only.
    let update_command = used
        .as_ref()
        .filter(|used| used.source.origin == BinaryOrigin::Mine)
        .and_then(|_| catalog::record(parts.kind))
        .and_then(|record| record.update_command.clone());
    Detected {
        used,
        too_old: None,
        broken: None,
        explicit: false,
        missing_runtime: missing_runtime(parts.checks),
        managed_available: parts.installable,
        update_available: None,
        held_back: None,
        rolled_back: None,
        update_command,
        unused_install: None,
        candidates,
    }
}

/// The ACP side as the settings page has always run it.
pub struct ExistingAcp {
    db: AppDatabase,
    emitter: EventEmitter,
}

impl ExistingAcp {
    pub fn new(db: AppDatabase, emitter: EventEmitter) -> Self {
        Self { db, emitter }
    }

    /// Puts the recommended version of `kind` there; `upgrade`: in place of
    /// another one.
    async fn put_in_place(&self, kind: AgentType, upgrade: bool) -> Result<(), AcpError> {
        let meta = registry::get_agent_meta(kind);
        let task_id = Self::task_id(kind);
        match meta.distribution {
            AgentDistribution::Npx { version, .. } | AgentDistribution::Uvx { version, .. } => {
                acp_prepare_npx_agent_core(
                    kind,
                    Some(version.to_owned()),
                    None,
                    upgrade,
                    task_id,
                    &self.db,
                    &self.emitter,
                )
                .await
                .map(|_| ())
            }
            AgentDistribution::Binary { version, .. } => {
                // The newest one there is launched: the one before goes once
                // the new one is there, so a failed download takes nothing.
                let installed =
                    acp_download_agent_binary_core(kind, None, task_id, &self.emitter).await;
                if upgrade && installed.is_ok() {
                    if let Err(error) = binary_cache::clear_other_versions(kind, version) {
                        tracing::warn!(target: "codeg_lib::readiness::production",
                            %kind, %error, "the version before was not removed");
                    }
                }
                installed
            }
            AgentDistribution::System { install_url, .. } => Err(AcpError::protocol(format!(
                "{} is installed with its vendor's installer: {install_url}",
                meta.name
            ))),
            AgentDistribution::Native { .. } => {
                Err(AcpError::protocol(not_an_acp_agent(meta.name)))
            }
        }
    }

    /// The settings page tells by it whose log it is (`use-install-logs.ts`).
    fn task_id(kind: AgentType) -> String {
        format!("readiness-install/{}/{}", kind.as_wire(), uuid::Uuid::new_v4())
    }
}

/// The command a distribution launches.
fn distribution_command(distribution: &AgentDistribution) -> &'static str {
    match distribution {
        AgentDistribution::Npx { cmd, .. }
        | AgentDistribution::Binary { cmd, .. }
        | AgentDistribution::Uvx { cmd, .. }
        | AgentDistribution::System { cmd, .. }
        | AgentDistribution::Native { cmd } => cmd,
    }
}

/// Where the launch finds the CLI, by the same lookups the launch uses; `env` is
/// what the user set for `kind`.
pub(crate) async fn detected_path(
    kind: AgentType,
    distribution: &AgentDistribution,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    match distribution {
        AgentDistribution::Npx { cmd, .. } => resolve_npx_command_for(kind, cmd).await,
        AgentDistribution::Binary { cmd, .. } => {
            resolve_launchable_binary_for(kind, cmd).ok().flatten()
        }
        AgentDistribution::Uvx { .. } => resolve_uvx_command(),
        AgentDistribution::System { cmd, .. } => {
            resolve_system_agent_program(kind, cmd, env).await
        }
        // [`RuntimeNatives`] finds these.
        AgentDistribution::Native { .. } => None,
    }
}

/// The ACP pipeline was asked about an agent [`RuntimeNatives`] serves.
fn not_an_acp_agent(name: &str) -> String {
    format!("{name} is installed from the runtime store, not by the ACP pipeline")
}

#[async_trait]
impl AcpRuntime for ExistingAcp {
    async fn detect(&self, kind: AgentType) -> Detected {
        let meta = registry::get_agent_meta(kind);
        let status = match acp_get_agent_status_core(kind, &self.db).await {
            Ok(status) => Some(status),
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::production",
                    %kind, %error, "agent status probe failed");
                None
            }
        };
        let checks = match acp_preflight_core(&self.db, kind, None).await {
            Ok(result) => result.checks,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::production",
                    %kind, %error, "agent preflight failed");
                Vec::new()
            }
        };
        let version = status.as_ref().and_then(|status| status.installed_version.clone());
        let path = match meta.distribution {
            // `uvx` is there without the agent too.
            AgentDistribution::Uvx { cmd, system_cmd, .. } if version.is_none() => {
                uvx_own_program(cmd, system_cmd)
            }
            _ => {
                let own = AgentInstanceId::default_for(kind);
                let env = agent_instance_service::env_of(&self.db.conn, &own).await;
                detected_path(kind, &meta.distribution, &env.unwrap_or_default()).await
            }
        };
        let unused_install = match (&meta.distribution, &path) {
            (AgentDistribution::Npx { cmd, package, .. }, Some(program)) => {
                unused_npm_install(kind, cmd, package, program, false).await
            }
            _ => None,
        };
        let codeg_roots: Vec<PathBuf> = [binary_cache::cache_dir(), binary_cache::uv_tool_dir()]
            .into_iter()
            .flatten()
            .collect();
        let available = status.as_ref().is_none_or(|status| status.available);
        let system = matches!(meta.distribution, AgentDistribution::System { .. });
        let installable = available && !system;
        let detected = acp_detected(AcpParts {
            kind,
            // The vendor's own program is there when it is found, and any
            // other also when it didn't say its version in time.
            installed: version.is_some()
                || path.as_deref().is_some_and(|path| system || slow_to_answer(path)),
            version,
            path,
            command: distribution_command(&meta.distribution),
            checks: &checks,
            codeg_roots: &codeg_roots,
            installable,
        });
        Detected {
            unused_install,
            ..detected
        }
    }

    async fn install(&self, kind: AgentType) -> Result<(), String> {
        let installed = self.put_in_place(kind, false).await;
        installed.map_err(|error| error.to_string())
    }

    async fn upgrade(&self, kind: AgentType) -> Result<(), UpgradeFailure> {
        let upgraded = self.put_in_place(kind, true).await;
        upgraded.map_err(|error| UpgradeFailure {
            not_downloaded: matches!(error, AcpError::DownloadFailed(_)),
            log: error.to_string(),
        })
    }

    async fn install_uv(&self, kind: AgentType) -> Result<(), String> {
        acp_install_uv_tool_core(Self::task_id(kind), &self.emitter)
            .await
            .map_err(|error| error.to_string())
    }

    async fn install_plan(&self, kind: AgentType) -> Result<InstallPlan, ReadinessError> {
        let meta = registry::get_agent_meta(kind);
        match meta.distribution {
            AgentDistribution::Npx {
                version,
                package,
                node_required,
                ..
            } => {
                let checks = acp_preflight_core(&self.db, kind, None)
                    .await
                    .map(|result| result.checks)
                    .unwrap_or_default();
                let met = !check_failed(&checks, &["node_available", "node_version"]);
                let name = match node_required {
                    Some(min) => format!("Node.js {min} or newer"),
                    None => "Node.js".to_owned(),
                };
                let directory = cached_npm_global_prefix()
                    .await
                    .map(|prefix| prefix.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(InstallPlan {
                    route: InstallPlanRoute::Npm,
                    version: version.to_owned(),
                    source: package.to_owned(),
                    directory,
                    size_bytes: None,
                    prerequisites: vec![InstallPrerequisite {
                        name,
                        met,
                        fix: (!met).then_some(ReadinessFix::InstallRuntime),
                    }],
                    command: Some(format!("npm install -g {package}")),
                })
            }
            AgentDistribution::Binary {
                version, platforms, ..
            } => {
                let platform = registry::current_platform();
                let url = platforms
                    .iter()
                    .find(|binary| binary.platform == platform)
                    .map(|binary| binary.url)
                    .ok_or_else(|| {
                        ReadinessError::Unsupported(format!(
                            "{} has no build for {platform}",
                            meta.name
                        ))
                    })?;
                let cache_key = binary_cache::agent_cache_key(kind);
                let directory = binary_cache::binary_dir(&cache_key, version)
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(InstallPlan {
                    route: InstallPlanRoute::BinaryRelease,
                    version: version.to_owned(),
                    source: url.to_owned(),
                    directory,
                    size_bytes: None,
                    prerequisites: Vec::new(),
                    command: None,
                })
            }
            // The install dialog's routes have no `uvx` one yet; "Install"
            // still runs it.
            AgentDistribution::Uvx { package, .. } => Err(ReadinessError::Unsupported(format!(
                "{} installs through uvx ({package}); there is no install plan to show for it",
                meta.name
            ))),
            AgentDistribution::System { install_url, .. } => {
                Err(ReadinessError::Unsupported(format!(
                    "{} is installed with its vendor's installer: {install_url}",
                    meta.name
                )))
            }
            AgentDistribution::Native { .. } => {
                Err(ReadinessError::Unsupported(not_an_acp_agent(meta.name)))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The resolver (B2) and onboarding's agent pass (B13)
// ---------------------------------------------------------------------------

/// `commands::acp::resolve_launch_for_instance` on the app's database, and
/// what its sources say of their sign-in.
pub struct DbLaunchResolver {
    db: AppDatabase,
    data_dir: PathBuf,
    emitter: EventEmitter,
}

impl DbLaunchResolver {
    pub fn new(db: AppDatabase, data_dir: PathBuf, emitter: EventEmitter) -> Self {
        Self {
            db,
            data_dir,
            emitter,
        }
    }

    /// What `kind`'s CLI is set up with by itself. Looking also puts it in the
    /// list, the first time there is something.
    async fn own_auth(&self, kind: AgentType, used: &UsedCopy) -> SourceAuth {
        let looked =
            own::settle_asking(&self.db, &self.data_dir, &self.emitter, kind, Some(used)).await;
        let settled = match looked {
            Ok(settled) => settled,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::production",
                    %kind, %error, "what the agent is set up with was not kept");
                return SourceAuth::Probe;
            }
        };
        if let Some(report) = settled.answer {
            return SourceAuth::Known {
                report,
                credential: None,
            };
        }
        match settled.read.settings {
            OwnSettings::Nothing => known(AuthState::SignedOut, None),
            OwnSettings::Key { .. } => {
                let route = settled.read.route.unwrap_or_default();
                match route.credential {
                    Some(key) => {
                        let address = route.base_url.unwrap_or_default();
                        known(AuthState::SignedIn, Some(format!("{address} {key}")))
                    }
                    // No key, one a command hands out, or a login sent there.
                    None => SourceAuth::Probe,
                }
            }
            _ => SourceAuth::Probe,
        }
    }

    async fn added_auth(&self, row: &agent_instance::Model) -> Result<SourceAuth, DbError> {
        let conn = &self.db.conn;
        Ok(match agent_instance_service::source_type_of(row) {
            SourceType::Provider => {
                let provider = match row.model_provider_id {
                    Some(id) => model_provider_service::get_by_id(conn, id).await?,
                    None => None,
                };
                let Some(provider) = provider else {
                    return Ok(known(AuthState::SignedOut, None));
                };
                let key = model_provider_service::key_of(&provider);
                let state = if provider.no_key || key.is_some() {
                    AuthState::SignedIn
                } else {
                    AuthState::SignedOut
                };
                let runs_on = format!(
                    "{} {} {} {}",
                    provider.id,
                    provider.api_url,
                    provider.endpoints_json,
                    key.unwrap_or_default()
                );
                known(state, Some(runs_on))
            }
            // Its provider is signed in to in the CLI, which doesn't say.
            SourceType::BuiltIn => known(AuthState::Unknown, None),
            SourceType::Login | SourceType::Own => {
                let id = agent_instance_service::id_of(row)?;
                let env = agent_instance_service::env_of(conn, &id).await?;
                let key = catalog::own_key(id.kind())
                    .and_then(|form| env.get(&form.env))
                    .filter(|key| !key.trim().is_empty());
                match key {
                    Some(key) => known(AuthState::SignedIn, Some(key.clone())),
                    None => SourceAuth::Probe,
                }
            }
        })
    }
}

/// `state`, told without a probe; `runs_on` names the key and where it goes.
fn known(state: AuthState, runs_on: Option<String>) -> SourceAuth {
    SourceAuth::Known {
        report: AuthReport {
            state,
            ..AuthReport::default()
        },
        credential: runs_on.as_deref().map(credential_fingerprint),
    }
}

#[async_trait]
impl LaunchResolver for DbLaunchResolver {
    async fn resolve(
        &self,
        instance: &AgentInstanceId,
        program: PathBuf,
    ) -> Result<ResolvedLaunch, String> {
        resolve_launch_for_instance(
            &self.db,
            instance,
            LaunchCommand {
                program,
                args: Vec::new(),
            },
            None,
            &self.data_dir,
            true,
        )
        .await
        .map_err(|error| error.to_string())
    }

    async fn auth(&self, instance: &AgentInstanceId, used: &UsedCopy) -> SourceAuth {
        if instance.is_default() {
            return self.own_auth(instance.kind(), used).await;
        }
        let told = match agent_instance_service::get_row(&self.db.conn, instance).await {
            Ok(Some(row)) => self.added_auth(&row).await,
            Ok(None) => Ok(SourceAuth::Probe),
            Err(error) => Err(error),
        };
        told.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::readiness::production",
                %instance, %error, "what the source runs on was not read");
            SourceAuth::Probe
        })
    }
}

/// `onboarding_service::settle_agents` on the app's database.
pub struct DbSettler {
    db: AppDatabase,
}

impl DbSettler {
    pub fn new(db: AppDatabase) -> Self {
        Self { db }
    }
}

#[async_trait]
impl AgentSettler for DbSettler {
    async fn settle(&self, facts: &[AgentFact]) -> Result<Option<AgentPlan>, DbError> {
        onboarding_service::settle_agents(&self.db.conn, facts).await
    }
}

// ---------------------------------------------------------------------------
// Shared folders (B4) and the inert service
// ---------------------------------------------------------------------------

/// The shared-folder checks installed with
/// [`super::seams::install_shared_folders`], looked up on every call so ones
/// installed after the service was built still count.
pub struct GlobalSharedFolders;

#[async_trait]
impl SharedFolders for GlobalSharedFolders {
    async fn has_conflict(&self, instance: &AgentInstanceId) -> bool {
        shared_folders().has_conflict(instance).await
    }

    async fn repair(&self, instance: &AgentInstanceId) -> Result<(), String> {
        shared_folders().repair(instance).await
    }
}

/// Finds, installs and spawns nothing: the seams of
/// [`super::ReadinessService::inert`].
pub struct Inert;

const INERT: &str = "agent readiness is not running in this process";

#[async_trait]
impl NativeRuntime for Inert {
    async fn detect(&self, _cli: Cli, _settings: &BinarySettings) -> Detected {
        Detected::default()
    }

    async fn locate(&self, _cli: Cli, _settings: &BinarySettings) -> Option<UsedCopy> {
        None
    }

    async fn install(
        &self,
        _cli: Cli,
        _version: Option<&str>,
        _progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        _cancel: CancellationToken,
    ) -> Result<String, InstallFailure> {
        Err(InstallFailure {
            reason: INERT.to_owned(),
            log: INERT.to_owned(),
        })
    }

    async fn upgrade_due(&self, _cli: Cli) -> Result<bool, String> {
        Ok(false)
    }

    async fn upgrade(
        &self,
        _cli: Cli,
        _progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        _cancel: CancellationToken,
    ) -> Result<Option<String>, String> {
        Err(INERT.to_owned())
    }

    async fn uninstall(&self, _cli: Cli) -> Result<bool, String> {
        Err(INERT.to_owned())
    }

    async fn latest(&self, _cli: Cli) -> Result<Option<String>, String> {
        Err(INERT.to_owned())
    }

    async fn install_plan(&self, _cli: Cli) -> Result<InstallPlan, ReadinessError> {
        Err(ReadinessError::Unsupported(INERT.to_owned()))
    }

    async fn has_old_adapter(&self, _cli: Cli) -> bool {
        false
    }

    fn last_install_log(&self, _cli: Cli) -> Option<String> {
        None
    }
}

#[async_trait]
impl AcpRuntime for Inert {
    async fn detect(&self, _kind: AgentType) -> Detected {
        Detected::default()
    }

    async fn install(&self, _kind: AgentType) -> Result<(), String> {
        Err(INERT.to_owned())
    }

    async fn upgrade(&self, _kind: AgentType) -> Result<(), UpgradeFailure> {
        Err(UpgradeFailure {
            log: INERT.to_owned(),
            not_downloaded: false,
        })
    }

    async fn install_uv(&self, _: AgentType) -> Result<(), String> {
        Err(INERT.to_owned())
    }

    async fn install_plan(&self, _kind: AgentType) -> Result<InstallPlan, ReadinessError> {
        Err(ReadinessError::Unsupported(INERT.to_owned()))
    }
}

#[async_trait]
impl LaunchResolver for Inert {
    async fn resolve(
        &self,
        _instance: &AgentInstanceId,
        _program: PathBuf,
    ) -> Result<ResolvedLaunch, String> {
        Err(INERT.to_owned())
    }
}

impl UpdateTerminal for Inert {
    fn is_running(&self, _terminal_id: &str) -> bool {
        false
    }

    fn spawn(&self, _run: &UpdateRun) -> Result<(), String> {
        Err(INERT.to_owned())
    }
}

#[async_trait]
impl SharedFolders for Inert {
    async fn has_conflict(&self, _instance: &AgentInstanceId) -> bool {
        false
    }

    async fn repair(&self, _instance: &AgentInstanceId) -> Result<(), String> {
        Err(INERT.to_owned())
    }
}

#[async_trait]
impl AgentSettler for Inert {
    async fn settle(&self, _facts: &[AgentFact]) -> Result<Option<AgentPlan>, DbError> {
        Ok(None)
    }
}
