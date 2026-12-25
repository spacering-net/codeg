//! [`ReadinessService`]: one snapshot per instance, kept current and
//! published as `agent-readiness-changed`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, BinaryOrigin, InstallState, ReadinessFix, ReadinessSnapshot,
};
use futures_util::future::join_all;
use serde::Serialize;
use tokio::sync::watch;

use crate::acp::codex_catalog_refresh::{self, Kick};
use crate::acp::registry;
use crate::agents::catalog;
use crate::agents::manifest::{CompatManifest, ManifestStore};
use crate::commands::acp::emit_acp_agents_updated;
use crate::commands::onboarding::ReadinessSource;
use crate::db::service::agent_instance_service::{self, InstancePatch};
use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
use crate::db::service::onboarding_service::AgentFact;
use crate::db::AppDatabase;
use crate::driver::AuthReport;
use crate::models::agent::AgentType;
use crate::runtime_store::{
    AgentDiagnostics, Cli, InstallPhase, InstallPlan, RuntimeStore, SourceSetting,
};
use crate::terminal::manager::TerminalManager;
use crate::web::event_bridge::{emit_event, EventEmitter};

use super::classify::{classify, effective_auth, Known};
use super::production::{
    DbLaunchResolver, DbSettler, ExistingAcp, GlobalSharedFolders, Inert, ManifestCompat,
    RuntimeNatives,
};
use super::seams::{
    AcpRuntime, AgentSettler, AuthProbes, CompatView, Detected, InstallFailure, LaunchResolver,
    MissingRuntime, NativeRuntime, SharedFolders, UpdateTerminal, UsedCopy,
};
use super::settings::{self, BinarySettings};
use super::update_run::{build_run, split_command, update_terminal_id, PtyUpdateTerminal};
use super::ReadinessError;

/// The event each changed snapshot is published on (payload: the snapshot).
pub const READINESS_CHANGED_EVENT: &str = "agent-readiness-changed";

/// Where Node.js comes from: Codeg doesn't install it.
const NODE_DOWNLOAD_URL: &str = "https://nodejs.org/en/download";

/// How often a running "Run in terminal" update is looked at for its exit.
const UPDATE_EXIT_POLL: Duration = Duration::from_secs(1);

/// At most this many instances are checked (detection, preflight, sign-in
/// probe) at once, whatever started the check: a cold start lists every
/// agent, and each check starts version and preflight processes.
pub const MAX_CONCURRENT_EVALUATIONS: usize = 4;

/// What the service works with. [`ReadinessService::production`] fills it
/// for the app; tests fill it with fakes.
pub struct ReadinessDeps {
    pub db: AppDatabase,
    pub data_dir: PathBuf,
    pub emitter: EventEmitter,
    /// The agent kinds that have a default instance (built-ins, then custom
    /// agents).
    pub kinds: Arc<dyn Fn() -> Vec<AgentType> + Send + Sync>,
    pub natives: Arc<dyn NativeRuntime>,
    pub acp: Arc<dyn AcpRuntime>,
    pub resolver: Arc<dyn LaunchResolver>,
    pub probes: Arc<AuthProbes>,
    pub compat: Arc<dyn CompatView>,
    pub terminal: Arc<dyn UpdateTerminal>,
    pub shared_folders: Arc<dyn SharedFolders>,
    pub settler: Arc<dyn AgentSettler>,
    /// How often a running update terminal is checked for its exit.
    pub exit_poll: Duration,
}

/// `getAgentDiagnostics`' answer: B6's diagnostics with the instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceDiagnostics {
    pub instance: AgentInstanceId,
    #[serde(flatten)]
    pub diagnostics: AgentDiagnostics,
}

/// `getAgentInstallPlan`'s answer: B6's install plan with the instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInstallPlan {
    pub instance: AgentInstanceId,
    #[serde(flatten)]
    pub plan: InstallPlan,
}

/// What is known about one instance.
struct Entry {
    enabled: bool,
    detected: Option<Detected>,
    checking: bool,
    auth: Option<AuthReport>,
    auth_failed: bool,
    shared_conflict: bool,
    /// The user chose the copy the last detection looked for.
    source_chosen: bool,
    /// The snapshot last published.
    last: Option<ReadinessSnapshot>,
}

impl Entry {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            detected: None,
            checking: false,
            auth: None,
            auth_failed: false,
            shared_conflict: false,
            source_chosen: false,
            last: None,
        }
    }
}

#[derive(Default)]
struct State {
    /// The instances in list order.
    order: Vec<AgentInstanceId>,
    entries: HashMap<AgentInstanceId, Entry>,
    /// Install jobs by kind: every instance of a kind runs the same binary.
    installs: HashMap<AgentType, InstallState>,
}

/// What an install job installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// The agent itself.
    Agent,
    /// `uv`, the runtime a `uvx` agent needs.
    Uv,
}

/// The service that was started last: the app's, once it runs.
static RUNNING: Mutex<Weak<ReadinessService>> = Mutex::new(Weak::new());

fn running() -> Option<Arc<ReadinessService>> {
    RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade()
}

/// [`ReadinessService::report_auth`] on the running service, for the ACP
/// connections, which are not handed one. Nothing before it started.
pub(crate) fn report_auth(instance: &AgentInstanceId, auth: AuthState) {
    if let Some(service) = running() {
        service.report_auth(instance, auth);
    }
}

/// The settings `kind` launches with were saved (its provider, env or config
/// files): what they sign it in with may be another. Asks again in the
/// background; nothing before the service started.
pub(crate) fn settings_changed(kind: AgentType) {
    let Some(service) = running() else {
        return;
    };
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move { service.settings_changed(kind).await });
    }
}

/// Computes and publishes one [`ReadinessSnapshot`] per agent instance (see
/// the module docs of `readiness`).
pub struct ReadinessService {
    deps: ReadinessDeps,
    me: Weak<ReadinessService>,
    state: Mutex<State>,
    /// Onboarding's agent pass ran (or found nothing to do).
    settled: AtomicBool,
    settling: tokio::sync::Mutex<()>,
    /// Bounds [`ReadinessService::evaluate`], the one function every check
    /// goes through. Tokio's semaphore is first come, first served, so a
    /// refresh the user asked for waits its turn and is never starved.
    evaluations: tokio::sync::Semaphore,
    /// Update terminals whose exit is being watched.
    watched: Mutex<HashSet<String>>,
}

impl ReadinessService {
    pub fn new(deps: ReadinessDeps) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            deps,
            me: me.clone(),
            state: Mutex::new(State::default()),
            settled: AtomicBool::new(false),
            settling: tokio::sync::Mutex::new(()),
            evaluations: tokio::sync::Semaphore::new(MAX_CONCURRENT_EVALUATIONS),
            watched: Mutex::new(HashSet::new()),
        })
    }

    /// The app's service: B6's runtime store for the native CLIs, the
    /// existing ACP pipeline for the rest, B2's resolver, the signed
    /// manifest, Codeg's terminals, the process's sign-in probes. `store` is
    /// the process's one runtime store (`drivers::runtime::open_store`): the
    /// launches mark the versions they run in it, and an install here must
    /// see those marks.
    pub fn production(
        db: &AppDatabase,
        data_dir: &Path,
        emitter: EventEmitter,
        terminals: TerminalManager,
        manifest: &Arc<ManifestStore>,
        store: Arc<RuntimeStore>,
    ) -> Arc<Self> {
        let compat = ManifestCompat(Arc::clone(manifest));
        let db_handle = || AppDatabase {
            conn: db.conn.clone(),
        };
        Self::new(ReadinessDeps {
            db: db_handle(),
            data_dir: data_dir.to_path_buf(),
            emitter: emitter.clone(),
            kinds: Arc::new(registry::all_acp_agents),
            natives: Arc::new(RuntimeNatives::new(store, compat.clone())),
            acp: Arc::new(ExistingAcp::new(db_handle(), emitter.clone())),
            resolver: Arc::new(DbLaunchResolver::new(db_handle(), data_dir.to_path_buf())),
            probes: AuthProbes::global(),
            compat: Arc::new(compat),
            terminal: Arc::new(PtyUpdateTerminal::new(terminals, emitter)),
            shared_folders: Arc::new(GlobalSharedFolders),
            settler: Arc::new(DbSettler::new(db_handle())),
            exit_poll: UPDATE_EXIT_POLL,
        })
    }

    /// A service that finds, installs and spawns nothing and leaves the
    /// settings as they are: for an `AppState` built in tests.
    pub fn inert(db: &AppDatabase, data_dir: &Path, manifest: &Arc<ManifestStore>) -> Arc<Self> {
        let inert = Arc::new(Inert);
        Self::new(ReadinessDeps {
            db: AppDatabase {
                conn: db.conn.clone(),
            },
            data_dir: data_dir.to_path_buf(),
            emitter: EventEmitter::Noop,
            kinds: Arc::new(registry::all_acp_agents),
            natives: inert.clone(),
            acp: inert.clone(),
            resolver: inert.clone(),
            probes: Arc::new(AuthProbes::new()),
            compat: Arc::new(ManifestCompat(Arc::clone(manifest))),
            terminal: inert.clone(),
            shared_folders: inert.clone(),
            settler: inert,
            exit_poll: UPDATE_EXIT_POLL,
        })
    }

    /// Start the first pass (detection of every instance, once), and
    /// re-evaluate every snapshot (no probing) each time the manifest in
    /// force changes. Call inside the tokio runtime.
    pub fn start(&self, manifest_changes: Option<watch::Receiver<Arc<CompatManifest>>>) {
        let Some(service) = self.me.upgrade() else {
            return;
        };
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = self.me.clone();
        let first_pass = Arc::clone(&service);
        tokio::spawn(async move { first_pass.first_pass().await });
        if let Some(mut changes) = manifest_changes {
            tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    service.reevaluate();
                }
            });
        }
    }

    /// Look for newer releases of Codeg's copies ([`Self::upgrade_managed`])
    /// `first` after now and then `every` so often, for as long as the
    /// service lives. Call inside the tokio runtime.
    pub fn spawn_upgrade_loop(&self, first: Duration, every: Duration) {
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut wait = first;
            loop {
                tokio::time::sleep(wait).await;
                wait = every;
                let Some(service) = me.upgrade() else {
                    return;
                };
                service.upgrade_managed().await;
            }
        });
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // -----------------------------------------------------------------------
    // Reading
    // -----------------------------------------------------------------------

    /// Every instance's snapshot, disabled ones included. An instance not
    /// checked yet reads `checking` while its first check runs.
    pub async fn list(&self) -> Result<Vec<ReadinessSnapshot>, ReadinessError> {
        let ids = self.sync_instances().await?;
        let pending = self.claim_unchecked(&ids);
        if let Some(service) = self.me.upgrade() {
            for id in pending {
                let service = Arc::clone(&service);
                tokio::spawn(async move {
                    service.evaluate(&id, false).await;
                    service.maybe_settle().await;
                });
            }
        }
        Ok(self.snapshots_of(&ids))
    }

    /// Detect again and probe sign-in again: `instance`, or every one. The
    /// answer is the snapshots of what was refreshed. An auth failure
    /// reported earlier is forgotten: the user asked to look again.
    pub async fn refresh(
        &self,
        instance: Option<&AgentInstanceId>,
    ) -> Result<Vec<ReadinessSnapshot>, ReadinessError> {
        let ids = self.sync_instances().await?;
        let targets = match instance {
            Some(id) if ids.contains(id) => vec![id.clone()],
            Some(id) => return Err(ReadinessError::UnknownInstance(id.clone())),
            None => ids,
        };
        {
            let mut state = self.lock();
            for id in &targets {
                if let Some(entry) = state.entries.get_mut(id) {
                    entry.checking = true;
                    entry.auth_failed = false;
                }
            }
        }
        self.publish(&targets);
        // The user may have installed something meanwhile, on a new PATH.
        crate::runtime_store::forget_login_shell_path().await;
        join_all(targets.iter().map(|id| self.evaluate(id, true))).await;
        self.maybe_settle().await;
        Ok(self.snapshots_of(&targets))
    }

    /// Re-probe one instance (after a sign-in, an update).
    // B8: the sign-in service's `ReadinessRefresh` hook calls this once B8
    // merges; until then the UI calls `agent_readiness_refresh` itself.
    pub async fn refresh_instance(
        &self,
        instance: &AgentInstanceId,
    ) -> Result<ReadinessSnapshot, ReadinessError> {
        self.refresh(Some(instance))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| ReadinessError::UnknownInstance(instance.clone()))
    }

    /// Probe the checked instances of `kind` again under its new settings.
    /// What they show stands until the answer is there; an auth failure
    /// reported under the old settings is forgotten.
    pub(crate) async fn settings_changed(&self, kind: AgentType) {
        let checked: Vec<AgentInstanceId> = {
            let mut state = self.lock();
            let of_kind = state.entries.iter_mut().filter(|(id, _)| id.kind() == kind);
            of_kind
                .filter(|(_, entry)| entry.detected.is_some())
                .map(|(id, entry)| {
                    entry.auth_failed = false;
                    id.clone()
                })
                .collect()
        };
        join_all(checked.iter().map(|id| self.evaluate(id, true))).await;
    }

    /// A launch failed to authenticate: the instance reads signed out (and
    /// needs a sign-in) until a probe finds it signed in or the user
    /// refreshes it. For the shell and the drivers.
    pub fn report_auth_failure(&self, instance: &AgentInstanceId) {
        self.lock()
            .entries
            .entry(instance.clone())
            .or_insert_with(|| Entry::new(true))
            .auth_failed = true;
        self.publish(std::slice::from_ref(instance));
    }

    /// An agent that tells its own sign-in told it (ACP `auth/status`): the
    /// answer of the instance's sign-in probe until the next one. Signed in
    /// also ends an auth failure reported before. An instance that isn't
    /// listed has no readiness to change.
    pub fn report_auth(&self, instance: &AgentInstanceId, auth: AuthState) {
        {
            let mut state = self.lock();
            let Some(entry) = state.entries.get_mut(instance) else {
                return;
            };
            if auth == AuthState::SignedIn {
                entry.auth_failed = false;
            }
            entry.auth = Some(AuthReport {
                state: auth,
                ..AuthReport::default()
            });
        }
        self.publish(std::slice::from_ref(instance));
    }

    /// Classify every instance again from what is known, probing nothing:
    /// what a manifest change does.
    pub fn reevaluate(&self) {
        let ids = self.lock().order.clone();
        self.publish(&ids);
    }

    /// The current snapshot of `instance`, if it is listed.
    pub fn snapshot(&self, instance: &AgentInstanceId) -> Option<ReadinessSnapshot> {
        let state = self.lock();
        self.snapshot_locked(&state, instance)
    }

    // -----------------------------------------------------------------------
    // Fixes
    // -----------------------------------------------------------------------

    /// Apply `fix` to `instance` and answer its snapshot. An install starts
    /// and answers `installing` at once. Sign-in, "update mine" and "choose
    /// a binary" happen in their dialogs: the snapshot comes back unchanged.
    pub async fn apply_fix(
        &self,
        instance: &AgentInstanceId,
        fix: ReadinessFix,
    ) -> Result<ReadinessSnapshot, ReadinessError> {
        self.known_instance(instance).await?;
        match fix {
            ReadinessFix::Enable => self.enable(instance).await?,
            ReadinessFix::Install => self.start_job(instance.kind(), Job::Agent),
            ReadinessFix::InstallRuntime => self.install_runtime(instance)?,
            ReadinessFix::UseManaged => self.use_managed(instance).await?,
            ReadinessFix::UseAutomatic => self.use_automatic(instance).await?,
            ReadinessFix::RepairSharedFolder => {
                self.deps
                    .shared_folders
                    .repair(instance)
                    .await
                    .map_err(ReadinessError::Failed)?;
                self.mark_checking(std::slice::from_ref(instance));
                self.evaluate(instance, false).await;
            }
            // SignIn, UpdateMine, ChooseBinary: UI-driven.
            _ => {}
        }
        self.snapshot(instance)
            .ok_or_else(|| ReadinessError::UnknownInstance(instance.clone()))
    }

    async fn enable(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
        let conn = &self.deps.db.conn;
        let kind = instance.kind();
        if let Some(row) = agent_setting_service::get_by_agent_type(conn, kind).await? {
            if !row.enabled {
                agent_setting_service::update_preferences(conn, kind, true, row.env_json).await?;
            }
        }
        if !instance.is_default() {
            agent_instance_service::update(
                conn,
                instance,
                InstancePatch {
                    enabled: Some(true),
                    ..InstancePatch::default()
                },
            )
            .await?;
        }
        emit_acp_agents_updated(&self.deps.emitter, "readiness_enabled", Some(kind));
        let ids = self.sync_instances().await?;
        let of_kind: Vec<AgentInstanceId> =
            ids.into_iter().filter(|id| id.kind() == kind).collect();
        self.publish(&of_kind);
        // A newly enabled instance gets its first sign-in probe.
        self.evaluate(instance, false).await;
        Ok(())
    }

    fn install_runtime(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
        let missing = self
            .lock()
            .entries
            .get(instance)
            .and_then(|entry| entry.detected.as_ref())
            .and_then(|detected| detected.missing_runtime);
        match missing {
            Some(MissingRuntime::Uv) => {
                self.start_job(instance.kind(), Job::Uv);
                Ok(())
            }
            // Codeg doesn't install Node.js (Pi's npm route asks for it too).
            Some(MissingRuntime::Node) | None => Err(ReadinessError::RuntimeInstallUnsupported {
                runtime: "Node.js".to_owned(),
                url: NODE_DOWNLOAD_URL.to_owned(),
            }),
        }
    }

    /// Use Codeg's copy: the source setting becomes Codeg's (an explicit
    /// program would win over it, so it goes), then install it if it isn't.
    /// For an ACP agent Codeg's copy is what its install pipeline installs.
    async fn use_managed(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
        let kind = instance.kind();
        if Cli::from_agent_type(kind).is_none() {
            self.start_job(kind, Job::Agent);
            return Ok(());
        }
        settings::update(&self.deps.db.conn, instance, |settings| {
            settings.source = SourceSetting::Codeg;
            settings.explicit_path = None;
        })
        .await?;
        self.mark_checking(std::slice::from_ref(instance));
        self.evaluate(instance, false).await;
        let managed = self
            .lock()
            .entries
            .get(instance)
            .and_then(|entry| entry.detected.as_ref())
            .and_then(|detected| detected.used.as_ref())
            .is_some_and(|used| used.source.origin == BinaryOrigin::Codeg);
        if !managed {
            self.start_job(kind, Job::Agent);
        }
        Ok(())
    }

    /// Undo "Use Codeg's copy" and a chosen program: detection picks the copy
    /// again. An ACP agent has no such choice.
    async fn use_automatic(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
        if Cli::from_agent_type(instance.kind()).is_none() {
            return Ok(());
        }
        settings::update(&self.deps.db.conn, instance, |settings| {
            *settings = BinarySettings::default();
        })
        .await?;
        self.mark_checking(std::slice::from_ref(instance));
        self.publish(std::slice::from_ref(instance));
        self.evaluate(instance, true).await;
        Ok(())
    }

    /// Mark an install of `kind` as running (every instance of it reads
    /// `installing`); `false` when one runs already.
    fn claim_install(&self, kind: AgentType) -> bool {
        {
            let mut state = self.lock();
            if matches!(state.installs.get(&kind), Some(InstallState::Installing { .. })) {
                return false;
            }
            state
                .installs
                .insert(kind, InstallState::Installing { progress: None });
        }
        self.publish(&self.ids_of_kind(kind));
        true
    }

    /// Start an install of `kind` unless one runs already.
    fn start_job(&self, kind: AgentType, job: Job) {
        let Some(service) = self.me.upgrade() else {
            return;
        };
        if !self.claim_install(kind) {
            return;
        }
        tokio::spawn(async move {
            let result = match (job, Cli::from_agent_type(kind)) {
                (Job::Uv, _) => service.deps.acp.install_uv().await,
                (Job::Agent, Some(cli)) => {
                    let installed = service.run_cli_install(cli, None, Arc::new(|_| {})).await;
                    if installed.is_ok() {
                        emit_acp_agents_updated(
                            &service.deps.emitter,
                            "runtime_installed",
                            Some(kind),
                        );
                    }
                    installed.map(|_| ()).map_err(|failure| failure.log)
                }
                (Job::Agent, None) => service.deps.acp.install(kind).await,
            };
            service.finish_job(kind, result).await;
        });
    }

    /// Install Codeg's copy of `cli`, reporting the percentage on the
    /// snapshots and every phase to `on_phase`. The caller holds the claim
    /// ([`Self::claim_install`]).
    async fn run_cli_install(
        self: &Arc<Self>,
        cli: Cli,
        version: Option<&str>,
        on_phase: Arc<dyn Fn(InstallPhase) + Send + Sync>,
    ) -> Result<String, InstallFailure> {
        let kind = cli.agent_type();
        let reporter = Arc::clone(self);
        let progress: Arc<dyn Fn(InstallPhase) + Send + Sync> = Arc::new(move |phase| {
            reporter.install_progress(kind, phase.percent());
            on_phase(phase);
        });
        let result = self.deps.natives.install(cli, version, progress).await;
        if result.is_ok() && cli == Cli::Codex {
            codex_catalog_refresh::kick(Kick::CodexChanged);
        }
        result
    }

    fn install_progress(&self, kind: AgentType, percent: Option<u8>) {
        if percent.is_none() {
            return;
        }
        {
            let mut state = self.lock();
            match state.installs.get_mut(&kind) {
                Some(InstallState::Installing { progress }) if *progress != percent => {
                    *progress = percent;
                }
                _ => return,
            }
        }
        self.publish(&self.ids_of_kind(kind));
    }

    async fn finish_job(&self, kind: AgentType, result: Result<(), String>) {
        let ids = self.record_install(kind, result);
        // After an install: detect again and probe sign-in.
        join_all(ids.iter().map(|id| self.evaluate(id, true))).await;
    }

    /// Record how the install of `kind` ended. Answers the instances to
    /// check again: every one of the kind, none after a failure.
    fn record_install(
        &self,
        kind: AgentType,
        result: Result<(), String>,
    ) -> Vec<AgentInstanceId> {
        let ids = self.ids_of_kind(kind);
        match result {
            Ok(()) => {
                self.lock().installs.remove(&kind);
                self.mark_checking(&ids);
                self.publish(&ids);
                ids
            }
            Err(log) => {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %kind, "agent install failed");
                self.lock()
                    .installs
                    .insert(kind, InstallState::Failed { log });
                self.publish(&ids);
                Vec::new()
            }
        }
    }

    // -----------------------------------------------------------------------
    // Automatic upgrades of Codeg's copies
    // -----------------------------------------------------------------------

    /// Move Codeg's copies to the releases that are due (§4), for the CLIs an
    /// instance that is on runs Codeg's copy of. A running session keeps its
    /// version. Quiet when it fails: the copy in place goes on working, and
    /// the next round asks again.
    pub(crate) async fn upgrade_managed(self: &Arc<Self>) {
        for cli in Cli::ALL {
            if self.runs_managed(cli) {
                if let Err(error) = self.upgrade_cli(cli).await {
                    tracing::debug!(target: "codeg_lib::readiness::service",
                        %cli, %error, "Codeg's copy was not upgraded");
                }
            }
        }
    }

    /// Whether an instance of `cli`'s kind that is on runs Codeg's copy.
    fn runs_managed(&self, cli: Cli) -> bool {
        let kind = cli.agent_type();
        self.lock().entries.iter().any(|(id, entry)| {
            id.kind() == kind
                && entry.enabled
                && entry
                    .detected
                    .as_ref()
                    .and_then(|detected| detected.used.as_ref())
                    .is_some_and(|used| used.source.origin == BinaryOrigin::Codeg)
        })
    }

    async fn upgrade_cli(self: &Arc<Self>, cli: Cli) -> Result<(), String> {
        let kind = cli.agent_type();
        // Asked before the claim: a check that finds nothing never reads as
        // an install. While an install runs, the claim is refused.
        if !self.deps.natives.upgrade_due(cli).await? || !self.claim_install(kind) {
            return Ok(());
        }
        let reporter = Arc::clone(self);
        let progress: Arc<dyn Fn(InstallPhase) + Send + Sync> =
            Arc::new(move |phase| reporter.install_progress(kind, phase.percent()));
        let upgraded = self.deps.natives.upgrade(cli, progress).await;
        if !matches!(upgraded, Ok(Some(_))) {
            self.lock().installs.remove(&kind);
            self.publish(&self.ids_of_kind(kind));
            return upgraded.map(|_| ());
        }
        if cli == Cli::Codex {
            codex_catalog_refresh::kick(Kick::CodexChanged);
        }
        emit_acp_agents_updated(&self.deps.emitter, "runtime_installed", Some(kind));
        self.finish_job(kind, Ok(())).await;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // The agents page's install commands, for the native CLIs
    // -----------------------------------------------------------------------

    /// The copy a launch of `cli`'s default instance runs, looked up without
    /// the network.
    pub async fn located(&self, cli: Cli) -> Option<UsedCopy> {
        let instance = AgentInstanceId::default_for(cli.agent_type());
        let settings = settings::load(&self.deps.db.conn, &instance).await;
        self.deps.natives.locate(cli, &settings).await
    }

    /// The version an install of `kind` takes by default: the manifest's
    /// tested version, else the catalog's.
    pub fn tested_version(&self, kind: AgentType) -> Option<String> {
        self.deps.compat.tested_version(kind)
    }

    /// The vendor's newest release of `cli`, when an install would take it.
    pub async fn latest_version(&self, cli: Cli) -> Result<Option<String>, ReadinessError> {
        self.deps
            .natives
            .latest(cli)
            .await
            .map_err(ReadinessError::Failed)
    }

    /// Install Codeg's copy of `cli` (`version`, by default the tested one)
    /// and answer its version once it is active. The instances are checked
    /// again behind the answer. Refused while another install of it runs.
    pub async fn install_cli(
        &self,
        cli: Cli,
        version: Option<String>,
        on_phase: Arc<dyn Fn(InstallPhase) + Send + Sync>,
    ) -> Result<String, ReadinessError> {
        let kind = cli.agent_type();
        // The instances that read `installing` are the listed ones.
        self.sync_instances().await?;
        let Some(service) = self.me.upgrade() else {
            return Err(ReadinessError::Failed("Codeg is shutting down".to_owned()));
        };
        if !self.claim_install(kind) {
            return Err(being_installed(cli));
        }
        // A task of its own: a caller that goes away (a closed page) neither
        // stops the install half way nor leaves it reading `installing`.
        let install = tokio::spawn(async move {
            let installed = service
                .run_cli_install(cli, version.as_deref(), on_phase)
                .await;
            let (answer, outcome) = match installed {
                Ok(version) => (Ok(version), Ok(())),
                Err(InstallFailure { reason, log }) => {
                    (Err(ReadinessError::Failed(reason)), Err(log))
                }
            };
            let ids = service.record_install(kind, outcome);
            tokio::spawn(async move {
                join_all(ids.iter().map(|id| service.evaluate(id, true))).await;
            });
            answer
        });
        install
            .await
            .map_err(|error| ReadinessError::Failed(error.to_string()))?
    }

    /// Remove Codeg's copies of `cli`; whether there was one. The user's own
    /// copy stays, and a version a running session uses stays until it ends.
    pub async fn uninstall_cli(&self, cli: Cli) -> Result<bool, ReadinessError> {
        let kind = cli.agent_type();
        let ids: Vec<AgentInstanceId> = self
            .sync_instances()
            .await?
            .into_iter()
            .filter(|id| id.kind() == kind)
            .collect();
        if matches!(
            self.lock().installs.get(&kind),
            Some(InstallState::Installing { .. })
        ) {
            return Err(being_installed(cli));
        }
        let had_copy = self
            .deps
            .natives
            .uninstall(cli)
            .await
            .map_err(ReadinessError::Failed)?;
        {
            // An earlier install's failure says nothing about now.
            let mut state = self.lock();
            if matches!(state.installs.get(&kind), Some(InstallState::Failed { .. })) {
                state.installs.remove(&kind);
            }
        }
        if had_copy && cli == Cli::Codex {
            codex_catalog_refresh::kick(Kick::CodexChanged);
        }
        if let Some(service) = self.me.upgrade() {
            self.mark_checking(&ids);
            self.publish(&ids);
            tokio::spawn(async move {
                join_all(ids.iter().map(|id| service.evaluate(id, true))).await;
            });
        }
        Ok(had_copy)
    }

    // -----------------------------------------------------------------------
    // Install plan, diagnostics, choosing a binary, updating the user's copy
    // -----------------------------------------------------------------------

    /// What "Install" will do, before it starts.
    pub async fn install_plan(
        &self,
        instance: &AgentInstanceId,
    ) -> Result<InstanceInstallPlan, ReadinessError> {
        self.known_instance(instance).await?;
        let kind = instance.kind();
        let plan = match Cli::from_agent_type(kind) {
            Some(cli) => self.deps.natives.install_plan(cli).await?,
            None => self.deps.acp.install_plan(kind).await?,
        };
        Ok(InstanceInstallPlan {
            instance: instance.clone(),
            plan,
        })
    }

    /// Every candidate found and why it was used or skipped; for an ACP
    /// agent, the one detected copy.
    pub async fn diagnostics(
        &self,
        instance: &AgentInstanceId,
    ) -> Result<InstanceDiagnostics, ReadinessError> {
        self.known_instance(instance).await?;
        let kind = instance.kind();
        let detected = self.detected_or_evaluate(instance).await;
        let last_install_log = self.failed_install_log(kind).or_else(|| {
            Cli::from_agent_type(kind).and_then(|cli| self.deps.natives.last_install_log(cli))
        });
        Ok(InstanceDiagnostics {
            instance: instance.clone(),
            diagnostics: AgentDiagnostics {
                candidates: detected.candidates,
                update_command: detected.update_command,
                last_install_log,
            },
        })
    }

    /// "Choose an installed binary…": `path` must be an executable file; it
    /// becomes the instance's explicit program, and detection runs again.
    pub async fn choose_binary(
        &self,
        instance: &AgentInstanceId,
        path: &str,
    ) -> Result<ReadinessSnapshot, ReadinessError> {
        self.known_instance(instance).await?;
        if Cli::from_agent_type(instance.kind()).is_none() {
            return Err(ReadinessError::Unsupported(format!(
                "{} runs the copy its install found; choosing another binary is for \
                 Claude Code, Codex and Pi",
                instance.kind()
            )));
        }
        let path = validate_executable(path)?;
        settings::update(&self.deps.db.conn, instance, |settings| {
            settings.explicit_path = Some(path.to_string_lossy().into_owned());
        })
        .await?;
        self.mark_checking(std::slice::from_ref(instance));
        self.publish(std::slice::from_ref(instance));
        self.evaluate(instance, true).await;
        self.snapshot(instance)
            .ok_or_else(|| ReadinessError::UnknownInstance(instance.clone()))
    }

    /// "Update mine" → "Run in terminal": Codeg's terminal
    /// `agent-update-<instance>` runs the update command readiness computed,
    /// as a program and arguments under the resolver's env; readiness
    /// detects again when it exits. While it runs, the same id is answered.
    pub async fn run_update(&self, instance: &AgentInstanceId) -> Result<String, ReadinessError> {
        self.known_instance(instance).await?;
        let terminal_id = update_terminal_id(instance);
        if self.deps.terminal.is_running(&terminal_id) {
            return Ok(terminal_id);
        }
        let detected = self.detected_or_evaluate(instance).await;
        let no_command = || {
            ReadinessError::Unsupported(format!("there is no update command for {instance}"))
        };
        let command = detected.update_command.as_deref().ok_or_else(no_command)?;
        let (program, args) = split_command(
            command,
            &command_name(instance.kind()),
            detected.used.as_ref(),
        )
        .ok_or_else(no_command)?;
        // Without the instance's env the updater could reach another
        // installation (another home, another PATH): refuse instead.
        let launch = self
            .deps
            .resolver
            .resolve(instance, PathBuf::from(&program))
            .await
            .map_err(|error| {
                ReadinessError::Failed(format!(
                    "the launch of {instance} did not resolve, so its update was not run: {error}"
                ))
            })?;
        let run = build_run(instance, program, args, &launch, self.deps.data_dir.clone());
        if let Err(error) = self.deps.terminal.spawn(&run) {
            // A second call racing this one started it first.
            if self.deps.terminal.is_running(&terminal_id) {
                return Ok(terminal_id);
            }
            return Err(ReadinessError::Failed(error));
        }
        self.watch_update(instance.clone(), terminal_id.clone());
        Ok(terminal_id)
    }

    /// Detect `instance` again once its update terminal exits.
    fn watch_update(&self, instance: AgentInstanceId, terminal_id: String) {
        let fresh = self
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(terminal_id.clone());
        let Some(service) = self.me.upgrade().filter(|_| fresh) else {
            return;
        };
        tokio::spawn(async move {
            while service.deps.terminal.is_running(&terminal_id) {
                tokio::time::sleep(service.deps.exit_poll).await;
            }
            service
                .watched
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&terminal_id);
            if let Err(error) = service.refresh(Some(&instance)).await {
                tracing::debug!(target: "codeg_lib::readiness::service",
                    %instance, %error, "re-detecting after the update failed");
            }
        });
    }

    // -----------------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------------

    /// The listed instances, from the database: every kind's default
    /// instance (created as the agent list creates them) and the added ones
    /// that aren't deleted. Entries are kept for the listed ones only.
    async fn sync_instances(&self) -> Result<Vec<AgentInstanceId>, ReadinessError> {
        let conn = &self.deps.db.conn;
        let kinds = (self.deps.kinds)();
        let defaults: Vec<AgentDefaultInput> = kinds
            .iter()
            .enumerate()
            .map(|(idx, kind)| AgentDefaultInput {
                agent_type: *kind,
                registry_id: registry::registry_id_for(*kind).to_string(),
                default_sort_order: idx as i32,
            })
            .collect();
        agent_setting_service::ensure_defaults(conn, &defaults).await?;
        let summaries = agent_instance_service::list(conn, false).await?;
        let known: HashSet<AgentType> = kinds.into_iter().collect();
        let kind_enabled: HashMap<AgentType, bool> = summaries
            .iter()
            .filter(|summary| summary.id.is_default())
            .map(|summary| (summary.id.kind(), summary.enabled))
            .collect();
        let listed: Vec<(AgentInstanceId, bool)> = summaries
            .into_iter()
            .filter(|summary| known.contains(&summary.id.kind()) && summary.removed_at.is_none())
            .map(|summary| {
                let kind_on = kind_enabled.get(&summary.id.kind()).copied().unwrap_or(true);
                let enabled = summary.enabled && (summary.id.is_default() || kind_on);
                (summary.id, enabled)
            })
            .collect();
        let ids: Vec<AgentInstanceId> = listed.iter().map(|(id, _)| id.clone()).collect();
        let keep: HashSet<&AgentInstanceId> = ids.iter().collect();
        let mut state = self.lock();
        state.entries.retain(|id, _| keep.contains(id));
        for (id, enabled) in listed {
            state
                .entries
                .entry(id)
                .or_insert_with(|| Entry::new(enabled))
                .enabled = enabled;
        }
        state.order = ids.clone();
        Ok(ids)
    }

    async fn known_instance(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
        if self.sync_instances().await?.contains(instance) {
            Ok(())
        } else {
            Err(ReadinessError::UnknownInstance(instance.clone()))
        }
    }

    /// The instances never checked and not being checked, now marked as
    /// being checked.
    fn claim_unchecked(&self, ids: &[AgentInstanceId]) -> Vec<AgentInstanceId> {
        let mut state = self.lock();
        let mut claimed = Vec::new();
        for id in ids {
            if let Some(entry) = state.entries.get_mut(id) {
                if entry.detected.is_none() && !entry.checking {
                    entry.checking = true;
                    claimed.push(id.clone());
                }
            }
        }
        claimed
    }

    fn mark_checking(&self, ids: &[AgentInstanceId]) {
        let mut state = self.lock();
        for id in ids {
            if let Some(entry) = state.entries.get_mut(id) {
                entry.checking = true;
            }
        }
    }

    fn ids_of_kind(&self, kind: AgentType) -> Vec<AgentInstanceId> {
        self.lock()
            .order
            .iter()
            .filter(|id| id.kind() == kind)
            .cloned()
            .collect()
    }

    fn failed_install_log(&self, kind: AgentType) -> Option<String> {
        match self.lock().installs.get(&kind) {
            Some(InstallState::Failed { log }) => Some(log.clone()),
            _ => None,
        }
    }

    fn cached_detection(&self, instance: &AgentInstanceId) -> Option<Detected> {
        self.lock()
            .entries
            .get(instance)
            .and_then(|entry| entry.detected.clone())
    }

    async fn detected_or_evaluate(&self, instance: &AgentInstanceId) -> Detected {
        if let Some(detected) = self.cached_detection(instance) {
            return detected;
        }
        self.mark_checking(std::slice::from_ref(instance));
        self.evaluate(instance, false).await;
        self.cached_detection(instance).unwrap_or_default()
    }

    /// Detect `instance`, check its shared folder, and probe its sign-in
    /// when it is installed and on: always with `probe_again`, else only if
    /// it was never probed. Then publish.
    async fn evaluate(&self, instance: &AgentInstanceId, probe_again: bool) {
        // Held for the detection and the probe only: nothing below waits on
        // another evaluation or on an install. The semaphore is never closed.
        let Ok(permit) = self.evaluations.acquire().await else {
            return;
        };
        let kind = instance.kind();
        let (detected, source_chosen) = match Cli::from_agent_type(kind) {
            Some(cli) => {
                let settings = settings::load(&self.deps.db.conn, instance).await;
                let detected = self.deps.natives.detect(cli, &settings).await;
                (detected, !settings.is_automatic())
            }
            None => (self.deps.acp.detect(kind).await, false),
        };
        let shared_conflict = self.deps.shared_folders.has_conflict(instance).await;
        let (enabled, probed) = self
            .lock()
            .entries
            .get(instance)
            .map_or((false, false), |entry| (entry.enabled, entry.auth.is_some()));
        let report = match detected.used.as_ref() {
            Some(used) if enabled && (probe_again || !probed) => self.probe(instance, used).await,
            _ => None,
        };
        drop(permit);
        {
            let mut state = self.lock();
            if let Some(entry) = state.entries.get_mut(instance) {
                entry.detected = Some(detected);
                entry.checking = false;
                entry.shared_conflict = shared_conflict;
                entry.source_chosen = source_chosen;
                if let Some(report) = report {
                    if report.state == AuthState::SignedIn {
                        entry.auth_failed = false;
                    }
                    entry.auth = Some(report);
                }
            }
        }
        self.publish(std::slice::from_ref(instance));
    }

    /// The kind's `AuthProbe` under the instance's `ResolvedLaunch`; the
    /// account it finds goes to the usage-limit evidence.
    async fn probe(&self, instance: &AgentInstanceId, used: &UsedCopy) -> Option<AuthReport> {
        let mut launch = match self
            .deps
            .resolver
            .resolve(instance, used.program.clone())
            .await
        {
            Ok(launch) => launch,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %instance, %error, "sign-in probe: the launch did not resolve");
                return None;
            }
        };
        for (name, value) in &used.extra_env {
            launch.env_remove.retain(|removed| removed != name);
            launch.env_set.insert(name.clone(), value.clone());
        }
        let report = self.deps.probes.get(instance.kind()).probe(&launch).await;
        crate::usage_limits::service::note_account(
            &launch.credential_binding,
            report.account.clone(),
        );
        Some(report)
    }

    /// Onboarding's agent pass, once: after the first pass in which no
    /// built-in kind's default instance is still unchecked. The agent list
    /// refreshes when it changed anything.
    async fn maybe_settle(&self) {
        if self.settled.load(Ordering::Acquire) {
            return;
        }
        let _serial = self.settling.lock().await;
        if self.settled.load(Ordering::Acquire) {
            return;
        }
        let Some(facts) = self.first_pass_facts() else {
            return;
        };
        match self.deps.settler.settle(&facts).await {
            Ok(plan) => {
                self.settled.store(true, Ordering::Release);
                let changed = plan
                    .as_ref()
                    .is_some_and(|plan| !plan.enable.is_empty() || !plan.disable.is_empty());
                if changed {
                    emit_acp_agents_updated(&self.deps.emitter, "onboarding_settled", None);
                    match self.sync_instances().await {
                        Ok(ids) => self.publish(&ids),
                        Err(error) => tracing::warn!(target: "codeg_lib::readiness::service",
                            %error, "re-reading the agents after onboarding's pass failed"),
                    }
                }
            }
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %error, "onboarding's agent pass failed; it runs again after the next pass");
            }
        }
    }

    /// The built-in kinds' facts, once every default instance of one has
    /// been checked; `None` before.
    fn first_pass_facts(&self) -> Option<Vec<AgentFact>> {
        let state = self.lock();
        let idle = InstallState::Idle;
        let mut facts = Vec::new();
        for id in &state.order {
            if !id.is_default() || id.kind().is_custom() {
                continue;
            }
            let entry = state.entries.get(id)?;
            if entry.checking {
                return None;
            }
            let detected = entry.detected.as_ref()?;
            let known = known_of(id, entry, &idle);
            facts.push(AgentFact {
                kind: id.kind(),
                installed: detected.used.is_some(),
                auth: effective_auth(&known),
            });
        }
        (!facts.is_empty()).then_some(facts)
    }

    fn snapshot_locked(&self, state: &State, id: &AgentInstanceId) -> Option<ReadinessSnapshot> {
        let entry = state.entries.get(id)?;
        let idle = InstallState::Idle;
        let install = state.installs.get(&id.kind()).unwrap_or(&idle);
        let known = known_of(id, entry, install);
        Some(classify(&known, self.deps.compat.as_ref(), Utc::now()))
    }

    fn snapshots_of(&self, ids: &[AgentInstanceId]) -> Vec<ReadinessSnapshot> {
        let state = self.lock();
        ids.iter()
            .filter_map(|id| self.snapshot_locked(&state, id))
            .collect()
    }

    /// Publish the snapshots of `ids` that changed since they were last
    /// published.
    fn publish(&self, ids: &[AgentInstanceId]) {
        let mut changed = Vec::new();
        {
            let mut state = self.lock();
            for id in ids {
                let Some(snapshot) = self.snapshot_locked(&state, id) else {
                    continue;
                };
                if let Some(entry) = state.entries.get_mut(id) {
                    if entry.last.as_ref() != Some(&snapshot) {
                        entry.last = Some(snapshot.clone());
                        changed.push(snapshot);
                    }
                }
            }
        }
        for snapshot in changed {
            emit_event(&self.deps.emitter, READINESS_CHANGED_EVENT, &snapshot);
        }
    }

    /// The first pass at startup: every instance checked once.
    async fn first_pass(&self) {
        let ids = match self.sync_instances().await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %error, "readiness could not list the agents");
                return;
            }
        };
        let pending = self.claim_unchecked(&ids);
        join_all(pending.iter().map(|id| self.evaluate(id, false))).await;
        self.maybe_settle().await;
    }
}

fn being_installed(cli: Cli) -> ReadinessError {
    ReadinessError::Failed(format!("{cli} is being installed; try again once that is done"))
}

fn known_of<'a>(
    id: &'a AgentInstanceId,
    entry: &'a Entry,
    install: &'a InstallState,
) -> Known<'a> {
    Known {
        instance: id,
        enabled: entry.enabled,
        detected: entry.detected.as_ref(),
        checking: entry.checking,
        auth: entry.auth.as_ref(),
        auth_failed: entry.auth_failed,
        install,
        shared_conflict: entry.shared_conflict,
        source_chosen: entry.source_chosen,
    }
}

/// The command name an update command starts with when it runs the CLI
/// itself (`claude update`, `pi update`).
fn command_name(kind: AgentType) -> String {
    match Cli::from_agent_type(kind) {
        Some(cli) => cli.name().to_owned(),
        None => catalog::record(kind)
            .map_or_else(|| kind.to_string(), |record| record.command.clone()),
    }
}

/// `raw` as an absolute path to an executable file.
pub(crate) fn validate_executable(raw: &str) -> Result<PathBuf, ReadinessError> {
    let path = PathBuf::from(raw.trim());
    if !path.is_absolute() {
        return Err(ReadinessError::NotExecutable(path));
    }
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() && has_execute_bit(&metadata) => Ok(path),
        _ => Err(ReadinessError::NotExecutable(path)),
    }
}

#[cfg(unix)]
fn has_execute_bit(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn has_execute_bit(_metadata: &std::fs::Metadata) -> bool {
    true
}

#[async_trait]
impl ReadinessSource for ReadinessService {
    async fn snapshots(&self) -> Vec<ReadinessSnapshot> {
        match self.list().await {
            Ok(snapshots) => snapshots,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %error, "readiness could not list the agents");
                Vec::new()
            }
        }
    }
}
