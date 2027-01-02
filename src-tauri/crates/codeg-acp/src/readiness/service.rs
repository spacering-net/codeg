//! [`ReadinessService`]: one snapshot per instance, kept current and
//! published as `agent-readiness-changed`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, BinaryOrigin, BlockReason, InstallState, LaunchState,
    ReadinessFix, ReadinessSnapshot,
};
use futures_util::future::join_all;
use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::acp::codex_catalog_refresh::{self, Kick};
use crate::acp::registry;
use crate::agents::catalog;
use crate::agents::manifest::{CompatManifest, ManifestStore};
use crate::commands::acp::emit_acp_agents_updated;
use crate::commands::onboarding::ReadinessSource;
use crate::db::service::agent_instance_service::{self, InstancePatch};
use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
use crate::db::service::app_metadata_service;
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
    MissingRuntime, NativeRuntime, SharedFolders, SourceAuth, UpdateTerminal, UpgradeFailure,
    UsedCopy,
};
use super::settings::{self, BinarySettings};
use super::update_run::{build_run, split_command, update_terminal_id, PtyUpdateTerminal};
use super::ReadinessError;

/// The `app_metadata` key that says that the CLIs the old adapters had brought
/// along were looked after ([`ReadinessService::replace_old_adapters`]).
const OLD_ADAPTERS_REPLACED_KEY: &str = "old_adapters_replaced";

/// The event each changed snapshot is published on (payload: the snapshot).
pub const READINESS_CHANGED_EVENT: &str = "agent-readiness-changed";

/// Where Node.js comes from: Codeg doesn't install it.
const NODE_DOWNLOAD_URL: &str = "https://nodejs.org/en/download";

/// How often a running "Run in terminal" update is looked at for its exit.
const UPDATE_EXIT_POLL: Duration = Duration::from_secs(1);

/// At most this many instances are checked (detection, preflight, sign-in
/// probe) at once in a pass over all of them: a cold start lists every agent,
/// and each check starts version and preflight processes.
pub const MAX_CONCURRENT_EVALUATIONS: usize = 4;

/// The slots of the checks somebody waits for (one agent looked at again, a
/// fix, an install that ended), so that none queues behind a pass.
pub const MAX_ASKED_EVALUATIONS: usize = 2;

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
    /// The number of the last check asked for: the one that ends `checking`.
    newest_check: u64,
    /// The checks the detection and the sign-in state come from: an older
    /// one that takes longer never overwrites them.
    detected_by: u64,
    auth_by: u64,
    auth: Option<AuthReport>,
    /// What it runs on instead of a login ([`SourceAuth::Known`]).
    credential: Option<String>,
    /// What the agent itself last said ([`ReadinessService::report_auth`]):
    /// the answer where a check can't tell.
    said: Option<AuthState>,
    auth_failed: bool,
    /// The login that was there when it was refused ([`AuthReport::login`]),
    /// once a check after that has read it.
    refused: Option<String>,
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
            newest_check: 0,
            detected_by: 0,
            auth_by: 0,
            auth: None,
            credential: None,
            said: None,
            auth_failed: false,
            refused: None,
            shared_conflict: false,
            source_chosen: false,
            last: None,
        }
    }
}

impl Entry {
    /// Whether its sign-in is told by the agent's files alone.
    fn told_by_files(&self) -> bool {
        self.auth.as_ref().is_some_and(|report| report.login.is_some())
    }
}

#[derive(Default)]
struct State {
    /// The listed instances, in list order.
    order: Vec<AgentInstanceId>,
    /// Theirs, and those of the sources still being signed in to.
    entries: HashMap<AgentInstanceId, Entry>,
    /// Install jobs by kind: every instance of a kind runs the same binary.
    installs: HashMap<AgentType, InstallState>,
    /// The running installs that can still be cancelled.
    cancels: HashMap<AgentType, CancellationToken>,
    /// The agents whose upgrade comes after the running one, in their order;
    /// `None` while none runs ([`ReadinessService::upgrade`]).
    upgrades: Option<VecDeque<AgentType>>,
    /// The agents that were there when an installer began to put another
    /// version in their place ([`ReadinessService::replacing`]).
    replaced: HashSet<AgentType>,
    /// The instances that use Codeg's copy as soon as it is installed, with
    /// the settings they had when that was asked
    /// ([`ReadinessService::settle_use_managed`]).
    want_managed: HashMap<AgentInstanceId, BinarySettings>,
    /// How many checks were asked for: each one's number.
    checks: u64,
}

impl State {
    /// The number of a check of `id` that is asked for now.
    fn next_check(&mut self, id: &AgentInstanceId) -> u64 {
        self.checks += 1;
        if let Some(entry) = self.entries.get_mut(id) {
            entry.newest_check = self.checks;
        }
        self.checks
    }
}

/// What an install job installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// The agent itself.
    Agent,
    /// `uv`, the runtime a `uvx` agent needs.
    Uv,
}

/// How an install ended.
enum Ended {
    Installed,
    /// With its log.
    Failed(String),
    /// The user stopped it: nothing changed, and nothing failed.
    Cancelled,
}

impl From<Result<(), String>> for Ended {
    fn from(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Ended::Installed,
            Err(log) => Ended::Failed(log),
        }
    }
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

/// The copy of `kind`'s CLI its default account launches, with the version
/// detection read from it: a program unchanged since isn't started for it
/// again. For what runs the CLI outside a session. `None` without one, before
/// the service started, and for the agents that aren't native.
pub async fn default_copy(kind: AgentType) -> Option<UsedCopy> {
    let cli = Cli::from_agent_type(kind)?;
    running()?.located(cli).await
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

/// `instance` was turned on or off in its agent's list. Awaited, so the next
/// pick doesn't pass over one that is on again. Nothing before the service
/// started.
pub(crate) async fn switched(instance: &AgentInstanceId, on: bool) {
    let Some(service) = running() else {
        return;
    };
    if let Err(error) = service.follow_switches(instance.kind()).await {
        tracing::warn!(target: "codeg_lib::readiness::service",
            %instance, %error, "readiness could not follow a switch");
        return;
    }
    if on {
        // It may have been off since before anything looked at it.
        let instance = instance.clone();
        tokio::spawn(async move { service.evaluate(&instance, false).await });
    }
}

/// [`ReadinessService::credentials_saved`] on the running service. Nothing
/// before it started.
pub(crate) fn credentials_saved(instances: &[AgentInstanceId]) {
    if let Some(service) = running() {
        service.credentials_saved(instances);
    }
}

/// [`ReadinessService::works_again`] on the running service, for the turns
/// that go through. Nothing before it started.
pub(crate) fn works_again(instance: &AgentInstanceId) {
    if let Some(service) = running() {
        service.works_again(instance);
    }
}

/// `kind` was installed by a command that runs outside the service (the
/// settings page's own installer of an ACP agent): turn it on if it wasn't
/// there before. Nothing before the service started.
pub(crate) async fn agent_installed(kind: AgentType) {
    if let Some(service) = running() {
        service
            .turn_on_new(&AgentInstanceId::default_for(kind))
            .await;
    }
}

/// Such a command is about to put `kind` in place, and may clear away the
/// version that is there first. Nothing before the service started.
pub(crate) fn agent_replacing(kind: AgentType) {
    if let Some(service) = running() {
        service.replacing(kind);
    }
}

/// Such a command is about to remove `kind`. Nothing before the service
/// started.
pub(crate) fn agent_removing(kind: AgentType) {
    if let Some(service) = running() {
        service.removing(kind);
    }
}

/// The settings that choose Codeg's copy: an explicit program would win over
/// it.
fn managed_settings() -> BinarySettings {
    BinarySettings {
        source: SourceSetting::Codeg,
        explicit_path: None,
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
    /// Bound [`ReadinessService::check`], the one function every check goes
    /// through: the passes over all instances, and the checks somebody waits
    /// for. Tokio's semaphore is first come, first served.
    evaluations: tokio::sync::Semaphore,
    asked_evaluations: tokio::sync::Semaphore,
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
            asked_evaluations: tokio::sync::Semaphore::new(MAX_ASKED_EVALUATIONS),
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
            resolver: Arc::new(DbLaunchResolver::new(
                db_handle(),
                data_dir.to_path_buf(),
                emitter.clone(),
            )),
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
    /// force changes; a copy of Codeg's that it marks broken is replaced
    /// ([`Self::replace_unusable_copies`]). Call inside the tokio runtime.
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
                    service.replace_unusable_copies();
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
                tokio::spawn(async move { service.evaluate_in_pass(&id).await });
            }
        }
        Ok(self.snapshots_of(&ids))
    }

    /// Detect again and probe sign-in again: `instance`, which may be one
    /// still being signed in to, or every one. The answer is the snapshots of
    /// what was refreshed. An auth failure reported earlier is forgotten, a
    /// refused key's too: the user asked to look again.
    pub async fn refresh(
        &self,
        instance: Option<&AgentInstanceId>,
    ) -> Result<Vec<ReadinessSnapshot>, ReadinessError> {
        let ids = self.sync_instances().await?;
        let targets = match instance {
            Some(id) if self.lock().entries.contains_key(id) => vec![id.clone()],
            Some(id) => return Err(ReadinessError::UnknownInstance(id.clone())),
            None => ids,
        };
        // One is somebody's to wait for; all of them are a pass.
        let asked = instance.is_some();
        // The user may have installed something meanwhile, on a new PATH.
        crate::runtime_store::forget_login_shell_path().await;
        crate::acp::preflight::look_again();
        {
            let mut state = self.lock();
            for id in &targets {
                if let Some(entry) = state.entries.get_mut(id) {
                    entry.auth_failed = false;
                    entry.said = None;
                }
            }
        }
        self.mark_checking(&targets);
        self.publish(&targets);
        join_all(targets.iter().map(|id| self.run_check(id, true, asked))).await;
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

    /// Look at `instance` again without forgetting what was refused.
    pub(crate) async fn look_again(&self, instance: &AgentInstanceId) {
        if self.lock().entries.contains_key(instance) {
            self.evaluate(instance, true).await;
        }
    }

    /// Probe the checked instances of `kind` again under its new settings.
    /// What they show stands until the answer is there; an auth failure
    /// reported under the old settings is forgotten, a refused key's once
    /// there is another one, and that of a login its files tell of once those
    /// changed.
    pub(crate) async fn settings_changed(&self, kind: AgentType) {
        let checked: Vec<AgentInstanceId> = {
            let mut state = self.lock();
            let of_kind = state.entries.iter_mut().filter(|(id, _)| id.kind() == kind);
            of_kind
                .filter(|(_, entry)| entry.detected.is_some())
                .map(|(id, entry)| {
                    entry.said = None;
                    if entry.credential.is_none() && !entry.told_by_files() {
                        entry.auth_failed = false;
                    }
                    id.clone()
                })
                .collect()
        };
        join_all(checked.iter().map(|id| self.evaluate(id, true))).await;
    }

    /// The key or address of `instances` was saved. Whatever refused the one
    /// before says nothing about this one, so they are free to be used when
    /// this returns; what they show then comes from a new check.
    pub(crate) fn credentials_saved(&self, instances: &[AgentInstanceId]) {
        let mut checked = Vec::new();
        {
            let mut state = self.lock();
            // A check asked for before this read the key before.
            let now = state.checks;
            for id in instances {
                let Some(entry) = state.entries.get_mut(id) else {
                    continue;
                };
                entry.auth_failed = false;
                entry.auth_by = now;
                let signed_out = |report: &AuthReport| report.state == AuthState::SignedOut;
                if entry.auth.as_ref().is_some_and(signed_out) {
                    entry.auth = None;
                }
                // One whose first check is under way needs another: that one's
                // answer isn't taken any more.
                if entry.detected.is_some() || entry.checking {
                    checked.push(id.clone());
                }
            }
        }
        self.publish(instances);
        let Some(service) = self.me.upgrade() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                join_all(checked.iter().map(|id| service.evaluate(id, true))).await;
            });
        }
    }

    /// `instance` answered: an auth failure reported before is over.
    pub(crate) fn works_again(&self, instance: &AgentInstanceId) {
        {
            let mut state = self.lock();
            let entry = state.entries.get_mut(instance);
            let Some(entry) = entry.filter(|entry| entry.auth_failed) else {
                return;
            };
            entry.auth_failed = false;
        }
        self.publish(std::slice::from_ref(instance));
    }

    /// A launch failed to authenticate: the instance reads signed out (and
    /// needs a sign-in) until a probe finds it signed in, its key is saved
    /// again or another one, it answers, or the user refreshes it. Files that
    /// hold a login don't say it is good, so where they are the probe another
    /// login has to be in them. For the shell and the drivers.
    pub fn report_auth_failure(&self, instance: &AgentInstanceId) {
        let by_files = {
            let mut state = self.lock();
            let entry = state
                .entries
                .entry(instance.clone())
                .or_insert_with(|| Entry::new(true));
            entry.auth_failed = true;
            entry.refused = None;
            entry.told_by_files()
        };
        self.publish(std::slice::from_ref(instance));
        if !by_files {
            return;
        }
        // The CLI may have written to them since the last look: which login it
        // was is read now, before the user signs in again.
        let service = self.me.upgrade();
        if let Some((service, runtime)) = service.zip(tokio::runtime::Handle::try_current().ok()) {
            let instance = instance.clone();
            runtime.spawn(async move { service.evaluate(&instance, true).await });
        }
    }

    /// An agent that tells its own sign-in told it (ACP `auth/status`): the
    /// answer of the instance's sign-in probe until the next one, and beyond
    /// where that can't tell. Signed in
    /// also ends an auth failure reported before. An instance that isn't
    /// listed has no readiness to change, and one that runs on a key has no
    /// login the agent could speak of.
    pub fn report_auth(&self, instance: &AgentInstanceId, auth: AuthState) {
        {
            let mut state = self.lock();
            // A probe asked for before this knows less.
            let now = state.checks;
            let Some(entry) = state.entries.get_mut(instance) else {
                return;
            };
            if entry.credential.is_some() {
                return;
            }
            if auth == AuthState::SignedIn {
                entry.auth_failed = false;
            }
            entry.said = Some(auth);
            entry.auth = Some(AuthReport {
                state: auth,
                login: entry.auth.take().and_then(|report| report.login),
                ..AuthReport::default()
            });
            entry.auth_by = now;
        }
        self.publish(std::slice::from_ref(instance));
    }

    /// Classify every instance again from what is known, probing nothing:
    /// what a manifest change does.
    pub fn reevaluate(&self) {
        let ids = self.lock().order.clone();
        self.publish(&ids);
    }

    /// The current snapshot of `instance`, if it is listed or being signed in
    /// to.
    pub fn snapshot(&self, instance: &AgentInstanceId) -> Option<ReadinessSnapshot> {
        let state = self.lock();
        self.snapshot_locked(&state, instance)
    }

    /// Whether `kind` is installed, by the last look at it; `None` before the
    /// first.
    pub fn installed(&self, kind: AgentType) -> Option<bool> {
        let state = self.lock();
        let entry = state.entries.get(&AgentInstanceId::default_for(kind))?;
        entry.detected.as_ref().map(Detected::installed)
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
            ReadinessFix::Install => self.start_job(instance, Job::Agent),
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
        self.switch_on(instance).await?;
        // A newly enabled instance gets its first sign-in probe.
        self.evaluate(instance, false).await;
        Ok(())
    }

    /// Turn `instance` on after its agent was installed, when nothing of the
    /// agent was there before: whoever installs an agent wants to use it. One
    /// that was there and switched off stays off through an update.
    pub(super) async fn turn_on_new(&self, instance: &AgentInstanceId) {
        let new = {
            let mut state = self.lock();
            // A check in between may have found it gone.
            let was_there = state.replaced.remove(&instance.kind());
            !was_there
                && state.entries.get(instance).is_some_and(|entry| {
                    let detected = entry.detected.as_ref();
                    !entry.enabled && detected.is_some_and(|detected| !detected.installed())
                })
        };
        if !new {
            return;
        }
        if let Err(error) = self.switch_on(instance).await {
            tracing::warn!(target: "codeg_lib::readiness::service",
                %instance, %error, "an installed agent was not turned on");
        }
    }

    /// Remember whether `kind` is there before another version takes its
    /// place, for [`Self::turn_on_new`]. One nobody looked for yet may be.
    pub(super) fn replacing(&self, kind: AgentType) {
        let mut state = self.lock();
        let there = state
            .entries
            .get(&AgentInstanceId::default_for(kind))
            .and_then(|entry| entry.detected.as_ref())
            .is_none_or(|detected| detected.installed());
        if there {
            state.replaced.insert(kind);
        }
    }

    /// Turn `instance` and its agent on. The agent's own settings stay in or
    /// out of its list as they are.
    async fn switch_on(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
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
        self.follow_switches(kind).await
    }

    /// Take over which of `kind`'s instances are on, and publish what that
    /// changes.
    pub(super) async fn follow_switches(&self, kind: AgentType) -> Result<(), ReadinessError> {
        let ids = self.sync_instances().await?;
        let of_kind: Vec<AgentInstanceId> =
            ids.into_iter().filter(|id| id.kind() == kind).collect();
        self.publish(&of_kind);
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
                self.start_job(instance, Job::Uv);
                Ok(())
            }
            // Codeg doesn't install Node.js (Pi's npm route asks for it too).
            Some(MissingRuntime::Node) | None => Err(ReadinessError::RuntimeInstallUnsupported {
                runtime: MissingRuntime::Node.name().to_owned(),
                url: NODE_DOWNLOAD_URL.to_owned(),
            }),
        }
    }

    /// Use Codeg's copy. One that isn't there is installed first, and until it
    /// is the instance goes on with what it uses: a download that fails or is
    /// cancelled takes nothing away.
    /// For an ACP agent Codeg's copy is what its install pipeline installs.
    async fn use_managed(&self, instance: &AgentInstanceId) -> Result<(), ReadinessError> {
        let conn = &self.deps.db.conn;
        if let Some(cli) = Cli::from_agent_type(instance.kind()) {
            let copy = self.deps.natives.locate(cli, &managed_settings()).await;
            if copy.is_some_and(|used| used.source.origin == BinaryOrigin::Codeg) {
                settings::update(conn, instance, |settings| *settings = managed_settings()).await?;
                self.mark_checking(std::slice::from_ref(instance));
                self.evaluate(instance, false).await;
                return Ok(());
            }
            let now = settings::load(conn, instance).await;
            self.lock().want_managed.insert(instance.clone(), now);
        }
        self.start_job(instance, Job::Agent);
        Ok(())
    }

    /// An install of `kind` ended, whoever started it: the instances that
    /// want Codeg's copy use it now, unless something else was chosen for
    /// them meanwhile. Without one, the wish is over.
    async fn settle_use_managed(&self, kind: AgentType, ended: &Ended) {
        let mut wanting = Vec::new();
        for id in self.ids_of_kind(kind) {
            if let Some(asked_with) = self.lock().want_managed.remove(&id) {
                wanting.push((id, asked_with));
            }
        }
        if !matches!(ended, Ended::Installed) {
            return;
        }
        for (instance, asked_with) in wanting {
            let switched = settings::update(&self.deps.db.conn, &instance, |settings| {
                if *settings == asked_with {
                    *settings = managed_settings();
                }
            })
            .await;
            if let Err(error) = switched {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %instance, %error, "Codeg's copy is installed, but was not chosen");
            }
        }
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
    /// `installing`) and answer what cancels it; `None` when one runs
    /// already or its upgrade waits for its turn. Only the installs into the
    /// runtime store can be cancelled: npm and the other installers of the
    /// ACP agents can't be stopped halfway without leaving something broken.
    /// `upgrading`: in place of the version that is there.
    fn claim_install(&self, kind: AgentType, upgrading: bool) -> Option<CancellationToken> {
        let cancel = CancellationToken::new();
        let cancellable = Cli::from_agent_type(kind).is_some();
        {
            let mut state = self.lock();
            if under_way(state.installs.get(&kind)) {
                return None;
            }
            state.installs.insert(kind, just_begun(cancellable, upgrading));
            if cancellable {
                state.cancels.insert(kind, cancel.clone());
            }
        }
        self.publish(&self.ids_of_kind(kind));
        Some(cancel)
    }

    /// Stop the running install of `instance`'s agent, whichever window
    /// started it. It cleans up after itself first and then reads as if it
    /// had never been started. Once the new version is being put in place it
    /// is too late: the install finishes.
    pub async fn cancel_install(
        &self,
        instance: &AgentInstanceId,
    ) -> Result<ReadinessSnapshot, ReadinessError> {
        self.known_instance(instance).await?;
        let kind = instance.kind();
        let cancel = {
            let mut state = self.lock();
            if let Some(InstallState::Installing { cancellable, .. }) =
                state.installs.get_mut(&kind)
            {
                *cancellable = false;
            }
            state.cancels.remove(&kind)
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
            self.publish(&self.ids_of_kind(kind));
        }
        self.snapshot(instance)
            .ok_or_else(|| ReadinessError::UnknownInstance(instance.clone()))
    }

    /// Start an install of `instance`'s agent unless one runs already.
    fn start_job(&self, instance: &AgentInstanceId, job: Job) {
        let kind = instance.kind();
        let Some(service) = self.me.upgrade() else {
            return;
        };
        let Some(cancel) = self.claim_install(kind, false) else {
            return;
        };
        let instance = instance.clone();
        tokio::spawn(async move {
            let ended = match (job, Cli::from_agent_type(kind)) {
                (Job::Uv, _) => service.deps.acp.install_uv(kind).await.into(),
                (Job::Agent, Some(cli)) => {
                    let installed = service
                        .run_cli_install(cli, None, Arc::new(|_| {}), &cancel)
                        .await;
                    match installed {
                        Ok(_) => {
                            emit_acp_agents_updated(
                                &service.deps.emitter,
                                "runtime_installed",
                                Some(kind),
                            );
                            Ended::Installed
                        }
                        Err(_) if cancel.is_cancelled() => Ended::Cancelled,
                        Err(failure) => Ended::Failed(failure.log),
                    }
                }
                (Job::Agent, None) => service.deps.acp.install(kind).await.into(),
            };
            if matches!((job, &ended), (Job::Agent, Ended::Installed)) {
                service.turn_on_new(&instance).await;
            }
            service.settle_use_managed(kind, &ended).await;
            service.finish_job(kind, ended).await;
        });
    }

    /// Install Codeg's copy of `cli`, reporting how far it is on the
    /// snapshots and every phase to `on_phase`. The caller holds the claim
    /// ([`Self::claim_install`]), whose token cancels it.
    async fn run_cli_install(
        self: &Arc<Self>,
        cli: Cli,
        version: Option<&str>,
        on_phase: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        cancel: &CancellationToken,
    ) -> Result<String, InstallFailure> {
        let kind = cli.agent_type();
        let reporter = Arc::clone(self);
        let progress: Arc<dyn Fn(InstallPhase) + Send + Sync> = Arc::new(move |phase| {
            reporter.install_progress(kind, phase);
            on_phase(phase);
        });
        let result = self
            .deps
            .natives
            .install(cli, version, progress, cancel.clone())
            .await;
        if result.is_ok() && cli == Cli::Codex {
            codex_catalog_refresh::kick(Kick::CodexChanged);
        }
        result
    }

    fn install_progress(&self, kind: AgentType, phase: InstallPhase) {
        {
            let mut state = self.lock();
            if phase == InstallPhase::Activating {
                state.cancels.remove(&kind);
            }
            let cancellable = state.cancels.contains_key(&kind);
            let Some(shown) = state.installs.get_mut(&kind) else {
                return;
            };
            match advanced(shown, phase, cancellable) {
                Some(next) => *shown = next,
                None => return,
            }
        }
        self.publish(&self.ids_of_kind(kind));
    }

    async fn finish_job(&self, kind: AgentType, ended: Ended) {
        let ids = self.record_install(kind, ended);
        // After an install: detect again and probe sign-in.
        join_all(ids.iter().map(|id| self.evaluate(id, true))).await;
    }

    /// Record how the install of `kind` ended. Answers the instances to
    /// check again: every one of the kind, none when nothing was installed.
    fn record_install(&self, kind: AgentType, ended: Ended) -> Vec<AgentInstanceId> {
        let ids = self.ids_of_kind(kind);
        let installed = matches!(ended, Ended::Installed);
        {
            let mut state = self.lock();
            state.cancels.remove(&kind);
            match ended {
                Ended::Installed | Ended::Cancelled => state.installs.remove(&kind),
                Ended::Failed(log) => {
                    tracing::warn!(target: "codeg_lib::readiness::service",
                        %kind, "agent install failed");
                    state.installs.insert(kind, InstallState::Failed { log })
                }
            };
        }
        if installed {
            self.mark_checking(&ids);
        }
        self.publish(&ids);
        if installed {
            ids
        } else {
            Vec::new()
        }
    }

    // -----------------------------------------------------------------------
    // Upgrades of the ACP agents
    // -----------------------------------------------------------------------

    /// Bring `kinds` to the version this build recommends, one after another
    /// and after those asked for before. One that fails stops none of the
    /// others, unless its download did: theirs would fail the same way.
    /// Answers as soon as they wait: their snapshots say how far it is, and it
    /// goes on without the page that asked. Those being installed already are
    /// left to that, and the native CLIs to [`Self::upgrade_managed`].
    pub async fn upgrade(&self, kinds: &[AgentType]) -> Result<(), ReadinessError> {
        // The instances that read `queued` are the listed ones.
        self.sync_instances().await?;
        let Some(service) = self.me.upgrade() else {
            return Err(ReadinessError::Failed("Codeg is shutting down".to_owned()));
        };
        let (queued, idle) = {
            let mut state = self.lock();
            let mut queued = Vec::new();
            for kind in kinds {
                let busy = under_way(state.installs.get(kind));
                if !busy && Cli::from_agent_type(*kind).is_none() {
                    state.installs.insert(*kind, InstallState::Queued);
                    queued.push(*kind);
                }
            }
            let idle = state.upgrades.is_none();
            if !queued.is_empty() {
                state.upgrades.get_or_insert_default().extend(&queued);
            }
            (queued, idle)
        };
        for kind in &queued {
            self.publish(&self.ids_of_kind(*kind));
        }
        if idle && !queued.is_empty() {
            tokio::spawn(async move {
                while let Some(kind) = service.next_upgrade() {
                    let ended = match service.deps.acp.upgrade(kind).await {
                        Ok(()) => Ended::Installed,
                        Err(UpgradeFailure {
                            log,
                            not_downloaded,
                        }) => {
                            let left = if not_downloaded {
                                service.leave_waiting()
                            } else {
                                Vec::new()
                            };
                            Ended::Failed(with_left(log, &left))
                        }
                    };
                    service.record_install(kind, ended);
                    // After a failure too: the version before may be gone.
                    let ids = service.ids_of_kind(kind);
                    join_all(ids.iter().map(|id| service.evaluate(id, true))).await;
                }
            });
        }
        Ok(())
    }

    /// The agent whose turn it is, marked as being upgraded; `None` when that
    /// was the last one.
    fn next_upgrade(&self) -> Option<AgentType> {
        let kind = {
            let mut state = self.lock();
            loop {
                let next = state.upgrades.as_mut().and_then(VecDeque::pop_front);
                let Some(kind) = next else {
                    state.upgrades = None;
                    return None;
                };
                // Unless it was removed since.
                if state.installs.get(&kind) == Some(&InstallState::Queued) {
                    state.installs.insert(kind, just_begun(false, true));
                    break kind;
                }
            }
        };
        self.publish(&self.ids_of_kind(kind));
        Some(kind)
    }

    /// Take the agents that wait for their upgrade out of the queue, as they
    /// were, and answer which.
    fn leave_waiting(&self) -> Vec<AgentType> {
        let left: Vec<AgentType> = {
            let mut state = self.lock();
            let waiting = state.upgrades.as_mut().map(std::mem::take).unwrap_or_default();
            let mut left = Vec::new();
            for kind in waiting {
                // Unless it was removed since.
                if state.installs.get(&kind) == Some(&InstallState::Queued) {
                    state.installs.remove(&kind);
                    left.push(kind);
                }
            }
            left
        };
        for kind in &left {
            self.publish(&self.ids_of_kind(*kind));
        }
        left
    }

    /// `kind` is being removed: an upgrade that waits would put it back.
    pub(super) fn removing(&self, kind: AgentType) {
        {
            let mut state = self.lock();
            if state.installs.get(&kind) != Some(&InstallState::Queued) {
                return;
            }
            state.installs.remove(&kind);
        }
        self.publish(&self.ids_of_kind(kind));
    }

    // -----------------------------------------------------------------------
    // Automatic upgrades of Codeg's copies
    // -----------------------------------------------------------------------

    /// Move Codeg's copies to the releases that are due (§4), for the CLIs an
    /// instance that is on runs Codeg's copy of; one that can't run any more
    /// is replaced ([`Self::replace_unusable_copies`]). A running session keeps
    /// its version. Quiet when it fails: the copy in place goes on working, and
    /// the next round asks again.
    pub(crate) async fn upgrade_managed(self: &Arc<Self>) {
        self.replace_unusable_copies();
        for cli in Cli::ALL {
            if self.runs_managed(cli) {
                if let Err(error) = self.upgrade_cli(cli).await {
                    tracing::debug!(target: "codeg_lib::readiness::service",
                        %cli, %error, "Codeg's copy was not upgraded");
                }
            }
        }
    }

    /// Install the recommended version, as the button does, in the place of
    /// each copy of Codeg's that an instance that is on can't start any more:
    /// it is too old for this release, or known not to work. That goes for a
    /// version asked for by its number too, which would never start again.
    fn replace_unusable_copies(&self) {
        for cli in Cli::ALL {
            let kind = cli.agent_type();
            if self.has_unusable_copy(kind) {
                tracing::info!(target: "codeg_lib::readiness::service",
                    %cli, "Codeg's copy can't be used any more; installing another");
                self.start_job(&AgentInstanceId::default_for(kind), Job::Agent);
            }
        }
    }

    /// Whether an instance of `kind` that is on is blocked by Codeg's own copy.
    fn has_unusable_copy(&self, kind: AgentType) -> bool {
        let state = self.lock();
        let on = |id: &&AgentInstanceId| {
            id.kind() == kind && state.entries.get(*id).is_some_and(|entry| entry.enabled)
        };
        state
            .order
            .iter()
            .filter(on)
            .filter_map(|id| self.snapshot_locked(&state, id))
            .any(|snapshot| {
                let unusable = matches!(
                    snapshot.launch,
                    LaunchState::Blocked {
                        reason: BlockReason::TooOld | BlockReason::Broken
                    }
                );
                unusable && snapshot.fix == Some(ReadinessFix::Install)
            })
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
        if !self.deps.natives.upgrade_due(cli).await? {
            return Ok(());
        }
        let Some(cancel) = self.claim_install(kind, true) else {
            return Ok(());
        };
        let reporter = Arc::clone(self);
        let progress: Arc<dyn Fn(InstallPhase) + Send + Sync> =
            Arc::new(move |phase| reporter.install_progress(kind, phase));
        let upgraded = self.deps.natives.upgrade(cli, progress, cancel).await;
        if !matches!(upgraded, Ok(Some(_))) {
            // Failed or cancelled, it leaves the copy in place as it was.
            self.record_install(kind, Ended::Cancelled);
            return upgraded.map(|_| ());
        }
        if cli == Cli::Codex {
            codex_catalog_refresh::kick(Kick::CodexChanged);
        }
        emit_acp_agents_updated(&self.deps.emitter, "runtime_installed", Some(kind));
        self.finish_job(kind, Ended::Installed).await;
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
    /// and answer its version once it is active. An agent that wasn't there
    /// is on then, and the instances are checked again behind the answer.
    /// Refused while another install of it runs; [`ReadinessError::Cancelled`]
    /// when the user stopped it.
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
        let Some(cancel) = self.claim_install(kind, false) else {
            return Err(being_installed(cli));
        };
        // A task of its own: a caller that goes away (a closed page) neither
        // stops the install half way nor leaves it reading `installing`.
        let install = tokio::spawn(async move {
            let installed = service
                .run_cli_install(cli, version.as_deref(), on_phase, &cancel)
                .await;
            let (answer, ended) = match installed {
                Ok(version) => (Ok(version), Ended::Installed),
                Err(_) if cancel.is_cancelled() => {
                    (Err(ReadinessError::Cancelled), Ended::Cancelled)
                }
                Err(InstallFailure { reason, log }) => {
                    (Err(ReadinessError::Failed(reason)), Ended::Failed(log))
                }
            };
            if answer.is_ok() {
                service
                    .turn_on_new(&AgentInstanceId::default_for(kind))
                    .await;
            }
            service.settle_use_managed(kind, &ended).await;
            let ids = service.record_install(kind, ended);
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

    /// What "Install" will do, before it starts. Asked for again after the
    /// user got what was missing, so it looks for it anew.
    pub async fn install_plan(
        &self,
        instance: &AgentInstanceId,
    ) -> Result<InstanceInstallPlan, ReadinessError> {
        self.known_instance(instance).await?;
        crate::acp::preflight::look_again();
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
                 Claude Code, Codex, OpenCode and Pi",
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

    /// The listed instances, from the database: every kind's own settings,
    /// whether or not they are in its list (created as the agent list creates
    /// them), and the added sources that aren't deleted. Entries are kept for
    /// these and for the sources still being signed in to.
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
        let settings = agent_setting_service::list(conn).await?;
        let added = agent_instance_service::added_rows(conn, None, false).await?;
        let known: HashSet<AgentType> = kinds.into_iter().collect();
        let mut ids: Vec<AgentInstanceId> = Vec::new();
        let mut enabled_by_id: HashMap<AgentInstanceId, bool> = HashMap::new();
        for setting in &settings {
            let Ok(kind) = serde_json::from_str::<AgentType>(&setting.agent_type) else {
                continue;
            };
            if !known.contains(&kind) {
                continue;
            }
            let own = AgentInstanceId::default_for(kind);
            enabled_by_id.insert(own.clone(), setting.enabled);
            ids.push(own);
            for row in added.iter().filter(|row| row.agent_type == *kind.as_wire()) {
                let Ok(id) = agent_instance_service::id_of(row) else {
                    continue;
                };
                enabled_by_id.insert(id.clone(), row.enabled && setting.enabled);
                if !row.pending {
                    ids.push(id);
                }
            }
        }
        let mut state = self.lock();
        state.entries.retain(|id, _| enabled_by_id.contains_key(id));
        for (id, enabled) in enabled_by_id {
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
        self.sync_instances().await?;
        if self.lock().entries.contains_key(instance) {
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

    /// `ids` read `checking` until a check asked for from now on answers:
    /// the caller asks for it at once.
    fn mark_checking(&self, ids: &[AgentInstanceId]) {
        let mut state = self.lock();
        for id in ids {
            state.next_check(id);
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

    /// Check `instance` for somebody who waits for it.
    async fn evaluate(&self, instance: &AgentInstanceId, probe_again: bool) {
        self.run_check(instance, probe_again, true).await;
    }

    /// Check `instance` as one of all, when its turn comes.
    async fn evaluate_in_pass(&self, instance: &AgentInstanceId) {
        self.run_check(instance, false, false).await;
    }

    /// One numbered [`Self::check`], then onboarding's agent pass if every
    /// instance is checked now. On a task of its own: a page that goes away
    /// while it waits must not leave the instance reading `checking`.
    async fn run_check(&self, instance: &AgentInstanceId, probe_again: bool, asked: bool) {
        let Some(service) = self.me.upgrade() else {
            return;
        };
        let instance = instance.clone();
        let number = self.lock().next_check(&instance);
        let checked = tokio::spawn(async move {
            service.check(&instance, number, probe_again, asked).await;
            service.maybe_settle().await;
        });
        let _ = checked.await;
    }

    /// Detect `instance`, check its shared folder, and probe its sign-in
    /// when it is installed and on: always with `probe_again`, else only if
    /// it was never probed. Then publish what no newer check has answered.
    async fn check(
        &self,
        instance: &AgentInstanceId,
        number: u64,
        probe_again: bool,
        asked: bool,
    ) {
        let slots = if asked {
            &self.asked_evaluations
        } else {
            &self.evaluations
        };
        // Held for the detection and the probe only: nothing below waits on
        // another evaluation or on an install. The semaphore is never closed.
        let Ok(permit) = slots.acquire().await else {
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
        let told = match detected.used.as_ref() {
            Some(used) if enabled && (probe_again || !probed) => self.auth(instance, used).await,
            _ => None,
        };
        drop(permit);
        {
            let mut state = self.lock();
            if let Some(entry) = state.entries.get_mut(instance) {
                if number > entry.detected_by {
                    entry.detected_by = number;
                    entry.detected = Some(detected);
                    entry.shared_conflict = shared_conflict;
                    entry.source_chosen = source_chosen;
                }
                if let Some((mut report, credential)) =
                    told.filter(|_| number > entry.auth_by)
                {
                    entry.auth_by = number;
                    // A login the probe finds is a new answer; a key that is
                    // still there is the one that was refused, and so is the
                    // login its files still hold.
                    let changed = entry.auth.is_some() && entry.credential != credential;
                    let works = credential.is_none()
                        && match &report.login {
                            None => report.state == AuthState::SignedIn,
                            Some(login) if entry.auth_failed => {
                                let refused = entry.refused.get_or_insert_with(|| login.clone());
                                refused != login
                            }
                            Some(_) => false,
                        };
                    if changed || works {
                        entry.auth_failed = false;
                    }
                    if report.state == AuthState::Unknown && credential.is_none() {
                        report.state = entry.said.unwrap_or(AuthState::Unknown);
                    }
                    entry.auth = Some(report);
                    entry.credential = credential;
                }
                if number == entry.newest_check {
                    entry.checking = false;
                }
            }
        }
        self.publish(std::slice::from_ref(instance));
    }

    /// Whether `instance` is signed in, and the key it runs on when that is
    /// what tells it.
    async fn auth(
        &self,
        instance: &AgentInstanceId,
        used: &UsedCopy,
    ) -> Option<(AuthReport, Option<String>)> {
        match self.deps.resolver.auth(instance, used).await {
            SourceAuth::Known { report, credential } => Some((report, credential)),
            SourceAuth::Probe => {
                let report = self.probe(instance, used).await?;
                Some((report, None))
            }
        }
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
        used.start_with(&mut launch);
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
                // Now it is known which agents are on and what each has.
                self.replace_unusable_copies();
                if let Some(service) = self.me.upgrade() {
                    tokio::spawn(async move { service.replace_old_adapters().await });
                }
            }
            Err(error) => {
                tracing::warn!(target: "codeg_lib::readiness::service",
                    %error, "onboarding's agent pass failed; it runs again after the next pass");
            }
        }
    }

    /// Once per installation: an agent that is on and has no CLI that can run,
    /// but the npm package that earlier releases ran it through, gets Codeg's
    /// copy as by its button. That package brought the CLI along, or took one
    /// older than this release does, so the agent stopped working with the
    /// update. A copy of the user's own stays as it is.
    pub(super) async fn replace_old_adapters(&self) {
        let conn = &self.deps.db.conn;
        let done = app_metadata_service::get_value(conn, OLD_ADAPTERS_REPLACED_KEY).await;
        // Written down before it is done: what can't be installed isn't tried
        // again at every start.
        let marked = match done {
            Ok(Some(_)) => return,
            Ok(None) => {
                app_metadata_service::upsert_value(conn, OLD_ADAPTERS_REPLACED_KEY, "1").await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = marked {
            tracing::warn!(target: "codeg_lib::readiness::service",
                %error, "the old adapters were not looked for");
            return;
        }
        for cli in Cli::ALL {
            let instance = AgentInstanceId::default_for(cli.agent_type());
            if self.waits_for_install(&instance) && self.deps.natives.has_old_adapter(cli).await {
                tracing::info!(target: "codeg_lib::readiness::service",
                    %cli, "installing what the old adapter had brought along");
                self.start_job(&instance, Job::Agent);
            }
        }
    }

    /// Whether `instance` is on and starts once Codeg's copy is installed:
    /// there is none it can run, and nobody chose which it should.
    fn waits_for_install(&self, instance: &AgentInstanceId) -> bool {
        let state = self.lock();
        let Some(entry) = state.entries.get(instance).filter(|entry| entry.enabled) else {
            return false;
        };
        let explicit = entry.detected.as_ref().is_some_and(|detected| detected.explicit);
        let chosen = entry.source_chosen || explicit;
        match self.snapshot_locked(&state, instance).and_then(|snapshot| snapshot.fix) {
            Some(ReadinessFix::Install) => true,
            Some(ReadinessFix::UseManaged) => !chosen,
            _ => false,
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
                installed: detected.anything_there(),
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
        join_all(pending.iter().map(|id| self.evaluate_in_pass(id))).await;
    }
}

/// Whether an install runs, or waits for its turn.
fn under_way(install: Option<&InstallState>) -> bool {
    matches!(
        install,
        Some(InstallState::Queued | InstallState::Installing { .. })
    )
}

/// The `log` of an upgrade that failed, which says first what was `left`
/// because of it.
fn with_left(log: String, left: &[AgentType]) -> String {
    if left.is_empty() {
        return log;
    }
    let names: Vec<&str> = left
        .iter()
        .map(|kind| registry::get_agent_meta(*kind).name)
        .collect();
    format!("Not upgraded either: {}\n{log}", names.join(", "))
}

/// An install that has just begun.
fn just_begun(cancellable: bool, upgrading: bool) -> InstallState {
    InstallState::Installing {
        progress: None,
        done: None,
        total: None,
        retrying: false,
        cancellable,
        upgrading,
    }
}

/// What an install that shows `shown` shows once it is at `phase`; `None`
/// when that is the same. Nothing goes back: a file that starts over counts
/// again from where it already was. Bytes count by the megabyte, which is
/// what is shown of them.
fn advanced(shown: &InstallState, phase: InstallPhase, cancellable: bool) -> Option<InstallState> {
    const MB: u64 = 1024 * 1024;
    let InstallState::Installing {
        progress,
        done,
        total,
        retrying,
        cancellable: could,
        upgrading,
    } = shown
    else {
        return None;
    };
    let (now, size, retries) = match phase {
        InstallPhase::Downloading { done, total } => (Some(done), total, false),
        InstallPhase::Retrying { done, total } => (Some(done), total, true),
        _ => (None, None, false),
    };
    // Before the first byte of a file whose size isn't known there is
    // nothing to tell.
    let now = now.filter(|bytes| *bytes > 0 || size.is_some());
    let next_progress = phase.percent().max(*progress);
    let next_done = now.max(*done);
    let next_total = size.or(*total);
    let same = next_progress == *progress
        && next_done.map(|bytes| bytes / MB) == done.map(|bytes| bytes / MB)
        && next_total == *total
        && retries == *retrying
        && cancellable == *could;
    (!same).then_some(InstallState::Installing {
        progress: next_progress,
        done: next_done,
        total: next_total,
        retrying: retries,
        cancellable,
        upgrading: *upgrading,
    })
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
