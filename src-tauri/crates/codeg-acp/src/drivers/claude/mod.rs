//! Claude Code stream-json driver (DESIGN §3.3, §16.2).
//! `mod.rs` is task D6's, wired up by D7.
//!
//! One `claude` process per session, spoken to over stdio in stream-json:
//!
//! - [`launch`] builds the process's argv, environment and private files
//!   from the instance's [`ResolvedLaunch`] and the session plan (new,
//!   resume, fork, resume at a message; permission mode, deny rules,
//!   instructions, MCP servers).
//! - [`transport`] starts it, frames its stdio as JSONL, classifies stdout
//!   and ends it (stdin → 2 s → `SIGTERM` → 5 s → `SIGKILL`).
//! - [`control`] is the control protocol both ways (`initialize`,
//!   `interrupt`, `set_*`, …; the CLI's `can_use_tool`, `hook_callback`, …).
//! - [`turn`] (D7) runs prompts, steers and turns over the stream
//!   messages, [`items`] maps them to items and [`limits`] classifies how
//!   they fail; [`requests`] and [`options`] (D8) answer the CLI's requests
//!   and follow and set options; [`trust`] (D9) keeps servers nobody
//!   approved from starting, [`rewind`] (D9) forks and rewinds, [`auth`]
//!   (D9) reads and starts sign-ins; [`mcp_command`], [`plugin_command`] and
//!   [`status_command`] run `/mcp`, `/plugin` and `/status`, [`notices`]
//!   words what the user is told beside the reply (G2), and
//!   [`idle_compaction`] compacts a long conversation left alone; the rest
//!   (D8) are the kind's extras.
//!
//! [`ClaudeDriver::initialize`] starts nothing: the CLI's argv depends on the
//! session, so the process starts in `new_session` / `resume_session` /
//! `load_session`, which send the control `initialize` and check the CLI's
//! version against the catalog floor. A run that fails to start (a resume
//! target that isn't there) reports its `result` before any `initialize`
//! answer and exits; that result is the failure reported (§16.9).
//!
//! A fork (and a rewind on a CLI without the native request) replaces the
//! process: the driver goes on, on the same generation, with the new one.
//!
//! What this driver declares is the catalog's static capabilities narrowed
//! to what it implements: steering by injection, background task control,
//! fork at any turn and rewind with files; no goal; no `compact` (the
//! controller's `Compacting::compact` names no turn, and the CLI's
//! `/compact` runs as one, which only a prompt may open).

pub mod auth;
mod compaction;
pub mod control;
mod idle_compaction;
pub mod items;
pub mod launch;
pub mod limits;
pub mod mcp_command;
pub mod notices;
pub mod options;
pub mod plugin_command;
pub mod remote_control;
pub mod requests;
pub mod rewind;
mod schedule;
pub mod status_command;
pub mod suggestions;
pub mod transport;
pub mod trust;
pub mod turn;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, ConfigOption, DispatchOutcome, Failure, FailureClass, ForkSupport,
    InitialOption, InitialOptionResult, ItemId, OptionValue, RequestAnswer, RequestId,
    ResolvedLaunch, RewindSupport, SessionCapabilities, SetterOutcome, SteerOutcome, SteeringMode,
};
use codeg_protocol::models::agent::AgentType;
use futures::future::{self, BoxFuture, FutureExt, Shared};
use serde_json::json;
use tokio::runtime::Handle;
use tokio::sync::{oneshot, watch};

use self::control::{check_version, ControlChannel, InitializeRequest, InitializeResponse};
use self::launch::{
    codeg_mcp_allowed_tools, new_files_dir, replaced_tools, ClaudeLaunch, ClaudeSessionPlan,
    ConfigDirTranscripts, LaunchFiles, SessionStart, StartArgs, CONFIG_DIR_VAR, ENTRYPOINT_VAR,
};
use self::limits::LimitContext;
use self::options::Options;
use self::requests::Requests;
use self::transport::{
    ClaudeSpawner, FrameRouter, MessageKind, Outbox, ProcessExit, ProcessSpawner, ResultMessage,
    StdoutFrame, Transport,
};
use self::turn::{TurnSetup, TurnState};
use crate::acp::stderr_tail::StderrTail;
use crate::driver::shell::SessionTarget;
use crate::driver::{
    AgentDriver, Dispatch, DriverContext, DriverError, DriverFactory, Fence, Forked, Forking,
    Initialized, McpServer, OpenSession, OptionProbe, ResumeSession, Rewinding,
    SessionOpened, Steering, StopVerdict, TaskControl,
};
use crate::drivers::unknown::Unknowns;
use crate::drivers::{error_output, safety_checks};
use crate::trust::claude::ClaudeTrustStore;

/// The id of the permission-mode option, as an initial option
/// (`--permission-mode`).
pub const MODE_OPTION_ID: &str = "mode";

/// How much stderr a failure to start quotes.
const STDERR_LINES: usize = 20;
const STDERR_BYTES: usize = 4 * 1024;

/// The mutexes here guard plain data; a poisoned one is used as is.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What this driver declares: the catalog's static capabilities, narrowed
/// to what is implemented.
pub fn declared() -> SessionCapabilities {
    let mut capabilities = crate::agents::catalog::static_caps(AgentType::ClaudeCode);
    capabilities.fork = ForkSupport::Checkpoint;
    capabilities.rewind = RewindSupport::Files;
    capabilities.compact = false;
    capabilities.steering = SteeringMode::Inject;
    capabilities.goal = false;
    capabilities.async_tasks = true;
    capabilities
}

/// Where each launch's private files go by default: a directory of its own
/// under Codeg's data dir, next to the ACP transcripts.
pub fn default_files_root() -> PathBuf {
    crate::paths::codeg_acp_transcripts_root().with_file_name("claude-launch")
}

/// Remove the launch files a crash or a kill left there. For the start of the
/// app; what this process or another running one uses stays.
pub fn sweep_launch_files() {
    launch::remove_left_behind(&default_files_root());
}

/// The Claude driver factory, as registered.
pub fn factory() -> Arc<dyn DriverFactory> {
    let files_root = default_files_root();
    // The files root sits right in Codeg's data dir, where the trust store
    // keeps its index of answered folders.
    let data_dir = files_root.parent().unwrap_or(&files_root).to_path_buf();
    Arc::new(ClaudeFactory::new(
        Arc::new(ProcessSpawner),
        files_root,
        std::env::var(ENTRYPOINT_VAR).ok(),
        trust::process_store(&data_dir),
    ))
}

// ---------------------------------------------------------------------------
// Factory.
// ---------------------------------------------------------------------------

struct ClaudeHost {
    spawner: Arc<dyn ClaudeSpawner>,
    files_root: PathBuf,
    /// The `CLAUDE_CODE_ENTRYPOINT` Codeg runs with, if any.
    inherited_entrypoint: Option<String>,
    /// Which of a folder's `.mcp.json` servers were approved.
    trust: ClaudeTrustStore,
}

pub struct ClaudeFactory {
    host: Arc<ClaudeHost>,
}

impl ClaudeFactory {
    /// A factory starting Claude through `spawner`, writing each launch's
    /// files in a directory of its own under `files_root`, with the
    /// folder's servers `trust` says are approved.
    pub fn new(
        spawner: Arc<dyn ClaudeSpawner>,
        files_root: PathBuf,
        inherited_entrypoint: Option<String>,
        trust: ClaudeTrustStore,
    ) -> Self {
        Self {
            host: Arc::new(ClaudeHost {
                spawner,
                files_root,
                inherited_entrypoint,
                trust,
            }),
        }
    }
}

#[async_trait]
impl DriverFactory for ClaudeFactory {
    fn declared(&self) -> SessionCapabilities {
        declared()
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        Ok(Arc::new(ClaudeDriver::new(
            fence,
            launch,
            ctx,
            Arc::clone(&self.host),
        )))
    }
}

// ---------------------------------------------------------------------------
// Session.
// ---------------------------------------------------------------------------

/// One running Claude session: its process, control channel and turn state.
pub struct ClaudeSession {
    session_id: String,
    /// The transcript segment live item ids are keyed under (`s0`, or
    /// `s<move seq>` after a move): `OpenSession::segment`.
    segment: String,
    /// What it was opened with, for a process that takes it over.
    open: OpenSession,
    /// The source it runs on.
    instance: AgentInstanceId,
    /// The runtime its process was started on; its shutdown runs there.
    runtime: Handle,
    launch: ClaudeLaunch,
    /// The arguments every CLI of the source is started with.
    source_args: Vec<String>,
    /// Starts another CLI on what the session runs on.
    spawner: Arc<dyn ClaudeSpawner>,
    transport: Transport,
    control: Arc<ControlChannel>,
    turn: Arc<TurnState>,
    requests: Arc<Requests>,
    options: Arc<Options>,
    files: Mutex<Option<LaunchFiles>>,
    initialize: OnceLock<InitializeResponse>,
}

impl std::fmt::Debug for ClaudeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeSession")
            .field("session_id", &self.session_id)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl ClaudeSession {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The segment label the session's item ids are keyed under.
    pub fn segment(&self) -> &str {
        &self.segment
    }

    /// What it was started with.
    pub fn launch(&self) -> &ClaudeLaunch {
        &self.launch
    }

    pub fn transport(&self) -> &Transport {
        &self.transport
    }

    pub fn control(&self) -> &Arc<ControlChannel> {
        &self.control
    }

    pub fn turn(&self) -> &Arc<TurnState> {
        &self.turn
    }

    pub fn requests(&self) -> &Arc<Requests> {
        &self.requests
    }

    /// The session's options, as the CLI reports them (D8).
    pub fn options(&self) -> &Arc<Options> {
        &self.options
    }

    /// The CLI's `initialize` answer (models, commands, capabilities, …).
    pub fn initialize_response(&self) -> Option<&InitializeResponse> {
        self.initialize.get()
    }

    /// End the process ([`transport::CLAUDE_SHUTDOWN`]) and remove the
    /// launch's files. How the process ended; a second call returns at once.
    pub async fn shutdown(&self) -> Option<ProcessExit> {
        let exit = self.transport.close().await;
        let files = lock(&self.files).take();
        if let Some(files) = files {
            files.remove();
        }
        exit
    }
}

/// Routes each stdout frame: control frames to the channel, everything else
/// to the options and then the turn state; the startup `result` is kept for
/// the open path.
struct SessionRouter {
    control: Arc<ControlChannel>,
    options: Arc<Options>,
    turn: Arc<TurnState>,
    startup: Mutex<Option<ResultMessage>>,
    unknown: Arc<Unknowns>,
}

impl SessionRouter {
    fn startup_failure(&self) -> Option<Failure> {
        lock(&self.startup).as_ref().map(limits::startup_failure)
    }
}

impl FrameRouter for SessionRouter {
    fn on_frame(&self, frame: StdoutFrame) {
        let Some(message) = self.control.route(frame) else {
            return;
        };
        if let Some(name) = message.news() {
            self.unknown.frame(&name);
        }
        if let MessageKind::Result(result) = &message.kind {
            if result.startup_failure_reason.is_some() {
                *lock(&self.startup) = Some((**result).clone());
            }
        }
        let Some(notice) = self.options.observe(&message) else {
            self.turn.on_message(message);
            return;
        };
        // In the turn it is about: a result ends one, an `init` may start one.
        if matches!(message.kind, MessageKind::Result(_)) {
            self.turn.announce(notice);
            self.turn.on_message(message);
        } else {
            self.turn.on_message(message);
            self.turn.announce(notice);
        }
    }

    fn on_exit(&self, exit: &ProcessExit) {
        self.control.on_exit(exit);
        self.turn.on_exit(exit);
    }
}

/// `failure` with the last of the process's stderr (redacted) appended.
fn with_stderr(mut failure: Failure, stderr: &StderrTail) -> Failure {
    let tail = stderr.tail_since(0, STDERR_LINES, STDERR_BYTES);
    if !tail.lines.is_empty() {
        failure.message = format!("{}\n{}", failure.message, tail.lines.join("\n"));
    }
    failure
}

/// The permission mode asked for as an initial option.
fn requested_mode(options: &[InitialOption]) -> Option<String> {
    options.iter().find_map(|option| match &option.value {
        OptionValue::String(mode) if option.id == MODE_OPTION_ID => Some(mode.clone()),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Driver.
// ---------------------------------------------------------------------------

/// The end of a session's shutdown, shared by everyone who waits for it.
type Stopped = Shared<BoxFuture<'static, ()>>;

fn already_stopped() -> Stopped {
    future::ready(()).boxed().shared()
}

/// A completion signal: the shared end is done once the sender is dropped.
fn completion() -> (oneshot::Sender<()>, Stopped) {
    let (sender, receiver) = oneshot::channel::<()>();
    let end = async move {
        let _ = receiver.await;
    };
    (sender, end.boxed().shared())
}

/// Shut `session` down on a task of its own on the runtime it was started
/// on, so a caller that stops waiting doesn't stop it half-way; the end
/// every closer waits for.
fn stop(session: Arc<ClaudeSession>) -> Stopped {
    let runtime = session.runtime.clone();
    let task = runtime.spawn(async move {
        session.shutdown().await;
    });
    async move {
        let _ = task.await;
    }
    .boxed()
    .shared()
}

enum DriverState {
    Idle,
    /// Open attempt `attempt` is starting a session. `cancel` asks it to
    /// stop (a close); `done` is the attempt's end: its session published,
    /// or its process (if it started one) shut down and its files removed.
    /// `current` is the live session a fork or a rewind works on; `None`
    /// when a session is opened.
    Opening {
        attempt: u64,
        cancel: oneshot::Sender<()>,
        done: Stopped,
        current: Option<Arc<ClaudeSession>>,
    },
    Open(Arc<ClaudeSession>),
    /// An open given up half-way (its future dropped) is shutting its
    /// session down; the next open waits for it.
    Stopping(Stopped),
    /// A rewind ended the session's process and none came up in its place:
    /// what `exited` reports.
    Lost(Box<Failure>),
    /// Closed for good; done once the process is gone.
    Closed(Stopped),
}

impl DriverState {
    /// The live session, a fork or a rewind working on it included.
    fn live(&self) -> Option<Arc<ClaudeSession>> {
        match self {
            Self::Open(session) => Some(Arc::clone(session)),
            Self::Opening { current, .. } => current.clone(),
            Self::Idle | Self::Stopping(_) | Self::Lost(_) | Self::Closed(_) => None,
        }
    }

    /// The session a call may use, or why there is none.
    fn usable(&self) -> Result<Arc<ClaudeSession>, DriverError> {
        let message = match self {
            Self::Open(session) => return Ok(Arc::clone(session)),
            Self::Lost(_) | Self::Closed(_) => return Err(DriverError::Closed),
            Self::Opening {
                current: Some(_), ..
            } => "Claude Code is forking or rewinding this session; try again in a moment.",
            Self::Idle | Self::Opening { .. } | Self::Stopping(_) => {
                "Claude Code has no session open yet."
            }
        };
        Err(DriverError::failed(Failure::new(
            FailureClass::Request,
            message,
        )))
    }
}

/// One open attempt while it runs, from claiming the driver to its end. It
/// owns the attempt's cleanup: whatever it started and doesn't publish, it
/// shuts down before [`Self::finish`] completes the attempt's `done`.
/// Dropped before that (the open's future was dropped), it shuts the
/// session down on the runtime the open started on and completes `done`
/// after.
///
/// A fork or a rewind is an attempt over the live session ([`Self::keep`]),
/// which the driver goes back to when the attempt fails or is dropped.
struct OpenAttempt<'a> {
    driver: &'a ClaudeDriver,
    attempt: u64,
    /// The runtime the open runs on, where its process runs.
    runtime: Handle,
    /// The session it started last, once its process runs.
    session: Mutex<Option<Arc<ClaudeSession>>>,
    /// The live session to go back to; `None` when there was none, or once
    /// its process is being ended.
    keep: Mutex<Option<Arc<ClaudeSession>>>,
    /// Dropped once the attempt has ended; `None` after [`Self::finish`].
    done: Option<oneshot::Sender<()>>,
}

impl OpenAttempt<'_> {
    /// Whether this attempt still holds the driver (no close took over).
    fn current(&self) -> bool {
        matches!(
            &*lock(&self.driver.state),
            DriverState::Opening { attempt, .. } if *attempt == self.attempt
        )
    }

    /// Hand the driver on: to `session` once open, or back to idle after a
    /// failure. False if a close took over.
    fn settle(&self, session: Option<&Arc<ClaudeSession>>) -> bool {
        self.hand_on(match session {
            Some(session) => DriverState::Open(Arc::clone(session)),
            None => DriverState::Idle,
        })
    }

    /// The live session's process was ended and nothing replaced it: the
    /// session is gone, `failure` says why. False if a close took over.
    fn lose(&self, failure: Box<Failure>) -> bool {
        self.hand_on(DriverState::Lost(failure))
    }

    fn hand_on(&self, next: DriverState) -> bool {
        let mut state = lock(&self.driver.state);
        let current = matches!(
            &*state,
            DriverState::Opening { attempt, .. } if *attempt == self.attempt
        );
        if current {
            *state = next;
        }
        drop(state);
        if current {
            // `exited` watches the session the driver has now.
            self.driver.swaps.send_modify(|swaps| *swaps += 1);
        }
        current
    }

    /// The attempt is over and cleaned up: complete its `done`.
    fn finish(mut self) {
        self.done = None;
    }
}

impl Drop for OpenAttempt<'_> {
    fn drop(&mut self) {
        let Some(done) = self.done.take() else {
            return;
        };
        let session = lock(&self.session).take();
        let keep = lock(&self.keep).take();
        {
            let mut state = lock(&self.driver.state);
            let end = match &*state {
                DriverState::Opening {
                    attempt, done: end, ..
                } if *attempt == self.attempt => Some(end.clone()),
                _ => None,
            };
            if let Some(end) = end {
                *state = match keep {
                    Some(live) => DriverState::Open(live),
                    None => DriverState::Stopping(end),
                };
            }
        }
        match session {
            Some(session) => {
                self.runtime.spawn(async move {
                    session.shutdown().await;
                    drop(done);
                });
            }
            None => drop(done),
        }
    }
}

/// One connection generation of a Claude session.
pub struct ClaudeDriver {
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
    host: Arc<ClaudeHost>,
    state: Mutex<DriverState>,
    attempts: AtomicU64,
    /// Counts the times the driver's session changed.
    swaps: watch::Sender<u64>,
    /// `expect_saved`: a session without a transcript is not started anew.
    expect_saved: AtomicBool,
    unknown: Arc<Unknowns>,
}

/// The runtime the calling future runs on.
fn current_runtime() -> Result<Handle, DriverError> {
    Handle::try_current().map_err(|error| {
        DriverError::failed(Failure::new(
            FailureClass::Other,
            format!("Claude Code sessions need a Tokio runtime: {error}"),
        ))
    })
}

impl ClaudeDriver {
    fn new(
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
        host: Arc<ClaudeHost>,
    ) -> Self {
        Self {
            fence,
            unknown: Arc::new(Unknowns::new(&launch.instance)),
            launch: launch::with_started_home(launch),
            ctx,
            host,
            state: Mutex::new(DriverState::Idle),
            attempts: AtomicU64::new(0),
            swaps: watch::channel(0).0,
            expect_saved: AtomicBool::new(false),
        }
    }

    fn check(&self, fence: Fence) -> Result<(), DriverError> {
        if fence == self.fence {
            Ok(())
        } else {
            Err(DriverError::StaleFence {
                current: self.fence,
                got: fence,
            })
        }
    }

    /// The open session, for calls that need one.
    fn session(&self) -> Result<Arc<ClaudeSession>, DriverError> {
        lock(&self.state).usable()
    }

    /// Claim the open session for a fork or a rewind: until the attempt is
    /// settled, no prompt and no other fork or rewind gets in. The receiver
    /// hears of a close.
    fn begin_swap(
        &self,
    ) -> Result<(OpenAttempt<'_>, Arc<ClaudeSession>, oneshot::Receiver<()>), DriverError> {
        let runtime = current_runtime()?;
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        let (cancel, cancelled) = oneshot::channel();
        let (finished, done) = completion();
        let session = {
            let mut state = lock(&self.state);
            let session = state.usable()?;
            *state = DriverState::Opening {
                attempt,
                cancel,
                done,
                current: Some(Arc::clone(&session)),
            };
            session
        };
        let guard = OpenAttempt {
            driver: self,
            attempt,
            runtime,
            session: Mutex::default(),
            keep: Mutex::new(Some(Arc::clone(&session))),
            done: Some(finished),
        };
        Ok((guard, session, cancelled))
    }

    /// Claim the driver for open attempt `attempt`, once an open given up
    /// before has finished stopping. The receiver hears of a close; the
    /// sender, dropped, completes the attempt's end a close waits for.
    async fn begin_open(
        &self,
        attempt: u64,
    ) -> Result<(oneshot::Receiver<()>, oneshot::Sender<()>), DriverError> {
        loop {
            let stopping = {
                let mut state = lock(&self.state);
                match &*state {
                    DriverState::Idle | DriverState::Lost(_) => {
                        let (cancel, cancelled) = oneshot::channel();
                        let (finished, done) = completion();
                        *state = DriverState::Opening {
                            attempt,
                            cancel,
                            done,
                            current: None,
                        };
                        return Ok((cancelled, finished));
                    }
                    DriverState::Stopping(stopped) => stopped.clone(),
                    DriverState::Closed(_) => return Err(DriverError::Closed),
                    DriverState::Opening { .. } | DriverState::Open(_) => {
                        return Err(DriverError::failed(Failure::new(
                            FailureClass::Request,
                            "This Claude Code connection has a session already.",
                        )))
                    }
                }
            };
            stopping.clone().await;
            let mut state = lock(&self.state);
            let unchanged =
                matches!(&*state, DriverState::Stopping(stopped) if stopped.ptr_eq(&stopping));
            if unchanged {
                *state = DriverState::Idle;
            }
        }
    }

    async fn open(
        &self,
        fence: Fence,
        start: SessionStart,
        open: OpenSession,
        replay: bool,
    ) -> Result<SessionOpened, DriverError> {
        self.check(fence)?;
        // The process and its shutdown run on the runtime the open runs on.
        let runtime = current_runtime()?;
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut cancel, finished) = self.begin_open(attempt).await?;
        let guard = OpenAttempt {
            driver: self,
            attempt,
            runtime,
            session: Mutex::default(),
            keep: Mutex::default(),
            done: Some(finished),
        };
        let outcome = match self.start_session(&guard, start, &open, &mut cancel).await {
            Ok((session, results)) => match replay_if(&session, replay).await {
                Ok(()) => Ok((session, results)),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        let result = match outcome {
            Ok((session, initial_options)) => {
                if guard.settle(Some(&session)) {
                    Ok(SessionOpened {
                        session_id: session.session_id.clone(),
                        capabilities: declared(),
                        options: session.options.catalog(),
                        initial_options,
                    })
                } else {
                    // A close took over once the session was up.
                    session.shutdown().await;
                    Err(DriverError::Closed)
                }
            }
            // The session (if any) was shut down on the way.
            Err(error) => {
                if guard.settle(None) {
                    Err(error)
                } else {
                    Err(DriverError::Closed)
                }
            }
        };
        guard.finish();
        result
    }

    /// Start the process and run `initialize`. Every failure, a close
    /// (`cancel`) included, shuts the process down before it returns.
    async fn start_session(
        &self,
        attempt: &OpenAttempt<'_>,
        start: SessionStart,
        open: &OpenSession,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<(Arc<ClaudeSession>, Vec<InitialOptionResult>), DriverError> {
        // A close before anything starts: nothing to stop.
        if !attempt.current() {
            return Err(DriverError::Closed);
        }
        let host = &self.host;
        let unanswered =
            trust::servers_to_disable(&host.trust, &self.launch, &open.cwd, &open.trust).await?;
        let plan = ClaudeSessionPlan {
            cwd: open.cwd.clone(),
            start,
            permission_mode: requested_mode(&open.initial_options),
            // The user's own rules reach the CLI through its settings
            // (`--setting-sources`).
            deny_rules: replaced_tools(&open.mcp_servers),
            append_system_prompt: open.instructions.clone(),
            mcp_servers: open.mcp_servers.clone(),
            allowed_tools: codeg_mcp_allowed_tools(&open.mcp_servers),
            unanswered_mcpjson_servers: unanswered,
            one_shot: open.one_shot.is_some(),
        };
        let args = plan
            .start
            .resolve(&ConfigDirTranscripts::for_launch(&self.launch));
        let resumes = matches!(plan.start, SessionStart::Resume { .. });
        if resumes
            && matches!(args, StartArgs::SessionId(_))
            && self.expect_saved.load(Ordering::Relaxed)
        {
            let mut failure = Failure::new(
                FailureClass::Request,
                format!("Claude Code has no transcript of session {}.", args.session_id()),
            );
            failure.native_code = Some(SessionTarget::NOT_FOUND.to_owned());
            return Err(DriverError::failed(failure));
        }
        let files_dir = new_files_dir(&host.files_root);
        let launch = ClaudeLaunch::session(
            &self.launch,
            &plan,
            &args,
            &files_dir,
            host.inherited_entrypoint.as_deref(),
        );
        let files = LaunchFiles::write(&launch).map_err(|error| {
            DriverError::failed(Failure::new(
                FailureClass::Other,
                format!(
                    "Could not write Claude Code's launch files in {}: {error}",
                    files_dir.display()
                ),
            ))
        })?;
        let io = match host.spawner.spawn(&launch) {
            Ok(io) => io,
            Err(error) => {
                files.remove();
                return Err(DriverError::failed(Failure::new(
                    FailureClass::Transport,
                    format!(
                        "Could not start Claude Code ({}): {error}",
                        launch.spec.program.display()
                    ),
                )));
            }
        };
        let session_id = args.session_id().to_string();
        let turn = Arc::new(TurnState::new(
            self.fence,
            self.ctx.clone(),
            TurnSetup {
                session_id: session_id.clone(),
                segment: open.segment.clone(),
                limits: LimitContext::new(
                    self.launch.credential_binding.clone(),
                    self.launch
                        .provider_binding
                        .as_ref()
                        .map(|binding| binding.provider.as_str()),
                ),
                config_dir: self.launch.home.get(CONFIG_DIR_VAR).cloned(),
                mcp_servers: open
                    .mcp_servers
                    .iter()
                    .map(|server| match server {
                        McpServer::Stdio { name, .. } | McpServer::Http { name, .. } => {
                            name.clone()
                        }
                    })
                    .collect(),
            },
        ));
        let requests = Arc::new(Requests::new(
            self.fence,
            self.ctx.clone(),
            Arc::clone(&turn),
            Arc::clone(&self.unknown),
        ));
        let options = Arc::new(Options::new(self.fence, self.ctx.clone(), &launch));
        requests.bind(&open.segment, &session_id, Some(Arc::clone(&options)));
        let (outbox, pipe) = Outbox::new();
        let control = Arc::new(ControlChannel::new(outbox, requests.clone()));
        if safety_checks::skipped(&self.launch) {
            requests.skip_safety_checks(&control);
        }
        let router = Arc::new(SessionRouter {
            control: Arc::clone(&control),
            options: Arc::clone(&options),
            turn: Arc::clone(&turn),
            startup: Mutex::default(),
            unknown: Arc::clone(&self.unknown),
        });
        let transport = Transport::start(io, pipe, router.clone());
        error_output::share(&self.ctx.events, transport.stderr());
        let session = Arc::new(ClaudeSession {
            session_id,
            segment: open.segment.clone(),
            open: open.clone(),
            instance: self.launch.instance.clone(),
            runtime: attempt.runtime.clone(),
            launch,
            source_args: self.launch.args.clone(),
            spawner: Arc::clone(&host.spawner),
            transport,
            control,
            turn,
            requests,
            options,
            files: Mutex::new(Some(files)),
            initialize: OnceLock::new(),
        });
        // From here a dropped open finds the session to stop. A close that
        // came while the process started has sent `cancel` already.
        *lock(&attempt.session) = Some(Arc::clone(&session));

        let request = initialize_request(open);
        let answered = tokio::select! {
            answered = session.control.initialize(&request) => Some(answered),
            _ = &mut *cancel => None,
        };
        let failure = match answered {
            // A close: it waits for this shutdown.
            None => {
                session.shutdown().await;
                return Err(DriverError::Closed);
            }
            Some(Ok(response)) => match check_version(response.claude_code_version.as_deref()) {
                Some(failure) => failure,
                None => {
                    let mode = response.current_permission_mode.clone();
                    session.options.on_initialize(&response);
                    let _ = session.initialize.set(response);
                    let applied = tokio::select! {
                        applied = session.options.apply_initial(
                            &session.control,
                            &open.initial_options,
                            mode.as_deref(),
                        ) => Some(applied),
                        _ = &mut *cancel => None,
                    };
                    let Some(results) = applied else {
                        session.shutdown().await;
                        return Err(DriverError::Closed);
                    };
                    // Nobody goes on with a one-shot session elsewhere, and
                    // it is over after its answer.
                    if open.one_shot.is_none() {
                        start_remote_control(&session);
                        plugin_command::opened(&session);
                        idle_compaction::watch(&session);
                    }
                    if matches!(args, StartArgs::Resume { .. } | StartArgs::ForkFrom { .. }) {
                        turn::follow_resumed_context(&session);
                    }
                    return Ok((session, results));
                }
            },
            Some(Err(error)) => router
                .startup_failure()
                .unwrap_or_else(|| with_stderr(error.into_failure(), session.transport.stderr())),
        };
        session.shutdown().await;
        Err(DriverError::failed(failure))
    }
}

/// What a session's `initialize` asks for. A one-shot session's fields are
/// the ones the Agent SDK sends for `systemPrompt` and `title` (0.3.353's
/// `sdk.mjs`): with a title of its own the session asks the model for none, a
/// whole second request that would carry the prompt again.
fn initialize_request(open: &OpenSession) -> InitializeRequest {
    let Some(one_shot) = &open.one_shot else {
        return InitializeRequest {
            prompt_suggestions: open.suggest_prompts,
            forward_subagent_text: true,
            per_task_stop: true,
            ..InitializeRequest::default()
        };
    };
    let extra = [
        ("systemPrompt", json!([one_shot.system_prompt])),
        ("title", json!(one_shot.title)),
    ];
    InitializeRequest {
        extra: extra
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
        ..InitializeRequest::default()
    }
}

/// Connect Remote Control on a task of its own when `initialize` asks for it
/// (the open doesn't wait for claude.ai).
fn start_remote_control(session: &Arc<ClaudeSession>) {
    let session = Arc::clone(session);
    let runtime = session.runtime.clone();
    runtime.spawn(async move {
        if let Some(Err(error)) = remote_control::start_at_startup(&session).await {
            tracing::warn!(
                target: "codeg_lib::drivers::claude",
                "[claude] Remote Control did not start with the session: {error}"
            );
        }
    });
}

/// How `session`'s process went by itself; pending while it runs and after a
/// close.
async fn process_failure(session: &ClaudeSession) -> Failure {
    let mut exit = session.turn.watch_exit();
    let failure = match exit.wait_for(Option::is_some).await {
        Ok(failure) => (*failure).clone(),
        // The session outlives its sender: never.
        Err(_) => None,
    };
    match failure {
        Some(failure) => failure,
        None => std::future::pending().await,
    }
}

/// `load_session`: replay the history; a failure shuts the session down.
async fn replay_if(session: &Arc<ClaudeSession>, replay: bool) -> Result<(), DriverError> {
    if !replay {
        return Ok(());
    }
    if let Err(error) = turn::replay_history(session).await {
        session.shutdown().await;
        return Err(error);
    }
    Ok(())
}

#[async_trait]
impl AgentDriver for ClaudeDriver {
    /// Nothing to start yet (see the module docs): the declared
    /// capabilities; options and the version come with the session.
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        self.check(fence)?;
        let live = {
            let state = lock(&self.state);
            if matches!(&*state, DriverState::Closed(_)) {
                return Err(DriverError::Closed);
            }
            state.live()
        };
        // Nothing runs yet: the catalog comes with the session (or the
        // probe).
        let options = live.map_or_else(Vec::new, |session| session.options.catalog());
        Ok(Initialized {
            capabilities: declared(),
            options,
            version: None,
        })
    }

    async fn new_session(
        &self,
        fence: Fence,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        let start = SessionStart::New {
            session_id: uuid::Uuid::new_v4().to_string(),
        };
        self.open(fence, start, open, false).await
    }

    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let start = SessionStart::Resume {
            session_id: resume.session_id,
            at: None,
        };
        self.open(fence, start, resume.open, true).await
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let start = SessionStart::Resume {
            session_id: resume.session_id,
            at: None,
        };
        self.open(fence, start, resume.open, false).await
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        let session = self.check(fence).and_then(|()| self.session());
        match session {
            Ok(session) => turn::prompt(&session, dispatch).await,
            // Nothing was written: a stale or closed connection is the
            // transport's failure.
            Err(error) => DispatchOutcome::Rejected {
                failure: Failure::new(FailureClass::Transport, error.to_string()),
            },
        }
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let session = match &*lock(&self.state) {
            DriverState::Open(session) => Arc::clone(session),
            DriverState::Closed(_) => return Err(DriverError::Closed),
            // No turn can be running.
            DriverState::Idle
            | DriverState::Opening { .. }
            | DriverState::Stopping(_)
            | DriverState::Lost(_) => return Ok(()),
        };
        turn::cancel(&session).await
    }

    fn stop_verdict(&self, fence: Fence) -> StopVerdict {
        if self.check(fence).is_err() {
            return StopVerdict::Settle;
        }
        let live = lock(&self.state).live();
        live.map_or(StopVerdict::Settle, |session| session.turn.stop_verdict())
    }

    fn expect_saved(&self) {
        self.expect_saved.store(true, Ordering::Relaxed);
    }

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        self.check(fence)?;
        let session = self.session()?;
        options::set_option(&session, id, value).await
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        self.check(fence)?;
        let session = self.session()?;
        requests::respond(&session, request_id, answer).await
    }

    /// End the process and remove its files; returns once it is gone, for
    /// every caller (a second close waits for the same end). Also stops a
    /// session still starting, and waits for that open to end.
    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let stopped = {
            let mut state = lock(&self.state);
            let previous = std::mem::replace(&mut *state, DriverState::Closed(already_stopped()));
            let stopped = match previous {
                DriverState::Idle | DriverState::Lost(_) => already_stopped(),
                DriverState::Opening {
                    cancel,
                    done,
                    current,
                    ..
                } => {
                    let _ = cancel.send(());
                    match current {
                        // The attempt ends what it started; the session it
                        // works on ends here.
                        Some(session) => {
                            let live = stop(session);
                            async move {
                                live.await;
                                done.await;
                            }
                            .boxed()
                            .shared()
                        }
                        None => done,
                    }
                }
                DriverState::Open(session) => stop(session),
                DriverState::Stopping(stopped) | DriverState::Closed(stopped) => stopped,
            };
            *state = DriverState::Closed(stopped.clone());
            stopped
        };
        stopped.await;
        Ok(())
    }

    /// The open session's process gone by itself, once `TurnState::on_exit`
    /// has settled its turns and items, with the last of its stderr. Follows
    /// the session a fork or a rewind puts in its place, and reports a rewind
    /// that left none. Pending for a stale fence, while no session is open
    /// and after a close.
    async fn exited(&self, fence: Fence) -> Failure {
        let mut swaps = self.swaps.subscribe();
        loop {
            let session = if fence == self.fence {
                let state = lock(&self.state);
                if let DriverState::Lost(failure) = &*state {
                    return (**failure).clone();
                }
                state.live()
            } else {
                None
            };
            let Some(session) = session else {
                return std::future::pending().await;
            };
            tokio::select! {
                biased;
                failure = process_failure(&session) => {
                    // Both may be ready: the end of a process that was
                    // replaced meanwhile is not the driver's.
                    let current = lock(&self.state)
                        .live()
                        .is_some_and(|live| Arc::ptr_eq(&live, &session));
                    if current {
                        return with_stderr(failure, session.transport.stderr());
                    }
                }
                // The driver outlives its sender: always `Ok`.
                _ = swaps.changed() => {}
            }
        }
    }

    fn forking(&self) -> Option<&dyn Forking> {
        Some(self)
    }

    fn rewinding(&self) -> Option<&dyn Rewinding> {
        Some(self)
    }

    fn steering(&self) -> Option<&dyn Steering> {
        Some(self)
    }

    fn task_control(&self) -> Option<&dyn TaskControl> {
        Some(self)
    }

    fn option_probe(&self) -> Option<&dyn OptionProbe> {
        Some(self)
    }
}

#[async_trait]
impl Steering for ClaudeDriver {
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        self.check(fence)?;
        let session = self.session()?;
        turn::steer(&session, dispatch).await
    }
}

#[async_trait]
impl Forking for ClaudeDriver {
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError> {
        self.check(fence)?;
        rewind::fork(self, at).await
    }
}

#[async_trait]
impl Rewinding for ClaudeDriver {
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError> {
        self.check(fence)?;
        rewind::rewind(self, before, restore_files).await
    }
}

#[async_trait]
impl TaskControl for ClaudeDriver {
    async fn stop_task(&self, fence: Fence, task_id: &str) -> Result<bool, DriverError> {
        self.check(fence)?;
        let session = self.session()?;
        turn::stop_task(&session, task_id).await
    }
}

#[async_trait]
impl OptionProbe for ClaudeDriver {
    /// The catalog from a CLI started in an empty folder of Codeg's with the
    /// user's settings only (`ClaudeLaunch::probe`), so no folder's settings
    /// take part; `cwd` is not used for that reason.
    async fn probe_options(
        &self,
        fence: Fence,
        _cwd: &Path,
    ) -> Result<Vec<ConfigOption>, DriverError> {
        self.check(fence)?;
        if matches!(*lock(&self.state), DriverState::Closed(_)) {
            return Err(DriverError::Closed);
        }
        let neutral_dir = new_files_dir(&self.host.files_root);
        std::fs::create_dir_all(&neutral_dir).map_err(|error| {
            DriverError::failed(Failure::new(
                FailureClass::Other,
                format!(
                    "Could not create Claude Code's probe folder {}: {error}",
                    neutral_dir.display()
                ),
            ))
        })?;
        let probed = options::probe_options(
            self.host.spawner.as_ref(),
            &self.launch,
            &neutral_dir,
            self.host.inherited_entrypoint.as_deref(),
        )
        .await;
        let _ = std::fs::remove_dir_all(&neutral_dir);
        probed
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use codeg_protocol::agent::{
        AgentEvent, CredentialBinding, InitialOptionOutcome, ItemBody, ItemStatus,
    };
    use serde_json::{json, Value};

    use std::sync::atomic::AtomicUsize;
    use std::sync::Barrier;
    use std::time::Duration;

    use super::transport::memory::{
        answering_initialize, control_error, control_success, silent, MemoryPeer, MemorySpawner,
        PeerEvent, Printed, Responder, Subcommands,
    };
    use super::transport::ClaudeIo;
    use super::*;
    use crate::acp::claude_model_picker;
    use crate::driver::fake::FakeHost;
    use crate::driver::{OneShot, TrustDecision};
    use crate::drivers::unknown::testing::Heard;

    const FENCE: Fence = Fence(1);

    fn resolved(config_dir: &Path) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("claude-fixture"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(
                launch::CONFIG_DIR_VAR.to_string(),
                config_dir.to_path_buf(),
            )]),
            credential_binding: CredentialBinding::new("claude_code:fixture"),
            provider_binding: None,
        }
    }

    fn open_session(mcp_servers: Vec<crate::driver::McpServer>) -> OpenSession {
        OpenSession {
            cwd: PathBuf::from("/work/repo"),
            segment: "s0".to_string(),
            mcp_servers,
            initial_options: vec![
                InitialOption {
                    id: MODE_OPTION_ID.to_string(),
                    value: OptionValue::String("plan".to_string()),
                },
                InitialOption {
                    id: "model".to_string(),
                    value: OptionValue::String("opus".to_string()),
                },
            ],
            instructions: Some("Be brief.".to_string()),
            trust: TrustDecision::NotAsked,
            one_shot: None,
            suggest_prompts: true,
        }
    }

    fn init_answer(version: &str) -> Value {
        json!({
            "claude_code_version": version,
            "current_permission_mode": "plan",
            "capabilities": [],
            "pid": 1,
        })
    }

    struct Rig {
        driver: Arc<dyn AgentDriver>,
        spawner: Arc<MemorySpawner>,
        host: Arc<FakeHost>,
        dirs: tempfile::TempDir,
        files_root: PathBuf,
    }

    async fn rig(spawner: MemorySpawner) -> Rig {
        let dirs = tempfile::tempdir().unwrap();
        let files_root = dirs.path().join("launch");
        let spawner = Arc::new(spawner);
        let factory = ClaudeFactory::new(
            spawner.clone(),
            files_root.clone(),
            Some("my-wrapper".to_string()),
            trust::fixture_store(dirs.path()),
        );
        let host = FakeHost::new(FENCE);
        let driver = crate::driver::create_driver(
            &factory,
            FENCE,
            resolved(&dirs.path().join("config")),
            host.context(),
        )
        .await
        .unwrap();
        Rig {
            driver,
            spawner,
            host,
            dirs,
            files_root,
        }
    }

    /// A rig with a session open, and the session's process.
    async fn open_rig() -> (Rig, Arc<MemoryPeer>) {
        let answers = answering_initialize(init_answer("2.1.352"));
        open_rig_on(MemorySpawner::new(answers)).await
    }

    /// The same with the CLI `spawner` starts.
    async fn open_rig_on(spawner: MemorySpawner) -> (Rig, Arc<MemoryPeer>) {
        let rig = rig(spawner).await;
        rig.driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        let peer = rig.spawner.peers().pop().unwrap();
        (rig, peer)
    }

    /// The prompt `text`.
    fn typed(text: &str) -> Dispatch {
        Dispatch {
            input: vec![codeg_history::acp::types::PromptInputBlock::Text {
                text: text.to_string(),
            }],
            ..dispatch()
        }
    }

    /// What the last command answered here said.
    fn last_reply(host: &FakeHost) -> String {
        let mut events = host.log().events.into_iter().rev();
        let reply = events.find_map(|event| match event {
            AgentEvent::ItemUpsert { item } => match item.body {
                ItemBody::AssistantText { text } => Some(text),
                _ => None,
            },
            _ => None,
        });
        reply.expect("a reply")
    }

    /// The CLI counts its context for it, and nothing else is sent.
    #[tokio::test(start_paused = true)]
    async fn the_status_is_answered_here() {
        let answers = answering_initialize(init_answer("2.1.352"));
        let (rig, peer) = open_rig_on(MemorySpawner::new(Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] != "get_context_usage" {
                return answers(frame);
            }
            let id = frame["request_id"].as_str().unwrap_or_default();
            let usage = json!({ "totalTokens": 50_000, "rawMaxTokens": 200_000 });
            vec![control_success(id, usage)]
        })))
        .await;
        assert_eq!(
            rig.driver.prompt(FENCE, typed("/status")).await,
            DispatchOutcome::Handled
        );
        assert!(!peer.received().iter().any(|frame| frame["type"] == "user"));
        let reply = last_reply(&rig.host);
        for line in [
            "**Version:** 2.1.352",
            "**Directory:** /work/repo",
            "**Approval:** Plan",
            "**Token usage:** data not available yet",
            "**Context window:** 25% used (50.0K used / 200.0K)",
        ] {
            assert!(reply.contains(line), "{line} in {reply}");
        }
        rig.driver.close(FENCE).await.unwrap();
    }

    /// How often `peer` was asked for `subtype`.
    fn asked(peer: &MemoryPeer, subtype: &str) -> usize {
        let received = peer.received();
        let asked = received
            .iter()
            .filter(|frame| frame["request"]["subtype"] == subtype);
        asked.count()
    }

    #[tokio::test(start_paused = true)]
    async fn clear_is_refused_and_mcp_is_answered_here() {
        let (rig, peer) = open_rig().await;
        let refused = rig.driver.prompt(FENCE, typed("/clear")).await;
        assert!(
            matches!(&refused, DispatchOutcome::Rejected { failure }
                if failure.class == FailureClass::Request && failure.message.contains("`/clear`")),
            "{refused:?}"
        );
        assert_eq!(
            rig.driver.prompt(FENCE, typed("/mcp")).await,
            DispatchOutcome::Handled
        );
        // Neither reached the CLI as a prompt; `/mcp` shows with its answer.
        assert!(!peer.received().iter().any(|frame| frame["type"] == "user"));
        let shown: Vec<ItemBody> = rig
            .host
            .log()
            .events
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item.body),
                _ => None,
            })
            .collect();
        assert!(
            matches!(&shown[..], [
                ItemBody::UserMessage { op_id: Some(op_id), .. },
                ItemBody::AssistantText { text },
            ] if op_id == "op-1" && text == "No MCP servers are configured."),
            "{shown:?}"
        );

        // An MCP server's prompt goes out under the CLI's name for it.
        rig.driver
            .prompt(FENCE, typed("/mcp:db:query all rows"))
            .await;
        let sent = peer.received().pop().unwrap();
        assert_eq!(
            sent["message"]["content"][0]["text"],
            "/db:query (MCP) all rows"
        );
        rig.driver.close(FENCE).await.unwrap();
    }

    /// What `peer` was sent to run, in order.
    fn sent(peer: &MemoryPeer) -> Vec<String> {
        let received = peer.received();
        received
            .iter()
            .filter(|frame| frame["type"] == "user")
            .filter_map(|frame| frame["message"]["content"][0]["text"].as_str())
            .map(str::to_string)
            .collect()
    }

    /// A CLI with `settings` whose answers each fill the context with 240 000
    /// tokens. It compacts as recorded, or, unless it `finishes`, until it is
    /// interrupted.
    fn long_conversation(settings: Value, finishes: bool) -> Responder {
        let answers = answering_initialize(init_answer("2.1.358"));
        Arc::new(move |frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            let uuid = frame["uuid"].as_str().unwrap_or_default();
            // No session is named: what the CLI runs is the driver's.
            let compaction = || idle_compaction::recorded::compaction(uuid, "");
            match (&frame["type"], &frame["request"]["subtype"]) {
                (_, subtype) if subtype == "get_settings" => {
                    vec![control_success(id, json!({ "effective": settings.clone() }))]
                }
                (_, subtype) if subtype == "interrupt" => vec![
                    control_success(id, json!({})),
                    json!({"type": "system", "subtype": "status", "status": null, "uuid": "s2",
                        "compact_result": "failed", "compact_error": "Compaction canceled."}),
                    json!({"type": "system", "subtype": "session_state_changed",
                        "state": "idle", "uuid": "s3"}),
                ],
                (kind, _) if kind != "user" => answers(frame),
                _ if frame["message"]["content"][0]["text"] != "/compact" => vec![
                    json!({"type": "assistant", "uuid": format!("a-{uuid}"),
                        "parent_tool_use_id": null,
                        "message": {"id": format!("msg-{uuid}"), "role": "assistant",
                            "model": "claude-opus-5-5",
                            "content": [{"type": "text", "text": "Done"}],
                            "usage": {"input_tokens": 100, "output_tokens": 900,
                                "cache_read_input_tokens": 239_000,
                                "cache_creation": {"ephemeral_1h_input_tokens": 900}}}}),
                    json!({"type": "result", "subtype": "success", "is_error": false,
                        "uuid": format!("r-{uuid}"), "result": "Done",
                        "user_message_uuid": uuid, "user_message_uuids": [uuid]}),
                ],
                _ if finishes => compaction(),
                _ => compaction()
                    .into_iter()
                    .take_while(|frame| frame["compact_result"] != "success")
                    .collect(),
            }
        })
    }

    /// `text`, as the prompt number `number`.
    fn prompt(number: u32, text: &str) -> Dispatch {
        Dispatch {
            op_id: format!("op-{number}"),
            ..typed(text)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_conversation_is_compacted_once_each_time_it_is_left_alone() {
        let cli = MemorySpawner::new(long_conversation(json!({}), true));
        let (rig, peer) = open_rig_on(cli).await;
        rig.driver.prompt(FENCE, prompt(1, "Hello")).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let turns = rig.host.log().turns;
        assert_eq!(sent(&peer), ["Hello"]);
        tokio::time::sleep(idle_compaction::DELAY * 3).await;
        assert_eq!(sent(&peer), ["Hello", "/compact"]);
        assert_eq!(rig.host.log().turns, turns, "nobody is told");

        rig.driver.prompt(FENCE, prompt(2, "Go on")).await;
        assert_eq!(asked(&peer, "interrupt"), 0);
        tokio::time::sleep(idle_compaction::DELAY * 3).await;
        assert_eq!(sent(&peer), ["Hello", "/compact", "Go on", "/compact"]);
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_compacted_where_the_user_turned_it_off_or_changed_the_model() {
        for settings in [
            json!({ "idleCompaction": false }),
            json!({ "env": { "DISABLE_AUTO_COMPACT": "1" } }),
            json!({ "env": { "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS": "500000" } }),
        ] {
            let cli = MemorySpawner::new(long_conversation(settings.clone(), true));
            let (rig, peer) = open_rig_on(cli).await;
            rig.driver.prompt(FENCE, prompt(1, "Hello")).await;
            tokio::time::sleep(idle_compaction::DELAY * 3).await;
            assert_eq!(sent(&peer), ["Hello"], "{settings}");
            rig.driver.close(FENCE).await.unwrap();
        }

        let cli = MemorySpawner::new(long_conversation(json!({}), true));
        let (rig, peer) = open_rig_on(cli).await;
        rig.driver.prompt(FENCE, prompt(1, "Hello")).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let sonnet = OptionValue::String("sonnet".to_string());
        let _ = rig.driver.set_option(FENCE, "model", sonnet).await;
        tokio::time::sleep(idle_compaction::DELAY * 3).await;
        assert_eq!(sent(&peer), ["Hello"], "the cache is the other model's");
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_comes_before_the_compaction_that_runs() {
        let cli = MemorySpawner::new(long_conversation(json!({}), false));
        let (rig, peer) = open_rig_on(cli).await;
        rig.driver.prompt(FENCE, prompt(1, "Hello")).await;
        tokio::time::sleep(idle_compaction::DELAY + Duration::from_secs(60)).await;
        assert_eq!(sent(&peer), ["Hello", "/compact"]);
        assert_eq!(asked(&peer, "interrupt"), 0);

        rig.driver.prompt(FENCE, prompt(2, "Go on")).await;
        let received = peer.received();
        let interrupted = received
            .iter()
            .position(|frame| frame["request"]["subtype"] == "interrupt");
        let went_out = received
            .iter()
            .position(|frame| frame["message"]["content"][0]["text"] == "Go on");
        assert!(interrupted.is_some() && interrupted < went_out);
        let cancelled = rig.host.log().events.into_iter().any(|event| {
            matches!(event, AgentEvent::ItemUpsert { item }
                if item.status == ItemStatus::Cancelled
                    && matches!(item.body, ItemBody::Unmodelled { .. }))
        });
        assert!(cancelled, "the compaction");
        rig.driver.close(FENCE).await.unwrap();
    }

    /// A CLI that is at the compaction of a conversation left alone, and goes on
    /// with it whatever it is told.
    async fn compacting_rig() -> (Rig, Arc<MemoryPeer>) {
        let answers = long_conversation(json!({}), false);
        let cli = MemorySpawner::new(Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] == "interrupt" {
                return Vec::new();
            }
            answers(frame)
        }));
        let (rig, peer) = open_rig_on(cli).await;
        rig.driver.prompt(FENCE, prompt(1, "Hello")).await;
        tokio::time::sleep(idle_compaction::DELAY + Duration::from_secs(60)).await;
        assert_eq!(sent(&peer), ["Hello", "/compact"]);
        (rig, peer)
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_stopped_while_it_waits_for_the_compaction_never_goes_out() {
        let (rig, peer) = compacting_rig().await;
        for text in ["Go on", "/plugin install formatter@tools"] {
            let next = prompt(2, text);
            let turn = next.turn.clone();
            let driver = Arc::clone(&rig.driver);
            let waiting = tokio::spawn(async move { driver.prompt(FENCE, next).await });
            tokio::time::sleep(Duration::from_secs(1)).await;
            rig.driver.cancel(FENCE).await.unwrap();
            let outcome = waiting.await.unwrap();
            assert!(
                matches!(outcome, DispatchOutcome::Rejected { .. }),
                "{text}: {outcome:?}"
            );
            let stopped = crate::driver::TurnEnd {
                turn,
                stop_reason: codeg_protocol::agent::StopReason::Cancelled,
                failure: None,
            };
            assert_eq!(
                rig.host.log().turns.last(),
                Some(&crate::driver::fake::FakeTurnCall::TurnEnded(stopped)),
                "{text}"
            );
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(sent(&peer), ["Hello", "/compact"]);
        assert_eq!(rig.spawner.launches().len(), 1, "no plugin command ran");
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_rewound_or_forked_until_the_compaction_is_known_to_be_over() {
        let (rig, peer) = compacting_rig().await;
        let rewound = || async {
            let rewinding = rig.driver.rewinding().expect("it rewinds");
            let before = ItemId::new("not one of its messages");
            let refused = rewinding.rewind(FENCE, before, false).await.unwrap_err();
            refused.to_string()
        };
        let why = rewound().await;
        assert!(why.contains("while a turn is running"), "{why}");
        let forking = rig.driver.forking().expect("it forks");
        let why = forking.fork(FENCE, None).await.unwrap_err().to_string();
        assert!(why.contains("while a turn is running"), "{why}");

        // Neither does a command the CLI never hears of end it.
        let status = rig.driver.prompt(FENCE, typed("/status")).await;
        assert_eq!(status, DispatchOutcome::Handled);
        let why = rewound().await;
        assert!(why.contains("while a turn is running"), "{why}");
        let why = forking.fork(FENCE, None).await.unwrap_err().to_string();
        assert!(why.contains("while a turn is running"), "{why}");

        peer.send(json!({"type": "system", "subtype": "session_state_changed",
            "state": "idle", "uuid": "s3"}));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let why = rewound().await;
        assert!(!why.contains("while a turn is running"), "{why}");
        rig.driver.close(FENCE).await.unwrap();
    }

    /// A fork goes on in a process of its own: a job the session scheduled
    /// ended with the one before.
    #[tokio::test]
    async fn a_fork_waits_for_no_job_scheduled_before_it() {
        let (rig, _peer) = open_rig().await;
        assert!(rig.host.log().waits_until.is_empty());
        let forking = rig.driver.forking().expect("it forks");
        forking.fork(FENCE, None).await.unwrap();
        assert_eq!(rig.spawner.peers().len(), 2);
        assert_eq!(rig.host.log().waits_until, [None]);
        rig.driver.close(FENCE).await.unwrap();
    }

    /// A CLI that loads its plugins again when asked, in the shape the Agent
    /// SDK types the answer: they bring one command.
    fn reloading() -> Responder {
        let answers = answering_initialize(init_answer("2.1.352"));
        Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] != "reload_plugins" {
                return answers(frame);
            }
            let id = frame["request_id"].as_str().unwrap_or_default();
            let loaded = json!({
                "commands": [{ "name": "formatter:run", "description": "Format the code" }],
                "agents": [],
                "plugins": [{ "name": "formatter", "path": "/p/formatter" }],
                "mcpServers": [],
                "error_count": 0,
            });
            vec![control_success(id, loaded)]
        })
    }

    /// A `claude plugin` that answers with `answer`.
    fn plugin_cli(answer: fn(&[String]) -> Printed) -> Subcommands {
        Arc::new(move |args: &[String]| {
            let plugin = args.first().is_some_and(|arg| arg == "plugin");
            plugin.then(|| answer(args))
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_plugin_is_installed_by_the_sessions_own_cli_and_loaded() {
        let cli = plugin_cli(|_| Printed {
            stdout: json!({
                "command": "install", "outcome": "ok", "pluginId": "formatter@tools",
                "message": "Successfully installed plugin: formatter@tools (scope: user)",
            })
            .to_string(),
            code: Some(0),
            ..Printed::default()
        });
        let spawner = MemorySpawner::new(reloading()).with_subcommands(cli);
        let (rig, peer) = open_rig_on(spawner).await;
        assert_eq!(
            rig.driver
                .prompt(FENCE, typed("/plugin install formatter@tools"))
                .await,
            DispatchOutcome::Handled
        );

        let launches = rig.spawner.launches();
        let [session, install] = &launches[..] else {
            panic!("{launches:?}");
        };
        assert_eq!(
            install.spec.args,
            ["plugin", "install", "formatter@tools", "--json"]
        );
        assert_eq!(install.spec.program, session.spec.program);
        assert_eq!(install.spec.env, session.spec.env);
        assert_eq!(install.spec.current_dir, session.spec.current_dir);

        let received = peer.received();
        assert!(!received.iter().any(|frame| frame["type"] == "user"));
        assert_eq!(
            received.last().unwrap()["request"],
            json!({ "subtype": "reload_plugins", "refuse_if_busy": true })
        );
        let reply = last_reply(&rig.host);
        assert!(
            reply.starts_with(
                "Successfully installed plugin: formatter@tools (scope: user)\n\n\
                 The change is in effect in this conversation."
            ),
            "{reply}"
        );
        let events = rig.host.log().events;
        let listed = events.iter().any(|event| {
            matches!(event, AgentEvent::SessionPatch { patch }
                if patch.commands.iter().flatten().any(|c| c.name == "formatter:run"))
        });
        assert!(listed);
        rig.driver.close(FENCE).await.unwrap();
    }

    /// What a CLI says that doesn't know `--json`.
    fn knows_no_json(code: Option<i32>) -> Printed {
        Printed {
            stderr: "error: unknown option '--json'".to_string(),
            code,
            ..Printed::default()
        }
    }

    /// Claude Code before 2.1.287 adds a marketplace, but not with `--json`.
    #[tokio::test(start_paused = true)]
    async fn a_cli_that_answers_in_words_only_is_asked_again() {
        let cli = plugin_cli(|args| {
            if args.iter().any(|arg| arg == "--json") {
                return knows_no_json(Some(1));
            }
            Printed {
                stdout: "Successfully added marketplace: tools\n".to_string(),
                code: Some(0),
                ..Printed::default()
            }
        });
        let spawner = MemorySpawner::new(reloading()).with_subcommands(cli);
        let (rig, peer) = open_rig_on(spawner).await;
        rig.driver
            .prompt(FENCE, typed("/plugin marketplace add acme/tools"))
            .await;
        assert_eq!(last_reply(&rig.host), "Successfully added marketplace: tools");
        // It brings no plugin by itself.
        assert_eq!(asked(&peer, "reload_plugins"), 0);
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_a_plugin_command() {
        let cli = plugin_cli(|_| Printed::default());
        let spawner = MemorySpawner::new(reloading()).with_subcommands(cli);
        let (rig, _peer) = open_rig_on(spawner).await;
        let driver = Arc::clone(&rig.driver);
        let update = typed("/plugin update formatter");
        let prompt = tokio::spawn(async move { driver.prompt(FENCE, update).await });
        while rig.spawner.launches().len() < 2 {
            tokio::task::yield_now().await;
        }
        let stopped = tokio::time::Instant::now();
        rig.driver.cancel(FENCE).await.unwrap();
        assert_eq!(prompt.await.unwrap(), DispatchOutcome::Handled);
        assert!(last_reply(&rig.host).starts_with("Stopped."));
        let grace = transport::CLAUDE_SHUTDOWN.stdin_grace;
        assert!(stopped.elapsed() >= grace, "it is gone by then");

        // Nobody stops this one.
        let update = typed("/plugin update formatter");
        rig.driver.prompt(FENCE, update).await;
        let reply = last_reply(&rig.host);
        assert!(
            reply.starts_with("Claude Code took longer than 5 minutes"),
            "{reply}"
        );
        rig.driver.close(FENCE).await.unwrap();
    }

    /// Whether it still runs or has just gone.
    #[tokio::test(start_paused = true)]
    async fn a_plugin_command_that_was_stopped_is_not_tried_again() {
        for cli in [
            plugin_cli(|_| knows_no_json(None)),
            plugin_cli(|_| knows_no_json(Some(1))),
        ] {
            let spawner = MemorySpawner::new(reloading()).with_subcommands(cli);
            let (rig, _peer) = open_rig_on(spawner).await;
            let driver = Arc::clone(&rig.driver);
            let update = typed("/plugin update formatter");
            let prompt = tokio::spawn(async move { driver.prompt(FENCE, update).await });
            while rig.spawner.launches().len() < 2 {
                tokio::task::yield_now().await;
            }
            rig.driver.cancel(FENCE).await.unwrap();
            assert_eq!(prompt.await.unwrap(), DispatchOutcome::Handled);
            let reply = last_reply(&rig.host);
            assert!(reply.starts_with("Stopped."), "{reply}");
            assert_eq!(rig.spawner.launches().len(), 2, "the session's and one");
            rig.driver.close(FENCE).await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_session_loads_changed_plugins_and_a_busy_one_keeps_its_own() {
        let (rig, peer) = open_rig_on(MemorySpawner::new(reloading())).await;
        let config_dir = rig.dirs.path().join("config");
        // Another login's plugins.
        let elsewhere = rig.dirs.path().join("elsewhere");
        assert!(!plugin_command::reload_open(&elsewhere).await);
        assert_eq!(asked(&peer, "reload_plugins"), 0);

        assert!(!plugin_command::reload_open(&config_dir).await);
        assert_eq!(asked(&peer, "reload_plugins"), 1);

        rig.driver.prompt(FENCE, dispatch()).await;
        assert!(plugin_command::reload_open(&config_dir).await);
        assert_eq!(asked(&peer, "reload_plugins"), 1);

        // One that is closed is nobody's to tell.
        rig.driver.close(FENCE).await.unwrap();
        assert!(!plugin_command::reload_open(&config_dir).await);
    }

    /// What a newer Claude Code sends is named once in the log; what Codeg
    /// knows and has nothing to show for isn't.
    #[tokio::test(start_paused = true)]
    async fn an_unknown_frame_is_logged_once() {
        let heard = Heard::start();
        let (rig, peer) = open_rig().await;
        for _ in 0..2 {
            peer.send(json!({ "type": "hologram", "text": "private" }));
            peer.send(json!({ "type": "system", "subtype": "hologram" }));
            peer.send(json!({ "type": "system", "subtype": "vcs_state_changed" }));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(heard.names(), ["hologram", "system hologram"]);
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn its_error_output_can_be_read_while_it_runs() {
        let (rig, peer) = open_rig().await;
        peer.stderr_line("Warning: slow disk");
        let output = error_output::of(&rig.host.context().events).expect("it is shared");
        assert_eq!(output.tail_since(0, 20, 1024).lines, ["Warning: slow disk"]);
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn what_a_result_says_of_fast_mode_is_told_in_the_turn_it_ends() {
        let mut answer = init_answer("2.1.352");
        answer["models"] = json!([
            { "value": "default", "displayName": "Default", "supportsFastMode": true },
        ]);
        answer["fast_mode_state"] = json!("on");
        let rig = rig(MemorySpawner::new(answering_initialize(answer))).await;
        let open = OpenSession {
            initial_options: Vec::new(),
            ..open_session(Vec::new())
        };
        rig.driver.new_session(FENCE, open).await.unwrap();
        let peer = rig.spawner.peers().pop().unwrap();
        // The next prompt waits in the CLI's queue while the first runs.
        let next = Dispatch {
            op_id: "op-2".to_string(),
            turn: crate::driver::TurnRef {
                turn_id: codeg_protocol::agent::TurnId::new("t2"),
                attempt: 1,
            },
            ..dispatch()
        };
        rig.driver.prompt(FENCE, dispatch()).await;
        rig.driver.prompt(FENCE, next).await;
        peer.send(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "sess",
            "uuid": "r1", "user_message_uuids": [turn::prompt_uuid("op-1")],
            "fast_mode_state": "off", "fast_mode_disabled_reason": "extra_usage_disabled",
        }));
        tokio::time::sleep(Duration::from_secs(1)).await;

        let log = rig.host.log();
        let ended: Vec<&str> = log
            .turns
            .iter()
            .filter_map(|call| match call {
                crate::driver::fake::FakeTurnCall::TurnEnded(end) => {
                    Some(end.turn.turn_id.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(ended, ["t1"]);
        let told: Vec<(Option<&str>, &str)> = log
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match &item.body {
                    ItemBody::Notice { text, .. } => {
                        Some((item.turn_id.as_ref().map(|id| id.as_str()), text.as_str()))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(told, [(Some("t1"), "Fast mode turned off")]);
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_process_that_exits_while_idle_is_reported_and_stays_reported() {
        let (rig, peer) = open_rig().await;
        peer.stderr_line("Error: out of memory");
        peer.exit(Some(3));
        let failure = tokio::time::timeout(Duration::from_secs(5), rig.driver.exited(FENCE))
            .await
            .expect("the exit is reported");
        assert_eq!(failure.class, FailureClass::Transport);
        assert!(
            failure.message.starts_with("Claude Code exited with code 3"),
            "{}",
            failure.message
        );
        assert!(failure.message.contains("out of memory"), "{}", failure.message);
        // Asked again after the exit: at once.
        let again = rig.driver.exited(FENCE).now_or_never();
        assert_eq!(again, Some(failure));
        // A stale generation hears nothing.
        assert!(rig.driver.exited(Fence(0)).now_or_never().is_none());
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_process_that_exits_in_a_turn_ends_the_turn_first() {
        let (rig, peer) = open_rig().await;
        // Nothing echoes it: admitted, and the turn stays open.
        assert_eq!(
            rig.driver.prompt(FENCE, dispatch()).await,
            DispatchOutcome::Admitted
        );
        let waiting = tokio::spawn({
            let driver = Arc::clone(&rig.driver);
            async move { driver.exited(FENCE).await }
        });
        peer.exit(Some(1));
        let failure = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the exit is reported")
            .unwrap();
        assert_eq!(failure.class, FailureClass::Transport);
        // By then the turn has ended, once, with that failure.
        let ends: Vec<crate::driver::TurnEnd> = rig
            .host
            .log()
            .turns
            .into_iter()
            .filter_map(|call| match call {
                crate::driver::fake::FakeTurnCall::TurnEnded(end) => Some(end),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0].turn, dispatch().turn);
        assert_eq!(ends[0].stop_reason, codeg_protocol::agent::StopReason::Error);
        assert_eq!(
            ends[0].failure.as_ref().map(|failure| failure.message.as_str()),
            Some("Claude Code exited with code 1")
        );
        assert!(ends[0].failure.as_ref().is_some_and(Failure::is_process_exit));
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_close_is_never_reported_as_an_exit() {
        let (rig, _peer) = open_rig().await;
        let mut waiting = tokio::spawn({
            let driver = Arc::clone(&rig.driver);
            async move { driver.exited(FENCE).await }
        });
        tokio::task::yield_now().await;
        rig.driver.close(FENCE).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(60), &mut waiting)
                .await
                .is_err(),
            "a close resolved exited"
        );
        waiting.abort();
        // Asked after the close: nothing either.
        assert!(rig.driver.exited(FENCE).now_or_never().is_none());
    }

    #[tokio::test]
    async fn the_exit_of_a_replaced_process_is_not_the_drivers() {
        let dirs = tempfile::tempdir().unwrap();
        let spawner = Arc::new(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))));
        let factory = ClaudeFactory::new(
            spawner.clone(),
            dirs.path().join("launch"),
            None,
            trust::fixture_store(dirs.path()),
        );
        let driver = ClaudeDriver::new(
            FENCE,
            resolved(&dirs.path().join("config")),
            FakeHost::new(FENCE).context(),
            Arc::clone(&factory.host),
        );
        driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        let mut exited = driver.exited(FENCE);
        assert!(futures::poll!(exited.as_mut()).is_pending());

        // Another process takes over, and the first one goes by itself before
        // it is ended: `exited` finds both at once.
        let (attempt, first, mut cancel) = driver.begin_swap().unwrap();
        let start = SessionStart::New {
            session_id: uuid::Uuid::new_v4().to_string(),
        };
        let (second, _) = driver
            .start_session(&attempt, start, &open_session(Vec::new()), &mut cancel)
            .await
            .unwrap();
        assert!(attempt.settle(Some(&second)));
        attempt.finish();
        let peers = spawner.peers();
        let mut gone = first.turn.watch_exit();
        peers[0].exit(Some(3));
        assert!(gone.wait_for(Option::is_some).await.is_ok());
        assert!(futures::poll!(exited.as_mut()).is_pending());

        // The process the driver has now is the one that counts.
        peers[1].exit(Some(7));
        let failure = tokio::time::timeout(Duration::from_secs(5), exited)
            .await
            .expect("the exit is reported");
        assert!(failure.message.contains("code 7"), "{}", failure.message);
        first.shutdown().await;
        driver.close(FENCE).await.unwrap();
    }

    fn mcp_server() -> crate::driver::McpServer {
        crate::driver::McpServer::Stdio {
            name: crate::drivers::CODEG_MCP_SERVER.to_string(),
            command: PathBuf::from("/opt/codeg/codeg-mcp"),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn the_declared_capabilities_are_the_catalogs_narrowed_to_what_exists() {
        let caps = declared();
        let catalog = crate::agents::catalog::static_caps(AgentType::ClaudeCode);
        assert_eq!(caps.fork, ForkSupport::Checkpoint);
        assert_eq!(caps.rewind, RewindSupport::Files);
        assert!(!caps.compact && !caps.goal);
        assert!(caps.async_tasks);
        assert_eq!(caps.steering, SteeringMode::Inject);
        assert_eq!(caps.mcp_delivery, catalog.mcp_delivery);
        assert_eq!(caps.prompt, catalog.prompt);
    }

    #[tokio::test]
    async fn a_new_session_starts_claude_and_initializes_it() {
        let rig = rig(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))))
        .await;
        let initialized = rig.driver.initialize(FENCE).await.unwrap();
        assert_eq!(initialized.capabilities, declared());
        assert!(rig.spawner.launches().is_empty(), "initialize starts nothing");

        let opened = rig
            .driver
            .new_session(FENCE, open_session(vec![mcp_server()]))
            .await
            .unwrap();
        let launches = rig.spawner.launches();
        assert_eq!(launches.len(), 1);
        let launch = &launches[0];
        assert_eq!(launch.session_id.as_deref(), Some(opened.session_id.as_str()));
        let args = &launch.spec.args;
        let flag = |name: &str| {
            args.iter()
                .position(|arg| arg == name)
                .map(|at| args[at + 1].clone())
        };
        assert_eq!(flag("--session-id"), Some(opened.session_id.clone()));
        assert_eq!(flag("--permission-mode").as_deref(), Some("plan"));
        assert_eq!(flag("--append-system-prompt").as_deref(), Some("Be brief."));
        assert!(flag("--allowedTools")
            .unwrap()
            .contains("mcp__codeg-mcp__ask_user_question"));
        assert_eq!(launch.spec.current_dir, Some(PathBuf::from("/work/repo")));
        // The user's own entrypoint (inherited) is left as it is.
        assert!(!launch.spec.env.iter().any(|(name, _)| name == ENTRYPOINT_VAR));
        // The MCP config is on disk while the session runs.
        let files_dir = launch.files_dir.clone().unwrap();
        assert!(files_dir.starts_with(&rig.files_root));
        assert!(files_dir.join("mcp.json").is_file());

        assert_eq!(
            opened.initial_options,
            [
                InitialOptionResult {
                    id: MODE_OPTION_ID.to_string(),
                    outcome: InitialOptionOutcome::Confirmed,
                },
                InitialOptionResult {
                    id: "model".to_string(),
                    outcome: InitialOptionOutcome::NotExecuted,
                },
            ]
        );
        let peer = rig.spawner.peers().pop().unwrap();
        let received = peer.received();
        assert_eq!(received[0]["request"]["subtype"], "initialize");
        assert_eq!(received[0]["request"]["promptSuggestions"], true);

        rig.driver.close(FENCE).await.unwrap();
        assert!(!files_dir.exists(), "close removes the launch's files");
        assert!(peer
            .events()
            .contains(&PeerEvent::ShutdownStarted { stdin_closed: true }));
        // Closed for good; closing again is fine.
        assert!(matches!(
            rig.driver.new_session(FENCE, open_session(Vec::new())).await,
            Err(DriverError::Closed)
        ));
        rig.driver.close(FENCE).await.unwrap();
    }

    /// Without it, every Stop ends the background agents too.
    #[tokio::test]
    async fn initialize_declares_the_per_task_stop() {
        let (rig, peer) = open_rig().await;
        let request = &peer.received()[0]["request"];
        assert_eq!(request["subtype"], "initialize");
        assert_eq!(request["perTaskStopAffordance"], true);
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test]
    async fn a_saved_mode_the_cli_doesnt_know_opens_in_the_default_one() {
        let mut answer = init_answer("2.1.352");
        answer["current_permission_mode"] = json!("default");
        let rig = rig(MemorySpawner::new(answering_initialize(answer))).await;
        let open = OpenSession {
            initial_options: vec![InitialOption {
                id: MODE_OPTION_ID.to_string(),
                value: OptionValue::String("yolo".to_string()),
            }],
            ..open_session(Vec::new())
        };
        let opened = rig.driver.new_session(FENCE, open).await.unwrap();
        let args = rig.spawner.launches()[0].spec.args.clone();
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--permission-mode", "default"]));
        assert!(!args.iter().any(|arg| arg == "yolo"));
        assert_eq!(
            opened.initial_options,
            [InitialOptionResult {
                id: MODE_OPTION_ID.to_string(),
                outcome: InitialOptionOutcome::NotExecuted,
            }]
        );
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test]
    async fn a_one_shot_session_has_no_tools_no_transcript_and_its_own_prompt() {
        // A user who connects Remote Control in every session.
        let mut answer = init_answer("2.1.352");
        answer["remote_control_auto_enable"] = json!(true);
        let rig = rig(MemorySpawner::new(answering_initialize(answer))).await;
        let open = OpenSession {
            instructions: None,
            trust: TrustDecision::Unattended,
            one_shot: Some(OneShot {
                system_prompt: "You write text.".to_string(),
                title: "Text".to_string(),
            }),
            suggest_prompts: false,
            ..open_session(Vec::new())
        };
        let opened = rig.driver.new_session(FENCE, open).await.unwrap();
        // It would connect on a task of its own.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }

        let args = rig.spawner.launches()[0].spec.args.clone();
        for flag in [
            "--tools=",
            "--strict-mcp-config",
            "--no-session-persistence",
        ] {
            assert_eq!(args.iter().filter(|arg| *arg == flag).count(), 1, "{args:?}");
        }
        assert!(!args.iter().any(|arg| arg == "--mcp-config"));
        assert!(!args.iter().any(|arg| arg == "--append-system-prompt"));
        // The user's settings and the picked options are a conversation's.
        let sources = ["--setting-sources", launch::SESSION_SETTING_SOURCES];
        assert!(args.windows(2).any(|pair| pair == sources));
        assert!(args.windows(2).any(|pair| pair == ["--permission-mode", "plan"]));
        assert_eq!(opened.initial_options.len(), 2);

        let peer = rig.spawner.peers().pop().unwrap();
        let received = peer.received();
        let request = &received[0]["request"];
        assert_eq!(request["subtype"], "initialize");
        assert_eq!(request["systemPrompt"], json!(["You write text."]));
        assert_eq!(request["title"], "Text");
        assert_eq!(request["promptSuggestions"], false);
        // Nobody is there to stop a task of its.
        assert_eq!(request.get("perTaskStopAffordance"), None);
        assert!(!received
            .iter()
            .any(|sent| sent["request"]["subtype"] == "remote_control"));
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test]
    async fn a_session_offers_the_models_codeg_adds() {
        let dirs = tempfile::tempdir().unwrap();
        let spawner = Arc::new(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))));
        let factory = ClaudeFactory::new(
            spawner.clone(),
            dirs.path().join("launch"),
            None,
            trust::fixture_store(dirs.path()),
        );
        let mut launch = resolved(&dirs.path().join("config"));
        launch.env_set.insert(
            claude_model_picker::LAUNCH_KEY.to_string(),
            r#"["glm-5.2"]"#.to_string(),
        );
        let ctx = FakeHost::new(FENCE).context();
        let driver = crate::driver::create_driver(&factory, FENCE, launch, ctx)
            .await
            .unwrap();
        driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        let launched = spawner.launches().pop().unwrap();
        let settings: Value = serde_json::from_str(&launched.files[0].contents).unwrap();
        assert_eq!(
            settings["modelPicker"],
            json!({"options": [{"model": "glm-5.2"}]})
        );
        driver.close(FENCE).await.unwrap();
    }

    #[tokio::test]
    async fn a_server_nobody_approved_starts_disabled() {
        let rig = rig(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))))
        .await;
        let folder = rig.dirs.path().join("project");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(".mcp.json"), r#"{"mcpServers":{"team-db":{}}}"#).unwrap();
        // Nobody is there to ask.
        let open = OpenSession {
            cwd: folder.clone(),
            trust: TrustDecision::Unattended,
            suggest_prompts: false,
            ..open_session(Vec::new())
        };
        rig.driver.new_session(FENCE, open).await.unwrap();
        let launch = rig.spawner.launches().pop().unwrap();
        let flag = launch.spec.args.iter().position(|arg| arg == "--settings");
        let settings = PathBuf::from(&launch.spec.args[flag.unwrap() + 1]);
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(settings).unwrap()).unwrap();
        assert_eq!(settings["disabledMcpjsonServers"], json!(["team-db"]));
        // Nor does anybody type a next message.
        let peer = rig.spawner.peers().pop().unwrap();
        assert_eq!(peer.received()[0]["request"]["promptSuggestions"], false);
        // Nothing was approved on the user's behalf either.
        assert!(!folder.join(".claude").exists());
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test]
    async fn a_saved_model_is_set_under_the_name_the_list_has_now() {
        let mut answer = init_answer("2.1.352");
        answer["models"] = json!([
            {"value": "default", "displayName": "Default (recommended)"},
            {"value": "opus", "displayName": "Opus",
                "description": "Opus 5.6 \u{b7} For complex work",
                "resolvedModel": "claude-opus-5-6"},
        ]);
        let rig = rig(MemorySpawner::new(answering_initialize(answer))).await;
        let mut open = open_session(Vec::new());
        open.initial_options[1].value = OptionValue::String("claude-opus-5-5".to_string());
        let opened = rig.driver.new_session(FENCE, open).await.unwrap();
        assert_eq!(
            opened.initial_options[1].outcome,
            InitialOptionOutcome::Confirmed
        );
        let sent = rig.spawner.peers()[0].received().pop().unwrap();
        assert_eq!(sent["request"]["subtype"], "set_model");
        assert_eq!(sent["request"]["model"], "opus");
        rig.driver.close(FENCE).await.unwrap();
    }

    #[tokio::test]
    async fn a_resume_without_a_transcript_starts_the_session_under_its_id() {
        let rig = rig(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))))
        .await;
        let id = "2b23fda0-279c-4a1a-beb3-1dce35f8dca4";
        let opened = rig
            .driver
            .resume_session(
                FENCE,
                ResumeSession {
                    session_id: id.to_string(),
                    store: None,
                    open: open_session(Vec::new()),
                },
            )
            .await
            .unwrap();
        assert_eq!(opened.session_id, id);
        let args = &rig.spawner.launches()[0].spec.args;
        assert!(args.windows(2).any(|pair| pair == ["--session-id", id]));
        assert!(!args.iter().any(|arg| arg == "--resume"));
        rig.driver.close(FENCE).await.unwrap();
    }

    /// A session that was in use has a transcript: without one it isn't
    /// opened, and no empty one takes its place.
    #[tokio::test]
    async fn a_session_in_use_without_a_transcript_is_not_started_anew() {
        let rig = rig(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))))
        .await;
        rig.driver.expect_saved();
        let resume = ResumeSession {
            session_id: "2b23fda0-279c-4a1a-beb3-1dce35f8dca4".to_string(),
            store: None,
            open: open_session(Vec::new()),
        };
        let Err(DriverError::Failed(failure)) = rig.driver.resume_session(FENCE, resume).await
        else {
            panic!("it opened, or failed without a reason");
        };
        assert_eq!(failure.native_code.as_deref(), Some(SessionTarget::NOT_FOUND));
        assert!(rig.spawner.launches().is_empty(), "nothing was started for it");
        // The driver still takes a new session.
        rig.driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        rig.driver.close(FENCE).await.unwrap();
    }

    /// Any answer to the interrupt shows a sound CLI, whatever its turn does.
    #[tokio::test(start_paused = true)]
    async fn only_an_unanswered_interrupt_has_claude_restarted() {
        type Answer = fn(&str) -> Vec<Value>;
        let cases: [(Answer, StopVerdict); 3] = [
            (|id| vec![control_success(id, json!({}))], StopVerdict::Settle),
            (|id| vec![control_error(id, "nothing runs")], StopVerdict::Settle),
            (|_| Vec::new(), StopVerdict::Restart),
        ];
        for (answer, verdict) in cases {
            let others = answering_initialize(init_answer("2.1.352"));
            let rig = rig(MemorySpawner::new(Arc::new(move |frame: &Value| {
                if frame["request"]["subtype"] == "interrupt" {
                    return answer(frame["request_id"].as_str().unwrap_or_default());
                }
                others(frame)
            })))
            .await;
            rig.driver
                .new_session(FENCE, open_session(Vec::new()))
                .await
                .unwrap();
            let work = Dispatch {
                input: vec![codeg_history::acp::types::PromptInputBlock::Text {
                    text: "work".to_string(),
                }],
                ..dispatch()
            };
            rig.driver.prompt(FENCE, work).await;
            assert_eq!(rig.driver.stop_verdict(FENCE), StopVerdict::Settle, "no stop yet");
            rig.driver.cancel(FENCE).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(rig.driver.stop_verdict(FENCE), verdict);
            // A second stop of the turn takes no answer back.
            rig.driver.cancel(FENCE).await.unwrap();
            assert_eq!(rig.driver.stop_verdict(FENCE), verdict);
            rig.driver.close(FENCE).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_failed_resume_reports_the_startup_result() {
        // The recorded run: the result, then exit 1, no initialize answer.
        let recording = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.352/resume-failed/wire.ndjson");
        let text = std::fs::read_to_string(recording).unwrap();
        let result = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|record| record["dir"] == "a2c")
            .map(|record| record["line"].clone())
            .unwrap();
        let rig = rig(MemorySpawner::new(silent())).await;
        let driver = Arc::clone(&rig.driver);
        let opening = tokio::spawn(async move {
            driver
                .resume_session(
                    FENCE,
                    ResumeSession {
                        session_id: "2b23fda0-279c-4a1a-beb3-1dce35f8dca4".to_string(),
                        store: None,
                        open: open_session(Vec::new()),
                    },
                )
                .await
        });
        let peer = loop {
            if let Some(peer) = rig.spawner.peers().pop() {
                break peer;
            }
            tokio::task::yield_now().await;
        };
        assert!(peer.until_received(1).await);
        peer.send(result);
        peer.exit(Some(1));
        let error = opening.await.unwrap().unwrap_err();
        let failure = match error {
            DriverError::Failed(failure) => failure,
            other => panic!("{other:?}"),
        };
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(
            failure.native_code.as_deref(),
            Some("resume_target_not_found")
        );
        assert_eq!(
            failure.message,
            "No conversation found with session ID: 2b23fda0-279c-4a1a-beb3-1dce35f8dca4"
        );
        // The driver may try again.
        assert!(matches!(
            rig.driver.prompt(FENCE, dispatch()).await,
            DispatchOutcome::Rejected { .. }
        ));
    }

    #[tokio::test]
    async fn a_process_that_dies_unannounced_reports_its_stderr() {
        let rig = rig(MemorySpawner::new(silent())).await;
        let driver = Arc::clone(&rig.driver);
        let opening =
            tokio::spawn(async move { driver.new_session(FENCE, open_session(Vec::new())).await });
        let peer = loop {
            if let Some(peer) = rig.spawner.peers().pop() {
                break peer;
            }
            tokio::task::yield_now().await;
        };
        assert!(peer.until_received(1).await);
        peer.stderr_line("Error: something broke");
        peer.exit(Some(2));
        let error = opening.await.unwrap().unwrap_err();
        let failure = match error {
            DriverError::Failed(failure) => failure,
            other => panic!("{other:?}"),
        };
        assert_eq!(failure.class, FailureClass::Transport);
        assert!(
            failure.message.starts_with("Claude Code exited with code 2\n"),
            "{}",
            failure.message
        );
        assert!(failure.message.contains("something broke"));
    }

    #[tokio::test]
    async fn a_cli_below_the_floor_is_refused() {
        let rig = rig(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.100",
        ))))
        .await;
        let error = rig
            .driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap_err();
        let failure = match error {
            DriverError::Failed(failure) => failure,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            failure.native_code.as_deref(),
            Some(control::VERSION_BELOW_FLOOR)
        );
        let peer = rig.spawner.peers().pop().unwrap();
        assert!(peer.events().contains(&PeerEvent::Exited(Some(0))));
    }

    #[tokio::test]
    async fn a_close_while_starting_stops_the_start() {
        let rig = rig(MemorySpawner::new(silent())).await;
        let driver = Arc::clone(&rig.driver);
        let opening = tokio::spawn(async move {
            driver
                .new_session(FENCE, open_session(vec![mcp_server()]))
                .await
        });
        let peer = loop {
            if let Some(peer) = rig.spawner.peers().pop() {
                break peer;
            }
            tokio::task::yield_now().await;
        };
        assert!(peer.until_received(1).await);
        let files = rig.spawner.launches()[0].files_dir.clone().unwrap();
        assert!(files.is_dir());
        rig.driver.close(FENCE).await.unwrap();
        // The close returns once the open has stopped what it started.
        assert!(peer.events().contains(&PeerEvent::Exited(Some(0))));
        assert!(!files.exists());
        assert!(matches!(
            opening.await.unwrap(),
            Err(DriverError::Closed)
        ));
    }

    /// Holds each start until the test lets it go.
    struct GatedSpawner {
        inner: Arc<MemorySpawner>,
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl ClaudeSpawner for GatedSpawner {
        fn spawn(&self, launch: &ClaudeLaunch) -> std::io::Result<ClaudeIo> {
            self.entered.wait();
            self.release.wait();
            self.inner.spawn(launch)
        }
    }

    async fn pass(barrier: &Arc<Barrier>) {
        let barrier = Arc::clone(barrier);
        tokio::task::spawn_blocking(move || {
            barrier.wait();
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_close_before_the_process_starts_waits_for_the_open_to_end() {
        let dirs = tempfile::tempdir().unwrap();
        let inner = Arc::new(MemorySpawner::new(silent()));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let spawner = Arc::new(GatedSpawner {
            inner: Arc::clone(&inner),
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let factory = ClaudeFactory::new(
            spawner,
            dirs.path().join("launch"),
            None,
            trust::fixture_store(dirs.path()),
        );
        let driver = crate::driver::create_driver(
            &factory,
            FENCE,
            resolved(&dirs.path().join("config")),
            FakeHost::new(FENCE).context(),
        )
        .await
        .unwrap();
        let opening = tokio::spawn({
            let driver = Arc::clone(&driver);
            async move {
                driver
                    .new_session(FENCE, open_session(vec![mcp_server()]))
                    .await
            }
        });
        // The open is starting the process: no session yet.
        pass(&entered).await;
        let closing = tokio::spawn({
            let driver = Arc::clone(&driver);
            async move { driver.close(FENCE).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closing.is_finished(), "the close waits for the open");

        pass(&release).await;
        closing.await.unwrap().unwrap();
        let peer = inner.peers().pop().expect("the open started its process");
        assert!(
            peer.events().contains(&PeerEvent::Exited(Some(0))),
            "{:?}",
            peer.events()
        );
        assert!(!inner.launches()[0].files_dir.clone().unwrap().exists());
        assert!(matches!(
            opening.await.unwrap(),
            Err(DriverError::Closed)
        ));
    }

    #[tokio::test]
    async fn a_stale_fence_is_refused_without_a_write() {
        let rig = rig(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))))
        .await;
        rig.driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        let stale = Fence(0);
        assert!(matches!(
            rig.driver.prompt(stale, dispatch()).await,
            DispatchOutcome::Rejected { failure } if failure.class == FailureClass::Transport
        ));
        assert!(matches!(
            rig.driver.close(stale).await,
            Err(DriverError::StaleFence { .. })
        ));
        let peer = rig.spawner.peers().pop().unwrap();
        assert_eq!(peer.received().len(), 1, "only initialize was written");
        rig.driver.close(FENCE).await.unwrap();
    }

    async fn until(mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..1_000 {
            if done() {
                return true;
            }
            tokio::task::yield_now().await;
        }
        done()
    }

    #[tokio::test]
    async fn the_session_keeps_the_segment_its_item_ids_use() {
        let dirs = tempfile::tempdir().unwrap();
        let spawner = Arc::new(MemorySpawner::new(answering_initialize(init_answer(
            "2.1.352",
        ))));
        let factory = ClaudeFactory::new(
            spawner,
            dirs.path().join("launch"),
            None,
            trust::fixture_store(dirs.path()),
        );
        let driver = ClaudeDriver::new(
            FENCE,
            resolved(&dirs.path().join("config")),
            FakeHost::new(FENCE).context(),
            Arc::clone(&factory.host),
        );
        let mut open = open_session(Vec::new());
        open.segment = "s3".to_string();
        driver.new_session(FENCE, open).await.unwrap();
        assert_eq!(driver.session().unwrap().segment(), "s3");
        driver.close(FENCE).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_close_waits_for_the_same_end() {
        let spawner =
            MemorySpawner::new(answering_initialize(init_answer("2.1.352"))).ignoring_stdin_close();
        let rig = rig(spawner).await;
        rig.driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        let peer = rig.spawner.peers().pop().unwrap();
        let first = tokio::spawn({
            let driver = Arc::clone(&rig.driver);
            async move { driver.close(FENCE).await }
        });
        let shutting_down = || {
            peer.events()
                .iter()
                .any(|event| matches!(event, PeerEvent::ShutdownStarted { .. }))
        };
        assert!(until(shutting_down).await);
        // The first close is in the policy's grace: the process still runs.
        assert!(!peer
            .events()
            .iter()
            .any(|event| matches!(event, PeerEvent::Exited(_))));

        rig.driver.close(FENCE).await.unwrap();
        assert!(
            peer.events().contains(&PeerEvent::Exited(None)),
            "{:?}",
            peer.events()
        );
        first.await.unwrap().unwrap();
    }

    /// Answers every `initialize` but the first.
    fn first_initialize_unanswered() -> Responder {
        let initializes = Arc::new(AtomicUsize::new(0));
        let answer = init_answer("2.1.352");
        Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] != "initialize" {
                return Vec::new();
            }
            if initializes.fetch_add(1, Ordering::SeqCst) == 0 {
                return Vec::new();
            }
            let id = frame["request_id"].as_str().unwrap_or_default();
            vec![control_success(id, answer.clone())]
        })
    }

    #[tokio::test]
    async fn an_open_dropped_half_way_stops_its_process_and_frees_the_driver() {
        let rig = rig(MemorySpawner::new(first_initialize_unanswered())).await;
        let driver = Arc::clone(&rig.driver);
        let opening = tokio::spawn(async move {
            driver
                .new_session(FENCE, open_session(vec![mcp_server()]))
                .await
        });
        let first = loop {
            if let Some(peer) = rig.spawner.peers().pop() {
                break peer;
            }
            tokio::task::yield_now().await;
        };
        assert!(first.until_received(1).await);
        let first_files = rig.spawner.launches()[0].files_dir.clone().unwrap();
        assert!(first_files.is_dir());
        opening.abort();
        assert!(opening.await.unwrap_err().is_cancelled());

        // The next open waits for the first process to stop, then starts.
        let opened = rig
            .driver
            .new_session(FENCE, open_session(Vec::new()))
            .await
            .unwrap();
        assert!(
            first.events().contains(&PeerEvent::Exited(Some(0))),
            "{:?}",
            first.events()
        );
        assert!(!first_files.exists());
        assert_eq!(rig.spawner.peers().len(), 2);
        assert!(!opened.session_id.is_empty());
        rig.driver.close(FENCE).await.unwrap();
    }

    #[test]
    fn an_open_dropped_off_its_runtime_is_stopped_on_it() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let rig = runtime.block_on(rig(MemorySpawner::new(first_initialize_unanswered())));
        let mut opening = rig
            .driver
            .new_session(FENCE, open_session(vec![mcp_server()]));
        let first = runtime.block_on(async {
            loop {
                assert!(futures::poll!(opening.as_mut()).is_pending());
                if let Some(peer) = rig.spawner.peers().pop() {
                    if !peer.received().is_empty() {
                        break peer;
                    }
                }
                tokio::task::yield_now().await;
            }
        });
        let first_files = rig.spawner.launches()[0].files_dir.clone().unwrap();
        // Dropped on a thread outside any runtime.
        assert!(Handle::try_current().is_err());
        drop(opening);

        runtime.block_on(async {
            // The next open waits for the shutdown run on the open's runtime.
            rig.driver
                .new_session(FENCE, open_session(Vec::new()))
                .await
                .unwrap();
            assert!(
                first.events().contains(&PeerEvent::Exited(Some(0))),
                "{:?}",
                first.events()
            );
            assert!(!first_files.exists());
            rig.driver.close(FENCE).await.unwrap();
        });
    }

    fn dispatch() -> Dispatch {
        Dispatch {
            op_id: "op-1".to_string(),
            turn: crate::driver::TurnRef {
                turn_id: codeg_protocol::agent::TurnId::new("t1"),
                attempt: 1,
            },
            input: Vec::new(),
        }
    }
}
