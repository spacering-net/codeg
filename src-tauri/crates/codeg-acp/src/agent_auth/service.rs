//! [`SignInService`]: one sign-in flow per instance, driven through the
//! kind's [`AccountLogin`] or, without one, the terminal sign-in (never for
//! Codex).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, CredentialBinding, ResolvedLaunch, SignInFailure, SignInFlow,
    SignInInteraction, SignInPhase,
};
use codeg_protocol::models::agent::AgentType;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::hooks::{
    CredentialsChanged, ExecutableLocator, InstalledCredentials, InstalledLocator,
    InstalledReadiness, ReadinessRefresh, SignedIn,
};
use super::origin::ClientOrigin;
use super::sign_out;
use super::terminal::{PtyTerminal, SignInCommand, TerminalExit, TerminalSpawner};
use crate::agents::catalog;
use crate::agents::resolver::LaunchCommand;
use crate::commands::acp::{make_home, resolve_launch_for_instance};
use crate::db::AppDatabase;
use crate::driver::{self, AccountLogin, DriverError, LoginAttempt};
use crate::terminal::manager::TerminalManager;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// The event every change of a flow goes out on; the payload is the
/// [`SignInFlow`].
pub const SIGN_IN_FLOW_EVENT: &str = "agent-sign-in-flow";

/// Kinds whose sign-ins in this computer's browser run one at a time,
/// whichever account: `codex login` and the app-server's browser login both
/// listen on the fixed callback port 1455 (§16.3). The Codex driver (D3) needs
/// nothing more.
const EXCLUSIVE_KINDS: &[AgentType] = &[AgentType::Codex];

/// Kinds never signed in through the terminal: `codex login` signs the
/// account out before it does anything else, so giving up half way would lose
/// it. The in-app sign-in leaves it alone until the new one is there.
const IN_APP_ONLY: &[AgentType] = &[AgentType::Codex];

const REMOTE_BROWSER: &str = "the agent offered a browser sign-in to a client on another device";
const STILL_SIGNED_OUT: &str = "the agent still reports being signed out";
const NO_EXIT_CODE: &str = "the sign-in command ended without an exit code";

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// The instance can't be launched (unknown, deleted, turned off, its
    /// agent disabled, no CLI to sign in with).
    #[error("{0}")]
    Resolve(String),
    #[error("no sign-in is running for {0}")]
    NotRunning(AgentInstanceId),
    #[error("the sign-in for {0} doesn't take a code")]
    NoCode(AgentInstanceId),
    /// The agent refused the pasted code; the flow waits for another.
    #[error("the code was not accepted: {0}")]
    Code(String),
    /// Another pasted code is being checked right now.
    #[error("a code for {0} is being checked already")]
    CodeInFlight(AgentInstanceId),
    /// The account couldn't be signed out, or not everywhere.
    #[error("{0}")]
    SignOut(String),
}

/// How an instance's CLI runs, for signing it in.
#[async_trait]
pub trait LaunchResolver: Send + Sync {
    /// The instance's launch with its executable and only its own arguments.
    async fn resolve(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String>;
}

/// Where flow changes go: the `agent-sign-in-flow` event in both runtimes.
/// Called with the service's flow table locked, so changes arrive in order;
/// must not call back into the service.
pub trait FlowListener: Send + Sync {
    fn flow_changed(&self, flow: &SignInFlow);
}

impl FlowListener for EventEmitter {
    fn flow_changed(&self, flow: &SignInFlow) {
        emit_event(self, SIGN_IN_FLOW_EVENT, flow);
    }
}

/// The resolver over the database: B2's instance-aware
/// `resolve_launch_for_instance` with the instance's executable as the
/// locator finds it, else the catalog's command name. A disabled agent or a
/// source turned off or removed is refused, as readiness offers `Enable`
/// before `SignIn`. The folder the login goes into is made here: an added
/// source has none before its first sign-in, and not every CLI makes it.
pub struct DbLaunchResolver {
    db: AppDatabase,
    data_dir: PathBuf,
    locator: Arc<dyn ExecutableLocator>,
}

#[async_trait]
impl LaunchResolver for DbLaunchResolver {
    async fn resolve(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String> {
        let locator = self.locator.as_ref();
        let launch = resolve(&self.db, &self.data_dir, locator, instance, false).await?;
        make_home(&self.db, &launch, &self.data_dir)
            .await
            .map_err(|err| err.to_string())?;
        Ok(launch)
    }
}

/// The launch of `instance`, its program the catalog's bare command name when
/// the locator finds none ([`not_found`]).
async fn resolve(
    db: &AppDatabase,
    data_dir: &Path,
    locator: &dyn ExecutableLocator,
    instance: &AgentInstanceId,
    allow_disabled: bool,
) -> Result<ResolvedLaunch, String> {
    let kind = instance.kind();
    let program = match locator.locate(instance).await {
        Some(program) => program,
        None => catalog::record(kind)
            .map(|record| PathBuf::from(&record.command))
            .ok_or_else(|| no_sign_in(kind))?,
    };
    resolve_launch_for_instance(
        db,
        instance,
        LaunchCommand {
            program,
            args: Vec::new(),
        },
        None,
        data_dir,
        allow_disabled,
    )
    .await
    .map_err(|err| err.to_string())
}

/// What [`SignInService::sign_out`] signs `instance` out with; also one that
/// is turned off.
pub(crate) async fn launch_to_sign_out(
    db: &AppDatabase,
    data_dir: &Path,
    instance: &AgentInstanceId,
) -> Result<ResolvedLaunch, String> {
    resolve(db, data_dir, &InstalledLocator, instance, true).await
}

/// The sources in the database (`commands::sources`).
struct DbSources {
    db: AppDatabase,
    emitter: EventEmitter,
}

#[async_trait]
impl SignedIn for DbSources {
    async fn signed_in(&self, instance: &AgentInstanceId) -> Result<(), String> {
        crate::commands::sources::signed_in(&self.db, &self.emitter, instance)
            .await
            .map_err(|err| err.to_string())
    }
}

/// What a [`SignInService`] runs on; production's come from
/// [`SignInService::new`], tests hand in fakes.
pub struct SignInParts {
    pub resolver: Arc<dyn LaunchResolver>,
    pub terminal: Arc<dyn TerminalSpawner>,
    pub listener: Arc<dyn FlowListener>,
    pub sources: Arc<dyn SignedIn>,
    pub readiness: Arc<dyn ReadinessRefresh>,
    pub credentials: Arc<dyn CredentialsChanged>,
    /// The terminal sign-in's working folder.
    pub terminal_cwd: PathBuf,
}

/// The sign-in service (one per process, in `AppState`). Cheap to clone.
#[derive(Clone)]
pub struct SignInService {
    inner: Arc<Inner>,
}

struct Inner {
    parts: SignInParts,
    logins: Mutex<HashMap<AgentType, Arc<dyn AccountLogin>>>,
    exclusive: Mutex<HashMap<AgentType, Arc<tokio::sync::Mutex<()>>>>,
    /// One lock per credential; the map only grows (one entry per account).
    bindings: Mutex<HashMap<CredentialBinding, Arc<tokio::sync::Mutex<()>>>>,
    flows: Mutex<HashMap<AgentInstanceId, FlowEntry>>,
    next_generation: AtomicU64,
}

/// How a start asked to be signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    /// As the kind does it for this client.
    Default,
    /// Without this computer's browser, as for a client on another device.
    Code,
    Terminal,
}

impl Method {
    fn asked(kind: AgentType, preferred: Option<&SignInInteraction>) -> Self {
        match preferred {
            // What an older page asks for.
            Some(SignInInteraction::Terminal { .. }) if IN_APP_ONLY.contains(&kind) => Method::Code,
            Some(SignInInteraction::Terminal { .. }) => Method::Terminal,
            Some(SignInInteraction::DeviceCode { .. }) => Method::Code,
            _ => Method::Default,
        }
    }
}

/// An instance's current flow (the last one, once it ended).
struct FlowEntry {
    generation: u64,
    method: Method,
    /// Without this computer's browser: it takes no turn of an exclusive kind.
    remote: bool,
    flow: SignInFlow,
    cancel: CancellationToken,
    /// Cancelled once nothing of the flow runs any more, its hooks included.
    ended: CancellationToken,
    /// The in-app attempt, while it waits.
    attempt: Option<Arc<dyn LoginAttempt>>,
}

impl FlowEntry {
    /// Whether this flow is what a start asking for `method` wants.
    fn serves(&self, method: Method) -> bool {
        method == Method::Default
            || method == self.method
            || (method == Method::Code
                && matches!(
                    self.flow.interaction,
                    Some(SignInInteraction::DeviceCode { .. } | SignInInteraction::PasteCode { .. })
                ))
    }
}

/// A flow's turn: the exclusive kind's gate, if it needs that, and its
/// credential's.
type Turns = (Option<OwnedMutexGuard<()>>, OwnedMutexGuard<()>);

enum Outcome {
    Succeeded,
    Failed(String),
    /// [`Self::Failed`] with what the dialog says it by.
    Known(SignInFailure, String),
    Cancelled,
}

enum InApp {
    Done(Outcome),
    /// The kind's login has no in-app sign-in.
    Unsupported,
}

impl SignInService {
    /// The production service: the database resolver, Codeg's terminal, the
    /// `agent-sign-in-flow` event and the installed hooks.
    pub fn new(
        db: AppDatabase,
        data_dir: PathBuf,
        terminals: TerminalManager,
        emitter: EventEmitter,
    ) -> Self {
        Self::with_locator(db, data_dir, terminals, emitter, Arc::new(InstalledLocator))
    }

    /// [`Self::new`] with what finds the programs handed in.
    pub(crate) fn with_locator(
        db: AppDatabase,
        data_dir: PathBuf,
        terminals: TerminalManager,
        emitter: EventEmitter,
        locator: Arc<dyn ExecutableLocator>,
    ) -> Self {
        let sources = DbSources {
            db: AppDatabase {
                conn: db.conn.clone(),
            },
            emitter: emitter.clone(),
        };
        let service = Self::with_parts(SignInParts {
            resolver: Arc::new(DbLaunchResolver {
                db,
                data_dir: data_dir.clone(),
                locator,
            }),
            terminal: Arc::new(PtyTerminal::new(terminals, emitter.clone())),
            listener: Arc::new(emitter),
            sources: Arc::new(sources),
            readiness: Arc::new(InstalledReadiness),
            credentials: Arc::new(InstalledCredentials),
            terminal_cwd: data_dir,
        });
        for kind in EXCLUSIVE_KINDS {
            service.exclusive(*kind);
        }
        // The drivers `register` their `AccountLogin` on this service at
        // startup.
        service
    }

    pub fn with_parts(parts: SignInParts) -> Self {
        Self {
            inner: Arc::new(Inner {
                parts,
                logins: Mutex::new(HashMap::new()),
                exclusive: Mutex::new(HashMap::new()),
                bindings: Mutex::new(HashMap::new()),
                flows: Mutex::new(HashMap::new()),
                next_generation: AtomicU64::new(0),
            }),
        }
    }

    /// The in-app sign-in of `kind` (a native driver's). Without one, its
    /// sign-ins run in the terminal ([`IN_APP_ONLY`] kinds have none then). A
    /// later registration replaces it.
    pub fn register(&self, kind: AgentType, login: Arc<dyn AccountLogin>) {
        lock(&self.inner.logins).insert(kind, login);
    }

    /// Run `kind`'s sign-ins on this computer one at a time, across all its
    /// accounts (Codex: the fixed callback port). One that needs no browser
    /// here takes no turn. Idempotent.
    pub fn exclusive(&self, kind: AgentType) {
        lock(&self.inner.exclusive).entry(kind).or_default();
    }

    /// The instance's current or last flow.
    pub fn flow(&self, instance: &AgentInstanceId) -> Option<SignInFlow> {
        self.inner
            .flows()
            .get(instance)
            .map(|entry| entry.flow.clone())
    }

    /// Start signing `instance` in, or return the flow already running for
    /// it (never a second login). `preferred`: `Terminal` when the user chose
    /// "Use a terminal instead", `DeviceCode` for "Use a code instead"; a
    /// flow running another way ends for it. Otherwise the kind's in-app
    /// sign-in picks the method for `origin`. A remote client is never given
    /// `Browser`, and [`IN_APP_ONLY`] kinds are never given a terminal.
    ///
    /// Sign-ins on one credential (sources in one folder) run one after
    /// another: a second one waits in `Starting` until the first ended, then
    /// runs. One of an [`Self::exclusive`] kind that needs the browser here
    /// ends the one before it instead.
    #[codeg_macros::boxed_async]
    pub async fn start(
        &self,
        instance: AgentInstanceId,
        preferred: Option<SignInInteraction>,
        origin: ClientOrigin,
    ) -> Result<SignInFlow, SignInError> {
        let method = Method::asked(instance.kind(), preferred.as_ref());
        let remote = !origin.is_local() || method == Method::Code;
        let alone = !remote && lock(&self.inner.exclusive).contains_key(&instance.kind());
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = CancellationToken::new();
        let ended = CancellationToken::new();
        // Whichever way it ends, a start that is given up on included.
        let ends = ended.clone().drop_guard();
        let starting = SignInFlow {
            instance: instance.clone(),
            phase: SignInPhase::Starting,
            interaction: None,
            error: None,
            failure: None,
        };
        {
            let mut flows = self.inner.flows();
            if let Some(entry) = flows.get(&instance) {
                if !is_final(entry.flow.phase) {
                    if entry.serves(method) {
                        return Ok(entry.flow.clone());
                    }
                    // Its end is nobody's news; the new flow waits for it to
                    // have let go of the credential.
                    entry.cancel.cancel();
                }
            }
            if alone {
                // Whoever signs another account in has left this one, its
                // window closed maybe: it would hold the turn until the agent
                // gives it up, many minutes later.
                let left = flows.iter().filter(|(other, entry)| {
                    *other != &instance
                        && other.kind() == instance.kind()
                        && !entry.remote
                        && !is_final(entry.flow.phase)
                });
                for (_, entry) in left {
                    entry.cancel.cancel();
                }
            }
            flows.insert(
                instance.clone(),
                FlowEntry {
                    generation,
                    method,
                    remote,
                    flow: starting.clone(),
                    cancel: cancel.clone(),
                    ended,
                    attempt: None,
                },
            );
        }
        let launch = match self.inner.parts.resolver.resolve(&instance).await {
            Ok(launch) => launch,
            Err(message) => {
                let mut flows = self.inner.flows();
                if flows
                    .get(&instance)
                    .is_some_and(|entry| entry.generation == generation)
                {
                    flows.remove(&instance);
                }
                return Err(SignInError::Resolve(message));
            }
        };
        let flow = self
            .inner
            .update(&instance, generation, |_| {})
            .unwrap_or(starting);
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let _ends = ends;
            inner.run(generation, launch, method, remote, cancel).await;
        });
        Ok(flow)
    }

    /// Hand a pasted code to the running in-app sign-in. The code is claimed
    /// atomically (`Waiting → Verifying`): while one is being checked,
    /// another submission is refused ([`SignInError::CodeInFlight`]). A
    /// refused code puts the flow back to `Waiting` with the agent's message,
    /// ready for another. The code is never logged.
    #[codeg_macros::boxed_async]
    pub async fn submit_code(
        &self,
        instance: &AgentInstanceId,
        code: &str,
    ) -> Result<SignInFlow, SignInError> {
        let (generation, attempt) = self.inner.claim_code(instance)?;
        match attempt.submit_code(code).await {
            Ok(()) => self
                .flow(instance)
                .ok_or_else(|| SignInError::NotRunning(instance.clone())),
            Err(err) => {
                let message = err.to_string();
                self.inner.update(instance, generation, |entry| {
                    if entry.flow.phase == SignInPhase::Verifying {
                        entry.flow.phase = SignInPhase::Waiting;
                        entry.flow.error = Some(message.clone());
                    }
                });
                Err(SignInError::Code(message))
            }
        }
    }

    /// Cancel the instance's running sign-in (the attempt is cancelled, the
    /// terminal closed); the flow ends `Cancelled`. Nothing when none runs.
    pub fn cancel(&self, instance: &AgentInstanceId) {
        if let Some(entry) = self.inner.flows().get(instance) {
            if !is_final(entry.flow.phase) {
                entry.cancel.cancel();
            }
        }
    }

    /// [`Self::cancel`], and wait until the sign-in has let go of the
    /// account's folder: whoever removes that does so after it.
    #[codeg_macros::boxed_async]
    pub async fn cancel_and_wait(&self, instance: &AgentInstanceId) {
        self.cancel(instance);
        let ended = self
            .inner
            .flows()
            .get(instance)
            .map(|entry| entry.ended.clone());
        if let Some(ended) = ended {
            ended.cancelled().await;
        }
    }

    /// Whether a sign-in of `instance` is going on.
    pub fn under_way(&self, instance: &AgentInstanceId) -> bool {
        self.flow(instance)
            .is_some_and(|flow| !is_final(flow.phase))
    }

    /// Sign the account of `launch` out, a sign-in it has going on cancelled
    /// first. What runs on the credential restarts, as after a sign-in.
    pub(crate) async fn sign_out(&self, launch: &ResolvedLaunch) -> Result<(), SignInError> {
        self.cancel(&launch.instance);
        let gate = self.inner.credential_gate(&launch.credential_binding);
        let _turn = gate.lock_owned().await;
        let done = sign_out::sign_out(launch).await;
        self.inner
            .parts
            .credentials
            .on_credentials_changed(&launch.credential_binding);
        done.map_err(SignInError::SignOut)
    }

    /// Have readiness look at `instance` again.
    pub(crate) async fn look_again(&self, instance: &AgentInstanceId) {
        self.inner.parts.readiness.refresh(instance).await;
    }
}

impl Inner {
    fn flows(&self) -> MutexGuard<'_, HashMap<AgentInstanceId, FlowEntry>> {
        lock(&self.flows)
    }

    /// Claim the instance's waiting in-app attempt for one code: `Waiting →
    /// Verifying`, published, in one step under the flow table's lock.
    fn claim_code(
        &self,
        instance: &AgentInstanceId,
    ) -> Result<(u64, Arc<dyn LoginAttempt>), SignInError> {
        let mut flows = self.flows();
        let entry = flows
            .get_mut(instance)
            .filter(|entry| !is_final(entry.flow.phase))
            .ok_or_else(|| SignInError::NotRunning(instance.clone()))?;
        let attempt = entry
            .attempt
            .clone()
            .ok_or_else(|| SignInError::NoCode(instance.clone()))?;
        if entry.flow.phase != SignInPhase::Waiting {
            return Err(SignInError::CodeInFlight(instance.clone()));
        }
        entry.flow.phase = SignInPhase::Verifying;
        entry.flow.error = None;
        self.publish(&entry.flow);
        Ok((entry.generation, attempt))
    }

    /// Change the instance's flow if it is still `generation`'s, and publish
    /// it. The new flow, or `None` when another flow replaced it.
    fn update(
        &self,
        instance: &AgentInstanceId,
        generation: u64,
        change: impl FnOnce(&mut FlowEntry),
    ) -> Option<SignInFlow> {
        let mut flows = self.flows();
        let entry = flows
            .get_mut(instance)
            .filter(|entry| entry.generation == generation)?;
        change(entry);
        self.publish(&entry.flow);
        Some(entry.flow.clone())
    }

    /// Hand a changed flow to the listener; called with the table locked.
    fn publish(&self, flow: &SignInFlow) {
        tracing::debug!(
            target: "codeg_lib::agent_auth::service",
            instance = %flow.instance,
            phase = ?flow.phase,
            "sign-in flow"
        );
        self.parts.listener.flow_changed(flow);
    }

    /// The whole flow, from the gates to the hooks.
    async fn run(
        self: Arc<Self>,
        generation: u64,
        launch: ResolvedLaunch,
        method: Method,
        remote: bool,
        cancel: CancellationToken,
    ) {
        let instance = launch.instance.clone();
        // The gates stay held until the hooks below ran, so the next sign-in
        // on this credential starts after the restarts were asked for.
        let turns = self.take_turns(&launch, remote, &cancel).await;
        let (outcome, probed) = if turns.is_some() {
            self.sign_in(generation, &launch, method, remote, &cancel)
                .await
        } else {
            (Outcome::Cancelled, false)
        };
        let succeeded = matches!(outcome, Outcome::Succeeded);
        // First, so that whoever hears of it finds the source in the list.
        let outcome = match outcome {
            Outcome::Succeeded => match self.parts.sources.signed_in(&instance).await {
                Ok(()) => Outcome::Succeeded,
                Err(message) => Outcome::Failed(message),
            },
            outcome => outcome,
        };
        let updated = self.update(&instance, generation, |entry| {
            entry.attempt = None;
            let (phase, error, failure) = match outcome {
                Outcome::Succeeded => (SignInPhase::Succeeded, None, None),
                Outcome::Failed(message) => (SignInPhase::Failed, Some(message), None),
                Outcome::Known(failure, message) => {
                    (SignInPhase::Failed, Some(message), Some(failure))
                }
                Outcome::Cancelled => (SignInPhase::Cancelled, None, None),
            };
            entry.flow.phase = phase;
            entry.flow.error = error;
            entry.flow.failure = failure;
        });
        // Whatever the ending, readiness looks again (once: the terminal
        // sign-in already asked while verifying). A flow another one replaced
        // changed nothing, and the new one is waiting for its turn.
        if !probed && (updated.is_some() || succeeded) {
            self.parts.readiness.refresh(&instance).await;
        }
        if succeeded {
            self.parts
                .credentials
                .on_credentials_changed(&launch.credential_binding);
        }
        drop(turns);
    }

    /// Wait for the kind's gate (an exclusive kind, signed in with the browser
    /// here) and then the credential's; `None` once the flow is cancelled
    /// meanwhile.
    async fn take_turns(
        &self,
        launch: &ResolvedLaunch,
        remote: bool,
        cancel: &CancellationToken,
    ) -> Option<Turns> {
        let kind = launch.instance.kind();
        let kind_gate = if remote {
            None
        } else {
            lock(&self.exclusive).get(&kind).cloned()
        };
        let kind_turn = match kind_gate {
            Some(gate) => Some(acquire(gate, cancel).await?),
            None => None,
        };
        let gate = self.credential_gate(&launch.credential_binding);
        let binding_turn = acquire(gate, cancel).await?;
        Some((kind_turn, binding_turn))
    }

    fn credential_gate(&self, binding: &CredentialBinding) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.bindings)
            .entry(binding.clone())
            .or_default()
            .clone()
    }

    /// The flow, once its turn came, up to its outcome; and whether
    /// readiness was asked already.
    async fn sign_in(
        &self,
        generation: u64,
        launch: &ResolvedLaunch,
        method: Method,
        remote: bool,
        cancel: &CancellationToken,
    ) -> (Outcome, bool) {
        let kind = launch.instance.kind();
        if method != Method::Terminal {
            let login = lock(&self.logins).get(&kind).cloned();
            if let Some(login) = login {
                if not_found(&launch.program) {
                    return (not_installed(kind), false);
                }
                match self
                    .in_app(generation, login.as_ref(), launch, remote, cancel)
                    .await
                {
                    InApp::Done(outcome) => return (outcome, false),
                    InApp::Unsupported => {}
                }
            }
        }
        if IN_APP_ONLY.contains(&kind) {
            let failed = Outcome::Known(SignInFailure::NoSignIn, no_sign_in(kind));
            return (failed, false);
        }
        self.in_terminal(generation, launch, remote, cancel).await
    }

    async fn in_app(
        &self,
        generation: u64,
        login: &dyn AccountLogin,
        launch: &ResolvedLaunch,
        remote: bool,
        cancel: &CancellationToken,
    ) -> InApp {
        let begun = tokio::select! {
            biased;
            _ = cancel.cancelled() => return InApp::Done(Outcome::Cancelled),
            begun = login.begin(launch, remote) => begun,
        };
        let start = match begun {
            Ok(start) => start,
            Err(DriverError::Unsupported { .. }) => return InApp::Unsupported,
            Err(err) => return InApp::Done(Outcome::Failed(err.to_string())),
        };
        if remote && matches!(start.interaction, SignInInteraction::Browser { .. }) {
            start.attempt.cancel().await;
            return InApp::Done(Outcome::Known(
                SignInFailure::NeedsLocalBrowser,
                REMOTE_BROWSER.to_owned(),
            ));
        }
        let attempt = start.attempt;
        let interaction = start.interaction;
        self.update(&launch.instance, generation, |entry| {
            entry.flow.phase = SignInPhase::Waiting;
            entry.flow.interaction = Some(interaction);
            entry.attempt = Some(attempt.clone());
        });
        let waited = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            waited = attempt.wait() => Some(waited),
        };
        InApp::Done(match waited {
            None => {
                attempt.cancel().await;
                // Too late for a login that is through: what runs on the
                // credential has to hear of it.
                if attempt.stored() {
                    Outcome::Succeeded
                } else {
                    Outcome::Cancelled
                }
            }
            Some(Ok(report)) if report.state == AuthState::SignedOut => {
                Outcome::Known(SignInFailure::StillSignedOut, STILL_SIGNED_OUT.to_owned())
            }
            Some(Ok(_)) => Outcome::Succeeded,
            Some(Err(err)) => Outcome::Failed(err.to_string()),
        })
    }

    async fn in_terminal(
        &self,
        generation: u64,
        launch: &ResolvedLaunch,
        remote: bool,
        cancel: &CancellationToken,
    ) -> (Outcome, bool) {
        let kind = launch.instance.kind();
        let command = catalog::record(kind).and_then(|record| {
            SignInCommand::for_launch(record, launch, remote, self.parts.terminal_cwd.clone())
        });
        let Some(command) = command else {
            let failed = Outcome::Known(SignInFailure::NoSignIn, no_sign_in(kind));
            return (failed, false);
        };
        let line = match driver::registry::factory_for(kind) {
            Some(factory) => factory.command_line(launch).await,
            None => Ok(None),
        };
        let (command, _files) = match line {
            Ok(Some(line)) => (command.run_by(&line.spec), Some(line.files)),
            Ok(None) => (command, None),
            Err(err) => return (Outcome::Failed(err.to_string()), false),
        };
        // Only now: a factory may have found the program itself.
        if not_found(&command.program) {
            return (not_installed(kind), false);
        }
        if cancel.is_cancelled() {
            return (Outcome::Cancelled, false);
        }
        // No flow of this instance runs, so a terminal left under its id is
        // an earlier sign-in's: close it first.
        self.parts.terminal.close(&command.terminal_id);
        if let Err(err) = self.parts.terminal.spawn(&command) {
            return (Outcome::Failed(err), false);
        }
        let shown = command.display();
        self.update(&launch.instance, generation, |entry| {
            entry.flow.phase = SignInPhase::Waiting;
            entry.flow.interaction = Some(SignInInteraction::Terminal { command: shown });
        });
        let exit = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            exit = self.parts.terminal.wait_exit(&command.terminal_id) => Some(exit),
        };
        let code = match exit {
            None => {
                self.parts.terminal.close(&command.terminal_id);
                return (Outcome::Cancelled, false);
            }
            Some(TerminalExit::Gone) => return (Outcome::Cancelled, false),
            Some(TerminalExit::Exited(code)) => code,
        };
        self.update(&launch.instance, generation, |entry| {
            entry.flow.phase = SignInPhase::Verifying;
        });
        let state = self.parts.readiness.refresh(&launch.instance).await;
        let outcome = match code {
            Some(0) if state == AuthState::SignedOut => {
                Outcome::Known(SignInFailure::StillSignedOut, STILL_SIGNED_OUT.to_owned())
            }
            Some(0) => Outcome::Succeeded,
            Some(code) => Outcome::Known(
                SignInFailure::CommandFailed,
                format!("the sign-in command exited with code {code}"),
            ),
            None => Outcome::Known(SignInFailure::CommandFailed, NO_EXIT_CODE.to_owned()),
        };
        (outcome, true)
    }
}

/// Wait for `gate`, or `None` once the flow is cancelled.
async fn acquire(
    gate: Arc<tokio::sync::Mutex<()>>,
    cancel: &CancellationToken,
) -> Option<OwnedMutexGuard<()>> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        turn = gate.lock_owned() => Some(turn),
    }
}

fn no_sign_in(kind: AgentType) -> String {
    format!("{kind} has no sign-in Codeg can run")
}

/// Whether `program` is only a name ([`resolve`]). The locator has looked
/// wherever a launch does, so a terminal would only say that there is no such
/// command, or run another program of that name (Antigravity's IDE).
fn not_found(program: &Path) -> bool {
    program.parent().is_none_or(|dir| dir.as_os_str().is_empty())
}

fn not_installed(kind: AgentType) -> Outcome {
    Outcome::Known(
        SignInFailure::NotInstalled,
        format!("Codeg found no {kind} it can run; install or update it first"),
    )
}

fn is_final(phase: SignInPhase) -> bool {
    matches!(
        phase,
        SignInPhase::Succeeded | SignInPhase::Failed | SignInPhase::Cancelled
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
