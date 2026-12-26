//! claude driver: `auth` (task D9).
//!
//! Sign-in state and in-app sign-in, each through the CLI itself under the
//! instance's [`ResolvedLaunch`] (DESIGN §8A, §16.2) and with the settings its
//! sessions get, in a folder of Codeg's with nothing else in it:
//!
//! - [`ClaudeAuthProbe`] runs `claude auth status --json`. Its answer is
//!   read whole and its exit code ignored (it is 1 when signed out);
//!   anything that isn't an answer, a timeout included, is `unknown`, never
//!   signed out. Nothing it prints is logged. When the login expires is not
//!   in it: the CLI says so on a turn's `result`, which [`note_expiry`]
//!   keeps for the next probe.
//! - [`ClaudeAccountLogin`] signs in over the control protocol of a
//!   stream-json process (`claude_authenticate`, `claude_oauth_callback`,
//!   `claude_oauth_wait_for_completion`), rather than over `claude auth
//!   login`: the URLs and the pasted code are fields there, not terminal
//!   text. One flow serves both clients. On this computer the browser comes
//!   back to the CLI's own port; for a remote client the page shows a code
//!   to paste (`<code>#<state>`). The CLI saves the credential itself.
//!   Whoever ends the attempt first, `wait` or `cancel`, takes its process
//!   and ends it.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AuthState, CredentialBinding, Failure, FailureClass, ResolvedLaunch, SignInInteraction,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::{watch, Notify};

use super::control::{
    check_version, ControlChannel, ControlError, InitializeRequest, NoHandler, CONTROL_TIMEOUT,
};
use super::launch::{create_private_dir, write_files, ClaudeLaunch, ENTRYPOINT_VAR};
use super::options::ProbeRouter;
use super::transport::{ClaudeIo, ClaudeSpawner, Outbox, ProcessSpawner, Transport};
use super::{default_files_root, lock};
use crate::driver::{
    AccountIdentity, AccountLogin, AuthProbe, AuthReport, DriverError, LoginAttempt, LoginStart,
};

/// How long `claude auth status` may take before the answer is `unknown`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a sign-in may wait for the user.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The most `auth status` output that is read.
const STATUS_BYTES: u64 = 256 * 1024;

// ---------------------------------------------------------------------------
// When a login expires.
// ---------------------------------------------------------------------------

/// The expiry the CLI last reported, by credential.
static EXPIRIES: LazyLock<Mutex<HashMap<CredentialBinding, DateTime<Utc>>>> =
    LazyLock::new(Mutex::default);

/// A root `result`'s `credential_expires_at` (ISO 8601); one that says
/// nothing changes nothing.
pub(super) fn note_expiry(binding: &CredentialBinding, expires_at: Option<&Value>) {
    let at = expires_at
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    if let Some(at) = at {
        lock(&EXPIRIES).insert(binding.clone(), at.with_timezone(&Utc));
    }
}

fn forget_expiry(binding: &CredentialBinding) {
    lock(&EXPIRIES).remove(binding);
}

// ---------------------------------------------------------------------------
// The CLI, outside a session.
// ---------------------------------------------------------------------------

/// How the CLI is started here.
#[derive(Clone)]
struct Cli {
    spawner: Arc<dyn ClaudeSpawner>,
    files_root: PathBuf,
    inherited_entrypoint: Option<String>,
}

impl Cli {
    fn process() -> Self {
        Self {
            spawner: Arc::new(ProcessSpawner),
            files_root: default_files_root(),
            inherited_entrypoint: std::env::var(ENTRYPOINT_VAR).ok(),
        }
    }

    fn neutral_dir(&self) -> io::Result<NeutralDir> {
        let dir = self.files_root.join(format!("auth-{}", uuid::Uuid::new_v4()));
        create_private_dir(&dir)?;
        Ok(NeutralDir(dir))
    }
}

/// A folder of its own a process runs in, so no folder's settings take part;
/// removed when dropped, with the files its launch has there.
struct NeutralDir(PathBuf);

impl NeutralDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for NeutralDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// Probe.
// ---------------------------------------------------------------------------

/// Reads whether an instance is signed in.
#[derive(Clone)]
pub struct ClaudeAuthProbe {
    cli: Cli,
}

impl ClaudeAuthProbe {
    /// A probe starting Claude through `spawner`, in folders of its own
    /// under `files_root`.
    pub fn new(
        spawner: Arc<dyn ClaudeSpawner>,
        files_root: PathBuf,
        inherited_entrypoint: Option<String>,
    ) -> Self {
        Self {
            cli: Cli {
                spawner,
                files_root,
                inherited_entrypoint,
            },
        }
    }
}

/// Claude's auth probe over the real CLI, for readiness.
pub fn auth_probe() -> Arc<dyn AuthProbe> {
    Arc::new(ClaudeAuthProbe {
        cli: Cli::process(),
    })
}

#[async_trait]
impl AuthProbe for ClaudeAuthProbe {
    async fn probe(&self, launch: &ResolvedLaunch) -> AuthReport {
        probe(&self.cli, launch).await
    }
}

async fn probe(cli: &Cli, launch: &ResolvedLaunch) -> AuthReport {
    match read_status(cli, launch).await {
        Some(status) => report(&status, &launch.credential_binding),
        None => AuthReport::default(),
    }
}

/// The answer of `claude auth status --json`; `None` when there was none in
/// time.
async fn read_status(cli: &Cli, launch: &ResolvedLaunch) -> Option<Value> {
    let dir = cli.neutral_dir().ok()?;
    let command = ClaudeLaunch::subcommand(
        launch,
        &["auth", "status", "--json"],
        dir.path(),
        cli.inherited_entrypoint.as_deref(),
    );
    write_files(&command).ok()?;
    let ClaudeIo {
        stdin,
        stdout,
        child,
        ..
    } = cli.spawner.spawn(&command).ok()?;
    // On a task of its own: the process is ended whoever stops waiting, and
    // a stuck one doesn't hold the answer up.
    let reading = tokio::spawn(async move {
        let mut text = String::new();
        let mut stdout = stdout.take(STATUS_BYTES);
        let read = tokio::time::timeout(PROBE_TIMEOUT, stdout.read_to_string(&mut text)).await;
        tokio::spawn(async move {
            drop(stdin);
            child.shutdown().await;
            drop(dir);
        });
        matches!(read, Ok(Ok(_))).then_some(text)
    });
    let text = reading.await.ok()??;
    let json = &text[text.find('{')?..];
    serde_json::from_str(json.trim_end()).ok()
}

/// What an `auth status` answer says.
fn report(status: &Value, binding: &CredentialBinding) -> AuthReport {
    let Some(logged_in) = status.get("loggedIn").and_then(Value::as_bool) else {
        return AuthReport::default();
    };
    let text = |key: &str| {
        status
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    // A cloud provider or a key of the user's own needs no login.
    let elsewhere = text("apiProvider").is_some_and(|provider| provider != "firstParty");
    let keyed = text("apiKeySource").is_some_and(|source| source != "none");
    if !logged_in && !elsewhere && !keyed {
        return AuthReport {
            state: AuthState::SignedOut,
            account: None,
            expires_at: None,
        };
    }
    let on_account = logged_in && !elsewhere;
    AuthReport {
        state: AuthState::SignedIn,
        account: if on_account {
            account_identity(text("email"), text("orgName"))
        } else {
            None
        },
        expires_at: if on_account {
            lock(&EXPIRIES).get(binding).copied()
        } else {
            None
        },
    }
}

/// The login's identity: a digest of the user and organization, never the
/// address itself.
fn account_identity(email: Option<&str>, organization: Option<&str>) -> Option<AccountIdentity> {
    let email = email?;
    let mut hasher = Sha256::new();
    hasher.update(b"claude-account\0");
    hasher.update(email.to_lowercase().as_bytes());
    hasher.update(b"\0");
    hasher.update(organization.unwrap_or_default().as_bytes());
    Some(AccountIdentity(format!("claude:{:x}", hasher.finalize())))
}

// ---------------------------------------------------------------------------
// Sign-in.
// ---------------------------------------------------------------------------

/// In-app sign-in with a Claude account.
#[derive(Clone)]
pub struct ClaudeAccountLogin {
    cli: Cli,
}

impl ClaudeAccountLogin {
    /// Sign-ins starting Claude through `spawner`, in folders of their own
    /// under `files_root`.
    pub fn new(
        spawner: Arc<dyn ClaudeSpawner>,
        files_root: PathBuf,
        inherited_entrypoint: Option<String>,
    ) -> Self {
        Self {
            cli: Cli {
                spawner,
                files_root,
                inherited_entrypoint,
            },
        }
    }
}

/// Claude's in-app sign-in over the real CLI.
pub fn account_login() -> Arc<dyn AccountLogin> {
    Arc::new(ClaudeAccountLogin {
        cli: Cli::process(),
    })
}

fn auth_failure(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Auth, message))
}

fn cancelled() -> DriverError {
    auth_failure("Claude Code sign-in was cancelled")
}

/// A refusal in the CLI's own words; anything else is the connection's.
fn sign_in_failure(error: ControlError) -> Failure {
    match error {
        ControlError::Refused { message, .. } if !message.trim().is_empty() => {
            Failure::new(FailureClass::Auth, message)
        }
        other => other.into_failure(),
    }
}

#[async_trait]
impl AccountLogin for ClaudeAccountLogin {
    async fn begin(
        &self,
        launch: &ResolvedLaunch,
        remote: bool,
    ) -> Result<LoginStart, DriverError> {
        let no_folder = |error: io::Error| {
            DriverError::failed(Failure::new(
                FailureClass::Other,
                format!(
                    "Could not create a folder for the sign-in in {}: {error}",
                    self.cli.files_root.display()
                ),
            ))
        };
        let dir = self.cli.neutral_dir().map_err(no_folder)?;
        let command = ClaudeLaunch::probe(
            launch,
            dir.path(),
            self.cli.inherited_entrypoint.as_deref(),
        );
        write_files(&command).map_err(no_folder)?;
        let io = self.cli.spawner.spawn(&command).map_err(|error| {
            DriverError::failed(Failure::new(
                FailureClass::Transport,
                format!(
                    "Could not start Claude Code ({}): {error}",
                    command.spec.program.display()
                ),
            ))
        })?;
        let (outbox, pipe) = Outbox::new();
        let control = Arc::new(ControlChannel::new(outbox, Arc::new(NoHandler)));
        let running = Running {
            transport: Transport::start(io, pipe, Arc::new(ProbeRouter(Arc::clone(&control)))),
            dir,
        };
        let interaction = match authenticate(&control, remote).await {
            Ok(interaction) => interaction,
            Err(failure) => {
                running.end().await;
                return Err(DriverError::failed(failure));
            }
        };
        // Asked for at once: the CLI forgets a flow that ended.
        let (ended, outcome) = watch::channel(None);
        tokio::spawn({
            let control = Arc::clone(&control);
            async move {
                let outcome = control
                    .request("claude_oauth_wait_for_completion", Map::new(), LOGIN_TIMEOUT)
                    .await;
                ended.send_replace(Some(outcome.map(|_| ()).map_err(sign_in_failure)));
            }
        });
        Ok(LoginStart {
            interaction,
            attempt: Arc::new(ClaudeLoginAttempt {
                cli: self.cli.clone(),
                launch: launch.clone(),
                control,
                held: Mutex::new(Some(running)),
                outcome,
                cancelled: AtomicBool::new(false),
                cancel: Notify::new(),
            }),
        })
    }
}

/// Start the flow; what to show for it.
#[allow(clippy::result_large_err)]
async fn authenticate(
    control: &ControlChannel,
    remote: bool,
) -> Result<SignInInteraction, Failure> {
    let answer = control
        .initialize(&InitializeRequest::default())
        .await
        .map_err(ControlError::into_failure)?;
    if let Some(failure) = check_version(answer.claude_code_version.as_deref()) {
        return Err(failure);
    }
    let fields = Map::from_iter([("loginWithClaudeAi".to_string(), Value::from(true))]);
    let started = control
        .request("claude_authenticate", fields, CONTROL_TIMEOUT)
        .await
        .map_err(sign_in_failure)?;
    let url = |key: &str| {
        started
            .payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
    };
    if !remote {
        // Comes back to the CLI's port on this computer.
        if let Some(url) = url("automaticUrl") {
            return Ok(SignInInteraction::Browser { url });
        }
    }
    url("manualUrl")
        .map(|url| SignInInteraction::PasteCode { url })
        .ok_or_else(|| {
            Failure::new(
                FailureClass::Auth,
                "Claude Code gave no sign-in page to open.",
            )
        })
}

/// The process a sign-in runs in, and its folder.
struct Running {
    transport: Transport,
    dir: NeutralDir,
}

impl Running {
    async fn end(self) {
        self.transport.close().await;
        drop(self.dir);
    }
}

/// One sign-in under way.
struct ClaudeLoginAttempt {
    cli: Cli,
    launch: ResolvedLaunch,
    control: Arc<ControlChannel>,
    /// The process, until the login ends; taken by whoever ends it.
    held: Mutex<Option<Running>>,
    /// How the CLI says the login ended, once it has.
    outcome: watch::Receiver<Option<Result<(), Failure>>>,
    cancelled: AtomicBool,
    cancel: Notify,
}

impl ClaudeLoginAttempt {
    fn take_held(&self) -> Option<Running> {
        lock(&self.held).take()
    }

    /// Wait for the CLI's word, or for a cancel.
    async fn completion(&self) -> Result<(), DriverError> {
        let mut outcome = self.outcome.clone();
        let ended = async {
            match outcome.wait_for(Option::is_some).await {
                Ok(ended) => (*ended).clone(),
                // The task that reports it went with its runtime.
                Err(_) => None,
            }
        };
        let ended = tokio::select! {
            ended = ended => ended,
            _ = self.cancel.notified() => None,
        };
        // A cancel ends the process, which the CLI's word may report first.
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        match ended {
            Some(Ok(())) => Ok(()),
            Some(Err(failure)) => Err(DriverError::failed(failure)),
            None => Err(auth_failure("Claude Code sign-in ended without an answer")),
        }
    }
}

/// The two halves of a pasted code.
fn split_code(pasted: &str) -> Option<(&str, &str)> {
    let (code, state) = pasted.trim().split_once('#')?;
    let (code, state) = (code.trim(), state.trim());
    (!code.is_empty() && !state.is_empty()).then_some((code, state))
}

#[async_trait]
impl LoginAttempt for ClaudeLoginAttempt {
    async fn submit_code(&self, code: &str) -> Result<(), DriverError> {
        if lock(&self.held).is_none() {
            return Err(auth_failure("This Claude Code sign-in is over; start it again"));
        }
        let Some((code, state)) = split_code(code) else {
            return Err(DriverError::failed(Failure::new(
                FailureClass::Request,
                "That is not the whole code. Copy all of it from the sign-in page, the part \
                 after # included.",
            )));
        };
        let fields = Map::from_iter([
            ("authorizationCode".to_string(), Value::from(code)),
            ("state".to_string(), Value::from(state)),
        ]);
        self.control
            .request("claude_oauth_callback", fields, CONTROL_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(|error| DriverError::failed(sign_in_failure(error)))
    }

    async fn wait(&self) -> Result<AuthReport, DriverError> {
        let outcome = self.completion().await;
        // `cancel` got there first: it ends the process.
        let Some(running) = self.take_held() else {
            return Err(outcome.err().unwrap_or_else(cancelled));
        };
        running.end().await;
        outcome?;
        // The old login's.
        forget_expiry(&self.launch.credential_binding);
        Ok(probe(&self.cli, &self.launch).await)
    }

    async fn cancel(&self) {
        // The process first, so the waiter this wakes can't take it.
        let held = self.take_held();
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel.notify_one();
        if let Some(running) = held {
            running.end().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use codeg_protocol::agent::AgentInstanceId;
    use codeg_protocol::models::agent::AgentType;
    use serde_json::json;

    use super::super::transport::memory::{
        control_error, control_success, silent, MemoryPeer, MemorySpawner, PeerEvent, Responder,
    };
    use super::*;

    fn launch(binding: &str) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("claude-fixture"),
            args: Vec::new(),
            env_set: BTreeMap::from([("CLAUDE_CONFIG_DIR".to_string(), "/fixture".to_string())]),
            env_remove: vec!["ANTHROPIC_API_KEY".to_string()],
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new(binding),
            provider_binding: None,
        }
    }

    struct Rig {
        dirs: tempfile::TempDir,
        spawner: Arc<MemorySpawner>,
    }

    impl Rig {
        fn new(responder: Responder) -> Self {
            Self {
                dirs: tempfile::tempdir().unwrap(),
                spawner: Arc::new(MemorySpawner::new(responder)),
            }
        }

        fn files_root(&self) -> PathBuf {
            self.dirs.path().join("launch")
        }

        fn probe(&self) -> ClaudeAuthProbe {
            ClaudeAuthProbe::new(self.spawner.clone(), self.files_root(), None)
        }

        fn login(&self) -> ClaudeAccountLogin {
            ClaudeAccountLogin::new(self.spawner.clone(), self.files_root(), None)
        }

        /// The `index`-th process started, once it is.
        async fn peer(&self, index: usize) -> Arc<MemoryPeer> {
            loop {
                if let Some(peer) = self.spawner.peers().get(index) {
                    return Arc::clone(peer);
                }
                tokio::task::yield_now().await;
            }
        }

        /// Play `auth status` as the `index`-th process: print `status`, exit
        /// with `code`.
        async fn answer_status(&self, index: usize, status: Value, code: i32) {
            let peer = self.peer(index).await;
            peer.send(status);
            peer.exit(Some(code));
        }

        async fn probed(&self, launch: &ResolvedLaunch, status: Value, code: i32) -> AuthReport {
            let index = self.spawner.peers().len();
            let probe = self.probe();
            let (report, ()) = tokio::join!(
                probe.probe(launch),
                self.answer_status(index, status, code)
            );
            report
        }
    }

    fn signed_in() -> Value {
        json!({"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
            "email": "Someone@Example.com", "orgName": "Example", "subscriptionType": "max"})
    }

    #[tokio::test]
    async fn the_status_command_says_who_is_signed_in() {
        let rig = Rig::new(silent());
        let launch = launch("claude_code:auth-status");
        let report = rig.probed(&launch, signed_in(), 0).await;
        assert_eq!(report.state, AuthState::SignedIn);
        let identity = report.account.clone().unwrap().0;
        assert!(identity.starts_with("claude:"), "{identity}");
        assert!(!identity.to_lowercase().contains("example"), "{identity}");
        assert_eq!(report.expires_at, None);

        // Run as the instance is, in an empty folder.
        let started = &rig.spawner.launches()[0].spec;
        assert_eq!(started.args, ["auth", "status", "--json"]);
        assert!(started
            .env
            .contains(&("CLAUDE_CONFIG_DIR".to_string(), "/fixture".to_string())));
        assert!(started
            .env
            .contains(&("ANTHROPIC_API_KEY".to_string(), String::new())));
        assert!(started
            .current_dir
            .as_ref()
            .unwrap()
            .starts_with(rig.files_root()));

        // A login beside the agent's own settings reads its own state, not
        // that of a key those settings name.
        let source = ResolvedLaunch {
            instance: "claude_code@work".parse().unwrap(),
            ..launch.clone()
        };
        assert_eq!(rig.probed(&source, signed_in(), 0).await.state, AuthState::SignedIn);
        let started = rig.spawner.launches().pop().unwrap();
        let settings = started.files[0].path.to_string_lossy().into_owned();
        assert_eq!(
            started.spec.args,
            ["--settings", settings.as_str(), "auth", "status", "--json"]
        );
        assert!(started.files[0].path.starts_with(rig.files_root()));

        // The same account from another home is the same identity.
        let mut again = signed_in();
        again["email"] = Value::from("someone@example.com");
        assert_eq!(rig.probed(&launch, again, 0).await.account, report.account);

        // Signed out exits 1; the answer still counts.
        let out = json!({"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"});
        assert_eq!(
            rig.probed(&launch, out, 1).await.state,
            AuthState::SignedOut
        );
        // A cloud provider needs no login.
        let bedrock = json!({"loggedIn": false, "apiProvider": "bedrock"});
        let report = rig.probed(&launch, bedrock, 1).await;
        assert_eq!((report.state, report.account), (AuthState::SignedIn, None));
        // Not an answer.
        let odd = json!({"error": "unknown command"});
        assert_eq!(rig.probed(&launch, odd, 1).await, AuthReport::default());
    }

    #[tokio::test]
    async fn a_turn_tells_when_the_login_expires() {
        let rig = Rig::new(silent());
        let launch = launch("claude_code:auth-expiry");
        let at = json!("2026-12-31T08:00:00.000Z");
        note_expiry(&launch.credential_binding, Some(&at));
        note_expiry(&launch.credential_binding, None);
        let report = rig.probed(&launch, signed_in(), 0).await;
        assert_eq!(
            report.expires_at.map(|at| at.to_rfc3339()),
            Some("2026-12-31T08:00:00+00:00".to_string())
        );
        // A new sign-in starts without one.
        forget_expiry(&launch.credential_binding);
        assert_eq!(rig.probed(&launch, signed_in(), 0).await.expires_at, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_status_that_never_comes_is_unknown() {
        let rig = Rig::new(silent());
        let started = tokio::time::Instant::now();
        let report = rig.probe().probe(&launch("claude_code:auth-stuck")).await;
        assert_eq!(report, AuthReport::default());
        let waited = started.elapsed();
        assert!(waited >= PROBE_TIMEOUT && waited < PROBE_TIMEOUT * 2, "{waited:?}");
        // The stuck process is ended.
        let peer = rig.peer(0).await;
        while !peer.events().contains(&PeerEvent::Exited(Some(0))) {
            tokio::task::yield_now().await;
        }
    }

    /// The CLI's side of a sign-in: the page's URLs, a completion that comes
    /// once the code `good` is handed over, a refusal of any other code.
    fn signing_in() -> Responder {
        let waiting: Mutex<Option<String>> = Mutex::default();
        Arc::new(move |frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            match frame["request"]["subtype"].as_str() {
                Some("initialize") => vec![control_success(
                    id,
                    json!({"claude_code_version": "2.1.352", "capabilities": []}),
                )],
                Some("claude_authenticate") => vec![control_success(
                    id,
                    json!({"manualUrl": "https://claude.example/manual",
                        "automaticUrl": "https://claude.example/auto"}),
                )],
                Some("claude_oauth_wait_for_completion") => {
                    *lock(&waiting) = Some(id.to_string());
                    Vec::new()
                }
                Some("claude_oauth_callback") => {
                    if frame["request"]["authorizationCode"] != "good" {
                        return vec![control_error(id, "Invalid code")];
                    }
                    let mut answers = vec![control_success(id, json!({}))];
                    if let Some(waiting) = lock(&waiting).take() {
                        answers.push(control_success(&waiting, json!({"account": {}})));
                    }
                    answers
                }
                _ => Vec::new(),
            }
        })
    }

    #[tokio::test]
    async fn a_remote_client_signs_in_with_a_pasted_code() {
        let rig = Rig::new(signing_in());
        let launch = launch("claude_code:auth-paste");
        let started = rig.login().begin(&launch, true).await.unwrap();
        assert_eq!(
            started.interaction,
            SignInInteraction::PasteCode {
                url: "https://claude.example/manual".to_string()
            }
        );
        let attempt = started.attempt;
        // Initialized, the flow started, its end asked for.
        assert!(rig.peer(0).await.until_received(3).await);

        // Half a code is not sent; a wrong one is refused and can be retried.
        assert!(attempt.submit_code("good").await.is_err());
        assert!(attempt.submit_code("good#").await.is_err());
        assert_eq!(rig.peer(0).await.received().len(), 3);
        let refused = attempt.submit_code("bad#s1").await.unwrap_err();
        assert_eq!(refused.to_string(), "Invalid code");
        attempt.submit_code(" good#s1\n").await.unwrap();
        let callback = rig.peer(0).await.received().pop().unwrap();
        assert_eq!(callback["request"]["authorizationCode"], "good");
        assert_eq!(callback["request"]["state"], "s1");

        let (report, ()) = tokio::join!(attempt.wait(), rig.answer_status(1, signed_in(), 0));
        assert_eq!(report.unwrap().state, AuthState::SignedIn);
        // The sign-in's process went before the status was read.
        assert!(rig
            .peer(0)
            .await
            .events()
            .contains(&PeerEvent::Exited(Some(0))));
        assert!(attempt.submit_code("good#s1").await.is_err(), "it is over");
    }

    #[tokio::test]
    async fn a_cancel_wakes_the_waiter_and_ends_the_process() {
        let rig = Rig::new(signing_in());
        let started = rig
            .login()
            .begin(&launch("claude_code:auth-cancel"), false)
            .await
            .unwrap();
        // On this computer the browser comes back to the CLI.
        assert_eq!(
            started.interaction,
            SignInInteraction::Browser {
                url: "https://claude.example/auto".to_string()
            }
        );
        let attempt = started.attempt;
        let waiting = tokio::spawn({
            let attempt = Arc::clone(&attempt);
            async move { attempt.wait().await }
        });
        tokio::task::yield_now().await;
        attempt.cancel().await;
        let peer = rig.peer(0).await;
        assert!(
            peer.events().contains(&PeerEvent::Exited(Some(0))),
            "{:?}",
            peer.events()
        );
        let error = waiting.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
        // Asked after the cancel, and cancelled twice: the same.
        assert!(attempt.wait().await.is_err());
        attempt.cancel().await;
        // No status was read, and nothing is left behind.
        assert_eq!(rig.spawner.peers().len(), 1);
        assert_eq!(std::fs::read_dir(rig.files_root()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_sign_in_the_cli_refuses_ends_its_process() {
        let rig = Rig::new(Arc::new(|frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            match frame["request"]["subtype"].as_str() {
                Some("initialize") => vec![control_success(id, json!({}))],
                Some(_) => vec![control_error(id, "Sign-in is turned off by your organization")],
                None => Vec::new(),
            }
        }));
        let error = rig
            .login()
            .begin(&launch("claude_code:auth-refused"), true)
            .await
            .err()
            .expect("the CLI refused");
        assert_eq!(
            error.to_string(),
            "Sign-in is turned off by your organization"
        );
        assert!(rig
            .peer(0)
            .await
            .events()
            .contains(&PeerEvent::Exited(Some(0))));
    }
}
