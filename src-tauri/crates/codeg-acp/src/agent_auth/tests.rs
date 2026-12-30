//! The sign-in service over fakes: no database, no PTY, no agent home.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, CredentialBinding, ResolvedLaunch, SignInFailure, SignInFlow,
    SignInInteraction, SignInPhase,
};
use codeg_protocol::models::agent::AgentType;
use tokio::sync::Notify;

use super::hooks::{CredentialsChanged, ReadinessRefresh, SignedIn};
use super::origin::{is_loopback, ClientOrigin};
use super::service::{FlowListener, LaunchResolver, SignInError, SignInParts, SignInService};
use super::terminal::{shell_launch, terminal_id, SignInCommand, TerminalExit, TerminalSpawner};
use crate::agents::catalog;
use crate::driver::process::LaunchSpec;
use crate::driver::{AccountLogin, AuthReport, DriverError, LoginAttempt, LoginStart};

// ─── Fakes ───────────────────────────────────────────────────────────────

fn id(raw: &str) -> AgentInstanceId {
    raw.parse().expect("a valid instance id")
}

/// A launch as the resolver gives it: the instance's executable, its own
/// arguments, a home variable set and a credential variable removed.
fn launch(instance: &str, binding: &str) -> ResolvedLaunch {
    ResolvedLaunch {
        instance: id(instance),
        program: PathBuf::from("/fixture/bin/agent"),
        args: Vec::new(),
        env_set: BTreeMap::from([(
            "FIXTURE_HOME".to_owned(),
            "/fixture/homes/one".to_owned(),
        )]),
        env_remove: vec!["FIXTURE_API_KEY".to_owned()],
        home: BTreeMap::from([(
            "FIXTURE_HOME".to_owned(),
            PathBuf::from("/fixture/homes/one"),
        )]),
        credential_binding: CredentialBinding::new(binding),
        provider_binding: None,
    }
}

#[derive(Default)]
struct FakeResolver {
    launches: Mutex<HashMap<AgentInstanceId, ResolvedLaunch>>,
}

impl FakeResolver {
    fn with(self, launch: ResolvedLaunch) -> Self {
        self.launches
            .lock()
            .unwrap()
            .insert(launch.instance.clone(), launch);
        self
    }
}

#[async_trait]
impl LaunchResolver for FakeResolver {
    async fn resolve(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String> {
        self.launches
            .lock()
            .unwrap()
            .get(instance)
            .cloned()
            .ok_or_else(|| format!("the account {instance} was deleted"))
    }
}

#[derive(Default)]
struct FakeTerminal {
    spawned: Mutex<Vec<SignInCommand>>,
    closed: Mutex<Vec<String>>,
    exit: Mutex<Option<TerminalExit>>,
    exited: Notify,
}

impl FakeTerminal {
    fn exit_with(&self, exit: TerminalExit) {
        *self.exit.lock().unwrap() = Some(exit);
        self.exited.notify_waiters();
    }

    fn spawned(&self) -> Vec<SignInCommand> {
        self.spawned.lock().unwrap().clone()
    }
}

#[async_trait]
impl TerminalSpawner for FakeTerminal {
    fn spawn(&self, command: &SignInCommand) -> Result<(), String> {
        self.spawned.lock().unwrap().push(command.clone());
        Ok(())
    }

    async fn wait_exit(&self, _terminal_id: &str) -> TerminalExit {
        loop {
            let notified = self.exited.notified();
            if let Some(exit) = *self.exit.lock().unwrap() {
                return exit;
            }
            notified.await;
        }
    }

    fn close(&self, terminal_id: &str) {
        self.closed.lock().unwrap().push(terminal_id.to_owned());
    }
}

#[derive(Default)]
struct Recorder {
    flows: Mutex<Vec<SignInFlow>>,
}

impl Recorder {
    fn phases(&self, instance: &AgentInstanceId) -> Vec<SignInPhase> {
        self.flows
            .lock()
            .unwrap()
            .iter()
            .filter(|flow| &flow.instance == instance)
            .map(|flow| flow.phase)
            .collect()
    }

    fn all(&self) -> Vec<SignInFlow> {
        self.flows.lock().unwrap().clone()
    }
}

impl FlowListener for Recorder {
    fn flow_changed(&self, flow: &SignInFlow) {
        self.flows.lock().unwrap().push(flow.clone());
    }
}

struct FakeReadiness {
    state: Mutex<AuthState>,
    calls: Mutex<Vec<AgentInstanceId>>,
}

impl Default for FakeReadiness {
    fn default() -> Self {
        Self {
            state: Mutex::new(AuthState::SignedIn),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl FakeReadiness {
    fn calls(&self) -> Vec<AgentInstanceId> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl ReadinessRefresh for FakeReadiness {
    async fn refresh(&self, instance: &AgentInstanceId) -> AuthState {
        self.calls.lock().unwrap().push(instance.clone());
        *self.state.lock().unwrap()
    }
}

/// The sources: who got a login.
#[derive(Default)]
struct FakeSources {
    signed_in: Mutex<Vec<AgentInstanceId>>,
    broken: AtomicBool,
}

impl FakeSources {
    fn signed_in(&self) -> Vec<AgentInstanceId> {
        self.signed_in.lock().unwrap().clone()
    }
}

#[async_trait]
impl SignedIn for FakeSources {
    async fn signed_in(&self, instance: &AgentInstanceId) -> Result<(), String> {
        self.signed_in.lock().unwrap().push(instance.clone());
        if self.broken.load(Ordering::SeqCst) {
            return Err("the database is locked".to_owned());
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeCredentials {
    changed: Mutex<Vec<CredentialBinding>>,
}

impl FakeCredentials {
    fn changed(&self) -> Vec<CredentialBinding> {
        self.changed.lock().unwrap().clone()
    }
}

impl CredentialsChanged for FakeCredentials {
    fn on_credentials_changed(&self, binding: &CredentialBinding) {
        self.changed.lock().unwrap().push(binding.clone());
    }
}

/// An attempt the test finishes by hand.
#[derive(Default)]
struct FakeAttempt {
    codes: Mutex<Vec<String>>,
    reject_codes: AtomicBool,
    stored: AtomicBool,
    cancelled: AtomicBool,
    outcome: Mutex<Option<Result<AuthState, ()>>>,
    done: Notify,
}

impl FakeAttempt {
    fn finish(&self, outcome: Result<AuthState, ()>) {
        *self.outcome.lock().unwrap() = Some(outcome);
        self.done.notify_waiters();
    }
}

#[async_trait]
impl LoginAttempt for FakeAttempt {
    async fn submit_code(&self, code: &str) -> Result<(), DriverError> {
        self.codes.lock().unwrap().push(code.to_owned());
        if self.reject_codes.load(Ordering::SeqCst) {
            return Err(DriverError::Unsupported { op: "fixture_code" });
        }
        Ok(())
    }

    async fn wait(&self) -> Result<AuthReport, DriverError> {
        loop {
            let notified = self.done.notified();
            if let Some(outcome) = *self.outcome.lock().unwrap() {
                return outcome
                    .map(|state| AuthReport {
                        state,
                        ..AuthReport::default()
                    })
                    .map_err(|()| DriverError::Closed);
            }
            notified.await;
        }
    }

    async fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.finish(Err(()));
    }

    fn stored(&self) -> bool {
        self.stored.load(Ordering::SeqCst)
    }
}

/// A kind's in-app sign-in: each `begin` hands out a fresh attempt.
struct FakeLogin {
    interaction: SignInInteraction,
    /// What a remote client is given, when that is something else.
    remote: Option<SignInInteraction>,
    unsupported: bool,
    begins: Mutex<Vec<(AgentInstanceId, bool)>>,
    attempts: Mutex<Vec<Arc<FakeAttempt>>>,
}

impl FakeLogin {
    fn offering(interaction: SignInInteraction) -> Arc<Self> {
        Arc::new(Self {
            interaction,
            remote: None,
            unsupported: false,
            begins: Mutex::new(Vec::new()),
            attempts: Mutex::new(Vec::new()),
        })
    }

    /// Codex's: the browser here, a code anywhere else.
    fn codex() -> Arc<Self> {
        Arc::new(Self {
            interaction: SignInInteraction::Browser {
                url: "http://localhost:1455/auth".to_owned(),
            },
            remote: Some(device_code()),
            unsupported: false,
            begins: Mutex::new(Vec::new()),
            attempts: Mutex::new(Vec::new()),
        })
    }

    fn unsupported() -> Arc<Self> {
        Arc::new(Self {
            interaction: SignInInteraction::Unknown,
            remote: None,
            unsupported: true,
            begins: Mutex::new(Vec::new()),
            attempts: Mutex::new(Vec::new()),
        })
    }

    fn begins(&self) -> Vec<(AgentInstanceId, bool)> {
        self.begins.lock().unwrap().clone()
    }

    fn attempt(&self, index: usize) -> Arc<FakeAttempt> {
        self.attempts.lock().unwrap()[index].clone()
    }
}

#[async_trait]
impl AccountLogin for FakeLogin {
    async fn begin(
        &self,
        launch: &ResolvedLaunch,
        remote: bool,
    ) -> Result<LoginStart, DriverError> {
        self.begins
            .lock()
            .unwrap()
            .push((launch.instance.clone(), remote));
        if self.unsupported {
            return Err(DriverError::Unsupported { op: "sign_in" });
        }
        let attempt = Arc::new(FakeAttempt::default());
        self.attempts.lock().unwrap().push(attempt.clone());
        let interaction = match &self.remote {
            Some(interaction) if remote => interaction,
            _ => &self.interaction,
        };
        Ok(LoginStart {
            interaction: interaction.clone(),
            attempt,
        })
    }
}

struct Harness {
    service: SignInService,
    terminal: Arc<FakeTerminal>,
    recorder: Arc<Recorder>,
    sources: Arc<FakeSources>,
    readiness: Arc<FakeReadiness>,
    credentials: Arc<FakeCredentials>,
}

fn harness(resolver: FakeResolver) -> Harness {
    let terminal = Arc::new(FakeTerminal::default());
    let recorder = Arc::new(Recorder::default());
    let sources = Arc::new(FakeSources::default());
    let readiness = Arc::new(FakeReadiness::default());
    let credentials = Arc::new(FakeCredentials::default());
    let service = SignInService::with_parts(SignInParts {
        resolver: Arc::new(resolver),
        terminal: terminal.clone(),
        listener: recorder.clone(),
        sources: sources.clone(),
        readiness: readiness.clone(),
        credentials: credentials.clone(),
        terminal_cwd: PathBuf::from("/fixture/data"),
    });
    Harness {
        service,
        terminal,
        recorder,
        sources,
        readiness,
        credentials,
    }
}

const LOCAL: ClientOrigin = ClientOrigin::Desktop;
const REMOTE: ClientOrigin = ClientOrigin::Relay;

/// Wait until `cond` holds (the flow runs on its own task).
async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(5), async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "timed out waiting for {what}");
}

async fn until_phase(h: &Harness, instance: &AgentInstanceId, phase: SignInPhase) {
    until(&format!("{instance} {phase:?}"), || {
        h.service.flow(instance).map(|flow| flow.phase) == Some(phase)
    })
    .await;
}

/// Let spawned tasks run a while (to show something does *not* happen).
async fn settle() {
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn paste_code() -> SignInInteraction {
    SignInInteraction::PasteCode {
        url: "https://example.invalid/oauth".to_owned(),
    }
}

fn device_code() -> SignInInteraction {
    SignInInteraction::DeviceCode {
        url: "https://example.invalid/device".to_owned(),
        user_code: "ABCD-1234".to_owned(),
    }
}

/// "Use a terminal instead", as a page sends it.
fn use_terminal() -> Option<SignInInteraction> {
    Some(SignInInteraction::Terminal {
        command: "ignored: the backend builds the command".to_owned(),
    })
}

/// "Use a code instead", as a page sends it.
fn use_code() -> Option<SignInInteraction> {
    Some(SignInInteraction::DeviceCode {
        url: String::new(),
        user_code: String::new(),
    })
}

// ─── Local vs remote ─────────────────────────────────────────────────────

#[test]
fn origin_table() {
    let direct = |peer: IpAddr| ClientOrigin::Direct {
        peer: Some(peer),
        forwarded: false,
    };
    let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
    let mapped_loopback = IpAddr::V6(Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped());
    let mapped_lan = IpAddr::V6(Ipv4Addr::new(192, 168, 1, 20).to_ipv6_mapped());
    let rows: &[(&str, ClientOrigin, bool)] = &[
        ("desktop webview", ClientOrigin::Desktop, true),
        ("direct 127.0.0.1", direct(v4(127, 0, 0, 1)), true),
        ("direct 127.1.2.3", direct(v4(127, 1, 2, 3)), true),
        ("direct ::1", direct(IpAddr::V6(Ipv6Addr::LOCALHOST)), true),
        ("direct ::ffff:127.0.0.1", direct(mapped_loopback), true),
        ("direct LAN peer", direct(v4(192, 168, 1, 20)), false),
        ("direct ::ffff:192.168.1.20", direct(mapped_lan), false),
        (
            "direct IPv6 link-local",
            direct(IpAddr::V6("fe80::1".parse().unwrap())),
            false,
        ),
        ("direct public peer", direct(v4(203, 0, 113, 7)), false),
        (
            "direct, unknown peer",
            ClientOrigin::Direct {
                peer: None,
                forwarded: false,
            },
            false,
        ),
        (
            "loopback peer, forwarded by a proxy",
            ClientOrigin::Direct {
                peer: Some(v4(127, 0, 0, 1)),
                forwarded: true,
            },
            false,
        ),
        ("relay tunnel", ClientOrigin::Relay, false),
    ];
    for (what, origin, local) in rows {
        assert_eq!(origin.is_local(), *local, "{what}");
    }
    assert!(is_loopback(mapped_loopback));
    assert!(!is_loopback(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
}

// ─── In-app flows ────────────────────────────────────────────────────────

#[tokio::test]
async fn paste_code_flow_succeeds_and_runs_the_hooks_once() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    let started = h
        .service
        .start(instance.clone(), None, LOCAL)
        .await
        .unwrap();
    assert_eq!(started.phase, SignInPhase::Starting);
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert_eq!(login.begins(), vec![(instance.clone(), false)]);
    assert_eq!(h.service.flow(&instance).unwrap().interaction, Some(paste_code()));

    let flow = h.service.submit_code(&instance, "fixture-code").await.unwrap();
    assert_eq!(flow.phase, SignInPhase::Verifying);
    let attempt = login.attempt(0);
    assert_eq!(*attempt.codes.lock().unwrap(), vec!["fixture-code".to_owned()]);

    attempt.finish(Ok(AuthState::SignedIn));
    until_phase(&h, &instance, SignInPhase::Succeeded).await;
    until("the readiness refresh", || !h.readiness.calls().is_empty()).await;
    until("the credentials hook", || !h.credentials.changed().is_empty()).await;
    settle().await;

    assert_eq!(
        h.recorder.phases(&instance),
        vec![
            SignInPhase::Starting,
            SignInPhase::Waiting,
            SignInPhase::Verifying,
            SignInPhase::Succeeded,
        ]
    );
    assert_eq!(h.sources.signed_in(), vec![instance.clone()]);
    assert_eq!(h.readiness.calls(), vec![instance.clone()]);
    assert_eq!(h.credentials.changed(), vec![CredentialBinding::new("claude:work")]);
    assert!(h.terminal.spawned().is_empty(), "no terminal for an in-app login");
    // The code never reaches the published flows.
    let published = serde_json::to_string(&h.recorder.all()).unwrap();
    assert!(!published.contains("fixture-code"));
}

#[tokio::test]
async fn a_refused_code_waits_for_another() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    login.attempt(0).reject_codes.store(true, Ordering::SeqCst);

    let refused = h.service.submit_code(&instance, "wrong").await;
    assert!(matches!(refused, Err(SignInError::Code(_))));
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.phase, SignInPhase::Waiting);
    assert!(flow.error.is_some());

    // The CLI asks again: the next code goes through.
    login.attempt(0).reject_codes.store(false, Ordering::SeqCst);
    let retried = h.service.submit_code(&instance, "right").await.unwrap();
    assert_eq!(retried.phase, SignInPhase::Verifying);
    assert_eq!(retried.error, None);
    assert_eq!(
        *login.attempt(0).codes.lock().unwrap(),
        vec!["wrong".to_owned(), "right".to_owned()]
    );
    login.attempt(0).finish(Ok(AuthState::SignedIn));
    until_phase(&h, &instance, SignInPhase::Succeeded).await;
}

#[tokio::test]
async fn two_concurrent_codes_reach_the_attempt_once() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;

    let (first, second) = tokio::join!(
        h.service.submit_code(&instance, "code-one"),
        h.service.submit_code(&instance, "code-two"),
    );
    let results = [first, second];
    let accepted = results.iter().filter(|result| result.is_ok()).count();
    let in_flight = results
        .iter()
        .filter(|result| matches!(result, Err(SignInError::CodeInFlight(_))))
        .count();
    assert_eq!((accepted, in_flight), (1, 1));
    assert_eq!(login.attempt(0).codes.lock().unwrap().len(), 1);
    assert_eq!(h.service.flow(&instance).unwrap().phase, SignInPhase::Verifying);
    // Still being checked: a third one is refused too.
    assert!(matches!(
        h.service.submit_code(&instance, "code-three").await,
        Err(SignInError::CodeInFlight(_))
    ));
}

#[tokio::test]
async fn a_failed_login_fails_the_flow_without_restarting_anything() {
    let instance = id("codex@work");
    let h = harness(FakeResolver::default().with(launch("codex@work", "codex:work")));
    let login = FakeLogin::offering(SignInInteraction::DeviceCode {
        url: "https://example.invalid/device".to_owned(),
        user_code: "ABCD-1234".to_owned(),
    });
    h.service.register(AgentType::Codex, login.clone());

    h.service.start(instance.clone(), None, REMOTE).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert_eq!(login.begins(), vec![(instance.clone(), true)]);

    login.attempt(0).finish(Err(()));
    until_phase(&h, &instance, SignInPhase::Failed).await;
    until("the readiness refresh", || !h.readiness.calls().is_empty()).await;
    settle().await;
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.error.as_deref(), Some("the session is closed"));
    assert_eq!(h.readiness.calls(), vec![instance]);
    assert!(h.sources.signed_in().is_empty());
    assert!(h.credentials.changed().is_empty());
}

/// Signed in, but the source couldn't be put in the list: that is no success.
#[tokio::test]
async fn a_source_that_could_not_be_settled_fails_the_flow() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    h.sources.broken.store(true, Ordering::SeqCst);
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    login.attempt(0).finish(Ok(AuthState::SignedIn));
    until_phase(&h, &instance, SignInPhase::Failed).await;
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.error.as_deref(), Some("the database is locked"));
    // The login is there all the same.
    until("the credentials hook", || !h.credentials.changed().is_empty()).await;
}

#[tokio::test]
async fn still_signed_out_after_the_login_is_a_failure() {
    let instance = id("codex@work");
    let h = harness(FakeResolver::default().with(launch("codex@work", "codex:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::Codex, login.clone());

    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    login.attempt(0).finish(Ok(AuthState::SignedOut));
    until_phase(&h, &instance, SignInPhase::Failed).await;
    settle().await;
    assert!(h.credentials.changed().is_empty());
}

#[tokio::test]
async fn cancel_cancels_the_attempt() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    h.service.cancel(&instance);
    until_phase(&h, &instance, SignInPhase::Cancelled).await;
    until("the readiness refresh", || !h.readiness.calls().is_empty()).await;
    settle().await;

    assert!(login.attempt(0).cancelled.load(Ordering::SeqCst));
    assert_eq!(h.readiness.calls(), vec![instance.clone()]);
    assert!(h.credentials.changed().is_empty());
    // A finished flow takes no code.
    assert!(matches!(
        h.service.submit_code(&instance, "late").await,
        Err(SignInError::NotRunning(_))
    ));
}

/// Whoever removes the account's folder waits for the sign-in to be out of
/// it, the look at it afterwards included.
#[tokio::test]
async fn cancel_and_wait_returns_once_nothing_runs() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    // None was ever started.
    h.service.cancel_and_wait(&instance).await;

    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert!(h.service.under_way(&instance));
    h.service.cancel_and_wait(&instance).await;
    assert!(!h.service.under_way(&instance));
    assert!(login.attempt(0).cancelled.load(Ordering::SeqCst));
    assert_eq!(h.readiness.calls(), vec![instance.clone()]);
    // It ended already.
    h.service.cancel_and_wait(&instance).await;
    assert!(h.sources.signed_in().is_empty());
}

/// A sign-in of the same account that is going on ends first, and what runs
/// on the credential hears of it.
#[tokio::test]
async fn signing_out_ends_the_sign_in_and_removes_the_login() {
    let home = tempfile::tempdir().unwrap();
    let login_file = home.path().join("auth.json");
    std::fs::write(&login_file, "login").unwrap();
    let mut account = pi_launch();
    account.home = BTreeMap::from([(
        "PI_CODING_AGENT_DIR".to_owned(),
        home.path().to_path_buf(),
    )]);
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(account.clone()));
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;

    h.service.sign_out(&account).await.expect("signed out");
    assert_eq!(
        h.service.flow(&instance).unwrap().phase,
        SignInPhase::Cancelled
    );
    assert!(!login_file.exists());
    assert_eq!(h.credentials.changed(), vec![CredentialBinding::new("pi:work")]);
}

#[tokio::test]
async fn a_second_start_returns_the_running_flow() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    let again = h.service.start(instance.clone(), None, REMOTE).await.unwrap();
    assert_eq!(again.phase, SignInPhase::Waiting);
    assert_eq!(again.interaction, Some(paste_code()));
    settle().await;
    assert_eq!(login.begins().len(), 1, "no second login");

    // Once it ended, a start is a new flow.
    login.attempt(0).finish(Ok(AuthState::SignedIn));
    until_phase(&h, &instance, SignInPhase::Succeeded).await;
    let fresh = h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    assert_eq!(fresh.phase, SignInPhase::Starting);
    until("the second login", || login.begins().len() == 2).await;
}

#[tokio::test]
async fn sign_ins_on_one_credential_run_one_after_another() {
    let first = id("claude_code@a");
    let second = id("claude_code@b");
    let h = harness(
        FakeResolver::default()
            .with(launch("claude_code@a", "claude:shared"))
            .with(launch("claude_code@b", "claude:shared")),
    );
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    h.service.start(first.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &first, SignInPhase::Waiting).await;
    let waiting = h.service.start(second.clone(), None, LOCAL).await.unwrap();
    assert_eq!(waiting.instance, second);
    assert_eq!(waiting.phase, SignInPhase::Starting);
    settle().await;
    assert_eq!(login.begins().len(), 1, "the second waits for the credential");
    assert_eq!(h.service.flow(&second).unwrap().phase, SignInPhase::Starting);

    login.attempt(0).finish(Ok(AuthState::SignedIn));
    until_phase(&h, &first, SignInPhase::Succeeded).await;
    until_phase(&h, &second, SignInPhase::Waiting).await;
    assert_eq!(login.begins()[1].0, second);
}

#[tokio::test]
async fn different_credentials_sign_in_side_by_side() {
    let first = id("claude_code@a");
    let second = id("claude_code@b");
    let h = harness(
        FakeResolver::default()
            .with(launch("claude_code@a", "claude:a"))
            .with(launch("claude_code@b", "claude:b")),
    );
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());

    h.service.start(first.clone(), None, LOCAL).await.unwrap();
    h.service.start(second.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &first, SignInPhase::Waiting).await;
    until_phase(&h, &second, SignInPhase::Waiting).await;
    assert_eq!(login.begins().len(), 2);
}

/// Codex as [`SignInService::new`] sets it up, with two accounts.
fn two_codex_accounts() -> (Harness, Arc<FakeLogin>, [AgentInstanceId; 2]) {
    let h = harness(
        FakeResolver::default()
            .with(launch("codex@a", "codex:a"))
            .with(launch("codex@b", "codex:b")),
    );
    let login = FakeLogin::codex();
    h.service.register(AgentType::Codex, login.clone());
    h.service.exclusive(AgentType::Codex);
    (h, login, [id("codex@a"), id("codex@b")])
}

/// The first one's window was closed: nobody cancels it, and Codex itself
/// gives it up only many minutes later.
#[tokio::test]
async fn an_exclusive_kind_leaves_the_sign_in_before_for_the_next() {
    let (h, login, [first, second]) = two_codex_accounts();
    h.service.start(first.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &first, SignInPhase::Waiting).await;

    h.service.start(second.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &second, SignInPhase::Waiting).await;
    assert!(login.attempt(0).cancelled.load(Ordering::SeqCst));
    // It had let go of port 1455 before the next one listened there.
    let told = h.recorder.all();
    let when = |instance: &AgentInstanceId, phase: SignInPhase| {
        told.iter()
            .position(|flow| &flow.instance == instance && flow.phase == phase)
            .expect("told")
    };
    assert!(when(&first, SignInPhase::Cancelled) < when(&second, SignInPhase::Waiting));

    login.attempt(1).finish(Ok(AuthState::SignedIn));
    until_phase(&h, &second, SignInPhase::Succeeded).await;
}

/// A code needs no port here.
#[tokio::test]
async fn an_exclusive_kind_signs_in_with_codes_side_by_side() {
    let (h, login, [first, second]) = two_codex_accounts();
    h.service.start(first.clone(), None, REMOTE).await.unwrap();
    until_phase(&h, &first, SignInPhase::Waiting).await;
    h.service.start(second.clone(), None, REMOTE).await.unwrap();
    until_phase(&h, &second, SignInPhase::Waiting).await;
    assert_eq!(h.service.flow(&first).unwrap().phase, SignInPhase::Waiting);

    // Nor does one with the browser here end one with a code.
    h.service.cancel(&second);
    until_phase(&h, &second, SignInPhase::Cancelled).await;
    h.service.start(second.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &second, SignInPhase::Waiting).await;
    assert_eq!(login.begins()[2], (second, false));
    assert_eq!(h.service.flow(&first).unwrap().phase, SignInPhase::Waiting);
}

/// "Use a code instead" and "Use a terminal instead" come while a flow is
/// waiting: it ends and the other method takes its place.
#[tokio::test]
async fn asking_for_another_method_replaces_the_running_flow() {
    let instance = id("codex@work");
    let h = harness(FakeResolver::default().with(launch("codex@work", "codex:work")));
    let login = FakeLogin::codex();
    h.service.register(AgentType::Codex, login.clone());
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;

    let flow = h
        .service
        .start(instance.clone(), use_code(), LOCAL)
        .await
        .unwrap();
    assert_eq!(flow.phase, SignInPhase::Starting);
    until("the code", || {
        h.service.flow(&instance).unwrap().interaction == Some(device_code())
    })
    .await;
    assert!(login.attempt(0).cancelled.load(Ordering::SeqCst));
    assert_eq!(
        login.begins(),
        vec![(instance.clone(), false), (instance.clone(), true)]
    );
    // The page only ever saw one sign-in going on.
    assert!(!h.recorder.phases(&instance).contains(&SignInPhase::Cancelled));
    assert!(h.readiness.calls().is_empty());

    // Asked again, or for a terminal by an older page: it is that already.
    for preferred in [use_code(), use_terminal()] {
        let flow = h
            .service
            .start(instance.clone(), preferred, LOCAL)
            .await
            .unwrap();
        assert_eq!(flow.interaction, Some(device_code()));
    }
    settle().await;
    assert_eq!(login.begins().len(), 2);

    login.attempt(1).finish(Ok(AuthState::SignedIn));
    until_phase(&h, &instance, SignInPhase::Succeeded).await;
    until("the credentials hook", || !h.credentials.changed().is_empty()).await;
}

/// Replaced while Codex looks at the credential it has stored already: the
/// sessions on the old one hear of it all the same.
#[tokio::test]
async fn a_login_that_is_through_counts_though_it_is_replaced() {
    let instance = id("codex@work");
    let h = harness(FakeResolver::default().with(launch("codex@work", "codex:work")));
    let login = FakeLogin::codex();
    h.service.register(AgentType::Codex, login.clone());
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    login.attempt(0).stored.store(true, Ordering::SeqCst);

    h.service
        .start(instance.clone(), use_code(), LOCAL)
        .await
        .unwrap();
    until("the credentials hook", || !h.credentials.changed().is_empty()).await;
    until("the code", || {
        h.service.flow(&instance).unwrap().interaction == Some(device_code())
    })
    .await;
    assert_eq!(h.credentials.changed().len(), 1);
}

#[tokio::test]
async fn a_browser_offered_to_a_remote_client_is_refused() {
    let instance = id("codex@work");
    let h = harness(FakeResolver::default().with(launch("codex@work", "codex:work")));
    let login = FakeLogin::offering(SignInInteraction::Browser {
        url: "http://localhost:1455/auth".to_owned(),
    });
    h.service.register(AgentType::Codex, login.clone());

    h.service.start(instance.clone(), None, REMOTE).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Failed).await;
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.failure, Some(SignInFailure::NeedsLocalBrowser));
    assert!(login.attempt(0).cancelled.load(Ordering::SeqCst));
    assert!(h
        .recorder
        .all()
        .iter()
        .all(|flow| !matches!(flow.interaction, Some(SignInInteraction::Browser { .. }))));
}

#[tokio::test]
async fn an_unresolvable_instance_is_an_error_and_leaves_no_flow() {
    let h = harness(FakeResolver::default());
    let instance = id("claude_code@gone");
    let started = h.service.start(instance.clone(), None, LOCAL).await;
    assert!(matches!(started, Err(SignInError::Resolve(_))));
    assert!(h.service.flow(&instance).is_none());
    assert!(h.recorder.all().is_empty());
    assert!(matches!(
        h.service.submit_code(&instance, "x").await,
        Err(SignInError::NotRunning(_))
    ));
}

// ─── Terminal sign-in ────────────────────────────────────────────────────

/// A Pi account sharing another's sessions: its own `--session-dir`.
fn pi_launch() -> ResolvedLaunch {
    let mut launch = launch("pi@work", "pi:work");
    launch.program = PathBuf::from("/fixture/bin/pi");
    launch.args = vec!["--session-dir".to_owned(), "/fixture/sessions".to_owned()];
    launch.env_set = BTreeMap::from([
        (
            "PI_CODING_AGENT_DIR".to_owned(),
            "/fixture/homes/pi work".to_owned(),
        ),
        ("FIXTURE_SECRET".to_owned(), "secret-value".to_owned()),
    ]);
    launch.home = BTreeMap::from([(
        "PI_CODING_AGENT_DIR".to_owned(),
        PathBuf::from("/fixture/homes/pi work"),
    )]);
    launch
}

#[tokio::test]
async fn the_terminal_fallback_runs_the_catalog_login_under_the_launch() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));

    h.service.start(instance.clone(), None, REMOTE).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;

    let spawned = h.terminal.spawned();
    assert_eq!(spawned.len(), 1);
    let command = &spawned[0];
    assert_eq!(command.terminal_id, "agent-sign-in-pi:work");
    assert_eq!(command.terminal_id, terminal_id(&instance));
    assert_eq!(command.program, PathBuf::from("/fixture/bin/pi"));
    // The catalog's login and the remote flag; Pi's session args stay out.
    assert_eq!(command.args, ["auth", "login", "--no-browser"]);
    assert_eq!(command.env_set, pi_launch().env_set);
    assert_eq!(command.env_remove, vec!["FIXTURE_API_KEY".to_owned()]);
    assert_eq!(command.cwd, PathBuf::from("/fixture/data"));

    let Some(SignInInteraction::Terminal { command: shown }) =
        h.service.flow(&instance).unwrap().interaction
    else {
        panic!("a terminal interaction");
    };
    assert_eq!(
        shown,
        "PI_CODING_AGENT_DIR='/fixture/homes/pi work' /fixture/bin/pi auth login … \
         --no-browser"
    );
    assert!(!shown.contains("secret-value"));

    h.terminal.exit_with(TerminalExit::Exited(Some(0)));
    until_phase(&h, &instance, SignInPhase::Succeeded).await;
    until("the credentials hook", || !h.credentials.changed().is_empty()).await;
    settle().await;
    assert_eq!(
        h.recorder.phases(&instance),
        vec![
            SignInPhase::Starting,
            SignInPhase::Waiting,
            SignInPhase::Verifying,
            SignInPhase::Succeeded,
        ]
    );
    // Readiness re-probed once, while verifying.
    assert_eq!(h.readiness.calls(), vec![instance]);
    assert_eq!(h.credentials.changed(), vec![CredentialBinding::new("pi:work")]);
}

#[tokio::test]
async fn a_local_terminal_sign_in_has_no_remote_flag() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert_eq!(h.terminal.spawned()[0].args, ["auth", "login"]);
}

#[tokio::test]
async fn the_pi_terminal_fallback_carries_no_session_args() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    h.service.start(instance.clone(), None, REMOTE).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    let spawned = h.terminal.spawned();
    let command = &spawned[0];
    assert!(
        !command.args.iter().any(|arg| arg == "--session-dir"
            || arg == "/fixture/sessions"),
        "{:?}",
        command.args
    );
    // The agent dir travels in the env instead.
    assert_eq!(
        command.env_set["PI_CODING_AGENT_DIR"],
        "/fixture/homes/pi work"
    );
}

#[test]
fn the_display_never_shows_a_config_override_value() {
    let codex = catalog::record(AgentType::Codex).unwrap();
    let mut routed = launch("codex@work", "codex:work");
    routed.program = PathBuf::from("/fixture/bin/codex");
    routed.args = [
        "-c",
        "model_providers.work.base_url=\"https://user:pw@gw.example.invalid/v1?token=tk-secret\"",
        "-c",
        "cli_auth_credentials_store=\"file\"",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    let command =
        SignInCommand::for_launch(codex, &routed, true, PathBuf::from("/fixture/data")).unwrap();
    // The process still gets the values.
    assert_eq!(command.args[..2], ["login", "--device-auth"]);
    assert_eq!(command.args[2..], routed.args[..]);
    let shown = command.display();
    assert_eq!(
        shown,
        "FIXTURE_HOME=/fixture/homes/one /fixture/bin/codex login --device-auth \
         -c model_providers.work.base_url=… -c cli_auth_credentials_store=…"
    );
    for secret in ["user:pw", "tk-secret", "gw.example.invalid", "file"] {
        assert!(!shown.contains(secret), "{secret} in {shown}");
    }
}

#[test]
fn a_login_keeps_only_the_allowed_config_overrides() {
    let codex = catalog::record(AgentType::Codex).unwrap();
    let pi = catalog::record(AgentType::Pi).unwrap();
    let args: Vec<String> = [
        "-c",
        "cli_auth_credentials_store=\"file\"",
        "--session-dir",
        "/fixture/sessions",
        "-c",
        "model_providers.work.env_key=\"WORK_KEY\"",
        "-c",
        "not_a_codeg_key=1",
        "-c",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    assert_eq!(
        super::terminal::login_instance_args(codex, &args),
        [
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "-c",
            "model_providers.work.env_key=\"WORK_KEY\"",
        ]
    );
    assert!(super::terminal::login_instance_args(pi, &args).is_empty());
}

/// `codex login` signs the account out before anything else.
#[tokio::test]
async fn codex_never_signs_in_through_the_terminal() {
    let instance = id("codex@work");
    let codex = || harness(FakeResolver::default().with(launch("codex@work", "codex:work")));

    // With nothing in-app, or nothing it can do, it fails instead.
    for login in [None, Some(FakeLogin::unsupported())] {
        for preferred in [None, use_terminal()] {
            let h = codex();
            if let Some(login) = &login {
                h.service.register(AgentType::Codex, login.clone());
            }
            h.service
                .start(instance.clone(), preferred, LOCAL)
                .await
                .unwrap();
            until_phase(&h, &instance, SignInPhase::Failed).await;
            let flow = h.service.flow(&instance).unwrap();
            assert!(flow.error.is_some());
            assert_eq!(flow.failure, Some(SignInFailure::NoSignIn));
            assert!(h.terminal.spawned().is_empty());
        }
    }

    // An older page that asks for the terminal gets the code.
    let h = codex();
    let login = FakeLogin::codex();
    h.service.register(AgentType::Codex, login.clone());
    h.service
        .start(instance.clone(), use_terminal(), LOCAL)
        .await
        .unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert_eq!(
        h.service.flow(&instance).unwrap().interaction,
        Some(device_code())
    );
    assert_eq!(login.begins(), vec![(instance, true)]);
    assert!(h.terminal.spawned().is_empty());
}

#[tokio::test]
async fn a_failing_exit_or_a_signed_out_probe_fails_the_flow() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    h.terminal.exit_with(TerminalExit::Exited(Some(1)));
    until_phase(&h, &instance, SignInPhase::Failed).await;
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.failure, Some(SignInFailure::CommandFailed));
    assert!(flow.error.unwrap().contains("code 1"));
    settle().await;
    assert_eq!(h.readiness.calls().len(), 1);
    assert!(h.credentials.changed().is_empty());

    let h = harness(FakeResolver::default().with(pi_launch()));
    *h.readiness.state.lock().unwrap() = AuthState::SignedOut;
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    h.terminal.exit_with(TerminalExit::Exited(Some(0)));
    until_phase(&h, &instance, SignInPhase::Failed).await;
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.failure, Some(SignInFailure::StillSignedOut));
    settle().await;
    assert!(h.credentials.changed().is_empty());
}

/// The resolver gives the bare command name for a program nobody found: a
/// terminal would only say that there is no such command.
#[tokio::test]
async fn an_agent_that_is_not_installed_opens_no_terminal() {
    for raw in ["antigravity", "antigravity@work"] {
        let instance = id(raw);
        let mut missing = launch(raw, raw);
        missing.program = PathBuf::from("antigravity");
        let h = harness(FakeResolver::default().with(missing));
        h.service.start(instance.clone(), None, LOCAL).await.unwrap();
        until_phase(&h, &instance, SignInPhase::Failed).await;
        let flow = h.service.flow(&instance).unwrap();
        assert_eq!(flow.failure, Some(SignInFailure::NotInstalled), "{raw}");
        assert!(flow.interaction.is_none(), "{raw}");
        assert!(h.terminal.spawned().is_empty(), "{raw}");
        settle().await;
        assert!(h.sources.signed_in().is_empty(), "{raw}");
        assert!(h.credentials.changed().is_empty(), "{raw}");
    }

    // Nor does the kind's own sign-in begin.
    let instance = id("claude_code");
    let mut missing = launch("claude_code", "claude:own");
    missing.program = PathBuf::from("claude");
    let h = harness(FakeResolver::default().with(missing));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Failed).await;
    let flow = h.service.flow(&instance).unwrap();
    assert_eq!(flow.failure, Some(SignInFailure::NotInstalled));
    assert!(login.begins().is_empty());
}

#[tokio::test]
async fn an_unknown_auth_state_after_exit_zero_succeeds() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    *h.readiness.state.lock().unwrap() = AuthState::Unknown;
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    h.terminal.exit_with(TerminalExit::Exited(Some(0)));
    until_phase(&h, &instance, SignInPhase::Succeeded).await;
}

#[tokio::test]
async fn cancelling_a_terminal_sign_in_closes_the_terminal() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    // A terminal flow takes no code.
    assert!(matches!(
        h.service.submit_code(&instance, "x").await,
        Err(SignInError::NoCode(_))
    ));
    let closed_before = h.terminal.closed.lock().unwrap().len();
    h.service.cancel(&instance);
    until_phase(&h, &instance, SignInPhase::Cancelled).await;
    let closed = h.terminal.closed.lock().unwrap().clone();
    assert_eq!(closed.len(), closed_before + 1);
    assert_eq!(closed.last().unwrap(), "agent-sign-in-pi:work");
    until("the readiness refresh", || h.readiness.calls().len() == 1).await;
}

#[tokio::test]
async fn closing_the_terminal_cancels_the_flow() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    h.terminal.exit_with(TerminalExit::Gone);
    until_phase(&h, &instance, SignInPhase::Cancelled).await;
}

#[tokio::test]
async fn an_unsupported_login_falls_back_to_the_terminal() {
    let instance = id("pi@work");
    let h = harness(FakeResolver::default().with(pi_launch()));
    let login = FakeLogin::unsupported();
    h.service.register(AgentType::Pi, login.clone());
    h.service.start(instance.clone(), None, LOCAL).await.unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert_eq!(login.begins().len(), 1);
    assert_eq!(h.terminal.spawned()[0].args, ["auth", "login"]);
}

#[tokio::test]
async fn asking_for_the_terminal_skips_the_in_app_login() {
    let instance = id("claude_code@work");
    let h = harness(FakeResolver::default().with(launch("claude_code@work", "claude:work")));
    let login = FakeLogin::offering(paste_code());
    h.service.register(AgentType::ClaudeCode, login.clone());
    h.service
        .start(instance.clone(), use_terminal(), LOCAL)
        .await
        .unwrap();
    until_phase(&h, &instance, SignInPhase::Waiting).await;
    assert!(login.begins().is_empty());
    let spawned = h.terminal.spawned();
    let command = &spawned[0];
    assert_eq!(command.program, PathBuf::from("/fixture/bin/agent"));
    assert_eq!(command.args, ["auth", "login"]);
}

// ─── The command itself ──────────────────────────────────────────────────

fn command_with(args: &[&str], env_remove: &[&str]) -> SignInCommand {
    SignInCommand {
        terminal_id: "agent-sign-in-codex".to_owned(),
        program: PathBuf::from("/opt/my tools/codex"),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env_set: BTreeMap::from([("CODEX_HOME".to_owned(), "/fixture/codex".to_owned())]),
        env_remove: env_remove.iter().map(|name| (*name).to_owned()).collect(),
        cwd: PathBuf::from("/fixture/data"),
        shown_env: vec!["CODEX_HOME".to_owned()],
        shown_args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        asks_provider: None,
    }
}

/// `pi auth login` alone prints its usage and fails. The terminal asks for the
/// provider, and again when that login fails.
#[test]
fn a_login_that_takes_a_provider_asks_for_it() {
    let pi = catalog::record(AgentType::Pi).expect("pi's record");
    let cwd = PathBuf::from("/fixture/data");
    let command = SignInCommand::for_launch(pi, &pi_launch(), true, cwd).expect("pi signs in");
    assert_eq!(command.args, ["auth", "login", "--no-browser"]);
    assert_eq!(command.asks_provider, Some(2));
    let windows = shell_launch(&command, true).line;
    assert!(
        windows.ends_with(
            "while ($true) { $provider = \"$(Read-Host $env:CODEG_SIGN_IN_ASK)\".Trim(); \
             if ($provider) { & $env:CODEG_SIGN_IN_PROGRAM $env:CODEG_SIGN_IN_ARG_1 \
             $env:CODEG_SIGN_IN_ARG_2 $provider $env:CODEG_SIGN_IN_ARG_3; \
             if ($LASTEXITCODE -eq 0) { exit 0 } } }"
        ),
        "{windows}"
    );
}

#[cfg(unix)]
#[test]
fn the_provider_is_asked_for_until_a_login_succeeds() {
    use std::io::Write;

    // Says what it was run with, and knows one provider.
    let script = "echo \"<$*>\"; [ \"$1\" = 'my provider' ]";
    let mut command = command_with(&["-c", script, "login", "--no-browser"], &[]);
    command.program = PathBuf::from("/bin/sh");
    command.asks_provider = Some(3);
    let answer = |answers: &str| {
        let launch = shell_launch(&command, false);
        let mut child = std::process::Command::new(&launch.shell)
            .args(["-c", &launch.line])
            .envs(&launch.env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("a shell");
        let mut stdin = child.stdin.take().expect("its input");
        stdin.write_all(answers.as_bytes()).expect("answered");
        drop(stdin);
        let output = child.wait_with_output().expect("it ends");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), said.matches("(? lists all): ").count(), said)
    };
    let (code, asked, said) = answer("\nwrong\n my provider \n");
    assert_eq!((code, asked), (Some(0), 3), "{said}");
    assert!(said.contains("<wrong --no-browser>"), "{said}");
    assert!(said.contains("<my provider --no-browser>"), "{said}");
    // Given up without a login.
    let (code, asked, said) = answer("wrong\n");
    assert_eq!((code, asked), (Some(1), 2), "{said}");
}

/// `agy login` signs in to the user's own folder whatever `GEMINI_HOME` says.
#[test]
fn an_added_antigravity_login_signs_in_to_its_own_folder() {
    let sign_in = |instance: &str| {
        let mut launch = launch(instance, "antigravity");
        launch.program = PathBuf::from("/fixture/bin/agy");
        let folder = ("GEMINI_HOME".to_owned(), "/fixture/homes/agy".to_owned());
        launch.home = BTreeMap::from([(folder.0.clone(), PathBuf::from(&folder.1))]);
        launch.env_set = BTreeMap::from([folder]);
        let record = catalog::record(AgentType::Antigravity).expect("antigravity's record");
        SignInCommand::for_launch(record, &launch, true, PathBuf::from("/fixture/data"))
            .expect("antigravity signs in")
    };
    let added = sign_in("antigravity@work");
    assert_eq!(
        added.display(),
        "/fixture/bin/agy acp --login --gemini-dir /fixture/homes/agy"
    );
    assert!(added.env_set.is_empty());
    assert_eq!(added.env_remove, ["FIXTURE_API_KEY", "GEMINI_HOME"]);
    // The user's own folder, wherever it is: as in a terminal of theirs.
    let own = sign_in("antigravity");
    assert_eq!(own.args, ["login", "--no-browser"]);
    assert!(own.env_set.contains_key("GEMINI_HOME"));
}

/// An agent that is a script of its app (ZCode).
#[test]
fn a_command_line_that_another_program_runs_comes_before_the_sign_in() {
    let mut launch = launch("zcode", "zcode:own");
    launch.env_set.insert("ZCODE_BIN".to_owned(), "/app/zcode.cjs".to_owned());
    let record = catalog::record(AgentType::ZCode).expect("zcode's record");
    let command = SignInCommand::for_launch(record, &launch, true, PathBuf::from("/fixture/data"));
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    let command = command.expect("zcode signs in").run_by(&LaunchSpec {
        program: PathBuf::from("/bin/node"),
        args: vec!["--flag".to_owned(), "/app/zcode.cjs".to_owned()],
        env: vec![
            pair("FIXTURE_API_KEY", ""),
            pair("FIXTURE_TABLE", ""),
            pair("FIXTURE_TABLE", "/fixture/table.json"),
        ],
        ..LaunchSpec::default()
    });
    assert_eq!(command.program, PathBuf::from("/bin/node"));
    let args = ["--flag", "/app/zcode.cjs", "login", "--no-browser"];
    assert_eq!(command.args, args);
    assert_eq!(command.display(), format!("/bin/node {}", args.join(" ")));
    let set = BTreeMap::from([pair("FIXTURE_TABLE", "/fixture/table.json")]);
    assert_eq!(command.env_set, set);
    let shell = shell_launch(&command, false);
    assert!(shell.line.starts_with("unset FIXTURE_API_KEY; "), "{}", shell.line);
}

#[test]
fn the_shell_line_names_variables_only() {
    let command = command_with(
        &["login", "-c", "x=\"$(touch /fixture/pwned)\"; rm"],
        &["OPENAI_API_KEY", "odd-name"],
    );
    let unix = shell_launch(&command, false);
    assert_eq!(unix.shell, "/bin/sh");
    assert_eq!(
        unix.line,
        "unset OPENAI_API_KEY; export CODEX_HOME=\"$CODEG_SIGN_IN_ENV_1\"; \
         \"$CODEG_SIGN_IN_PROGRAM\" \"$CODEG_SIGN_IN_ARG_1\" \
         \"$CODEG_SIGN_IN_ARG_2\" \"$CODEG_SIGN_IN_ARG_3\""
    );
    assert!(!unix.line.contains("codex") && !unix.line.contains("pwned"));
    assert_eq!(unix.env["CODEG_SIGN_IN_PROGRAM"], "/opt/my tools/codex");
    assert_eq!(unix.env["CODEG_SIGN_IN_ARG_3"], "x=\"$(touch /fixture/pwned)\"; rm");
    assert_eq!(unix.env["CODEX_HOME"], "/fixture/codex");
    assert_eq!(unix.env["CODEG_SIGN_IN_ENV_1"], "/fixture/codex");
    // A name the shell can't unset is emptied instead.
    assert_eq!(unix.env["odd-name"], "");
    assert!(!unix.env.contains_key("OPENAI_API_KEY"));

    let windows = shell_launch(&command, true);
    assert_eq!(windows.shell, "powershell.exe");
    assert_eq!(
        windows.line,
        "Remove-Item Env:OPENAI_API_KEY -ErrorAction SilentlyContinue; \
         $env:CODEX_HOME = $env:CODEG_SIGN_IN_ENV_1; \
         & $env:CODEG_SIGN_IN_PROGRAM $env:CODEG_SIGN_IN_ARG_1 $env:CODEG_SIGN_IN_ARG_2 \
         $env:CODEG_SIGN_IN_ARG_3; exit $LASTEXITCODE"
    );
    assert_eq!(windows.env, unix.env);
}

/// A shell profile may export the folder of the user's own settings, and a key.
#[cfg(unix)]
#[test]
fn a_profile_has_no_say_in_the_folder_of_a_sign_in() {
    let mut command = command_with(&["-c", "echo \"$CODEX_HOME|$OPENAI_API_KEY|$MINE\""], &[]);
    command.program = PathBuf::from("/bin/sh");
    command.env_set.insert("CODEX_HOME".to_owned(), "/fixture/it's $HOME".to_owned());
    command.env_remove.push("OPENAI_API_KEY".to_owned());
    let launch = shell_launch(&command, false);
    let profile = "export CODEX_HOME=/fixture/mine OPENAI_API_KEY=sk-fixture MINE=kept; ";
    let output = std::process::Command::new(&launch.shell)
        .args(["-c", &format!("{profile}{}", launch.line)])
        .envs(&launch.env)
        .output()
        .expect("a shell");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "/fixture/it's $HOME||kept\n");
}

#[test]
fn a_command_without_args_runs_the_program_alone() {
    let mut command = command_with(&[], &[]);
    let folder = std::mem::take(&mut command.env_set);
    assert_eq!(
        shell_launch(&command, false).line,
        "\"$CODEG_SIGN_IN_PROGRAM\""
    );
    command.env_set = folder;
    assert_eq!(
        command.display(),
        "CODEX_HOME=/fixture/codex '/opt/my tools/codex'"
    );
}

#[test]
fn a_command_debug_shows_env_names_only() {
    let mut command = command_with(&["login"], &[]);
    command
        .env_set
        .insert("OPENAI_API_KEY".to_owned(), "sk-fixture-secret".to_owned());
    let printed = format!("{command:?}");
    assert!(printed.contains("OPENAI_API_KEY"));
    assert!(!printed.contains("sk-fixture-secret"));
}

#[test]
fn every_terminal_sign_in_in_the_catalog_builds_and_never_opens_a_browser_remotely() {
    for record in catalog::all() {
        let Some(remote) = record.login_args(None, true) else {
            continue;
        };
        let local = record.login_args(None, false).unwrap();
        assert!(
            remote.starts_with(&local),
            "{:?}: remote args extend the local ones",
            record.kind
        );
        assert!(
            !remote.iter().any(|arg| arg.contains("{provider}")),
            "{:?}: no placeholder left",
            record.kind
        );
    }
    let pi = catalog::record(AgentType::Pi).unwrap();
    assert!(pi
        .login_args(None, true)
        .unwrap()
        .contains(&"--no-browser".to_owned()));
}
