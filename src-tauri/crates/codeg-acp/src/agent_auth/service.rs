//! [`SignInService`]: one sign-in flow per instance, driven through the
//! kind's [`AccountLogin`] or, without one, the terminal sign-in (never for
//! Codex).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, CredentialBinding, OtherSignIn, ResolvedLaunch, SignInFailure,
    SignInFlow,
    SignInInteraction, SignInPhase,
};
use codeg_protocol::models::agent::AgentType;
use tokio::sync::{oneshot, OwnedMutexGuard};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::hooks::{
    CredentialsChanged, ExecutableLocator, InstalledCredentials, InstalledLocator,
    InstalledReadiness, LoginCheck, ReadinessRefresh, SignedIn, StillGivenUp,
};
use super::origin::ClientOrigin;
use super::output;
use super::sign_out;
use super::terminal::{PtyTerminal, SignInCommand, TerminalExit, TerminalSpawner};
use crate::agents::catalog;
use crate::agents::resolver::LaunchCommand;
use crate::commands::acp::{make_home, resolve_launch_for_instance};
use crate::db::AppDatabase;
use crate::driver::{self, AccountLogin, AuthReport, DriverError, LoginAttempt};
use crate::sources::own::LoginFiles;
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

/// How long a sign-in may take, waiting for its turn included: nobody may be
/// there to finish it.
const LIMIT: Duration = Duration::from_secs(15 * 60);
/// How often a login that a terminal is to bring is looked for.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How often a terminal's output is read until the link is in it.
const READ_EVERY: Duration = Duration::from_millis(500);

const REMOTE_BROWSER: &str = "the agent offered a browser sign-in to a client on another device";
const STILL_SIGNED_OUT: &str = "the agent still reports being signed out";
const NO_EXIT_CODE: &str = "the sign-in command ended without an exit code";
const TOO_LATE: &str = "nobody finished the sign-in in time";
const CUT_OFF: &str = "the sign-in was cut off";
const CANNOT_TELL: &str = "the agent ended, and doesn't say whether it is signed in";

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
    data_dir: PathBuf,
    emitter: EventEmitter,
}

#[async_trait]
impl SignedIn for DbSources {
    async fn signed_in(&self, instance: &AgentInstanceId) -> Result<(), String> {
        crate::commands::sources::signed_in(&self.db, &self.emitter, instance)
            .await
            .map_err(|err| err.to_string())
    }

    async fn given_up(&self, instance: &AgentInstanceId, still: StillGivenUp<'_>) {
        let (db, emitter) = (&self.db, &self.emitter);
        crate::commands::sources::given_up(db, emitter, &self.data_dir, instance, still).await;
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
    pub check: Arc<dyn LoginCheck>,
    pub credentials: Arc<dyn CredentialsChanged>,
    /// The terminal sign-in's working folder.
    pub terminal_cwd: PathBuf,
    /// How long a sign-in may take, and how long one that failed is kept to be
    /// tried again.
    pub limit: Duration,
    /// How often a login that a terminal is to bring is looked for.
    pub look_every: Duration,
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
    /// The user says that it is done.
    confirmed: CancellationToken,
    /// The credential it signs in to, once that is known.
    binding: Option<CredentialBinding>,
    /// Cancelled once nothing of the flow runs any more, its hooks included.
    ended: CancellationToken,
    /// The in-app attempt, while it waits.
    attempt: Option<Arc<dyn LoginAttempt>>,
}

impl FlowEntry {
    fn is(&self, id: Option<u64>) -> bool {
        id.is_none_or(|id| id == self.generation)
    }

    fn goes_on(&self) -> bool {
        !is_final(self.flow.phase)
    }

    /// Something of it runs once more, until the answer is [`Again::done`].
    fn runs_again(&mut self) -> Again {
        let ended = CancellationToken::new();
        let before = std::mem::replace(&mut self.ended, ended.clone());
        Again {
            before,
            _ends: ended.drop_guard(),
        }
    }

    /// Show how it ended.
    fn end(&mut self, outcome: Outcome) {
        self.attempt = None;
        let (phase, error, failure) = match outcome {
            Outcome::Succeeded => (SignInPhase::Succeeded, None, None),
            Outcome::Failed(message) => (SignInPhase::Failed, Some(message), None),
            Outcome::Known(failure, message) => {
                (SignInPhase::Failed, Some(message), Some(failure))
            }
            Outcome::Cancelled => (SignInPhase::Cancelled, None, None),
        };
        self.flow.phase = phase;
        self.flow.error = error;
        self.flow.failure = failure;
        self.flow.waiting_for = None;
        self.flow.can_confirm = failure == Some(SignInFailure::CannotTell);
    }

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

/// More of a flow that had ended, while what ran of it before may still look at
/// the account's folder.
struct Again {
    before: CancellationToken,
    _ends: DropGuard,
}

impl Again {
    /// This part is done; the flow is once the one before is too.
    async fn done(self) {
        self.before.cancelled().await;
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

/// What a flow runs by.
struct Run {
    generation: u64,
    method: Method,
    remote: bool,
    cancel: CancellationToken,
    confirmed: CancellationToken,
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
            data_dir: data_dir.clone(),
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
            check: Arc::new(LoginFiles),
            credentials: Arc::new(InstalledCredentials),
            terminal_cwd: data_dir,
            limit: LIMIT,
            look_every: LOOK_EVERY,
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
                // Not from 0: a page from before a restart names none of
                // this one's.
                next_generation: AtomicU64::new(now_in_millis()),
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
        let confirmed = CancellationToken::new();
        let ended = CancellationToken::new();
        // Whichever way it ends, a start that is given up on included.
        let ends = ended.clone().drop_guard();
        let starting = SignInFlow {
            instance: instance.clone(),
            id: generation,
            phase: SignInPhase::Starting,
            interaction: None,
            error: None,
            failure: None,
            waiting_for: None,
            can_confirm: false,
        };
        {
            let mut flows = self.inner.flows();
            if let Some(entry) = flows.get(&instance) {
                if entry.goes_on() {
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
                    confirmed: confirmed.clone(),
                    binding: None,
                    ended,
                    attempt: None,
                },
            );
        }
        let inner = self.inner.clone();
        let run = Run {
            generation,
            method,
            remote,
            cancel,
            confirmed,
        };
        let (answer, answered) = oneshot::channel();
        // From here on it is the service's: whoever asked for it may be gone
        // before the launch is known.
        tokio::spawn(async move {
            let _ends = ends;
            match inner.parts.resolver.resolve(&instance).await {
                Ok(launch) => {
                    let flow = inner.update(&instance, generation, |entry| {
                        entry.binding = Some(launch.credential_binding.clone());
                    });
                    let _ = answer.send(Ok(flow.unwrap_or(starting)));
                    inner.run(launch, run).await;
                }
                Err(message) => {
                    let ended = inner.update(&instance, generation, |entry| {
                        entry.end(Outcome::Failed(message.clone()));
                    });
                    let _ = answer.send(Err(SignInError::Resolve(message)));
                    if ended.is_some() {
                        inner.forget_later(instance, generation);
                    }
                }
            }
        });
        answered
            .await
            .unwrap_or_else(|_| Err(SignInError::Resolve(CUT_OFF.to_owned())))
    }

    /// Hand a pasted code to the running in-app sign-in. The code is claimed
    /// atomically (`Waiting → Verifying`): while one is being checked,
    /// another submission is refused ([`SignInError::CodeInFlight`]). A
    /// refused code puts the flow back to `Waiting` with the agent's message,
    /// ready for another, with a new link where the agent takes one code for
    /// each. The code is never logged.
    ///
    /// `id`: the flow the page shows ([`SignInFlow::id`]); one that isn't the
    /// running one is refused.
    #[codeg_macros::boxed_async]
    pub async fn submit_code(
        &self,
        instance: &AgentInstanceId,
        id: Option<u64>,
        code: &str,
    ) -> Result<SignInFlow, SignInError> {
        let (generation, attempt) = self.inner.claim_code(instance, id)?;
        match attempt.submit_code(code).await {
            Ok(()) => self
                .flow(instance)
                .ok_or_else(|| SignInError::NotRunning(instance.clone())),
            Err(err) => {
                let message = err.to_string();
                let renewed = attempt.renewed();
                self.inner.update(instance, generation, |entry| {
                    if entry.flow.phase == SignInPhase::Verifying {
                        entry.flow.phase = SignInPhase::Waiting;
                        entry.flow.error = Some(message.clone());
                        if renewed.is_some() {
                            entry.flow.interaction = renewed;
                        }
                    }
                });
                Err(SignInError::Code(message))
            }
        }
    }

    /// Cancel the instance's running sign-in (the attempt is cancelled, the
    /// terminal closed); the flow ends `Cancelled`. One that failed is let go
    /// of: nobody can say any more that it is done. Nothing when there is none,
    /// or another one than `id`.
    pub fn cancel(&self, instance: &AgentInstanceId, id: Option<u64>) {
        let failed = {
            let flows = self.inner.flows();
            let Some(entry) = flows.get(instance).filter(|entry| entry.is(id)) else {
                return;
            };
            if entry.goes_on() {
                entry.cancel.cancel();
                return;
            }
            (entry.flow.phase == SignInPhase::Failed).then_some(entry.generation)
        };
        let Some(generation) = failed else {
            return;
        };
        if let Some(ends) = self.inner.let_go(instance, generation) {
            let (inner, instance) = (self.inner.clone(), instance.clone());
            tokio::spawn(async move {
                inner.give_up(&instance, generation).await;
                ends.done().await;
            });
        }
    }

    /// The user says that the sign-in is done, where Codeg can't tell
    /// ([`SignInFlow::can_confirm`]): it is.
    #[codeg_macros::boxed_async]
    pub async fn confirm(
        &self,
        instance: &AgentInstanceId,
        id: Option<u64>,
    ) -> Result<SignInFlow, SignInError> {
        let not_running = || SignInError::NotRunning(instance.clone());
        let (generation, binding, ends) = {
            let mut flows = self.inner.flows();
            let entry = flows
                .get_mut(instance)
                .filter(|entry| entry.is(id) && entry.flow.can_confirm)
                .ok_or_else(not_running)?;
            if entry.goes_on() {
                entry.confirmed.cancel();
                return Ok(entry.flow.clone());
            }
            // Said once: nobody else says it, or lets go of it, meanwhile.
            entry.flow.phase = SignInPhase::Verifying;
            entry.flow.can_confirm = false;
            self.inner.publish(&entry.flow);
            (entry.generation, entry.binding.clone(), entry.runs_again())
        };
        // Whoever said it may be gone before it is written down.
        let (inner, of) = (self.inner.clone(), instance.clone());
        let (answer, settled) = oneshot::channel();
        tokio::spawn(async move {
            let done = inner.parts.sources.signed_in(&of).await;
            let flow = inner.update(&of, generation, |entry| {
                entry.end(match done {
                    Ok(()) => Outcome::Succeeded,
                    Err(message) => Outcome::Failed(message),
                });
            });
            let phase = flow.as_ref().map(|flow| flow.phase);
            if phase == Some(SignInPhase::Succeeded) {
                inner.parts.readiness.refresh(&of, true).await;
                if let Some(binding) = binding {
                    inner.parts.credentials.on_credentials_changed(&binding);
                }
            } else if flow.is_some() {
                inner.forget_later(of, generation);
            }
            let _ = answer.send(flow);
            ends.done().await;
        });
        settled.await.ok().flatten().ok_or_else(not_running)
    }

    /// End what the driver of `kind` keeps running in `home`, which is about to
    /// go ([`AccountLogin::leave`]).
    pub async fn leave(&self, kind: AgentType, home: &Path) {
        let login = lock(&self.inner.logins).get(&kind).cloned();
        if let Some(login) = login {
            login.leave(home).await;
        }
    }

    /// The sign-ins of `kind` that go on, or ended last; and whether each uses
    /// this computer's browser and would be ended by another one that does.
    pub fn flows_of(&self, kind: AgentType) -> Vec<(SignInFlow, bool)> {
        let exclusive = lock(&self.inner.exclusive).contains_key(&kind);
        let flows = self.inner.flows();
        let of_kind = flows.values().filter(|entry| entry.flow.instance.kind() == kind);
        of_kind
            .map(|entry| (entry.flow.clone(), exclusive && !entry.remote && entry.goes_on()))
            .collect()
    }

    /// [`Self::cancel`], and wait until the sign-in has let go of the
    /// account's folder: whoever removes that does so after it.
    #[codeg_macros::boxed_async]
    pub async fn cancel_and_wait(&self, instance: &AgentInstanceId) {
        self.cancel(instance, None);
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
        self.cancel(&launch.instance, None);
        let gate = self.inner.credential_gate(&launch.credential_binding);
        let _turn = gate.lock_owned().await;
        let done = sign_out::sign_out(launch).await;
        self.inner
            .parts
            .credentials
            .on_credentials_changed(&launch.credential_binding);
        done.map_err(SignInError::SignOut)
    }

    /// Have readiness look at `instance` again, whatever was wrong before.
    pub(crate) async fn look_again(&self, instance: &AgentInstanceId) {
        self.inner.parts.readiness.refresh(instance, true).await;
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
        id: Option<u64>,
    ) -> Result<(u64, Arc<dyn LoginAttempt>), SignInError> {
        let mut flows = self.flows();
        let entry = flows
            .get_mut(instance)
            .filter(|entry| entry.goes_on() && entry.is(id))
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
    async fn run(self: Arc<Self>, launch: ResolvedLaunch, run: Run) {
        let instance = launch.instance.clone();
        let generation = run.generation;
        let too_late = Arc::new(AtomicBool::new(false));
        let timer = tokio::spawn({
            let (too_late, cancel) = (too_late.clone(), run.cancel.clone());
            let limit = self.parts.limit;
            async move {
                tokio::time::sleep(limit).await;
                too_late.store(true, Ordering::SeqCst);
                cancel.cancel();
            }
        });
        // The gates stay held until the hooks below ran, so the next sign-in
        // on this credential starts after the restarts were asked for.
        let turns = self.take_turns(&launch, &run).await;
        let outcome = match turns {
            Some(_) => self.sign_in(&launch, &run).await,
            None => Outcome::Cancelled,
        };
        timer.abort();
        let outcome = match outcome {
            Outcome::Cancelled if too_late.load(Ordering::SeqCst) => {
                Outcome::Known(SignInFailure::TimedOut, TOO_LATE.to_owned())
            }
            outcome => outcome,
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
        let given_up = matches!(
            outcome,
            Outcome::Cancelled | Outcome::Known(SignInFailure::TimedOut, _)
        );
        let to_try_again = !given_up && !matches!(outcome, Outcome::Succeeded);
        let updated = self.update(&instance, generation, |entry| entry.end(outcome));
        // Whatever the ending, readiness looks again. A flow another one
        // replaced changed nothing, and the new one is waiting for its turn.
        if updated.is_some() || succeeded {
            self.parts.readiness.refresh(&instance, succeeded).await;
        }
        if succeeded {
            self.parts
                .credentials
                .on_credentials_changed(&launch.credential_binding);
        }
        if updated.is_some() && given_up {
            self.give_up(&instance, generation).await;
        }
        drop(turns);
        if updated.is_some() && to_try_again {
            self.forget_later(instance, generation);
        }
    }

    /// Nothing is left of a login that was being added with flow `generation`,
    /// unless another sign-in began at it since.
    async fn give_up(&self, instance: &AgentInstanceId, generation: u64) {
        let still = || {
            self.flows()
                .get(instance)
                .is_none_or(|entry| entry.generation == generation)
        };
        self.parts.sources.given_up(instance, &still).await;
    }

    /// A flow that failed is over for good. `None`: it was another one. What is
    /// left to do for it goes on until the answer is [`Again::done`].
    fn let_go(&self, instance: &AgentInstanceId, generation: u64) -> Option<Again> {
        let mut flows = self.flows();
        let entry = flows.get_mut(instance).filter(|entry| {
            entry.generation == generation && entry.flow.phase == SignInPhase::Failed
        });
        let entry = entry?;
        entry.end(Outcome::Cancelled);
        self.publish(&entry.flow);
        Some(entry.runs_again())
    }

    /// One that failed can be tried again for a while; then nothing is left of
    /// a login that was being added.
    fn forget_later(self: &Arc<Self>, instance: AgentInstanceId, generation: u64) {
        let inner = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(inner.parts.limit).await;
            if let Some(ends) = inner.let_go(&instance, generation) {
                inner.give_up(&instance, generation).await;
                ends.done().await;
            }
        });
    }

    /// Wait for the kind's gate (an exclusive kind, signed in with the browser
    /// here) and then the credential's; `None` once the flow is cancelled
    /// meanwhile.
    async fn take_turns(&self, launch: &ResolvedLaunch, run: &Run) -> Option<Turns> {
        let kind = launch.instance.kind();
        let kind_gate = if run.remote {
            None
        } else {
            lock(&self.exclusive).get(&kind).cloned()
        };
        let kind_turn = match kind_gate {
            Some(gate) => Some(acquire(gate, &run.cancel).await?),
            None => None,
        };
        let gate = self.credential_gate(&launch.credential_binding);
        if let Ok(turn) = gate.clone().try_lock_owned() {
            return Some((kind_turn, turn));
        }
        let before = self.signing_in_to(&launch.credential_binding, &launch.instance);
        self.update(&launch.instance, run.generation, |entry| {
            entry.flow.waiting_for = before;
        });
        let binding_turn = acquire(gate, &run.cancel).await?;
        self.update(&launch.instance, run.generation, |entry| {
            entry.flow.waiting_for = None;
        });
        Some((kind_turn, binding_turn))
    }

    /// The other source whose sign-in to `binding` goes on.
    fn signing_in_to(
        &self,
        binding: &CredentialBinding,
        beside: &AgentInstanceId,
    ) -> Option<OtherSignIn> {
        let flows = self.flows();
        let others = flows.iter().filter(|(instance, entry)| {
            *instance != beside && entry.goes_on() && entry.binding.as_ref() == Some(binding)
        });
        // One that has its turn, before one that waits as well.
        others
            .min_by_key(|(_, entry)| (entry.flow.waiting_for.is_some(), entry.generation))
            .map(|(instance, entry)| OtherSignIn {
                instance: instance.clone(),
                id: entry.generation,
            })
    }

    fn credential_gate(&self, binding: &CredentialBinding) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.bindings)
            .entry(binding.clone())
            .or_default()
            .clone()
    }

    /// The flow, once its turn came, up to its outcome.
    async fn sign_in(&self, launch: &ResolvedLaunch, run: &Run) -> Outcome {
        let kind = launch.instance.kind();
        if run.method != Method::Terminal {
            let login = lock(&self.logins).get(&kind).cloned();
            if let Some(login) = login {
                if not_found(&launch.program) {
                    return not_installed(kind);
                }
                match self.in_app(login.as_ref(), launch, run).await {
                    InApp::Done(outcome) => return outcome,
                    InApp::Unsupported => {}
                }
            }
        }
        if IN_APP_ONLY.contains(&kind) {
            return Outcome::Known(SignInFailure::NoSignIn, no_sign_in(kind));
        }
        self.in_terminal(launch, run).await
    }

    async fn in_app(
        &self,
        login: &dyn AccountLogin,
        launch: &ResolvedLaunch,
        run: &Run,
    ) -> InApp {
        let (remote, cancel) = (run.remote, &run.cancel);
        let begun = tokio::select! {
            biased;
            _ = cancel.cancelled() => return InApp::Done(Outcome::Cancelled),
            begun = login.begin(launch, remote) => begun,
        };
        let start = match begun {
            Ok(start) => start,
            Err(DriverError::Unsupported { .. }) => return InApp::Unsupported,
            Err(DriverError::SignIn { why, message }) if why != SignInFailure::Unknown => {
                return InApp::Done(Outcome::Known(why, message))
            }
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
        self.update(&launch.instance, run.generation, |entry| {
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

    /// The agent's own command in Codeg's terminal. That ends with the command,
    /// with a login that comes to be there while it runs on, or with the user
    /// saying so.
    async fn in_terminal(&self, launch: &ResolvedLaunch, run: &Run) -> Outcome {
        let kind = launch.instance.kind();
        let record = catalog::record(kind);
        let command = record.and_then(|record| {
            SignInCommand::for_launch(record, launch, run.remote, self.parts.terminal_cwd.clone())
        });
        let Some(command) = command else {
            return Outcome::Known(SignInFailure::NoSignIn, no_sign_in(kind));
        };
        let line = match driver::registry::factory_for(kind) {
            Some(factory) => factory.command_line(launch).await,
            None => Ok(None),
        };
        let (command, _files) = match line {
            Ok(Some(line)) => (command.run_by(&line.spec), Some(line.files)),
            Ok(None) => (command, None),
            Err(err) => return Outcome::Failed(err.to_string()),
        };
        // Only now: a factory may have found the program itself.
        if not_found(&command.program) {
            return not_installed(kind);
        }
        let before = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => return Outcome::Cancelled,
            before = self.parts.check.look(launch) => before,
        };
        // No flow of this instance runs, so a terminal left under its id is
        // an earlier sign-in's: close it first.
        self.parts.terminal.close(&command.terminal_id);
        if let Err(err) = self.parts.terminal.spawn(&command) {
            return Outcome::Failed(err);
        }
        let shown = command.display();
        let asks = command.asks_provider.is_some();
        self.update(&launch.instance, run.generation, |entry| {
            entry.flow.phase = SignInPhase::Waiting;
            entry.flow.interaction = Some(SignInInteraction::Terminal {
                command: shown,
                url: None,
                user_code: None,
                asks,
            });
            // Where there was a login, or nobody knows, a new one doesn't show.
            entry.flow.can_confirm = before.state != AuthState::SignedOut;
        });
        let login = record.and_then(|record| record.login.as_ref());
        let code_pattern = login.and_then(|login| login.code_pattern.as_deref());
        let ended = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => InTerminal::Cancelled,
            _ = run.confirmed.cancelled() => InTerminal::SignedIn,
            _ = self.login_comes(launch, &before) => InTerminal::SignedIn,
            exit = self.parts.terminal.wait_exit(&command.terminal_id) => InTerminal::Ended(exit),
            never = self.show_output(&launch.instance, run.generation, &command.terminal_id, code_pattern) => match never {},
        };
        let code = match ended {
            InTerminal::Cancelled => {
                self.parts.terminal.close(&command.terminal_id);
                return Outcome::Cancelled;
            }
            InTerminal::SignedIn => {
                self.parts.terminal.close(&command.terminal_id);
                return Outcome::Succeeded;
            }
            InTerminal::Ended(TerminalExit::Gone) => return Outcome::Cancelled,
            InTerminal::Ended(TerminalExit::Exited(code)) => code,
        };
        self.update(&launch.instance, run.generation, |entry| {
            entry.flow.phase = SignInPhase::Verifying;
            entry.flow.can_confirm = false;
        });
        let mut now = self.parts.check.look(launch).await;
        let whole_app = login.is_some_and(|login| login.whole_app);
        if whole_app && is_new_login(&before, &now) {
            // As while it ran: once more, its files written.
            let again = async {
                tokio::time::sleep(self.parts.look_every).await;
                self.parts.check.look(launch).await
            };
            now = tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Outcome::Cancelled,
                again = again => again,
            };
        }
        let signed_out = now.state == AuthState::SignedOut;
        // Leaving the whole agent, or its setup, well or not says nothing
        // about a login.
        if whole_app {
            return if is_new_login(&before, &now) {
                Outcome::Succeeded
            } else if signed_out {
                Outcome::Known(SignInFailure::StillSignedOut, STILL_SIGNED_OUT.to_owned())
            } else {
                Outcome::Known(SignInFailure::CannotTell, CANNOT_TELL.to_owned())
            };
        }
        match code {
            Some(0) if signed_out => {
                Outcome::Known(SignInFailure::StillSignedOut, STILL_SIGNED_OUT.to_owned())
            }
            Some(0) => Outcome::Succeeded,
            Some(code) => Outcome::Known(
                SignInFailure::CommandFailed,
                format!("the sign-in command exited with code {code}"),
            ),
            None => Outcome::Known(SignInFailure::CommandFailed, NO_EXIT_CODE.to_owned()),
        }
    }

    /// Until there is another login than `before`, and the same one still a
    /// look later, its files written. The same account signed in again looks
    /// like a session's refresh of its token, which is no sign-in: that one is
    /// told by the command's end or by the user.
    async fn login_comes(&self, launch: &ResolvedLaunch, before: &AuthReport) {
        let check = &self.parts.check;
        let mut stamp = check.stamp(launch).await;
        let mut seen = false;
        loop {
            tokio::time::sleep(self.parts.look_every).await;
            let now = check.stamp(launch).await;
            let still = now == stamp;
            if still && !seen {
                continue;
            }
            stamp = now;
            let is_new = is_new_login(before, &check.look(launch).await);
            if is_new && seen && still {
                return;
            }
            seen = is_new;
        }
    }

    /// Put the page and the code that the terminal shows into the flow, once
    /// they are there.
    async fn show_output(
        &self,
        instance: &AgentInstanceId,
        generation: u64,
        terminal_id: &str,
        code_pattern: Option<&str>,
    ) -> std::convert::Infallible {
        let code = code_pattern.and_then(output::code_matcher);
        let mut last = output::Shown::default();
        loop {
            tokio::time::sleep(READ_EVERY.min(self.parts.look_every)).await;
            let Some((text, cols)) = self.parts.terminal.output(terminal_id) else {
                continue;
            };
            let shown = output::read(&text, cols, code.as_ref());
            if shown.url.is_none() || shown == last {
                continue;
            }
            last = shown.clone();
            self.update(instance, generation, |entry| {
                if let Some(SignInInteraction::Terminal { url, user_code, .. }) =
                    &mut entry.flow.interaction
                {
                    *url = shown.url;
                    *user_code = shown.user_code;
                }
            });
            if code.is_none() || last.user_code.is_some() {
                // Nothing more to find: the terminal's end is somebody else's.
                std::future::pending::<()>().await;
            }
        }
    }
}

/// How a sign-in in the terminal ended.
enum InTerminal {
    Cancelled,
    SignedIn,
    Ended(TerminalExit),
}

/// Whether `now` is a login that wasn't there `before`. One that couldn't be
/// read before may have been there: a session writes its token again, too.
fn is_new_login(before: &AuthReport, now: &AuthReport) -> bool {
    let accounts = before.account.as_ref().zip(now.account.as_ref());
    now.state == AuthState::SignedIn
        && (before.state == AuthState::SignedOut
            || accounts.is_some_and(|(one, other)| one != other))
}

fn now_in_millis() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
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
