//! Readiness on fakes: an in-memory database, temp dirs, no network, no
//! agent home, no PTY.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{Duration as ChronoDuration, Utc};
use codeg_protocol::agent::{
    Advisory, AgentInstanceId, AuthState, BinaryOrigin, BinarySource, BlockReason,
    CredentialBinding, InstallState, LaunchState, ReadinessFix, ReadinessSnapshot, ResolvedLaunch,
};
use tokio::sync::{broadcast, watch, Notify};
use tokio_util::sync::CancellationToken;

use super::classify::{classify, Known, CREDENTIAL_EXPIRY_WARNING_DAYS};
use super::production::{
    acp_detected, missing_runtime, native_detected, AcpParts, DbLaunchResolver, NativeParts,
};
use super::seams::{
    AcpRuntime, AgentSettler, AuthProbes, CompatView, Detected, InstallFailure, LaunchResolver,
    MissingRuntime, NativeRuntime, SharedFolders, SourceAuth, UpdateRun, UpdateTerminal,
    UpgradeFailure, UsedCopy,
};
use super::settings::{self, BinarySettings};
use super::update_run::{split_command, update_terminal_id};
use super::{ReadinessDeps, ReadinessError, ReadinessService, READINESS_CHANGED_EVENT};
use crate::acp::preflight::{self, CheckItem, CheckStatus};
use crate::agents::catalog;
use crate::agents::manifest::{Compat, CompatManifest};
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{self, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::{self, AgentDefaultInput, ProviderBindingColumns};
use crate::db::service::model_provider_service::{self, ProviderPatch};
use crate::db::service::onboarding_service::{AgentFact, AgentPlan};
use crate::db::test_helpers::fresh_in_memory_db;
use crate::driver::{AuthProbe, AuthReport};
use crate::models::agent::AgentType;
use crate::models::model_provider::ProviderProtocol;
use crate::runtime_store::{
    Cli, CliCandidate, CliOrigin, CliVerdict, InstallPhase, InstallPlan, InstallPlanRoute,
    SourceSetting,
};
use crate::web::event_bridge::{EventEmitter, WebEvent, WebEventBroadcaster};

const CLAUDE: AgentType = AgentType::ClaudeCode;
const GEMINI: AgentType = AgentType::Gemini;

fn claude() -> AgentInstanceId {
    AgentInstanceId::default_for(CLAUDE)
}

fn gemini() -> AgentInstanceId {
    AgentInstanceId::default_for(GEMINI)
}

fn floor(kind: AgentType) -> String {
    catalog::record(kind)
        .and_then(|record| record.floor_version.clone())
        .expect("the catalog has a floor for this kind")
}

/// A version at the floor, so never too old.
fn good_version(kind: AgentType) -> String {
    floor(kind)
}

fn mine(program: &str) -> BinarySource {
    BinarySource {
        origin: BinaryOrigin::Mine,
        path: Some(program.to_owned()),
    }
}

fn codegs() -> BinarySource {
    BinarySource {
        origin: BinaryOrigin::Codeg,
        path: None,
    }
}

/// An installed copy at `program`.
fn installed(program: &str, version: &str, source: BinarySource) -> Detected {
    Detected {
        used: Some(UsedCopy {
            program: PathBuf::from(program),
            version: Some(version.to_owned()),
            source,
            extra_env: vec![("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned())],
        }),
        managed_available: true,
        candidates: vec![CliCandidate {
            path: program.to_owned(),
            version: Some(version.to_owned()),
            origin: CliOrigin::Path,
            verdict: CliVerdict::Used,
            detail: None,
        }],
        ..Detected::default()
    }
}

/// Codeg's copy at `version`, which can't be used: `verdict`.
fn own_copy(version: &str, verdict: CliVerdict) -> CliCandidate {
    CliCandidate {
        path: "/opt/codeg/old/claude".to_owned(),
        version: Some(version.to_owned()),
        origin: CliOrigin::Managed,
        verdict,
        detail: None,
    }
}

fn claude_installed() -> Detected {
    let mut detected = installed(
        "/opt/fake/bin/claude",
        &good_version(CLAUDE),
        mine("/opt/fake/bin/claude"),
    );
    detected.update_command = Some("claude update".to_owned());
    detected
}

fn gemini_installed() -> Detected {
    installed("/opt/fake/bin/gemini", "0.30.0", mine("/opt/fake/bin/gemini"))
}

fn report(state: AuthState) -> AuthReport {
    AuthReport {
        state,
        ..AuthReport::default()
    }
}

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

#[derive(Default)]
struct StaticCompat {
    verdicts: Mutex<HashMap<(AgentType, String), Compat>>,
}

impl StaticCompat {
    fn set(&self, kind: AgentType, version: &str, compat: Compat) {
        self.verdicts
            .lock()
            .unwrap()
            .insert((kind, version.to_owned()), compat);
    }
}

impl CompatView for StaticCompat {
    fn compat(&self, kind: AgentType, version: &str) -> Compat {
        self.verdicts
            .lock()
            .unwrap()
            .get(&(kind, version.to_owned()))
            .copied()
            .unwrap_or(Compat::Unknown)
    }

    fn tested_version(&self, kind: AgentType) -> Option<String> {
        catalog::record(kind).and_then(|record| record.tested_version.clone())
    }
}

/// An install that waits for [`Gate::open`] when it is closed.
#[derive(Default)]
struct Gate {
    closed: AtomicBool,
    opened: Notify,
}

impl Gate {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn open(&self) {
        self.closed.store(false, Ordering::SeqCst);
        self.opened.notify_waiters();
        self.opened.notify_one();
    }

    async fn pass(&self) {
        while self.closed.load(Ordering::SeqCst) {
            self.opened.notified().await;
        }
    }
}

#[derive(Default)]
struct FakeNatives {
    detections: Mutex<HashMap<Cli, Detected>>,
    detects: AtomicUsize,
    settings_seen: Mutex<Vec<BinarySettings>>,
    gate: Gate,
    /// `Err(log)` makes the install fail.
    install_result: Mutex<Option<Result<(), String>>>,
    /// What detection finds once an install succeeded.
    after_install: Mutex<Option<Detected>>,
    installs: AtomicUsize,
    /// What an install reports before the gate; empty: 40 % of the whole.
    phases: Mutex<Vec<InstallPhase>>,
    /// The versions the installs were asked for.
    versions: Mutex<Vec<Option<String>>>,
    /// Whether Codeg's copy is there, for an uninstall.
    managed: AtomicBool,
    /// A newer release of Codeg's copy is due, and what upgrading to it
    /// answers. `None`: none is due.
    due: Mutex<Option<Result<String, String>>>,
    due_checks: AtomicUsize,
    upgrades: AtomicUsize,
    /// The CLIs whose old npm adapter is on the disk.
    old_adapters: Mutex<HashSet<Cli>>,
}

impl FakeNatives {
    fn set(&self, cli: Cli, detected: Detected) {
        self.detections.lock().unwrap().insert(cli, detected);
    }
}

#[async_trait]
impl NativeRuntime for FakeNatives {
    async fn detect(&self, cli: Cli, settings: &BinarySettings) -> Detected {
        self.detects.fetch_add(1, Ordering::SeqCst);
        self.settings_seen.lock().unwrap().push(settings.clone());
        self.detections
            .lock()
            .unwrap()
            .get(&cli)
            .cloned()
            .unwrap_or_default()
    }

    async fn locate(&self, cli: Cli, settings: &BinarySettings) -> Option<UsedCopy> {
        self.settings_seen.lock().unwrap().push(settings.clone());
        self.detections
            .lock()
            .unwrap()
            .get(&cli)
            .and_then(|detected| detected.used.clone())
    }

    async fn install(
        &self,
        cli: Cli,
        version: Option<&str>,
        progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<String, InstallFailure> {
        self.versions
            .lock()
            .unwrap()
            .push(version.map(str::to_owned));
        let mut phases = std::mem::take(&mut *self.phases.lock().unwrap());
        if phases.is_empty() {
            phases.push(InstallPhase::Downloading {
                done: 7,
                total: Some(16),
            });
        }
        for phase in phases {
            progress(phase);
        }
        tokio::select! {
            _ = cancel.cancelled() => {
                return Err(InstallFailure {
                    reason: "stopped".to_owned(),
                    log: "stopped".to_owned(),
                });
            }
            _ = self.gate.pass() => {}
        }
        self.installs.fetch_add(1, Ordering::SeqCst);
        let result = self.install_result.lock().unwrap().clone().unwrap_or(Ok(()));
        if result.is_ok() {
            if let Some(detected) = self.after_install.lock().unwrap().take() {
                self.set(cli, detected);
            }
        }
        match result {
            Ok(()) => Ok(version.map_or_else(|| good_version(cli.agent_type()), str::to_owned)),
            Err(log) => Err(InstallFailure {
                reason: "the install failed".to_owned(),
                log,
            }),
        }
    }

    async fn upgrade_due(&self, _cli: Cli) -> Result<bool, String> {
        self.due_checks.fetch_add(1, Ordering::SeqCst);
        Ok(self.due.lock().unwrap().is_some())
    }

    async fn upgrade(
        &self,
        cli: Cli,
        progress: Arc<dyn Fn(InstallPhase) + Send + Sync>,
        _cancel: CancellationToken,
    ) -> Result<Option<String>, String> {
        // 40 % of the whole install.
        progress(InstallPhase::Downloading {
            done: 7,
            total: Some(16),
        });
        self.gate.pass().await;
        self.upgrades.fetch_add(1, Ordering::SeqCst);
        let version = self.due.lock().unwrap().take().transpose()?;
        if let Some(version) = &version {
            self.set(cli, installed("/opt/fake/managed/claude", version, codegs()));
        }
        Ok(version)
    }

    async fn uninstall(&self, _cli: Cli) -> Result<bool, String> {
        Ok(self.managed.swap(false, Ordering::SeqCst))
    }

    async fn latest(&self, _cli: Cli) -> Result<Option<String>, String> {
        Ok(Some("9.9.9".to_owned()))
    }

    async fn install_plan(&self, _cli: Cli) -> Result<InstallPlan, ReadinessError> {
        Ok(InstallPlan {
            route: InstallPlanRoute::ManagedDownload,
            version: good_version(CLAUDE),
            source: "https://downloads.invalid/claude".to_owned(),
            directory: "/opt/fake/agent-runtimes/claude".to_owned(),
            size_bytes: Some(42),
            prerequisites: Vec::new(),
            command: None,
        })
    }

    async fn has_old_adapter(&self, cli: Cli) -> bool {
        self.old_adapters.lock().unwrap().contains(&cli)
    }

    fn last_install_log(&self, _cli: Cli) -> Option<String> {
        None
    }
}

#[derive(Default)]
struct FakeAcp {
    detections: Mutex<HashMap<AgentType, Detected>>,
    detects: AtomicUsize,
    detect_gate: Gate,
    installs: AtomicUsize,
    uv_installs: AtomicUsize,
    /// The agents upgraded, in their order.
    upgrades: Mutex<Vec<AgentType>>,
    upgrade_gate: Gate,
    /// The agents whose upgrade fails, and how.
    broken_upgrades: Mutex<HashMap<AgentType, UpgradeFailure>>,
}

impl FakeAcp {
    fn set(&self, kind: AgentType, detected: Detected) {
        self.detections.lock().unwrap().insert(kind, detected);
    }
}

#[async_trait]
impl AcpRuntime for FakeAcp {
    async fn detect(&self, kind: AgentType) -> Detected {
        self.detect_gate.pass().await;
        self.detects.fetch_add(1, Ordering::SeqCst);
        self.detections
            .lock()
            .unwrap()
            .get(&kind)
            .cloned()
            .unwrap_or_default()
    }

    async fn install(&self, _kind: AgentType) -> Result<(), String> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn upgrade(&self, kind: AgentType) -> Result<(), UpgradeFailure> {
        self.upgrades.lock().unwrap().push(kind);
        self.upgrade_gate.pass().await;
        match self.broken_upgrades.lock().unwrap().get(&kind) {
            Some(failure) => Err(failure.clone()),
            None => Ok(()),
        }
    }

    async fn install_uv(&self, _: AgentType) -> Result<(), String> {
        self.uv_installs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn install_plan(&self, kind: AgentType) -> Result<InstallPlan, ReadinessError> {
        Err(ReadinessError::Unsupported(format!("no plan for {kind}")))
    }
}

struct FakeResolver {
    home: PathBuf,
    programs: Mutex<Vec<PathBuf>>,
    /// Every resolution fails (an instance whose home is gone, …).
    fail: AtomicBool,
    /// The sources whose sign-in is told without the probe.
    told: Mutex<HashMap<AgentInstanceId, SourceAuth>>,
}

impl FakeResolver {
    /// `id` runs on `key` now, which is there.
    fn has_key(&self, id: &AgentInstanceId, key: &str) {
        let told = SourceAuth::Known {
            report: report(AuthState::SignedIn),
            credential: Some(key.to_owned()),
        };
        self.told.lock().unwrap().insert(id.clone(), told);
    }
}

#[async_trait]
impl LaunchResolver for FakeResolver {
    async fn auth(&self, instance: &AgentInstanceId, _used: &UsedCopy) -> SourceAuth {
        let told = self.told.lock().unwrap().get(instance).cloned();
        told.unwrap_or(SourceAuth::Probe)
    }

    async fn resolve(
        &self,
        instance: &AgentInstanceId,
        program: PathBuf,
    ) -> Result<ResolvedLaunch, String> {
        self.programs.lock().unwrap().push(program.clone());
        if self.fail.load(Ordering::SeqCst) {
            return Err(format!("{instance} has no home folder"));
        }
        Ok(ResolvedLaunch {
            instance: instance.clone(),
            program,
            args: Vec::new(),
            env_set: BTreeMap::from([(
                "CLAUDE_CONFIG_DIR".to_owned(),
                self.home.to_string_lossy().into_owned(),
            )]),
            env_remove: vec!["ANTHROPIC_API_KEY".to_owned()],
            home: BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), self.home.clone())]),
            credential_binding: CredentialBinding::new(format!("readiness-test:{instance}")),
            provider_binding: None,
        })
    }
}

struct CountingProbe {
    calls: AtomicUsize,
    report: Mutex<AuthReport>,
    launches: Mutex<Vec<ResolvedLaunch>>,
}

impl CountingProbe {
    fn answering(state: AuthState) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            report: Mutex::new(report(state)),
            launches: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AuthProbe for CountingProbe {
    async fn probe(&self, launch: &ResolvedLaunch) -> AuthReport {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.launches.lock().unwrap().push(launch.clone());
        self.report.lock().unwrap().clone()
    }
}

/// A probe that waits at [`Gate`] and records how many run at once.
#[derive(Default)]
struct GatedProbe {
    gate: Gate,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    calls: AtomicUsize,
}

#[async_trait]
impl AuthProbe for GatedProbe {
    async fn probe(&self, _launch: &ResolvedLaunch) -> AuthReport {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        self.gate.pass().await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
        report(AuthState::SignedIn)
    }
}

/// Answers each call with its own state, once its gate opens.
struct ScriptedProbe {
    answers: Vec<(Gate, AuthState)>,
    started: AtomicUsize,
}

impl ScriptedProbe {
    fn answering(states: [AuthState; 2]) -> Self {
        let closed = |state| {
            let gate = Gate::default();
            gate.close();
            (gate, state)
        };
        Self {
            answers: states.into_iter().map(closed).collect(),
            started: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl AuthProbe for ScriptedProbe {
    async fn probe(&self, _launch: &ResolvedLaunch) -> AuthReport {
        let call = self.started.fetch_add(1, Ordering::SeqCst);
        let (gate, state) = &self.answers[call];
        gate.pass().await;
        report(*state)
    }
}

#[derive(Default)]
struct FakeTerminal {
    running: Mutex<HashSet<String>>,
    spawned: Mutex<Vec<UpdateRun>>,
}

impl FakeTerminal {
    fn exit(&self, terminal_id: &str) {
        self.running.lock().unwrap().remove(terminal_id);
    }
}

impl UpdateTerminal for FakeTerminal {
    fn is_running(&self, terminal_id: &str) -> bool {
        self.running.lock().unwrap().contains(terminal_id)
    }

    fn spawn(&self, run: &UpdateRun) -> Result<(), String> {
        if !self.running.lock().unwrap().insert(run.terminal_id.clone()) {
            return Err(format!("{} is running", run.terminal_id));
        }
        self.spawned.lock().unwrap().push(run.clone());
        Ok(())
    }
}

#[derive(Default)]
struct FakeShared {
    conflict: AtomicBool,
    repairs: AtomicUsize,
}

#[async_trait]
impl SharedFolders for FakeShared {
    async fn has_conflict(&self, _instance: &AgentInstanceId) -> bool {
        self.conflict.load(Ordering::SeqCst)
    }

    async fn repair(&self, _instance: &AgentInstanceId) -> Result<(), String> {
        self.repairs.fetch_add(1, Ordering::SeqCst);
        self.conflict.store(false, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Default)]
struct CountingSettler {
    calls: AtomicUsize,
    facts: Mutex<Vec<Vec<AgentFact>>>,
    plan: Mutex<Option<AgentPlan>>,
}

impl CountingSettler {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AgentSettler for CountingSettler {
    async fn settle(&self, facts: &[AgentFact]) -> Result<Option<AgentPlan>, DbError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.facts.lock().unwrap().push(facts.to_vec());
        Ok(self.plan.lock().unwrap().clone())
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    service: Arc<ReadinessService>,
    db: crate::db::AppDatabase,
    natives: Arc<FakeNatives>,
    acp: Arc<FakeAcp>,
    probe: Arc<CountingProbe>,
    probes: Arc<AuthProbes>,
    resolver: Arc<FakeResolver>,
    compat: Arc<StaticCompat>,
    terminal: Arc<FakeTerminal>,
    shared: Arc<FakeShared>,
    settler: Arc<CountingSettler>,
    events: broadcast::Receiver<WebEvent>,
    dir: tempfile::TempDir,
}

/// Claude Code (native, probe answering `signed_in`) and Gemini (ACP, no
/// probe), both on.
async fn harness() -> Harness {
    harness_with(Vec::from([CLAUDE, GEMINI])).await
}

async fn harness_with(kinds: Vec<AgentType>) -> Harness {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = fresh_in_memory_db().await;
    let defaults: Vec<AgentDefaultInput> = kinds
        .iter()
        .enumerate()
        .map(|(idx, kind)| AgentDefaultInput {
            agent_type: *kind,
            registry_id: crate::acp::registry::registry_id_for(*kind).to_string(),
            default_sort_order: idx as i32,
        })
        .collect();
    agent_setting_service::ensure_defaults(&db.conn, &defaults)
        .await
        .unwrap();
    for kind in &kinds {
        agent_setting_service::update_preferences(&db.conn, *kind, true, None)
            .await
            .unwrap();
    }
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let events = broadcaster.subscribe();
    let emitter = EventEmitter::test_web_only(broadcaster);
    let natives = Arc::new(FakeNatives::default());
    let acp = Arc::new(FakeAcp::default());
    let probe = CountingProbe::answering(AuthState::SignedIn);
    let probes = Arc::new(AuthProbes::new());
    probes.register(CLAUDE, probe.clone());
    let resolver = Arc::new(FakeResolver {
        home: dir.path().join("claude-home"),
        programs: Mutex::new(Vec::new()),
        fail: AtomicBool::new(false),
        told: Mutex::new(HashMap::new()),
    });
    let compat = Arc::new(StaticCompat::default());
    let terminal = Arc::new(FakeTerminal::default());
    let shared = Arc::new(FakeShared::default());
    let settler = Arc::new(CountingSettler::default());
    let service = ReadinessService::new(ReadinessDeps {
        db: crate::db::AppDatabase {
            conn: db.conn.clone(),
        },
        data_dir: dir.path().to_path_buf(),
        emitter,
        kinds: Arc::new(move || kinds.clone()),
        natives: natives.clone(),
        acp: acp.clone(),
        resolver: resolver.clone(),
        probes: probes.clone(),
        compat: compat.clone(),
        terminal: terminal.clone(),
        shared_folders: shared.clone(),
        settler: settler.clone(),
        exit_poll: Duration::from_millis(5),
    });
    Harness {
        service,
        db,
        natives,
        acp,
        probe,
        probes,
        resolver,
        compat,
        terminal,
        shared,
        settler,
        events,
        dir,
    }
}

impl Harness {
    async fn snapshot(&self, id: &AgentInstanceId) -> ReadinessSnapshot {
        self.service
            .refresh(Some(id))
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
    }

    fn published(&mut self) -> Vec<ReadinessSnapshot> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if event.channel == READINESS_CHANGED_EVENT {
                out.push(serde_json::from_value((*event.payload).clone()).unwrap());
            }
        }
        out
    }

    fn channels(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            out.push(event.channel);
        }
        out
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn blocked_on(snapshot: &ReadinessSnapshot) -> Option<BlockReason> {
    match &snapshot.launch {
        LaunchState::Blocked { reason } => Some(*reason),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

struct Case {
    name: &'static str,
    instance: AgentInstanceId,
    enabled: bool,
    detected: Option<Detected>,
    checking: bool,
    auth: Option<AuthState>,
    install: InstallState,
    shared_conflict: bool,
    want: Option<BlockReason>,
    want_checking: bool,
    want_fix: Option<ReadinessFix>,
}

fn case(name: &'static str, detected: Option<Detected>) -> Case {
    Case {
        name,
        instance: claude(),
        enabled: true,
        detected,
        checking: false,
        auth: None,
        install: InstallState::Idle,
        shared_conflict: false,
        want: None,
        want_checking: false,
        want_fix: None,
    }
}

fn run_case(case: &Case, compat: &StaticCompat) -> ReadinessSnapshot {
    let auth = case.auth.map(report);
    let known = Known {
        instance: &case.instance,
        enabled: case.enabled,
        detected: case.detected.as_ref(),
        checking: case.checking,
        auth: auth.as_ref(),
        auth_failed: false,
        install: &case.install,
        shared_conflict: case.shared_conflict,
        source_chosen: false,
    };
    classify(&known, compat, Utc::now())
}

#[test]
fn precedence_table() {
    let compat = StaticCompat::default();
    let broken_version = "2.1.999";
    compat.set(CLAUDE, broken_version, Compat::Broken);
    let too_old = || {
        installed("/opt/fake/bin/claude", "0.0.1", mine("/opt/fake/bin/claude"))
    };
    let needs_node = || Detected {
        missing_runtime: Some(MissingRuntime::Node),
        ..too_old()
    };
    let cases = vec![
        Case {
            enabled: false,
            auth: Some(AuthState::SignedOut),
            want: Some(BlockReason::Disabled),
            want_fix: Some(ReadinessFix::Enable),
            ..case("off wins over everything found", Some(claude_installed()))
        },
        Case {
            enabled: false,
            want: Some(BlockReason::Disabled),
            want_fix: Some(ReadinessFix::Enable),
            ..case("off and never detected", None)
        },
        Case {
            enabled: false,
            want: Some(BlockReason::Disabled),
            want_fix: Some(ReadinessFix::Enable),
            ..case("off with a copy that can't be used", Some(too_old()))
        },
        Case {
            enabled: false,
            want: Some(BlockReason::NotInstalled),
            want_fix: Some(ReadinessFix::Install),
            ..case("off and not there", Some(Detected::default()))
        },
        Case {
            enabled: false,
            checking: true,
            want: Some(BlockReason::NotInstalled),
            want_fix: Some(ReadinessFix::Install),
            ..case("off, not there, looked at again", Some(Detected::default()))
        },
        Case {
            want_checking: true,
            ..case("never detected reads checking", None)
        },
        Case {
            checking: true,
            want_checking: true,
            ..case("a detection running reads checking", Some(claude_installed()))
        },
        Case {
            want: Some(BlockReason::NotInstalled),
            want_fix: Some(ReadinessFix::Install),
            ..case("not installed", Some(Detected::default()))
        },
        Case {
            install: InstallState::Failed {
                log: "boom".to_owned(),
            },
            want: Some(BlockReason::NotInstalled),
            want_fix: Some(ReadinessFix::Install),
            ..case("an install failed: install again", Some(Detected::default()))
        },
        Case {
            want: Some(BlockReason::NotInstalled),
            want_fix: Some(ReadinessFix::ChooseBinary),
            ..case(
                "an explicit program that isn't there",
                Some(Detected {
                    explicit: true,
                    ..Detected::default()
                }),
            )
        },
        Case {
            instance: gemini(),
            install: InstallState::Failed {
                log: "boom".to_owned(),
            },
            want: Some(BlockReason::NotInstalled),
            want_fix: Some(ReadinessFix::Install),
            ..case("an ACP install failed: install again", Some(Detected::default()))
        },
        Case {
            want: Some(BlockReason::NeedsRuntime),
            want_fix: Some(ReadinessFix::InstallRuntime),
            ..case("a missing runtime wins over too old", Some(needs_node()))
        },
        Case {
            want: Some(BlockReason::TooOld),
            want_fix: Some(ReadinessFix::UseManaged),
            ..case("too old with a managed copy available", Some(too_old()))
        },
        Case {
            want: Some(BlockReason::TooOld),
            want_fix: Some(ReadinessFix::UpdateMine),
            ..case(
                "too old without a managed copy",
                Some(Detected {
                    managed_available: false,
                    ..too_old()
                }),
            )
        },
        Case {
            want: Some(BlockReason::TooOld),
            want_fix: Some(ReadinessFix::UseManaged),
            ..case(
                "only a too-old copy found",
                Some(Detected {
                    too_old: Some("0.0.1".to_owned()),
                    managed_available: true,
                    ..Detected::default()
                }),
            )
        },
        Case {
            want: Some(BlockReason::TooOld),
            want_fix: Some(ReadinessFix::Install),
            ..case(
                "only a too-old copy of Codeg's found",
                Some(Detected {
                    too_old: Some("0.0.1".to_owned()),
                    managed_available: true,
                    candidates: vec![own_copy("0.0.1", CliVerdict::TooOld)],
                    ..Detected::default()
                }),
            )
        },
        Case {
            want: Some(BlockReason::TooOld),
            want_fix: Some(ReadinessFix::Install),
            ..case(
                "a too-old copy of Codeg's behind one of the user's",
                Some(Detected {
                    candidates: vec![
                        CliCandidate {
                            origin: CliOrigin::Path,
                            ..own_copy("0.0.2", CliVerdict::TooOld)
                        },
                        own_copy("0.0.1", CliVerdict::TooOld),
                    ],
                    too_old: Some("0.0.2".to_owned()),
                    managed_available: true,
                    ..Detected::default()
                }),
            )
        },
        Case {
            shared_conflict: true,
            auth: Some(AuthState::SignedOut),
            want: Some(BlockReason::Broken),
            want_fix: Some(ReadinessFix::RepairSharedFolder),
            ..case("a shared-folder conflict", Some(claude_installed()))
        },
        Case {
            want: Some(BlockReason::Broken),
            want_fix: Some(ReadinessFix::UseManaged),
            ..case(
                "the manifest marks the user's copy broken",
                Some(installed(
                    "/opt/fake/bin/claude",
                    broken_version,
                    mine("/opt/fake/bin/claude"),
                )),
            )
        },
        Case {
            want: Some(BlockReason::Broken),
            want_fix: Some(ReadinessFix::Install),
            ..case(
                "the manifest marks Codeg's copy broken",
                Some(installed("/opt/fake/claude", broken_version, codegs())),
            )
        },
        Case {
            want: Some(BlockReason::Broken),
            want_fix: Some(ReadinessFix::Install),
            ..case(
                "the same, looked at again",
                Some(Detected {
                    broken: Some(broken_version.to_owned()),
                    managed_available: true,
                    candidates: vec![own_copy(broken_version, CliVerdict::Broken)],
                    ..Detected::default()
                }),
            )
        },
        Case {
            want: Some(BlockReason::Broken),
            want_fix: Some(ReadinessFix::ChooseBinary),
            ..case(
                "a broken copy, and none of Codeg's to have",
                Some(Detected {
                    broken: Some(broken_version.to_owned()),
                    ..Detected::default()
                }),
            )
        },
        Case {
            want: Some(BlockReason::Broken),
            want_fix: Some(ReadinessFix::UseManaged),
            ..case(
                "only a broken copy found",
                Some(Detected {
                    broken: Some(broken_version.to_owned()),
                    managed_available: true,
                    ..Detected::default()
                }),
            )
        },
        Case {
            auth: Some(AuthState::SignedOut),
            want: Some(BlockReason::NeedsSignIn),
            want_fix: Some(ReadinessFix::SignIn),
            ..case("signed out", Some(claude_installed()))
        },
        Case {
            auth: Some(AuthState::SignedIn),
            ..case("signed in is ready", Some(claude_installed()))
        },
        Case {
            auth: Some(AuthState::Unknown),
            ..case("unknown is ready", Some(claude_installed()))
        },
        case("never probed is ready", Some(claude_installed())),
    ];
    for case in &cases {
        let snapshot = run_case(case, &compat);
        if case.want_checking {
            assert_eq!(snapshot.launch, LaunchState::Checking, "{}", case.name);
        } else if let Some(reason) = case.want {
            assert_eq!(blocked_on(&snapshot), Some(reason), "{}", case.name);
        } else {
            assert_eq!(snapshot.launch, LaunchState::Ready, "{}", case.name);
        }
        assert_eq!(snapshot.fix, case.want_fix, "{}", case.name);
    }
}

#[test]
fn unknown_auth_never_blocks_nor_asks_for_a_sign_in() {
    let compat = StaticCompat::default();
    let detections = [
        None,
        Some(Detected::default()),
        Some(claude_installed()),
        Some(gemini_installed()),
        Some(installed("/opt/fake/claude", &good_version(CLAUDE), codegs())),
    ];
    for instance in [claude(), gemini()] {
        for detected in &detections {
            for auth in [None, Some(AuthState::Unknown)] {
                let c = Case {
                    instance: instance.clone(),
                    auth,
                    ..case("unknown", detected.clone())
                };
                let snapshot = run_case(&c, &compat);
                assert_ne!(snapshot.fix, Some(ReadinessFix::SignIn));
                assert_ne!(blocked_on(&snapshot), Some(BlockReason::NeedsSignIn));
                assert_eq!(snapshot.auth, AuthState::Unknown);
            }
        }
    }
    let ready = run_case(
        &Case {
            auth: Some(AuthState::Unknown),
            ..case("unknown", Some(claude_installed()))
        },
        &compat,
    );
    assert_eq!(ready.launch, LaunchState::Ready);
}

#[test]
fn every_blocked_state_has_exactly_its_fixes() {
    let allowed = |reason: BlockReason| -> &'static [ReadinessFix] {
        match reason {
            BlockReason::Disabled => &[ReadinessFix::Enable],
            BlockReason::NotInstalled => &[ReadinessFix::Install, ReadinessFix::ChooseBinary],
            BlockReason::NeedsRuntime => &[ReadinessFix::InstallRuntime],
            BlockReason::TooOld => &[
                ReadinessFix::Install,
                ReadinessFix::UseManaged,
                ReadinessFix::UpdateMine,
            ],
            BlockReason::Broken => &[
                ReadinessFix::RepairSharedFolder,
                ReadinessFix::Install,
                ReadinessFix::UseManaged,
                ReadinessFix::ChooseBinary,
            ],
            BlockReason::NeedsSignIn => &[ReadinessFix::SignIn],
            _ => &[],
        }
    };
    let compat = StaticCompat::default();
    compat.set(CLAUDE, "2.1.999", Compat::Broken);
    let mut seen = HashSet::new();
    for enabled in [true, false] {
        for checking in [false, true] {
            for conflict in [false, true] {
                for auth in [None, Some(AuthState::SignedOut), Some(AuthState::SignedIn)] {
                    for detected in [
                        None,
                        Some(Detected::default()),
                        Some(claude_installed()),
                        Some(installed("/opt/fake/claude", "0.0.1", codegs())),
                        Some(installed("/opt/fake/claude", "2.1.999", mine("/opt/fake/claude"))),
                    ] {
                        let c = Case {
                            enabled,
                            checking,
                            shared_conflict: conflict,
                            auth,
                            ..case("matrix", detected)
                        };
                        let snapshot = run_case(&c, &compat);
                        match blocked_on(&snapshot) {
                            Some(reason) => {
                                let fix = snapshot.fix.expect("a blocked state has a fix");
                                assert!(allowed(reason).contains(&fix), "{reason:?} → {fix:?}");
                                seen.insert(reason);
                            }
                            None => assert_eq!(snapshot.fix, None),
                        }
                    }
                }
            }
        }
    }
    assert!(seen.contains(&BlockReason::Disabled));
    assert!(seen.contains(&BlockReason::NeedsSignIn));
    assert!(seen.contains(&BlockReason::Broken));
}

#[test]
fn advisories_follow_the_manifest_and_the_credential() {
    let compat = StaticCompat::default();
    compat.set(CLAUDE, "2.2.0", Compat::Supported);
    compat.set(CLAUDE, "2.3.0", Compat::Unsupported);
    let now = Utc::now();
    let id = claude();
    let idle = InstallState::Idle;
    let snapshot_of = |detected: &Detected, auth: Option<&AuthReport>, auth_failed: bool| {
        classify(
            &Known {
                instance: &id,
                enabled: true,
                detected: Some(detected),
                checking: false,
                auth,
                auth_failed,
                install: &idle,
                shared_conflict: false,
                source_chosen: false,
            },
            &compat,
            now,
        )
    };

    let supported = Detected {
        update_available: Some("2.2.0".to_owned()),
        ..claude_installed()
    };
    assert_eq!(
        snapshot_of(&supported, None, false).advisories,
        vec![Advisory::UpdateAvailable {
            version: "2.2.0".to_owned()
        }]
    );
    let unsupported = Detected {
        update_available: Some("2.3.0".to_owned()),
        ..claude_installed()
    };
    assert_eq!(
        snapshot_of(&unsupported, None, false).advisories,
        vec![Advisory::HeldBack {
            version: "2.3.0".to_owned()
        }]
    );
    let managed = Detected {
        held_back: Some("2.3.0".to_owned()),
        rolled_back: Some(("2.1.999".to_owned(), "2.1.300".to_owned())),
        ..installed("/opt/fake/claude", &good_version(CLAUDE), codegs())
    };
    let advisories = snapshot_of(&managed, None, false).advisories;
    assert!(advisories.contains(&Advisory::HeldBack {
        version: "2.3.0".to_owned()
    }));
    assert!(advisories.contains(&Advisory::RolledBack {
        from: "2.1.999".to_owned(),
        to: "2.1.300".to_owned()
    }));

    let hiding = Detected {
        unused_install: Some("0.31.0".to_owned()),
        ..gemini_installed()
    };
    assert_eq!(
        snapshot_of(&hiding, None, false).advisories,
        vec![Advisory::UnusedInstall {
            version: "0.31.0".to_owned(),
            path: "/opt/fake/bin/gemini".to_owned()
        }]
    );

    // Expiring within the warning window: an advisory; later: none.
    let soon =
        now + ChronoDuration::days(CREDENTIAL_EXPIRY_WARNING_DAYS) - ChronoDuration::hours(1);
    let later = now + ChronoDuration::days(CREDENTIAL_EXPIRY_WARNING_DAYS + 1);
    let expiring = |at| AuthReport {
        expires_at: Some(at),
        ..report(AuthState::SignedIn)
    };
    let soon_report = expiring(soon);
    let snapshot = snapshot_of(&claude_installed(), Some(&soon_report), false);
    assert_eq!(snapshot.advisories, vec![Advisory::CredentialExpiring { at: soon }]);
    assert_eq!(snapshot.launch, LaunchState::Ready);
    let later_report = expiring(later);
    assert!(snapshot_of(&claude_installed(), Some(&later_report), false)
        .advisories
        .is_empty());
    // A failed launch already says "sign in": no expiry hint on top.
    assert!(snapshot_of(&claude_installed(), Some(&soon_report), true)
        .advisories
        .is_empty());
}

#[test]
fn snapshot_reports_source_versions_and_update_command() {
    let compat = StaticCompat::default();
    let snapshot = run_case(&case("installed", Some(claude_installed())), &compat);
    assert_eq!(snapshot.source, Some(mine("/opt/fake/bin/claude")));
    assert_eq!(snapshot.version, Some(good_version(CLAUDE)));
    assert_eq!(snapshot.min_version, Some(floor(CLAUDE)));
    assert_eq!(
        snapshot.tested_version,
        catalog::record(CLAUDE).and_then(|record| record.tested_version.clone())
    );
    assert_eq!(snapshot.update_command.as_deref(), Some("claude update"));

    // One that can't be used is named all the same.
    let old = Detected {
        too_old: Some("0.0.1".to_owned()),
        ..Detected::default()
    };
    let snapshot = run_case(&case("too old", Some(old)), &compat);
    assert_eq!(snapshot.source, None);
    assert_eq!(snapshot.version.as_deref(), Some("0.0.1"));
}

/// The CLI inside an app is one its user can only update with the app.
#[test]
fn an_app_that_is_too_old_is_there_and_says_which_one_it_takes() {
    let program = "/Applications/ZCode.app/Contents/Resources/glm/zcode.cjs";
    let zcode = |version: &str| Case {
        instance: AgentInstanceId::default_for(AgentType::ZCode),
        ..case(
            "ZCode",
            Some(Detected {
                managed_available: false,
                ..installed(program, version, mine(program))
            }),
        )
    };
    let old = run_case(&zcode("0.17.0"), &StaticCompat::default());
    assert_eq!(blocked_on(&old), Some(BlockReason::TooOld));
    assert_eq!(old.fix, Some(ReadinessFix::UpdateMine));
    assert_eq!(old.version.as_deref(), Some("0.17.0"));
    assert_eq!(old.min_version.as_deref(), Some("0.18.4"));
    assert_eq!(old.min_app_version.as_deref(), Some("4.2.1"));
    let oldest = run_case(&zcode("0.18.4"), &StaticCompat::default());
    assert_eq!(oldest.launch, LaunchState::Ready);
}

// ---------------------------------------------------------------------------
// Detection mapping (natives through B6's shapes, ACP through the probes')
// ---------------------------------------------------------------------------

#[test]
fn native_detection_without_a_usable_copy_says_why() {
    let candidates = vec![
        CliCandidate {
            path: "/opt/fake/old/claude".to_owned(),
            version: Some("0.0.1".to_owned()),
            origin: CliOrigin::Path,
            verdict: CliVerdict::TooOld,
            detail: None,
        },
        CliCandidate {
            path: "/opt/fake/bad/claude".to_owned(),
            version: Some("2.1.999".to_owned()),
            origin: CliOrigin::VendorDir,
            verdict: CliVerdict::Broken,
            detail: None,
        },
    ];
    let detected = native_detected(NativeParts {
        candidates: &candidates,
        chosen: None,
        update_command: Some("claude update".to_owned()),
        managed_available: true,
        update_available: None,
        held_back: None,
        rolled_back: None,
    });
    assert_eq!(detected.used, None);
    assert_eq!(detected.too_old.as_deref(), Some("0.0.1"));
    assert_eq!(detected.broken.as_deref(), Some("2.1.999"));
    assert!(!detected.explicit);
    assert_eq!(detected.candidates, candidates);

    let explicit = vec![CliCandidate {
        path: "/opt/fake/missing".to_owned(),
        version: None,
        origin: CliOrigin::Explicit,
        verdict: CliVerdict::NotExecutable,
        detail: None,
    }];
    let detected = native_detected(NativeParts {
        candidates: &explicit,
        chosen: None,
        update_command: None,
        managed_available: true,
        update_available: None,
        held_back: None,
        rolled_back: None,
    });
    assert!(detected.explicit);
    assert!(!detected.anything_there());
}

/// A program that couldn't be run in time can't be used, but the agent isn't
/// missing: the first start must not turn it off.
#[test]
fn a_program_that_did_not_answer_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("claude");
    std::fs::write(&program, "").unwrap();
    let detected = Detected {
        candidates: vec![CliCandidate {
            path: program.to_string_lossy().into_owned(),
            version: None,
            origin: CliOrigin::Path,
            verdict: CliVerdict::NotExecutable,
            detail: None,
        }],
        ..Detected::default()
    };
    assert!(!detected.installed());
    assert!(detected.anything_there());
}

fn check(id: &str, status: CheckStatus) -> CheckItem {
    CheckItem {
        check_id: id.to_owned(),
        label: id.to_owned(),
        status,
        message: String::new(),
        fixes: Vec::new(),
    }
}

#[test]
fn acp_detection_maps_status_path_and_preflight() {
    let roots = vec![PathBuf::from("/opt/fake/codeg/acp-binaries")];
    let checks = vec![check("node_available", CheckStatus::Pass)];
    let mine_copy = acp_detected(AcpParts {
        kind: GEMINI,
        installed: true,
        version: Some("0.30.0".to_owned()),
        path: Some(PathBuf::from("/usr/local/bin/gemini")),
        command: "gemini",
        checks: &checks,
        codeg_roots: &roots,
        installable: true,
    });
    let used = mine_copy.used.as_ref().expect("installed");
    assert_eq!(used.source, mine("/usr/local/bin/gemini"));
    assert_eq!(used.version.as_deref(), Some("0.30.0"));
    assert_eq!(mine_copy.missing_runtime, None);
    assert_eq!(mine_copy.candidates.len(), 1);
    assert_eq!(mine_copy.candidates[0].verdict, CliVerdict::Used);

    let codeg_copy = acp_detected(AcpParts {
        kind: GEMINI,
        installed: true,
        version: Some("0.30.0".to_owned()),
        path: Some(PathBuf::from("/opt/fake/codeg/acp-binaries/gemini/bin/gemini")),
        command: "gemini",
        checks: &checks,
        codeg_roots: &roots,
        installable: true,
    });
    assert_eq!(codeg_copy.used.unwrap().source, codegs());
    assert_eq!(codeg_copy.update_command, None);
    assert_eq!(codeg_copy.candidates[0].origin, CliOrigin::Managed);

    let silent = acp_detected(AcpParts {
        kind: AgentType::Kiro,
        installed: true,
        version: None,
        path: Some(PathBuf::from("/usr/local/bin/kiro-cli")),
        command: "kiro-cli",
        checks: &[],
        codeg_roots: &roots,
        installable: false,
    });
    assert!(silent.installed());
    let used = silent.used.expect("found, whatever its version");
    assert_eq!(used.source, mine("/usr/local/bin/kiro-cli"));
    assert_eq!(used.version, None);

    let mute = acp_detected(AcpParts {
        kind: GEMINI,
        installed: false,
        version: None,
        path: Some(PathBuf::from("/usr/local/bin/gemini")),
        command: "gemini",
        checks: &checks,
        codeg_roots: &roots,
        installable: true,
    });
    assert_eq!(mute.used, None);
    assert_eq!(mute.candidates[0].path, "/usr/local/bin/gemini");
    assert_eq!(mute.candidates[0].verdict, CliVerdict::UnreadableVersion);

    let missing = acp_detected(AcpParts {
        kind: GEMINI,
        installed: false,
        version: None,
        path: None,
        command: "gemini",
        checks: &[check("node_available", CheckStatus::Fail)],
        codeg_roots: &roots,
        installable: true,
    });
    assert_eq!(missing.used, None);
    assert!(missing.candidates.is_empty());
    assert_eq!(missing.missing_runtime, Some(MissingRuntime::Node));
    assert!(missing.managed_available);

    assert_eq!(
        missing_runtime(&[check("uv_available", CheckStatus::Fail)]),
        Some(MissingRuntime::Uv)
    );
    assert_eq!(missing_runtime(&[check("uv_version", CheckStatus::Warn)]), None);
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_reads_checking_then_publishes_each_result() {
    let mut h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.acp.set(GEMINI, gemini_installed());

    let first = h.service.list().await.unwrap();
    assert_eq!(
        first.iter().map(|s| s.instance.clone()).collect::<Vec<_>>(),
        vec![claude(), gemini()]
    );
    assert!(first.iter().all(|s| s.launch == LaunchState::Checking));

    let service = h.service.clone();
    wait_until("both checked", || {
        [claude(), gemini()].iter().all(|id| {
            service
                .snapshot(id)
                .is_some_and(|s| s.launch == LaunchState::Ready)
        })
    })
    .await;
    let claude_now = h.service.snapshot(&claude()).unwrap();
    assert_eq!(claude_now.auth, AuthState::SignedIn);
    // Gemini has no probe: unknown, and ready all the same.
    assert_eq!(h.service.snapshot(&gemini()).unwrap().auth, AuthState::Unknown);

    let published = h.published();
    assert!(published.iter().any(|s| s.instance == claude() && s.launch == LaunchState::Ready));
    assert!(published.iter().any(|s| s.instance == gemini() && s.launch == LaunchState::Ready));
    // Listing again probes nothing new.
    let probes = h.probe.calls();
    h.service.list().await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(h.probe.calls(), probes);
}

#[tokio::test]
async fn the_probe_runs_under_the_resolved_launch_with_the_copy_s_env() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(snapshot.launch, LaunchState::Ready);
    let launches = h.probe.launches.lock().unwrap().clone();
    let launch = launches.last().expect("probed");
    assert_eq!(launch.program, PathBuf::from("/opt/fake/bin/claude"));
    assert_eq!(launch.env_set.get("DISABLE_AUTOUPDATER").map(String::as_str), Some("1"));
    assert!(launch.env_set.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(
        h.resolver.programs.lock().unwrap().first(),
        Some(&PathBuf::from("/opt/fake/bin/claude"))
    );
}

#[tokio::test]
async fn an_auth_failure_flips_to_signed_out_until_refreshed() {
    let mut h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    assert_eq!(h.snapshot(&claude()).await.launch, LaunchState::Ready);
    h.published();

    h.service.report_auth_failure(&claude());
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(snapshot.auth, AuthState::SignedOut);
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NeedsSignIn));
    assert_eq!(snapshot.fix, Some(ReadinessFix::SignIn));
    assert!(h.published().iter().any(|s| s.auth == AuthState::SignedOut));

    // The user signed in again and refreshed: the probe says signed in.
    let probes = h.probe.calls();
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(h.probe.calls(), probes + 1);
    assert_eq!(snapshot.auth, AuthState::SignedIn);
    assert_eq!(snapshot.launch, LaunchState::Ready);
}

/// What an agent with `auth/status` tells stands until the next probe, and
/// "signed in" ends an auth failure without one.
#[tokio::test]
async fn an_agent_tells_its_own_sign_in() {
    let mut h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.snapshot(&claude()).await;
    h.published();
    let probes = h.probe.calls();

    h.service.report_auth(&claude(), AuthState::SignedOut);
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NeedsSignIn));
    assert!(h.published().iter().any(|s| s.auth == AuthState::SignedOut));

    h.service.report_auth_failure(&claude());
    h.service.report_auth(&claude(), AuthState::SignedIn);
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(snapshot.auth, AuthState::SignedIn);
    assert_eq!(snapshot.launch, LaunchState::Ready);
    assert_eq!(h.probe.calls(), probes);

    // Not one of the listed agents: nothing to change, nothing to publish.
    h.published();
    let stranger = AgentInstanceId::default_for(AgentType::custom("stranger").unwrap());
    h.service.report_auth(&stranger, AuthState::SignedOut);
    assert!(h.service.snapshot(&stranger).is_none());
    assert!(h.published().is_empty());
}

/// Files that hold a login don't say it is good: the one that was refused
/// stays refused until another is in them, or the user looks again.
#[tokio::test]
async fn a_refused_login_in_a_file_holds_until_there_is_another() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    let holds = |login: &str| {
        *h.probe.report.lock().unwrap() = AuthReport {
            login: Some(login.to_owned()),
            ..report(AuthState::SignedIn)
        };
    };
    holds("old");
    assert_eq!(h.snapshot(&claude()).await.auth, AuthState::SignedIn);
    let auth = || h.service.snapshot(&claude()).unwrap().auth;
    let looks = || h.probe.calls();

    let before = looks();
    h.service.report_auth_failure(&claude());
    assert_eq!(auth(), AuthState::SignedOut);
    // Which login that was is read at once.
    wait_until("the look after it", || looks() > before).await;
    h.service.settings_changed(CLAUDE).await;
    assert_eq!(auth(), AuthState::SignedOut);
    holds("new");
    h.service.settings_changed(CLAUDE).await;
    assert_eq!(auth(), AuthState::SignedIn);

    h.service.report_auth_failure(&claude());
    assert_eq!(auth(), AuthState::SignedOut);
    assert_eq!(h.snapshot(&claude()).await.auth, AuthState::SignedIn);
}

/// What the agent said of itself is the answer where the files can't tell,
/// also after another look at them.
#[tokio::test]
async fn an_agents_word_stands_where_nothing_else_tells() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    *h.probe.report.lock().unwrap() = AuthReport::default();
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(snapshot.auth, AuthState::Unknown);
    assert_eq!(snapshot.launch, LaunchState::Ready, "what isn't known stops nobody");

    h.service.report_auth(&claude(), AuthState::SignedIn);
    h.service.look_again(&claude()).await;
    assert_eq!(h.service.snapshot(&claude()).unwrap().auth, AuthState::SignedIn);

    // The user looks again: what it said may be long ago.
    assert_eq!(h.snapshot(&claude()).await.auth, AuthState::Unknown);
}

/// Signed in under its new settings, without the user asking to look again.
#[tokio::test]
async fn saved_settings_are_probed_again() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    *h.probe.report.lock().unwrap() = report(AuthState::SignedOut);
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NeedsSignIn));
    h.service.report_auth_failure(&claude());

    *h.probe.report.lock().unwrap() = report(AuthState::SignedIn);
    h.service.settings_changed(AgentType::Gemini).await;
    assert_eq!(h.service.snapshot(&claude()).unwrap().auth, AuthState::SignedOut);
    h.service.settings_changed(AgentType::ClaudeCode).await;
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(snapshot.auth, AuthState::SignedIn);
    assert_eq!(snapshot.launch, LaunchState::Ready);
}

/// A source with a key has no login to ask for. A key that was refused stays
/// refused until another one is there, it is saved again, it works after all
/// or the user looks again, at that source or at all of them.
#[tokio::test]
async fn a_refused_key_holds_until_there_is_a_reason_to_try_it() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.resolver.has_key(&claude(), "one");
    assert_eq!(h.snapshot(&claude()).await.auth, AuthState::SignedIn);
    assert_eq!(h.probe.calls(), 0);
    let auth = || h.service.snapshot(&claude()).unwrap().auth;

    // The login beside it says nothing about the key.
    h.service.report_auth(&claude(), AuthState::SignedOut);
    assert_eq!(auth(), AuthState::SignedIn);

    let refused = || {
        h.service.report_auth_failure(&claude());
        assert_eq!(auth(), AuthState::SignedOut);
    };
    refused();
    h.service.settings_changed(CLAUDE).await;
    assert_eq!(auth(), AuthState::SignedOut);
    h.resolver.has_key(&claude(), "two");
    h.service.settings_changed(CLAUDE).await;
    assert_eq!(auth(), AuthState::SignedIn);

    // Nothing is awaited here: whoever saved it can go on with it at once.
    refused();
    h.service.credentials_saved(&[gemini()]);
    assert_eq!(auth(), AuthState::SignedOut);
    h.service.credentials_saved(&[claude()]);
    assert_eq!(auth(), AuthState::SignedIn);

    refused();
    h.service.works_again(&gemini());
    assert_eq!(auth(), AuthState::SignedOut);
    h.service.works_again(&claude());
    assert_eq!(auth(), AuthState::SignedIn);

    refused();
    h.service.refresh(None).await.unwrap();
    assert_eq!(auth(), AuthState::SignedIn);

    refused();
    assert_eq!(h.snapshot(&claude()).await.auth, AuthState::SignedIn);
    assert_eq!(h.probe.calls(), 0);
}

/// "Check again" in the install dialog and "Re-detect" come after the user has
/// updated Node.js: the version found before says nothing any more.
#[tokio::test]
async fn looking_again_forgets_the_node_js_found_before() {
    let h = harness().await;
    let old = || Some("v0.0.1".to_owned());

    preflight::remember_node("v0.0.1");
    // The stand-in has no plan; what it would read is what counts.
    let _ = h.service.install_plan(&gemini()).await;
    assert_ne!(preflight::remembered_node(), old());

    preflight::remember_node("v0.0.1");
    h.service.refresh(Some(&gemini())).await.unwrap();
    assert_ne!(preflight::remembered_node(), old());
}

/// Saved where there was none, a key can be used before it was looked at.
#[tokio::test]
async fn a_key_saved_where_there_was_none_is_used_at_once() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    let none = SourceAuth::Known {
        report: report(AuthState::SignedOut),
        credential: None,
    };
    h.resolver.told.lock().unwrap().insert(claude(), none);
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NeedsSignIn));

    h.resolver.has_key(&claude(), "one");
    h.service.credentials_saved(&[claude()]);
    let now = || h.service.snapshot(&claude()).unwrap();
    assert_eq!(now().launch, LaunchState::Ready);
    wait_until("it is looked at", || now().auth == AuthState::SignedIn).await;
}

#[tokio::test]
async fn a_signed_out_probe_asks_for_a_sign_in() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    *h.probe.report.lock().unwrap() = report(AuthState::SignedOut);
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NeedsSignIn));
    // Sign-in happens in its dialog: the fix answers the snapshot unchanged.
    let after = h
        .service
        .apply_fix(&claude(), ReadinessFix::SignIn)
        .await
        .unwrap();
    assert_eq!(after, snapshot);
}

#[tokio::test]
async fn manifest_changes_reclassify_without_probing_or_detecting() {
    let h = harness().await;
    let version = good_version(CLAUDE);
    h.natives.set(Cli::Claude, claude_installed());
    assert_eq!(h.snapshot(&claude()).await.launch, LaunchState::Ready);
    let probes = h.probe.calls();
    let detects = h.natives.detects.load(Ordering::SeqCst);

    let (tx, rx) = watch::channel(Arc::new(CompatManifest::bundled()));
    h.service.start(Some(rx));
    let service = h.service.clone();
    wait_until("the first pass", || {
        service
            .snapshot(&gemini())
            .is_some_and(|s| s.launch != LaunchState::Checking)
    })
    .await;
    let probes = probes.max(h.probe.calls());
    let detects = detects.max(h.natives.detects.load(Ordering::SeqCst));

    h.compat.set(CLAUDE, &version, Compat::Broken);
    tx.send(Arc::new(CompatManifest::bundled())).unwrap();
    wait_until("broken", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| blocked_on(&s) == Some(BlockReason::Broken))
    })
    .await;
    assert_eq!(
        h.service.snapshot(&claude()).unwrap().fix,
        Some(ReadinessFix::UseManaged)
    );

    // Several manifest refreshes later: still no probe, no detection.
    for _ in 0..3 {
        tx.send(Arc::new(CompatManifest::bundled())).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.service.reevaluate();
    }
    assert_eq!(h.probe.calls(), probes);
    assert_eq!(h.natives.detects.load(Ordering::SeqCst), detects);
}

#[tokio::test]
async fn a_held_back_release_is_an_advisory_not_a_block() {
    let h = harness().await;
    h.natives.set(
        Cli::Claude,
        Detected {
            update_available: Some("9.9.9".to_owned()),
            ..claude_installed()
        },
    );
    h.compat.set(CLAUDE, "9.9.9", Compat::Unsupported);
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(snapshot.launch, LaunchState::Ready);
    assert_eq!(
        snapshot.advisories,
        vec![Advisory::HeldBack {
            version: "9.9.9".to_owned()
        }]
    );
}

#[tokio::test]
async fn an_expiring_credential_shows_an_advisory() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    let at = Utc::now() + ChronoDuration::hours(30);
    *h.probe.report.lock().unwrap() = AuthReport {
        expires_at: Some(at),
        ..report(AuthState::SignedIn)
    };
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(snapshot.launch, LaunchState::Ready);
    assert_eq!(snapshot.advisories, vec![Advisory::CredentialExpiring { at }]);
}

#[tokio::test]
async fn install_reads_installing_at_once_then_detects_and_probes() {
    let h = harness().await;
    h.natives.gate.close();
    *h.natives.after_install.lock().unwrap() = Some(claude_installed());
    let before = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&before), Some(BlockReason::NotInstalled));
    assert_eq!(before.fix, Some(ReadinessFix::Install));
    let probes = h.probe.calls();

    let snapshot = h
        .service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    assert!(matches!(snapshot.install, InstallState::Installing { .. }));
    let service = h.service.clone();
    wait_until("progress", || {
        service.snapshot(&claude()).is_some_and(|s| {
            s.install
                == InstallState::Installing {
                    progress: Some(40),
                    done: Some(7),
                    total: Some(16),
                    retrying: false,
                    cancellable: true,
                    upgrading: false,
                }
        })
    })
    .await;
    // A second "Install" while one runs starts nothing new.
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();

    h.natives.gate.open();
    wait_until("installed", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.launch == LaunchState::Ready)
    })
    .await;
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 1);
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(snapshot.install, InstallState::Idle);
    assert_eq!(h.probe.calls(), probes + 1, "probed after the install");
}

async fn switch_off(h: &Harness, kind: AgentType) {
    agent_setting_service::update_preferences(&h.db.conn, kind, false, None)
        .await
        .unwrap();
}

async fn is_on(h: &Harness, kind: AgentType) -> bool {
    agent_setting_service::get_by_agent_type(&h.db.conn, kind)
        .await
        .unwrap()
        .unwrap()
        .enabled
}

/// On a new computer the agents that aren't there are off: they offer their
/// install all the same. One that is there and was switched off stays off.
#[tokio::test]
async fn a_missing_agent_offers_install() {
    let h = harness().await;
    switch_off(&h, CLAUDE).await;
    switch_off(&h, GEMINI).await;
    h.acp.set(GEMINI, gemini_installed());

    let missing = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&missing), Some(BlockReason::NotInstalled));
    assert_eq!(missing.fix, Some(ReadinessFix::Install));
    let off = h.snapshot(&gemini()).await;
    assert_eq!(blocked_on(&off), Some(BlockReason::Disabled));
    assert_eq!(off.fix, Some(ReadinessFix::Enable));
}

/// In the install itself, from its row and from the settings page: a page
/// closed meanwhile doesn't leave the agent installed and off.
#[tokio::test]
async fn installing_turns_the_agent_on() {
    for from_row in [true, false] {
        let h = harness().await;
        switch_off(&h, CLAUDE).await;
        h.snapshot(&claude()).await;

        // One that fails changes nothing.
        *h.natives.install_result.lock().unwrap() = Some(Err("no network".to_owned()));
        let failed = h.service.install_cli(Cli::Claude, None, no_phases()).await;
        assert!(failed.is_err());
        assert!(!is_on(&h, CLAUDE).await);

        *h.natives.install_result.lock().unwrap() = None;
        *h.natives.after_install.lock().unwrap() = Some(claude_installed());
        if from_row {
            h.service
                .apply_fix(&claude(), ReadinessFix::Install)
                .await
                .unwrap();
        } else {
            h.service
                .install_cli(Cli::Claude, None, no_phases())
                .await
                .unwrap();
        }
        let service = h.service.clone();
        wait_until("installed and on", || {
            service
                .snapshot(&claude())
                .is_some_and(|s| s.launch == LaunchState::Ready)
        })
        .await;
        assert!(is_on(&h, CLAUDE).await);
    }
}

#[tokio::test]
async fn updating_an_agent_that_is_off_leaves_it_off() {
    let h = harness().await;
    switch_off(&h, CLAUDE).await;
    h.natives.set(Cli::Claude, claude_installed());
    h.snapshot(&claude()).await;
    h.service
        .install_cli(Cli::Claude, None, no_phases())
        .await
        .unwrap();
    assert!(!is_on(&h, CLAUDE).await);
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::Disabled));
}

/// The version that is there may be cleared away first: found gone just then,
/// the agent is no new one.
#[tokio::test]
async fn replacing_an_agent_that_is_off_leaves_it_off() {
    let h = harness().await;
    switch_off(&h, GEMINI).await;
    h.acp.set(GEMINI, gemini_installed());
    h.snapshot(&gemini()).await;

    h.service.replacing(GEMINI);
    h.acp.set(GEMINI, Detected::default());
    let gone = h.snapshot(&gemini()).await;
    assert_eq!(blocked_on(&gone), Some(BlockReason::NotInstalled));
    h.service.turn_on_new(&gemini()).await;
    assert!(!is_on(&h, GEMINI).await);

    // Installed again later, it is.
    h.service.turn_on_new(&gemini()).await;
    assert!(is_on(&h, GEMINI).await);

    // Right after the start nobody has looked for it yet.
    let h = harness().await;
    switch_off(&h, GEMINI).await;
    h.service.replacing(GEMINI);
    h.snapshot(&gemini()).await;
    h.service.turn_on_new(&gemini()).await;
    assert!(!is_on(&h, GEMINI).await);
}

#[tokio::test]
async fn a_failed_install_keeps_its_log_and_can_be_retried() {
    let h = harness().await;
    *h.natives.install_result.lock().unwrap() = Some(Err("download failed: 404".to_owned()));
    h.snapshot(&claude()).await;
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    let service = h.service.clone();
    wait_until("failed", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| matches!(s.install, InstallState::Failed { .. }))
    })
    .await;
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(
        snapshot.install,
        InstallState::Failed {
            log: "download failed: 404".to_owned()
        }
    );
    assert_eq!(snapshot.fix, Some(ReadinessFix::Install));
    let diagnostics = h.service.diagnostics(&claude()).await.unwrap();
    assert_eq!(
        diagnostics.diagnostics.last_install_log.as_deref(),
        Some("download failed: 404")
    );
}

const MB: u64 = 1024 * 1024;

#[tokio::test]
async fn download_progress_never_goes_back() {
    let mut h = harness().await;
    h.natives.gate.close();
    let downloading = |done| InstallPhase::Downloading {
        done: done * MB,
        total: Some(16 * MB),
    };
    *h.natives.phases.lock().unwrap() = vec![
        InstallPhase::Resolving,
        downloading(8),
        InstallPhase::Retrying {
            done: 8 * MB,
            total: Some(16 * MB),
        },
        // From the start again.
        downloading(0),
        downloading(4),
        downloading(12),
        InstallPhase::Verifying,
    ];
    h.snapshot(&claude()).await;
    h.published();
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    let service = h.service.clone();
    wait_until("verifying", || {
        service.snapshot(&claude()).is_some_and(|s| {
            matches!(s.install, InstallState::Installing { progress: Some(86), .. })
        })
    })
    .await;
    let shown: Vec<_> = h
        .published()
        .into_iter()
        .filter_map(|snapshot| match snapshot.install {
            InstallState::Installing {
                progress,
                done,
                retrying,
                ..
            } => Some((progress, done.map(|done| done / MB), retrying)),
            _ => None,
        })
        .collect();
    assert_eq!(
        shown,
        vec![
            (None, None, false),
            (Some(0), None, false),
            (Some(45), Some(8), false),
            (Some(45), Some(8), true),
            (Some(45), Some(8), false),
            (Some(65), Some(12), false),
            (Some(86), Some(12), false),
        ]
    );
    h.natives.gate.open();
}

#[tokio::test]
async fn a_cancelled_install_is_no_failure() {
    let h = harness().await;
    h.natives.gate.close();
    let before = h.snapshot(&claude()).await;
    let service = h.service.clone();
    let idle = || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.install == InstallState::Idle)
    };

    // Started here, or by a command another window is waiting on.
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    let snapshot = h.service.cancel_install(&claude()).await.unwrap();
    // Asked once: the button is gone while it cleans up.
    assert!(!matches!(
        snapshot.install,
        InstallState::Installing { cancellable: true, .. }
    ));
    wait_until("cancelled", idle).await;
    assert_eq!(h.service.snapshot(&claude()).unwrap(), before);

    let waiting = {
        let service = h.service.clone();
        tokio::spawn(async move { service.install_cli(Cli::Claude, None, no_phases()).await })
    };
    let natives = h.natives.clone();
    wait_until("the second install", || natives.versions.lock().unwrap().len() == 2).await;
    h.service.cancel_install(&claude()).await.unwrap();
    let answer = waiting.await.unwrap();
    assert!(matches!(answer, Err(ReadinessError::Cancelled)));
    wait_until("cancelled again", idle).await;
    let diagnostics = h.service.diagnostics(&claude()).await.unwrap();
    assert_eq!(diagnostics.diagnostics.last_install_log, None);
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 0);

    // With nothing running there is nothing to stop.
    assert_eq!(h.service.cancel_install(&claude()).await.unwrap(), before);
}

#[tokio::test]
async fn an_install_being_put_in_place_is_too_late_to_cancel() {
    let h = harness().await;
    h.natives.gate.close();
    *h.natives.phases.lock().unwrap() = vec![InstallPhase::Activating];
    *h.natives.after_install.lock().unwrap() = Some(claude_installed());
    h.snapshot(&claude()).await;
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    let service = h.service.clone();
    wait_until("activating", || {
        service.snapshot(&claude()).is_some_and(|s| {
            matches!(
                s.install,
                InstallState::Installing { progress: Some(99), cancellable: false, .. }
            )
        })
    })
    .await;
    h.service.cancel_install(&claude()).await.unwrap();
    h.natives.gate.open();
    wait_until("installed", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.launch == LaunchState::Ready)
    })
    .await;
}

fn no_phases() -> Arc<dyn Fn(InstallPhase) + Send + Sync> {
    Arc::new(|_| {})
}

#[tokio::test]
async fn install_cli_answers_its_version_and_reports_every_phase() {
    let h = harness().await;
    *h.natives.after_install.lock().unwrap() = Some(claude_installed());
    let phases = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&phases);
    let version = h
        .service
        .install_cli(
            Cli::Claude,
            Some("2.1.299".to_owned()),
            Arc::new(move |phase| seen.lock().unwrap().push(phase)),
        )
        .await
        .unwrap();
    assert_eq!(version, "2.1.299");
    assert_eq!(
        *h.natives.versions.lock().unwrap(),
        vec![Some("2.1.299".to_owned())]
    );
    assert_eq!(
        *phases.lock().unwrap(),
        vec![InstallPhase::Downloading {
            done: 7,
            total: Some(16)
        }]
    );
    // The instances are checked again behind the answer.
    let service = h.service.clone();
    wait_until("ready", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.launch == LaunchState::Ready && s.install == InstallState::Idle)
    })
    .await;
    assert_eq!(
        h.service.located(Cli::Claude).await.map(|used| used.program),
        Some(PathBuf::from("/opt/fake/bin/claude"))
    );
}

#[tokio::test]
async fn install_cli_answers_the_reason_and_keeps_the_log() {
    let h = harness().await;
    *h.natives.install_result.lock().unwrap() = Some(Err("line 1\nline 2".to_owned()));
    let error = h
        .service
        .install_cli(Cli::Claude, None, no_phases())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "the install failed");
    assert_eq!(
        h.service.snapshot(&claude()).unwrap().install,
        InstallState::Failed {
            log: "line 1\nline 2".to_owned()
        }
    );
}

#[tokio::test]
async fn one_install_of_a_cli_runs_at_a_time() {
    let h = harness().await;
    h.natives.gate.close();
    h.snapshot(&claude()).await;
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    assert!(h
        .service
        .install_cli(Cli::Claude, None, no_phases())
        .await
        .is_err());
    assert!(h.service.uninstall_cli(Cli::Claude).await.is_err());
    h.natives.gate.open();
    let service = h.service.clone();
    wait_until("the first install", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.install == InstallState::Idle)
    })
    .await;
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn uninstall_cli_says_whether_codeg_had_a_copy() {
    let h = harness().await;
    h.natives.managed.store(true, Ordering::SeqCst);
    assert!(h.service.uninstall_cli(Cli::Claude).await.unwrap());
    assert!(!h.service.uninstall_cli(Cli::Claude).await.unwrap());
}

#[tokio::test]
async fn an_acp_install_goes_through_the_acp_pipeline() {
    let h = harness().await;
    h.snapshot(&gemini()).await;
    h.service
        .apply_fix(&gemini(), ReadinessFix::Install)
        .await
        .unwrap();
    let acp = h.acp.clone();
    wait_until("the ACP install", || acp.installs.load(Ordering::SeqCst) == 1).await;
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 0);
}

/// Earlier releases ran Claude Code and Codex through npm packages that brought
/// the CLI along: what only had that is installed at the first start after the
/// update, and never again by itself.
#[tokio::test]
async fn what_only_had_the_old_adapter_is_installed_once() {
    const CODEX: AgentType = AgentType::Codex;
    let h = harness_with(Vec::from([CLAUDE, CODEX])).await;
    let adapters = [Cli::Claude, Cli::Codex];
    h.natives.old_adapters.lock().unwrap().extend(adapters);
    // Codex is there besides.
    let codex = "/opt/fake/bin/codex";
    h.natives.set(Cli::Codex, installed(codex, &good_version(CODEX), mine(codex)));
    *h.natives.after_install.lock().unwrap() = Some(claude_installed());

    h.service.list().await.unwrap();
    let now = || h.service.snapshot(&claude()).unwrap();
    wait_until("installed", || now().launch == LaunchState::Ready).await;
    assert_eq!(*h.natives.versions.lock().unwrap(), vec![None::<String>]);

    // It was removed since, and Codeg starts again.
    h.natives.set(Cli::Claude, Detected::default());
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NotInstalled));
    h.service.replace_old_adapters().await;
    assert_eq!(now().install, InstallState::Idle);
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 1);
}

/// The adapter took a program of the user's older than this release does: that
/// one stays as it is, and Codeg's copy comes beside it, unless the user chose
/// what to run.
#[tokio::test]
async fn an_old_program_behind_the_old_adapter_gets_codeg_s_copy_beside_it() {
    for (adapter, explicit) in [(true, false), (true, true), (false, false)] {
        let h = harness().await;
        if adapter {
            h.natives.old_adapters.lock().unwrap().insert(Cli::Claude);
        }
        let theirs = CliCandidate {
            origin: CliOrigin::Path,
            ..own_copy("0.0.1", CliVerdict::TooOld)
        };
        let old = Detected {
            too_old: Some("0.0.1".to_owned()),
            managed_available: true,
            explicit,
            candidates: vec![theirs],
            ..Detected::default()
        };
        h.natives.set(Cli::Claude, old);
        let snapshot = h.snapshot(&claude()).await;
        assert_eq!(snapshot.fix, Some(ReadinessFix::UseManaged));
        h.natives.gate.close();
        h.service.replace_old_adapters().await;
        let install = h.service.snapshot(&claude()).unwrap().install;
        let started = matches!(install, InstallState::Installing { .. });
        assert_eq!(started, adapter && !explicit, "{adapter} {explicit}");
        let settings = settings::load(&h.db.conn, &claude()).await;
        assert_eq!(settings, BinarySettings::default());
    }
}

/// Too old for this release at the first start after an update, or marked
/// broken since: nobody has to press a button for it.
#[tokio::test]
async fn a_copy_of_codeg_s_that_can_t_run_is_replaced_by_itself() {
    let h = harness().await;
    let good = good_version(CLAUDE);
    let becomes = |version: &str| {
        *h.natives.after_install.lock().unwrap() = Some(managed_claude(version));
    };
    let now = || h.service.snapshot(&claude()).unwrap();
    let ready_at = |version: &str| {
        let snapshot = now();
        snapshot.launch == LaunchState::Ready && snapshot.version.as_deref() == Some(version)
    };
    let too_old = Detected {
        too_old: Some("0.0.1".to_owned()),
        managed_available: true,
        candidates: vec![own_copy("0.0.1", CliVerdict::TooOld)],
        ..Detected::default()
    };
    h.natives.set(Cli::Claude, too_old);
    becomes(&good);
    h.service.list().await.unwrap();
    wait_until("replaced", || ready_at(&good)).await;
    assert_eq!(*h.natives.versions.lock().unwrap(), vec![None::<String>]);

    let (changed, changes) = watch::channel(Arc::new(CompatManifest::bundled()));
    h.service.start(Some(changes));
    becomes("2.1.998");
    h.compat.set(CLAUDE, &good, Compat::Broken);
    changed.send(Arc::new(CompatManifest::bundled())).unwrap();
    wait_until("replaced again", || ready_at("2.1.998")).await;

    // What fails is tried again with the next look for upgrades.
    h.compat.set(CLAUDE, "2.1.998", Compat::Broken);
    *h.natives.install_result.lock().unwrap() = Some(Err("no network".to_owned()));
    h.service.upgrade_managed().await;
    wait_until("failed", || matches!(now().install, InstallState::Failed { .. })).await;
    *h.natives.install_result.lock().unwrap() = None;
    becomes("2.1.999");
    h.service.upgrade_managed().await;
    wait_until("replaced at last", || ready_at("2.1.999")).await;
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn nothing_is_installed_for_an_agent_that_is_off_or_had_no_adapter() {
    for (enabled, adapter) in [(false, true), (true, false)] {
        let h = harness().await;
        if adapter {
            h.natives.old_adapters.lock().unwrap().insert(Cli::Claude);
        }
        agent_setting_service::update_preferences(&h.db.conn, CLAUDE, enabled, None)
            .await
            .unwrap();
        h.snapshot(&claude()).await;
        h.service.replace_old_adapters().await;
        let install = h.service.snapshot(&claude()).unwrap().install;
        assert_eq!(install, InstallState::Idle, "{enabled} {adapter}");
        assert_eq!(h.natives.installs.load(Ordering::SeqCst), 0);
    }
}

/// One click for all of them, and the page may be gone by the time the first
/// is done.
#[tokio::test]
async fn agents_are_upgraded_one_after_another() {
    const KIMI: AgentType = AgentType::KimiCode;
    const GROK: AgentType = AgentType::Grok;
    const CLINE: AgentType = AgentType::Cline;
    let h = harness_with(Vec::from([CLAUDE, GEMINI, KIMI, GROK, CLINE])).await;
    for kind in [GEMINI, KIMI, GROK, CLINE] {
        h.acp.set(kind, gemini_installed());
        h.snapshot(&AgentInstanceId::default_for(kind)).await;
    }
    let install_of = |kind| {
        let snapshot = h.service.snapshot(&AgentInstanceId::default_for(kind));
        snapshot.unwrap().install
    };
    let upgrading = InstallState::Installing {
        progress: None,
        done: None,
        total: None,
        retrying: false,
        cancellable: false,
        upgrading: true,
    };
    let log = "npm error code EPERM".to_owned();
    let failure = UpgradeFailure {
        log: log.clone(),
        not_downloaded: false,
    };
    h.acp.broken_upgrades.lock().unwrap().insert(GEMINI, failure);
    h.acp.upgrade_gate.close();

    // The native CLIs have an upgrade of their own.
    h.service.upgrade(&[CLAUDE, GEMINI, KIMI]).await.unwrap();
    assert_eq!(install_of(CLAUDE), InstallState::Idle);
    wait_until("the first", || install_of(GEMINI) == upgrading).await;
    assert_eq!(install_of(KIMI), InstallState::Queued);
    // One that waits can be used all the same.
    let waiting = h.service.snapshot(&AgentInstanceId::default_for(KIMI));
    assert_eq!(waiting.unwrap().launch, LaunchState::Ready);

    // Asked again, only what isn't under way joins, behind the others.
    let all = [GEMINI, GROK, CLINE, KIMI];
    h.service.upgrade(&all).await.unwrap();
    assert_eq!(install_of(GROK), InstallState::Queued);
    assert_eq!(*h.acp.upgrades.lock().unwrap(), [GEMINI]);

    // Nothing else installs one that waits, and removing it is the end of it.
    let kimi = AgentInstanceId::default_for(KIMI);
    let answer = h.service.apply_fix(&kimi, ReadinessFix::Install).await;
    assert_eq!(answer.unwrap().install, InstallState::Queued);
    h.service.removing(GROK);
    assert_eq!(install_of(GROK), InstallState::Idle);

    // One that fails stops none of the others.
    h.acp.upgrade_gate.open();
    wait_until("the last", || install_of(CLINE) == InstallState::Idle).await;
    assert_eq!(*h.acp.upgrades.lock().unwrap(), [GEMINI, KIMI, CLINE]);
    assert_eq!(h.acp.installs.load(Ordering::SeqCst), 0);
    assert_eq!(install_of(GEMINI), InstallState::Failed { log });
    assert_eq!(install_of(KIMI), InstallState::Idle);

    // And it can be asked for once more.
    h.acp.broken_upgrades.lock().unwrap().clear();
    h.service.upgrade(&[GEMINI]).await.unwrap();
    wait_until("upgraded", || install_of(GEMINI) == InstallState::Idle).await;
}

/// Without a network none of the others would be downloaded either: they stay
/// as they are, and the failure names them.
#[tokio::test]
async fn upgrades_stop_after_one_that_was_not_downloaded() {
    const KIMI: AgentType = AgentType::KimiCode;
    const GROK: AgentType = AgentType::Grok;
    const CLINE: AgentType = AgentType::Cline;
    let all = [GEMINI, KIMI, GROK, CLINE];
    let h = harness_with(all.to_vec()).await;
    for kind in all {
        h.acp.set(kind, gemini_installed());
        h.snapshot(&AgentInstanceId::default_for(kind)).await;
    }
    let install_of = |kind| {
        let snapshot = h.service.snapshot(&AgentInstanceId::default_for(kind));
        snapshot.unwrap().install
    };
    let failure = UpgradeFailure {
        log: "npm error code ENOTFOUND".to_owned(),
        not_downloaded: true,
    };
    h.acp.broken_upgrades.lock().unwrap().insert(KIMI, failure);
    h.service.upgrade(&all).await.unwrap();
    wait_until("the failure", || {
        matches!(install_of(KIMI), InstallState::Failed { .. })
    })
    .await;
    assert_eq!(*h.acp.upgrades.lock().unwrap(), [GEMINI, KIMI]);
    for kind in [GEMINI, GROK, CLINE] {
        assert_eq!(install_of(kind), InstallState::Idle, "{kind}");
    }
    let name = |kind| crate::acp::registry::get_agent_meta(kind).name;
    let log = format!(
        "Not upgraded either: {}, {}\nnpm error code ENOTFOUND",
        name(GROK),
        name(CLINE)
    );
    assert_eq!(install_of(KIMI), InstallState::Failed { log });

    // The next click takes them again.
    h.acp.broken_upgrades.lock().unwrap().clear();
    h.service.upgrade(&all[1..]).await.unwrap();
    wait_until("the last", || {
        *h.acp.upgrades.lock().unwrap() == [GEMINI, KIMI, KIMI, GROK, CLINE]
    })
    .await;
}

#[tokio::test]
async fn install_runtime_installs_uv_and_refuses_node() {
    let h = harness().await;
    h.acp.set(
        GEMINI,
        Detected {
            missing_runtime: Some(MissingRuntime::Uv),
            ..gemini_installed()
        },
    );
    let snapshot = h.snapshot(&gemini()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::NeedsRuntime));
    assert_eq!(snapshot.missing_runtime.as_deref(), Some("uv"));
    h.service
        .apply_fix(&gemini(), ReadinessFix::InstallRuntime)
        .await
        .unwrap();
    let acp = h.acp.clone();
    wait_until("uv", || acp.uv_installs.load(Ordering::SeqCst) == 1).await;

    h.acp.set(
        GEMINI,
        Detected {
            missing_runtime: Some(MissingRuntime::Node),
            ..gemini_installed()
        },
    );
    let snapshot = h.snapshot(&gemini()).await;
    assert_eq!(snapshot.missing_runtime.as_deref(), Some("Node.js"));
    let error = h
        .service
        .apply_fix(&gemini(), ReadinessFix::InstallRuntime)
        .await
        .unwrap_err();
    assert!(matches!(error, ReadinessError::RuntimeInstallUnsupported { .. }));
}

/// An instance that runs the user's own program `version`, by its path.
async fn runs_its_own(h: &Harness, version: &str) -> BinarySettings {
    let program = "/opt/fake/bin/claude";
    let own = BinarySettings {
        source: SourceSetting::Auto,
        explicit_path: Some(program.to_owned()),
    };
    settings::update(&h.db.conn, &claude(), |settings| *settings = own.clone())
        .await
        .unwrap();
    h.natives
        .set(Cli::Claude, installed(program, version, mine(program)));
    own
}

#[tokio::test]
async fn use_managed_installs_then_switches_the_source() {
    let h = harness().await;
    let own = runs_its_own(&h, "0.0.1").await;
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::TooOld));
    assert_eq!(snapshot.fix, Some(ReadinessFix::UseManaged));

    h.natives.gate.close();
    let copy = installed("/opt/codeg/claude", &good_version(CLAUDE), codegs());
    *h.natives.after_install.lock().unwrap() = Some(copy);
    h.service
        .apply_fix(&claude(), ReadinessFix::UseManaged)
        .await
        .unwrap();
    assert_eq!(settings::load(&h.db.conn, &claude()).await, own);
    h.natives.gate.open();
    let service = h.service.clone();
    wait_until("Codeg's copy in use", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.launch == LaunchState::Ready)
    })
    .await;
    let managed = BinarySettings {
        source: SourceSetting::Codeg,
        explicit_path: None,
    };
    assert_eq!(settings::load(&h.db.conn, &claude()).await, managed);
    assert_eq!(h.natives.settings_seen.lock().unwrap().last(), Some(&managed));
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 1);

    // There already, it is only chosen.
    settings::update(&h.db.conn, &claude(), |settings| *settings = own.clone())
        .await
        .unwrap();
    h.service
        .apply_fix(&claude(), ReadinessFix::UseManaged)
        .await
        .unwrap();
    assert_eq!(settings::load(&h.db.conn, &claude()).await, managed);
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 1);
}

/// Also when the download was going on already, started by somebody else.
#[tokio::test]
async fn use_managed_without_a_copy_leaves_what_was_used() {
    for (joined, cancelled) in [(false, true), (true, true), (false, false)] {
        let h = harness().await;
        let own = runs_its_own(&h, &good_version(CLAUDE)).await;
        let before = h.snapshot(&claude()).await;
        assert_eq!(before.launch, LaunchState::Ready);

        h.natives.gate.close();
        if joined {
            let service = h.service.clone();
            tokio::spawn(async move { service.install_cli(Cli::Claude, None, no_phases()).await });
            let natives = h.natives.clone();
            wait_until("a download", || natives.versions.lock().unwrap().len() == 1).await;
        }
        h.service
            .apply_fix(&claude(), ReadinessFix::UseManaged)
            .await
            .unwrap();
        if cancelled {
            h.service.cancel_install(&claude()).await.unwrap();
        } else {
            *h.natives.install_result.lock().unwrap() = Some(Err("no network".to_owned()));
            h.natives.gate.open();
        }
        let service = h.service.clone();
        wait_until("the end", || {
            service
                .snapshot(&claude())
                .is_some_and(|s| !matches!(s.install, InstallState::Installing { .. }))
        })
        .await;
        let after = h.service.snapshot(&claude()).unwrap();
        assert_eq!(after.launch, LaunchState::Ready);
        assert_eq!(after.install == InstallState::Idle, cancelled);
        assert_eq!(settings::load(&h.db.conn, &claude()).await, own);
    }
}

#[tokio::test]
async fn use_managed_gives_way_to_what_is_chosen_meanwhile() {
    let h = harness().await;
    runs_its_own(&h, &good_version(CLAUDE)).await;
    h.snapshot(&claude()).await;
    h.natives.gate.close();
    h.service
        .apply_fix(&claude(), ReadinessFix::UseManaged)
        .await
        .unwrap();
    h.service
        .apply_fix(&claude(), ReadinessFix::UseAutomatic)
        .await
        .unwrap();
    h.natives.gate.open();
    let service = h.service.clone();
    wait_until("the end", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.install == InstallState::Idle)
    })
    .await;
    assert_eq!(
        settings::load(&h.db.conn, &claude()).await,
        BinarySettings::default()
    );
}

#[tokio::test]
async fn use_automatic_undoes_codeg_s_copy_and_a_chosen_program() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    assert!(!h.snapshot(&claude()).await.source_chosen);
    let chosen = [
        BinarySettings {
            source: SourceSetting::Codeg,
            explicit_path: None,
        },
        BinarySettings {
            source: SourceSetting::Auto,
            explicit_path: Some("/opt/fake/own/claude".to_owned()),
        },
    ];
    for choice in chosen {
        settings::update(&h.db.conn, &claude(), |settings| *settings = choice)
            .await
            .unwrap();
        assert!(h.snapshot(&claude()).await.source_chosen);

        let snapshot = h
            .service
            .apply_fix(&claude(), ReadinessFix::UseAutomatic)
            .await
            .unwrap();
        assert!(!snapshot.source_chosen);
        assert_eq!(snapshot.launch, LaunchState::Ready);
        assert_eq!(
            settings::load(&h.db.conn, &claude()).await,
            BinarySettings::default()
        );
        // Detection ran again, free to pick any copy.
        assert_eq!(
            h.natives.settings_seen.lock().unwrap().last(),
            Some(&BinarySettings::default())
        );
    }
}

/// Codeg's copy at `version`, in use.
fn managed_claude(version: &str) -> Detected {
    installed("/opt/fake/managed/claude", version, codegs())
}

#[tokio::test]
async fn a_due_release_upgrades_codeg_s_copy_as_an_install_does() {
    let mut h = harness().await;
    h.natives.set(Cli::Claude, managed_claude(&good_version(CLAUDE)));
    h.snapshot(&claude()).await;
    h.published();
    *h.natives.due.lock().unwrap() = Some(Ok("2.1.998".to_owned()));

    h.service.upgrade_managed().await;
    assert_eq!(h.natives.upgrades.load(Ordering::SeqCst), 1);
    let snapshot = h.service.snapshot(&claude()).unwrap();
    assert_eq!(snapshot.version.as_deref(), Some("2.1.998"));
    assert_eq!(snapshot.install, InstallState::Idle);
    assert_eq!(snapshot.launch, LaunchState::Ready);
    // The lists follow, as after an upgrade by hand.
    let mut installing = false;
    let mut told = false;
    while let Ok(event) = h.events.try_recv() {
        if event.channel == READINESS_CHANGED_EVENT {
            let snapshot: ReadinessSnapshot =
                serde_json::from_value((*event.payload).clone()).unwrap();
            installing |= matches!(snapshot.install, InstallState::Installing { .. });
        } else {
            told = true;
        }
    }
    assert!(installing);
    assert!(told);

    // Nothing newer: the next round only asks, and shows nothing.
    h.service.upgrade_managed().await;
    assert_eq!(h.natives.upgrades.load(Ordering::SeqCst), 1);
    assert!(h.channels().is_empty());
}

#[tokio::test]
async fn an_upgrade_that_fails_is_quiet_and_is_tried_again() {
    let h = harness().await;
    h.natives.set(Cli::Claude, managed_claude(&good_version(CLAUDE)));
    let before = h.snapshot(&claude()).await;
    *h.natives.due.lock().unwrap() = Some(Err("no network".to_owned()));
    h.service.upgrade_managed().await;
    assert_eq!(h.service.snapshot(&claude()).unwrap(), before);

    *h.natives.due.lock().unwrap() = Some(Ok("2.1.998".to_owned()));
    h.service.upgrade_managed().await;
    assert_eq!(h.natives.upgrades.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn only_a_copy_of_codeg_s_that_is_in_use_is_upgraded() {
    let h = harness().await;
    *h.natives.due.lock().unwrap() = Some(Ok("2.1.998".to_owned()));
    // Never checked, then the user's own copy.
    h.service.upgrade_managed().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.snapshot(&claude()).await;
    h.service.upgrade_managed().await;
    // Codeg's, of an agent that is off.
    h.natives.set(Cli::Claude, managed_claude(&good_version(CLAUDE)));
    agent_setting_service::update_preferences(&h.db.conn, CLAUDE, false, None)
        .await
        .unwrap();
    h.snapshot(&claude()).await;
    h.service.upgrade_managed().await;
    assert_eq!(h.natives.due_checks.load(Ordering::SeqCst), 0);
    assert_eq!(h.natives.upgrades.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn no_upgrade_starts_while_an_install_runs() {
    let h = harness().await;
    h.natives.set(Cli::Claude, managed_claude(&good_version(CLAUDE)));
    h.snapshot(&claude()).await;
    h.natives.gate.close();
    h.service
        .apply_fix(&claude(), ReadinessFix::Install)
        .await
        .unwrap();
    *h.natives.due.lock().unwrap() = Some(Ok("2.1.998".to_owned()));
    h.service.upgrade_managed().await;
    assert_eq!(h.natives.upgrades.load(Ordering::SeqCst), 0);

    h.natives.gate.open();
    let service = h.service.clone();
    wait_until("installed", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.install == InstallState::Idle)
    })
    .await;
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_upgrade_loop_asks_at_first_and_then_every_so_often() {
    let h = harness().await;
    h.natives.set(Cli::Claude, managed_claude(&good_version(CLAUDE)));
    h.snapshot(&claude()).await;
    h.service
        .spawn_upgrade_loop(Duration::from_millis(1), Duration::from_millis(5));
    let natives = h.natives.clone();
    wait_until("asked twice", || {
        natives.due_checks.load(Ordering::SeqCst) >= 2
    })
    .await;
    assert_eq!(h.natives.upgrades.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn enable_turns_the_kind_on() {
    let h = harness().await;
    agent_setting_service::update_preferences(&h.db.conn, GEMINI, false, None)
        .await
        .unwrap();
    h.acp.set(GEMINI, gemini_installed());
    let snapshot = h.snapshot(&gemini()).await;
    assert_eq!(blocked_on(&snapshot), Some(BlockReason::Disabled));
    assert_eq!(snapshot.fix, Some(ReadinessFix::Enable));

    let snapshot = h
        .service
        .apply_fix(&gemini(), ReadinessFix::Enable)
        .await
        .unwrap();
    assert_eq!(snapshot.launch, LaunchState::Ready);
    let row = agent_setting_service::get_by_agent_type(&h.db.conn, GEMINI)
        .await
        .unwrap()
        .unwrap();
    assert!(row.enabled);
}

/// A source that was off when it was looked at, and is on again, is not
/// passed over until somebody lists the instances.
#[tokio::test]
async fn a_source_that_is_on_again_is_known_to_be() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    let new = NewInstance::login(CLAUDE, "work");
    let work = agent_instance_service::create(&h.db.conn, new).await.unwrap().id;
    for on in [false, true] {
        let patch = InstancePatch {
            enabled: Some(on),
            ..InstancePatch::default()
        };
        agent_instance_service::update(&h.db.conn, &work, patch)
            .await
            .unwrap();
        if on {
            h.service.follow_switches(CLAUDE).await.unwrap();
        } else {
            h.snapshot(&work).await;
        }
        let snapshot = h.service.snapshot(&work).unwrap();
        let off = blocked_on(&snapshot) == Some(BlockReason::Disabled);
        assert_eq!(off, !on, "{snapshot:?}");
    }
}

#[tokio::test]
async fn repairing_a_shared_folder_goes_through_the_hook() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.shared.conflict.store(true, Ordering::SeqCst);
    let snapshot = h.snapshot(&claude()).await;
    assert_eq!(snapshot.fix, Some(ReadinessFix::RepairSharedFolder));
    let snapshot = h
        .service
        .apply_fix(&claude(), ReadinessFix::RepairSharedFolder)
        .await
        .unwrap();
    assert_eq!(h.shared.repairs.load(Ordering::SeqCst), 1);
    assert_eq!(snapshot.launch, LaunchState::Ready);
}

#[tokio::test]
async fn without_b4_a_repair_is_refused() {
    let id = claude();
    let error = super::seams::NoSharedFolders.repair(&id).await.unwrap_err();
    assert!(error.contains(&id.to_string()));
    assert!(!super::seams::NoSharedFolders.has_conflict(&id).await);
}

#[tokio::test]
async fn ui_driven_fixes_answer_the_snapshot_unchanged() {
    let h = harness().await;
    h.natives.set(
        Cli::Claude,
        installed("/opt/fake/bin/claude", "0.0.1", mine("/opt/fake/bin/claude")),
    );
    let snapshot = h.snapshot(&claude()).await;
    for fix in [
        ReadinessFix::SignIn,
        ReadinessFix::UpdateMine,
        ReadinessFix::ChooseBinary,
    ] {
        let after = h.service.apply_fix(&claude(), fix).await.unwrap();
        assert_eq!(after, snapshot, "{fix:?}");
    }
    assert_eq!(h.natives.installs.load(Ordering::SeqCst), 0);
    assert!(h.terminal.spawned.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_instances_are_refused() {
    let h = harness().await;
    let stranger: AgentInstanceId = "codex@nobody".parse().unwrap();
    assert!(matches!(
        h.service.refresh(Some(&stranger)).await,
        Err(ReadinessError::UnknownInstance(_))
    ));
    assert!(matches!(
        h.service.apply_fix(&stranger, ReadinessFix::Install).await,
        Err(ReadinessError::UnknownInstance(_))
    ));
    assert!(matches!(
        h.service.run_update(&stranger).await,
        Err(ReadinessError::UnknownInstance(_))
    ));
}

#[tokio::test]
async fn added_instances_are_listed_and_deleted_ones_are_not() {
    let h = harness_with(vec![AgentType::Codex]).await;
    let home = h.dir.path().join("codex-work");
    let added = agent_instance_service::create(
        &h.db.conn,
        NewInstance {
            name: "Work".to_owned(),
            home_dir: Some(home.to_string_lossy().into_owned()),
            ..NewInstance::login(AgentType::Codex, "work")
        },
    )
    .await
    .unwrap();
    let ids: Vec<AgentInstanceId> = h
        .service
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.instance)
        .collect();
    assert_eq!(ids, vec![AgentInstanceId::default_for(AgentType::Codex), added.id.clone()]);

    agent_instance_service::tombstone(&h.db.conn, &added.id)
        .await
        .unwrap();
    let ids: Vec<AgentInstanceId> = h
        .service
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.instance)
        .collect();
    assert_eq!(ids, vec![AgentInstanceId::default_for(AgentType::Codex)]);
}

/// A sign-in ends in a look at the source it was for, which is in no list
/// until then.
#[tokio::test]
async fn a_source_being_signed_in_to_is_checked_and_not_listed() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    let new = NewInstance {
        pending: true,
        ..NewInstance::login(CLAUDE, "work")
    };
    let work = agent_instance_service::create(&h.db.conn, new)
        .await
        .unwrap()
        .id;
    let listed = |snapshots: Vec<ReadinessSnapshot>| {
        snapshots
            .into_iter()
            .map(|snapshot| snapshot.instance)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        listed(h.service.list().await.unwrap()),
        vec![claude(), gemini()]
    );
    assert_eq!(h.snapshot(&work).await.auth, AuthState::SignedIn);
    assert_eq!(
        listed(h.service.refresh(None).await.unwrap()),
        vec![claude(), gemini()]
    );
    assert!(h.service.snapshot(&work).is_some());

    agent_instance_service::settle_pending(&h.db.conn, &work)
        .await
        .unwrap();
    assert_eq!(
        listed(h.service.list().await.unwrap()),
        vec![claude(), work, gemini()]
    );
}

#[tokio::test]
async fn whether_an_agent_is_installed_is_known_once_it_was_looked_at() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    assert_eq!(h.service.installed(CLAUDE), None);
    h.service.refresh(None).await.unwrap();
    assert_eq!(h.service.installed(CLAUDE), Some(true));
    assert_eq!(h.service.installed(GEMINI), Some(false));
}

/// The resolver the app runs on, over the harness's database.
fn resolver_of(h: &Harness) -> DbLaunchResolver {
    let db = crate::db::AppDatabase {
        conn: h.db.conn.clone(),
    };
    DbLaunchResolver::new(db, h.dir.path().join("data"), EventEmitter::Noop)
}

fn state_of(told: &SourceAuth) -> Option<AuthState> {
    match told {
        SourceAuth::Known { report, .. } => Some(report.state),
        SourceAuth::Probe => None,
    }
}

#[tokio::test]
async fn a_source_with_a_key_is_signed_in_while_the_key_is_there() {
    let h = harness().await;
    let conn = &h.db.conn;
    let resolver = resolver_of(&h);
    let used = claude_installed().used.unwrap();
    let provider = model_provider_service::create_single(
        conn,
        "DeepSeek",
        ProviderProtocol::AnthropicMessages,
        "https://api.deepseek.com/anthropic",
        "sk-one",
    )
    .await;
    let binding = ProviderBindingColumns {
        provider_id: Some(provider.id),
        protocol: Some("anthropic_messages".to_owned()),
        model: None,
    };
    let new = NewInstance::provider(CLAUDE, "ds", binding);
    let added = agent_instance_service::create(conn, new).await.unwrap().id;
    let set_key = |key: &str| ProviderPatch {
        api_key: Some(key.to_owned()),
        ..ProviderPatch::default()
    };

    let first = resolver.auth(&added, &used).await;
    assert_eq!(state_of(&first), Some(AuthState::SignedIn));
    model_provider_service::update(conn, provider.id, set_key("sk-two"))
        .await
        .unwrap();
    let second = resolver.auth(&added, &used).await;
    assert_eq!(state_of(&second), Some(AuthState::SignedIn));
    assert_ne!(first, second);
    assert!(!format!("{second:?}").contains("sk-two"));

    model_provider_service::update(conn, provider.id, set_key(""))
        .await
        .unwrap();
    let missing = resolver.auth(&added, &used).await;
    assert_eq!(state_of(&missing), Some(AuthState::SignedOut));
    let takes_none = ProviderPatch {
        no_key: Some(true),
        ..ProviderPatch::default()
    };
    model_provider_service::update(conn, provider.id, takes_none)
        .await
        .unwrap();
    let none_needed = resolver.auth(&added, &used).await;
    assert_eq!(state_of(&none_needed), Some(AuthState::SignedIn));

    // The vendor's own key; a login is what the probe is for.
    let env = BTreeMap::from([("XAI_API_KEY".to_owned(), "sk-xai".to_owned())]);
    let new = NewInstance::key(AgentType::Grok, "key", env);
    let keyed = agent_instance_service::create(conn, new).await.unwrap().id;
    let told = resolver.auth(&keyed, &used).await;
    assert_eq!(state_of(&told), Some(AuthState::SignedIn));
    let new = NewInstance::login(CLAUDE, "work");
    let login = agent_instance_service::create(conn, new).await.unwrap().id;
    assert_eq!(resolver.auth(&login, &used).await, SourceAuth::Probe);
}

/// What an agent's own settings hold is a source from the first look on, and
/// nothing in them is signed out.
#[tokio::test]
async fn the_own_settings_are_a_source_once_there_is_something_in_them() {
    let h = harness().await;
    let resolver = resolver_of(&h);
    let home = h.dir.path().join("gemini");
    std::fs::create_dir_all(home.join(".gemini")).unwrap();
    let env = serde_json::json!({ "GEMINI_CLI_HOME": home }).to_string();
    agent_setting_service::update_preferences(&h.db.conn, GEMINI, true, Some(env))
        .await
        .unwrap();
    let used = gemini_installed().used.unwrap();
    let rows = || agent_instance_service::list_rows(&h.db.conn, Some(GEMINI), false);

    let told = resolver.auth(&gemini(), &used).await;
    assert_eq!(state_of(&told), Some(AuthState::SignedOut));
    assert!(rows().await.unwrap().is_empty());

    std::fs::write(home.join(".gemini/.env"), "GEMINI_API_KEY=sk-gem\n").unwrap();
    let told = resolver.auth(&gemini(), &used).await;
    assert_eq!(state_of(&told), Some(AuthState::SignedIn));
    assert_eq!(rows().await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_added_instance_reads_its_kind_s_binary_settings() {
    let db = fresh_in_memory_db().await;
    let default = AgentInstanceId::default_for(AgentType::Codex);
    let added: AgentInstanceId = "codex@work".parse().unwrap();
    settings::update(&db.conn, &default, |s| s.source = SourceSetting::Mine)
        .await
        .unwrap();
    assert_eq!(settings::load(&db.conn, &added).await.source, SourceSetting::Mine);
    settings::update(&db.conn, &added, |s| s.source = SourceSetting::Codeg)
        .await
        .unwrap();
    assert_eq!(settings::load(&db.conn, &added).await.source, SourceSetting::Codeg);
    assert_eq!(settings::load(&db.conn, &default).await.source, SourceSetting::Mine);
}

// ---------------------------------------------------------------------------
// Choosing a binary
// ---------------------------------------------------------------------------

#[tokio::test]
async fn choose_binary_validates_the_path() {
    let h = harness().await;
    let dir = h.dir.path();
    let cases = [
        "relative/claude".to_owned(),
        dir.join("missing").to_string_lossy().into_owned(),
        dir.to_string_lossy().into_owned(),
    ];
    for path in &cases {
        let error = h.service.choose_binary(&claude(), path).await.unwrap_err();
        assert!(matches!(error, ReadinessError::NotExecutable(_)), "{path}");
    }
    #[cfg(unix)]
    {
        // A file without the execute bit.
        let plain = dir.join("plain");
        std::fs::write(&plain, "not a program").unwrap();
        let error = h
            .service
            .choose_binary(&claude(), &plain.to_string_lossy())
            .await
            .unwrap_err();
        assert!(matches!(error, ReadinessError::NotExecutable(_)));
    }
    // Nothing was stored.
    assert_eq!(settings::load(&h.db.conn, &claude()).await.explicit_path, None);
}

#[tokio::test]
async fn choose_binary_stores_the_program_and_detects_again() {
    let h = harness().await;
    let program = h.dir.path().join("claude");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let raw = program.to_string_lossy().into_owned();
    h.natives.set(Cli::Claude, installed(&raw, &good_version(CLAUDE), mine(&raw)));
    let snapshot = h.service.choose_binary(&claude(), &raw).await.unwrap();
    assert_eq!(snapshot.launch, LaunchState::Ready);
    assert_eq!(snapshot.source, Some(mine(&raw)));
    assert_eq!(
        settings::load(&h.db.conn, &claude()).await.explicit_path.as_deref(),
        Some(raw.as_str())
    );
    let seen = h.natives.settings_seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(seen.explicit_path.as_deref(), Some(raw.as_str()));
}

#[tokio::test]
async fn choose_binary_is_for_the_native_clis() {
    let h = harness().await;
    let program = h.dir.path().join("gemini");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    let error = h
        .service
        .choose_binary(&gemini(), &program.to_string_lossy())
        .await
        .unwrap_err();
    assert!(matches!(error, ReadinessError::Unsupported(_)));
}

// ---------------------------------------------------------------------------
// "Update mine" → "Run in terminal"
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_update_spawns_the_computed_program_with_the_resolved_env() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.snapshot(&claude()).await;

    let terminal_id = h.service.run_update(&claude()).await.unwrap();
    assert_eq!(terminal_id, update_terminal_id(&claude()));
    assert!(terminal_id.starts_with("agent-update-"));
    let runs = h.terminal.spawned.lock().unwrap().clone();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.terminal_id, terminal_id);
    if cfg!(windows) {
        assert!(run.program.ends_with("claude"));
    } else {
        assert_eq!(run.program, "/opt/fake/bin/claude");
    }
    assert_eq!(run.args, vec!["update".to_owned()]);
    assert!(run.env_set.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(run.env_remove, vec!["ANTHROPIC_API_KEY".to_owned()]);
    assert_eq!(run.working_dir, h.dir.path());

    // While it runs, the same terminal is answered and nothing new spawns.
    let again = h.service.run_update(&claude()).await.unwrap();
    assert_eq!(again, terminal_id);
    assert_eq!(h.terminal.spawned.lock().unwrap().len(), 1);

    // When it exits, readiness detects again.
    let detects = h.natives.detects.load(Ordering::SeqCst);
    h.terminal.exit(&terminal_id);
    let natives = h.natives.clone();
    wait_until("re-detected", || natives.detects.load(Ordering::SeqCst) > detects).await;
}

#[tokio::test]
async fn run_update_with_an_unresolved_launch_spawns_nothing() {
    let h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.snapshot(&claude()).await;
    h.resolver.fail.store(true, Ordering::SeqCst);

    let error = h.service.run_update(&claude()).await.unwrap_err();
    match error {
        ReadinessError::Failed(message) => {
            assert!(message.contains("did not resolve"), "{message}");
            assert!(message.contains("has no home folder"), "{message}");
        }
        other => panic!("unexpected error {other:?}"),
    }
    assert!(h.terminal.spawned.lock().unwrap().is_empty());
    assert!(!h.terminal.is_running(&update_terminal_id(&claude())));
}

#[tokio::test]
async fn run_update_without_an_update_command_is_refused() {
    let h = harness().await;
    h.acp.set(GEMINI, gemini_installed());
    h.snapshot(&gemini()).await;
    let error = h.service.run_update(&gemini()).await.unwrap_err();
    assert!(matches!(error, ReadinessError::Unsupported(_)));
    assert!(h.terminal.spawned.lock().unwrap().is_empty());
}

#[test]
fn update_commands_split_into_program_and_arguments() {
    let used = UsedCopy {
        program: PathBuf::from("/opt/fake/bin/claude"),
        version: None,
        source: mine("/opt/fake/bin/claude"),
        extra_env: Vec::new(),
    };
    let (program, args) = split_command("claude update", "claude", Some(&used)).unwrap();
    if !cfg!(windows) {
        assert_eq!(program, "/opt/fake/bin/claude");
    }
    assert_eq!(args, vec!["update".to_owned()]);

    let (program, args) =
        split_command("npm install -g @openai/codex@latest", "codex", Some(&used)).unwrap();
    assert_eq!(program, "npm");
    assert_eq!(args, vec!["install", "-g", "@openai/codex@latest"]);

    // Codeg's copy is updated by Codeg: the command runs as written.
    let managed = UsedCopy {
        source: codegs(),
        ..used
    };
    let (program, _) = split_command("claude update", "claude", Some(&managed)).unwrap();
    assert_eq!(program, "claude");
    assert_eq!(split_command("   ", "claude", None), None);
}

#[cfg(unix)]
#[test]
fn the_terminal_line_carries_no_env_values() {
    use super::update_run::{command_line, terminal_env};

    let run = UpdateRun {
        terminal_id: "agent-update-claude_code".to_owned(),
        program: "/opt/fake dir/claude".to_owned(),
        args: vec!["update".to_owned()],
        env_set: BTreeMap::from([("ANTHROPIC_AUTH_TOKEN".to_owned(), "sk-secret".to_owned())]),
        env_remove: vec!["ANTHROPIC_API_KEY".to_owned()],
        working_dir: PathBuf::from("/opt/fake"),
    };
    let line = command_line(&run);
    assert_eq!(line, "env -u ANTHROPIC_API_KEY '/opt/fake dir/claude' update");
    assert!(!line.contains("sk-secret"));
    let env = terminal_env(&run);
    assert_eq!(env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str), Some("sk-secret"));
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));

    let quoted = UpdateRun {
        program: "/opt/it's/claude".to_owned(),
        env_remove: Vec::new(),
        ..run
    };
    assert_eq!(command_line(&quoted), r"'/opt/it'\''s/claude' update");
}

// ---------------------------------------------------------------------------
// Bounded evaluations
// ---------------------------------------------------------------------------

#[tokio::test]
async fn evaluations_are_bounded_across_every_entry_path() {
    use super::{MAX_ASKED_EVALUATIONS, MAX_CONCURRENT_EVALUATIONS};
    const LIMIT: usize = MAX_CONCURRENT_EVALUATIONS + MAX_ASKED_EVALUATIONS;

    let kinds = vec![
        AgentType::Gemini,
        AgentType::OpenClaw,
        AgentType::Qoder,
        AgentType::Cline,
        AgentType::Hermes,
        AgentType::CodeBuddy,
        AgentType::KimiCode,
        AgentType::Grok,
        AgentType::Cursor,
        AgentType::DeepSeek,
    ];
    let h = harness_with(kinds.clone()).await;
    let probe = Arc::new(GatedProbe::default());
    probe.gate.close();
    for kind in &kinds {
        h.acp.set(*kind, gemini_installed());
        h.probes.register(*kind, probe.clone());
    }

    // Every way in at once: the first pass, a list, a refresh of all, a
    // refresh of one, and the check after an install.
    h.service.start(None);
    h.service.list().await.unwrap();
    let all = {
        let service = h.service.clone();
        tokio::spawn(async move { service.refresh(None).await })
    };
    let one = {
        let service = h.service.clone();
        tokio::spawn(async move { service.refresh(Some(&gemini())).await })
    };
    let cline = AgentInstanceId::default_for(AgentType::Cline);
    h.service
        .apply_fix(&cline, ReadinessFix::Install)
        .await
        .unwrap();

    let gated = probe.clone();
    wait_until("the limit reached", || {
        gated.in_flight.load(Ordering::SeqCst) == LIMIT
    })
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(probe.max_in_flight.load(Ordering::SeqCst), LIMIT);

    probe.gate.open();
    // The user's refreshes finish: queued in turn, never starved.
    tokio::time::timeout(Duration::from_secs(5), one)
        .await
        .expect("the refresh of one finished")
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), all)
        .await
        .expect("the refresh of all finished")
        .unwrap()
        .unwrap();
    let acp = h.acp.clone();
    wait_until("the install's check", || acp.installs.load(Ordering::SeqCst) == 1).await;
    let gated = probe.clone();
    wait_until("every probe done", || gated.in_flight.load(Ordering::SeqCst) == 0).await;
    // First pass and the refresh of all probe every instance.
    assert!(probe.calls.load(Ordering::SeqCst) >= 2 * kinds.len());
    assert!(probe.max_in_flight.load(Ordering::SeqCst) <= LIMIT);
}

/// At startup every agent is being checked, four at a time: one the user
/// looks at again doesn't queue behind them.
#[tokio::test]
async fn an_asked_check_does_not_wait_for_the_first_pass() {
    use super::MAX_CONCURRENT_EVALUATIONS;

    let slow = [
        AgentType::Gemini,
        AgentType::OpenClaw,
        AgentType::KimiCode,
        AgentType::Cline,
        AgentType::Hermes,
    ];
    let mut kinds = slow.to_vec();
    kinds.push(CLAUDE);
    let h = harness_with(kinds).await;
    h.natives.set(Cli::Claude, claude_installed());
    let probe = Arc::new(GatedProbe::default());
    probe.gate.close();
    for kind in slow {
        h.acp.set(kind, gemini_installed());
        h.probes.register(kind, probe.clone());
    }
    h.service.start(None);
    let gated = probe.clone();
    wait_until("the first pass busy", || {
        gated.in_flight.load(Ordering::SeqCst) == MAX_CONCURRENT_EVALUATIONS
    })
    .await;

    let snapshot = tokio::time::timeout(Duration::from_secs(5), h.snapshot(&claude()))
        .await
        .expect("checked before the first pass is through");
    assert_eq!(snapshot.launch, LaunchState::Ready);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    probe.gate.open();
}

/// Signed in between two checks that overlap: the older one still answers
/// "signed out", whichever is through first.
#[tokio::test]
async fn an_older_check_never_overwrites_a_newer_one() {
    for older_first in [true, false] {
        let mut h = harness().await;
        h.natives.set(Cli::Claude, claude_installed());
        let probe = Arc::new(ScriptedProbe::answering([
            AuthState::SignedOut,
            AuthState::SignedIn,
        ]));
        h.probes.register(CLAUDE, probe.clone());
        let mut checks = Vec::new();
        for started in 1..=2 {
            let service = h.service.clone();
            checks.push(tokio::spawn(async move {
                service.refresh(Some(&claude())).await.unwrap().remove(0)
            }));
            let probe = probe.clone();
            wait_until("the probe", || {
                probe.started.load(Ordering::SeqCst) == started
            })
            .await;
        }
        h.published();

        let newer = checks.pop().unwrap();
        let older = checks.pop().unwrap();
        if older_first {
            probe.answers[0].0.open();
            assert_eq!(older.await.unwrap().launch, LaunchState::Checking);
            probe.answers[1].0.open();
            assert_eq!(newer.await.unwrap().launch, LaunchState::Ready);
        } else {
            probe.answers[1].0.open();
            assert_eq!(newer.await.unwrap().launch, LaunchState::Ready);
            probe.answers[0].0.open();
            assert_eq!(older.await.unwrap().launch, LaunchState::Ready);
        }
        // No page ever read "needs sign-in" in between.
        assert!(h.published().iter().all(|s| blocked_on(s).is_none()));
        assert_eq!(
            h.service.snapshot(&claude()).unwrap().auth,
            AuthState::SignedIn
        );
    }
}

// ---------------------------------------------------------------------------
// Onboarding
// ---------------------------------------------------------------------------

#[tokio::test]
async fn onboarding_settles_once_after_the_first_complete_pass() {
    let mut h = harness().await;
    h.natives.set(Cli::Claude, claude_installed());
    h.acp.detect_gate.close();
    *h.settler.plan.lock().unwrap() = Some(AgentPlan {
        enable: vec![CLAUDE],
        disable: Vec::new(),
    });

    h.service.start(None);
    let service = h.service.clone();
    wait_until("Claude checked", || {
        service
            .snapshot(&claude())
            .is_some_and(|s| s.launch == LaunchState::Ready)
    })
    .await;
    // Gemini is still being checked: no settling yet.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(h.settler.calls(), 0);

    h.acp.detect_gate.open();
    let settler = h.settler.clone();
    wait_until("settled", || settler.calls() == 1).await;
    let facts = h.settler.facts.lock().unwrap()[0].clone();
    assert_eq!(
        facts,
        vec![
            AgentFact {
                kind: CLAUDE,
                installed: true,
                auth: AuthState::SignedIn,
            },
            AgentFact {
                kind: GEMINI,
                installed: false,
                auth: AuthState::Unknown,
            },
        ]
    );
    assert!(h
        .channels()
        .iter()
        .any(|channel| channel == "app://acp-agents-updated"));

    // Later passes don't settle again.
    h.service.refresh(None).await.unwrap();
    h.service.list().await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(h.settler.calls(), 1);
}

#[tokio::test]
async fn no_plan_emits_no_agent_list_refresh() {
    let mut h = harness().await;
    h.service.refresh(None).await.unwrap();
    assert_eq!(h.settler.calls(), 1);
    assert!(!h
        .channels()
        .iter()
        .any(|channel| channel == "app://acp-agents-updated"));
}

#[tokio::test]
async fn the_readiness_source_lists_every_snapshot() {
    use crate::commands::onboarding::ReadinessSource;
    let h = harness().await;
    let snapshots = h.service.snapshots().await;
    assert_eq!(snapshots.len(), 2);
}

#[tokio::test]
async fn the_inert_service_finds_nothing_and_spawns_nothing() {
    let db = fresh_in_memory_db().await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = super::load_compat_manifest(dir.path());
    let service = ReadinessService::inert(&db, dir.path(), &manifest);
    let id = AgentInstanceId::default_for(AgentType::Gemini);
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[AgentDefaultInput {
            agent_type: AgentType::Gemini,
            registry_id: crate::acp::registry::registry_id_for(AgentType::Gemini).to_string(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    let snapshot = service.refresh(Some(&id)).await.unwrap().remove(0);
    assert!(matches!(
        blocked_on(&snapshot),
        Some(BlockReason::NotInstalled) | Some(BlockReason::Disabled)
    ));
    assert!(service.run_update(&id).await.is_err());
}
