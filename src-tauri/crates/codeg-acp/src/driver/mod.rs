//! The `AgentDriver` seam (DESIGN §2.1–§2.2) and the shared runtime pieces every
//! driver builds on. `mod.rs`, `capabilities` and `fake` are task P3's; `process`
//! and `framing` A1's; `shell` A2's; `turn` A3's; `broker` A4's.
//!
//! A driver is a session-scoped handle that reports protocol facts. It owns
//! its transport (stdio, a pooled app-server, HTTP + SSE) and nothing else:
//! lifecycle stays in ConnectionShell, turn boundaries in the TurnController,
//! open requests in the RequestBroker, continuation in the move engine. The
//! driver talks to them only through the handles in [`DriverContext`]:
//!
//! - [`EventSink`] (ConnectionShell): item, session and thread events.
//! - [`TurnHandle`] (TurnController): turns the agent starts, later delivery
//!   evidence, consumed steers, native turn ends, holds. The controller, not
//!   the driver, publishes `turn.started` / `turn.completed`.
//! - [`BrokerHandle`] (RequestBroker): open and withdraw requests. The broker
//!   holds them and resolves them by compare-and-swap; the winning answer
//!   comes back through [`AgentDriver::respond`], on ConnectionShell's control
//!   lane.
//!
//! Every call carries the connection generation's [`Fence`]. A driver answers
//! a call with a fence other than its own with [`DriverError::StaleFence`]
//! (or a `Rejected` dispatch), and the handles drop whatever a stale driver
//! sends, so late answers and late events of a replaced session go nowhere.
//!
//! Per-kind services outside any session — [`AuthProbe`], [`TrustStore`],
//! [`AccountLogin`] — have default methods with the ACP behaviour: sign-in
//! state `unknown`, no native trust to ask about, no in-app sign-in (callers
//! fall back to the terminal).

pub mod broker;
pub mod capabilities;
#[cfg(any(test, feature = "test-utils"))]
pub mod fake;
pub mod framing;
pub mod process;
pub mod registry;
pub mod shell;
pub mod turn;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, ApprovalSubject, AuthState, CancelCause, ConfigOption, DispatchOutcome, Failure,
    GoalAction, InitialOption, InitialOptionResult, ItemId, OptionValue, Request,
    RequestAnswer, RequestId, ResolvedLaunch, SessionCapabilities, SetterOutcome,
    SignInFailure, SignInInteraction, SteerOutcome, StopReason, TrustRecord, TurnId,
};

use self::capabilities::CapabilityError;
use self::process::LaunchSpec;

/// A connection generation. ConnectionShell bumps it on every (re)connect and
/// creates the driver with it; every call and every event carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fence(pub u64);

/// One attempt of a logical turn. A held turn that goes on continues the same
/// `turn_id` with the next `attempt` (§5C).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TurnRef {
    pub turn_id: TurnId,
    pub attempt: u32,
}

// ---------------------------------------------------------------------------
// Handles the shared pieces implement and drivers call.
// ---------------------------------------------------------------------------

/// Where a driver publishes item, session and thread events (implemented by
/// ConnectionShell). Non-blocking.
pub trait EventSink: Send + Sync {
    /// Publish `event`. `false` when `fence` is stale and the event was
    /// dropped. Drivers don't send `turn.*` or `request.*` events here; those
    /// belong to the TurnController and the RequestBroker.
    fn emit(&self, fence: Fence, event: AgentEvent) -> bool;
    /// Whether the session's goal runs now. For the readers inside Codeg
    /// only: what the clients show of a goal is its items. A stale `fence` is
    /// ignored.
    fn goal_runs(&self, _fence: Fence, _runs: bool) {}
    /// Until when the agent's process has to stay for the jobs the session
    /// scheduled, which it runs by itself when their time comes; `None`: no job
    /// waits. For the readers inside Codeg only, and only when it changes. A
    /// stale `fence` is ignored.
    fn waits_until(&self, _fence: Fence, _until: Option<DateTime<Utc>>) {}
}

/// The TurnController as a driver sees it. Non-blocking; every method ignores
/// a stale fence.
pub trait TurnHandle: Send + Sync {
    /// The agent started a turn of its own (a wake turn, a turn reading a
    /// background task's result). Returns its ref, or `None` when the fence is
    /// stale or a turn is already running (the activity belongs to it).
    fn agent_turn_started(&self, fence: Fence) -> Option<TurnRef>;
    /// Later delivery evidence for an earlier dispatch (`Admitted` →
    /// `Accepted`), same `op_id` and turn.
    fn dispatch_update(&self, fence: Fence, update: DispatchUpdate);
    /// The running turn consumed the steer `op_id`.
    fn steer_consumed(&self, fence: Fence, op_id: &str);
    /// The native turn ended. The controller de-duplicates by
    /// `(turn_id, attempt)`, holds one that ended on its connection, and
    /// publishes the one logical `turn.completed`.
    fn turn_ended(&self, fence: Fence, end: TurnEnd);
    /// Hold the turn open (`Some`) or release it (`None`).
    fn set_hold(&self, fence: Fence, turn: &TurnRef, hold: Option<TurnHold>);
}

/// The RequestBroker as a driver sees it. Non-blocking.
pub trait BrokerHandle: Send + Sync {
    /// Register `request` and publish `request.open`. `false` when the fence is
    /// stale or a request with that id is already open. The answer arrives at
    /// [`AgentDriver::respond`].
    fn open(&self, fence: Fence, request: Request) -> bool;
    /// The agent withdrew the request or it lapsed on the agent's side
    /// (ACP `$/cancel_request`, Codex `serverRequest/resolved`, a Claude
    /// control cancel, a Pi dialog timeout). Publishes `request.withdrawn`.
    fn withdraw(&self, fence: Fence, request_id: &RequestId, cause: CancelCause);
}

/// The handles a driver is created with.
#[derive(Clone)]
pub struct DriverContext {
    pub events: Arc<dyn EventSink>,
    pub turns: Arc<dyn TurnHandle>,
    pub requests: Arc<dyn BrokerHandle>,
}

/// Later delivery evidence for a dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchUpdate {
    pub op_id: String,
    pub turn: TurnRef,
    pub outcome: DispatchOutcome,
}

/// A native turn end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnEnd {
    pub turn: TurnRef,
    pub stop_reason: StopReason,
    pub failure: Option<Failure>,
}

/// Why a turn stays open although the agent isn't streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnHold {
    /// Parked on a usage limit (Claude ≥2.1.348 `api_retry{usage_limit}`):
    /// Codeg takes the turn over and goes on with it, now or at the reset; the
    /// delegation, assistant and work-board timeouts don't count it.
    UsageLimit { failure: Failure },
}

// ---------------------------------------------------------------------------
// The driver.
// ---------------------------------------------------------------------------

/// What becomes of a stop whose turn hasn't ended in the grace it gets
/// ([`AgentDriver::stop_verdict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopVerdict {
    /// The agent answered the stop, so its process is sound: the turn is
    /// published `cancelled` and the process stays.
    Settle,
    /// The agent never answered it: in the same step the process is replaced
    /// under the same session, and the turn is published `cancelled` once
    /// that is open again.
    Restart,
    /// The process answers but can't be replaced (other sessions run on it):
    /// the turn stays open until it ends, and the host asks again.
    Wait,
}

/// What `initialize` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Initialized {
    /// The negotiated capabilities.
    pub capabilities: SessionCapabilities,
    /// The option catalog, available before a session exists.
    pub options: Vec<ConfigOption>,
    /// The CLI's version, when the handshake says.
    pub version: Option<String>,
}

/// How to open a session.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenSession {
    pub cwd: PathBuf,
    /// The transcript segment the session's items are keyed under
    /// (`codeg_history::segments::segment_label`): `s0` for a conversation's
    /// original segment, `s<move seq>` after a move into a new session
    /// (`MoveMethod::opens_segment`). Live item ids must use it so they equal the
    /// history ids of that segment.
    pub segment: String,
    pub mcp_servers: Vec<McpServer>,
    /// Applied as the session opens; each gets an [`InitialOptionResult`].
    pub initial_options: Vec<InitialOption>,
    /// Text Codeg adds to the agent's system prompt.
    pub instructions: Option<String>,
    pub trust: TrustDecision,
    /// The session writes one text and ends; `None` for a conversation.
    pub one_shot: Option<OneShot>,
    /// Somebody types into the session: predict their next message after a
    /// turn ([`SessionPatch::prompt_suggestion`]), where the agent can. Each
    /// one is a request to the model.
    ///
    /// [`SessionPatch::prompt_suggestion`]: codeg_protocol::agent::SessionPatch::prompt_suggestion
    pub suggest_prompts: bool,
}

/// A session opened for a single generated text (`acp::one_shot`: a commit
/// message, a PR text), which nobody ever sees. Each driver keeps these
/// promises with its CLI's own means:
///
/// - nothing is saved on disk;
/// - no title and no next prompt is asked of the model;
/// - none of the user's MCP servers starts, and the agent has no tools as far
///   as its CLI can leave them out.
///
/// Its account, options, settings and hooks are a conversation's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShot {
    /// In place of the agent's own system prompt, where the CLI drops every
    /// tool that one describes (Claude Code, Pi).
    pub system_prompt: String,
    /// The session's title, where that keeps the agent from writing one.
    pub title: String,
}

/// An existing native session to open (`load_session` replays its history as
/// items, `resume_session` doesn't).
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeSession {
    pub session_id: String,
    /// The native file to open when the session isn't found by id alone
    /// (Codex rollout `path`, Pi `--session <abs>`).
    pub store: Option<PathBuf>,
    pub open: OpenSession,
}

/// What opening a session reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOpened {
    pub session_id: String,
    /// The session-narrowed capabilities.
    pub capabilities: SessionCapabilities,
    pub options: Vec<ConfigOption>,
    pub initial_options: Vec<InitialOptionResult>,
}

/// A prompt or steer to deliver. The TurnController mints `turn`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispatch {
    pub op_id: String,
    pub turn: TurnRef,
    pub input: Vec<PromptInputBlock>,
}

/// An MCP server Codeg hands the agent. Never serialized; `Debug` hides env
/// and header values.
#[derive(Clone, PartialEq, Eq)]
pub enum McpServer {
    Stdio {
        name: String,
        command: PathBuf,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        name: String,
        url: String,
        headers: BTreeMap<String, String>,
    },
}

/// Without what a key may be in: the arguments (only how many there are), the
/// address, the values of variables and headers.
impl fmt::Debug for McpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio {
                name,
                command,
                args,
                env,
            } => f
                .debug_struct("Stdio")
                .field("name", name)
                .field("command", command)
                .field("args", &args.len())
                .field("env", &env.keys().collect::<Vec<_>>())
                .finish(),
            Self::Http { name, headers, .. } => f
                .debug_struct("Http")
                .field("name", name)
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

/// How the folder's trust questions (§6) were settled before the session
/// starts. Drivers turn it into the native form: Codex per-thread
/// `projects.<root>.trust_level`, Pi `--approve` / `--no-approve`.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum TrustDecision {
    /// Nothing was asked: decided natively already, or the kind never asks.
    /// Drivers pass nothing, so a saved native answer is honoured.
    #[default]
    NotAsked,
    /// The user answered the cards ConnectionShell showed (native option ids).
    Answered(Vec<TrustAnswer>),
    /// An unattended run: never block, run without the folder's own config.
    Unattended,
}

/// One answered trust card.
#[derive(Debug, Clone, PartialEq)]
pub struct TrustAnswer {
    pub subject: ApprovalSubject,
    pub answer: RequestAnswer,
}

/// A fork's new native session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forked {
    pub session_id: String,
}

/// One agent session. Required methods are DESIGN §2.1's; the optional ones
/// sit behind accessors that return `None` unless the driver implements them,
/// gated by [`SessionCapabilities`] (registration checks that every declared
/// capability is implemented: [`capabilities::check_implemented`]).
///
/// There is no `list_sessions`, `read_snapshot` or `usage_limits`: history
/// belongs to the parsers, snapshots to `SessionState`, usage to
/// `usage_limits` (drivers only push observations into it).
#[async_trait]
pub trait AgentDriver: Send + Sync {
    /// Handshake: negotiated capabilities and the option catalog.
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError>;

    async fn new_session(
        &self,
        fence: Fence,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError>;

    /// Open an existing session and replay its history as items.
    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError>;

    /// Open an existing session without replaying it.
    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError>;

    /// Deliver a prompt. The outcome is graded by delivery evidence for this
    /// operation; a stale fence is `Rejected` (`Transport`), an unclear write
    /// `Unknown`. Later evidence goes through [`TurnHandle::dispatch_update`].
    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome;

    /// Cancel the running turn; nothing to do when idle.
    async fn cancel(&self, fence: Fence) -> Result<(), DriverError>;

    /// [`Self::cancel`] when the user stops everything, not only the turn:
    /// also what was left running in the background. The host stops the tasks
    /// it knows of itself ([`TaskControl::stop_task`]); one the turn has just
    /// left, or leaves as it ends, only the driver knows.
    async fn cancel_all(&self, fence: Fence) -> Result<(), DriverError> {
        self.cancel(fence).await
    }

    /// The turn a [`Self::cancel`] was for is still open once the grace ran
    /// out: what the host does about it, in the step it asks. Asked only when
    /// the host can restart the session, and again about every second while
    /// the answer is [`StopVerdict::Wait`]. Must not wait or do any I/O.
    ///
    /// `Restart` is a commitment on both sides. The host calls
    /// [`Self::close`] next, whatever has become of the turn by then (it may
    /// end right after this answer), so a driver that shares its process may
    /// let nobody else onto it from this answer on: that close is where it
    /// lets go. And the close must end the process even though it says
    /// nothing. Never `Restart` when the agent answered the stop: a sound
    /// process may still hold background work the user kept.
    fn stop_verdict(&self, _fence: Fence) -> StopVerdict {
        StopVerdict::Settle
    }

    /// The files of the session [`Self::resume_session`] opens next with `open` were
    /// just copied here, and it goes on from `ancestors` (their ids, the oldest
    /// first), which the agent may know already or not. One that knows the past of a
    /// session only once it has opened what that is in opens each of them, and lets
    /// it go again; one that may open another session in the place of a file it
    /// doesn't take sees to it that it didn't.
    async fn learn_sessions(
        &self,
        _fence: Fence,
        _ancestors: &[String],
        _open: &OpenSession,
    ) -> Result<(), DriverError> {
        Ok(())
    }

    /// Something was said in the session [`Self::resume_session`] opens next:
    /// a driver that would open an empty one in the place of one it finds
    /// nothing of refuses instead
    /// ([`SessionTarget::NOT_FOUND`](shell::SessionTarget::NOT_FOUND)).
    fn expect_saved(&self) {}

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError>;

    /// Hand the broker's winning answer to the agent.
    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError>;

    /// Refuse the request this once, as nobody answered it in time: the agent
    /// goes on with its turn, and is asked again another time. `note` tells it
    /// why, where the protocol carries words.
    async fn refuse_once(
        &self,
        fence: Fence,
        request_id: &RequestId,
        note: &str,
    ) -> Result<(), DriverError> {
        let feedback = Some(note.to_owned());
        self.respond(fence, request_id, RequestAnswer::Decline { feedback })
            .await
    }

    /// Release this session only, and return once its writer has stopped
    /// (Codex: `thread/closed` / `notLoaded`; never stops other threads).
    async fn close(&self, fence: Fence) -> Result<(), DriverError>;

    /// Resolves when this session can say nothing more because its process is
    /// gone by itself (never for a `close`): the failure to report. The driver
    /// has settled its own turns and items by then. Default: never resolves.
    async fn exited(&self, _fence: Fence) -> Failure {
        std::future::pending().await
    }

    /// Whether the session that is open went on without Codeg since `since`,
    /// when Codeg was cut off in it: its turn ended after all, or somebody else
    /// ran it, as an agent does that goes on by itself with what was
    /// interrupted. An error is "it can't be told". Default: no agent but Codeg
    /// goes on with a session.
    async fn went_on_since(
        &self,
        _fence: Fence,
        _since: DateTime<Utc>,
    ) -> Result<bool, DriverError> {
        Ok(false)
    }

    /// Give the session `title` (the user renamed the conversation), where
    /// the agent keeps one of its own.
    async fn set_title(&self, _fence: Fence, _title: &str) -> Result<(), DriverError> {
        Err(DriverError::Unsupported { op: "set_title" })
    }

    /// `steering: inject`.
    fn steering(&self) -> Option<&dyn Steering> {
        None
    }

    /// `fork` other than `none`.
    fn forking(&self) -> Option<&dyn Forking> {
        None
    }

    /// `rewind` other than `none`.
    fn rewinding(&self) -> Option<&dyn Rewinding> {
        None
    }

    /// `compact`.
    fn compacting(&self) -> Option<&dyn Compacting> {
        None
    }

    /// `async_tasks`.
    fn task_control(&self) -> Option<&dyn TaskControl> {
        None
    }

    /// `goal`.
    fn goals(&self) -> Option<&dyn Goals> {
        None
    }

    /// The option catalog before a session exists (Codex `model/list`, Pi
    /// `get_available_models`, ACP `session/options`).
    fn option_probe(&self) -> Option<&dyn OptionProbe> {
        None
    }
}

#[async_trait]
pub trait Steering: Send + Sync {
    /// Inject into the running turn; `PromptRequired` when it settled first.
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError>;
}

#[async_trait]
pub trait Forking: Send + Sync {
    /// Fork at `at` (`checkpoint`), or at the tip when `None`. On `Ok` the
    /// driver's session is the fork; on `Err` it is still the parent.
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError>;
}

#[async_trait]
pub trait Rewinding: Send + Sync {
    /// Rewind to just before the user message `before` (the driver emits
    /// `thread.truncate`), restoring files too when `restore_files` (`files`).
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError>;
}

#[async_trait]
pub trait Compacting: Send + Sync {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError>;
}

#[async_trait]
pub trait TaskControl: Send + Sync {
    /// Stop a background task; `false` when it wasn't running.
    async fn stop_task(&self, fence: Fence, task_id: &str) -> Result<bool, DriverError>;
}

#[async_trait]
pub trait Goals: Send + Sync {
    async fn goal(&self, fence: Fence, action: GoalAction) -> Result<(), DriverError>;
}

#[async_trait]
pub trait OptionProbe: Send + Sync {
    async fn probe_options(
        &self,
        fence: Fence,
        cwd: &Path,
    ) -> Result<Vec<ConfigOption>, DriverError>;
}

/// One registered driver kind.
#[async_trait]
pub trait DriverFactory: Send + Sync {
    /// The static capabilities this kind declares (catalog ∩ driver).
    fn declared(&self) -> SessionCapabilities;

    /// A driver for one connection generation.
    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError>;

    /// How the agent's own command line is run for `launch`: its sign-in is a
    /// command of it. `None`: `launch.program` is that.
    async fn command_line(
        &self,
        _launch: &ResolvedLaunch,
    ) -> Result<Option<CommandLine>, DriverError> {
        Ok(None)
    }
}

/// [`DriverFactory::command_line`].
pub struct CommandLine {
    /// The program, and the arguments that come before those of a command.
    pub spec: LaunchSpec,
    /// The files it reads, which go with this.
    pub files: Box<dyn Any + Send + Sync>,
}

/// Create a driver and check that it implements everything its factory
/// declares. The only way ConnectionShell creates drivers.
pub async fn create_driver(
    factory: &dyn DriverFactory,
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
) -> Result<Arc<dyn AgentDriver>, DriverError> {
    let driver = factory.create(fence, launch, ctx).await?;
    capabilities::check_implemented(&factory.declared(), driver.as_ref())?;
    Ok(driver)
}

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error("stale call: fence {got:?}, the driver is at {current:?}")]
    StaleFence { current: Fence, got: Fence },
    #[error("{op} is not supported by this agent")]
    Unsupported { op: &'static str },
    #[error("the session is closed")]
    Closed,
    #[error("no open request {0}")]
    UnknownRequest(RequestId),
    /// `rewind`: the agent holds no such message, so there is nothing to cut
    /// (it was stopped before the agent wrote it down). Nothing changed.
    #[error("this message is not in the agent's history")]
    NotRecorded,
    #[error("{0}")]
    Failed(Box<Failure>),
    /// `AccountLogin::begin`: it can't be signed in to this way, for a reason
    /// that the page has words for.
    #[error("{message}")]
    SignIn { why: SignInFailure, message: String },
    #[error(transparent)]
    Capability(#[from] CapabilityError),
}

impl DriverError {
    pub fn failed(failure: Failure) -> Self {
        Self::Failed(Box::new(failure))
    }
}

// ---------------------------------------------------------------------------
// Per-kind services (readiness, sign-in, trust).
// ---------------------------------------------------------------------------

/// A sign-in check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthReport {
    pub state: AuthState,
    /// Who is signed in, when the probe can tell. Two homes signed into the
    /// same account are the same account when one is used up.
    pub account: Option<AccountIdentity>,
    /// When the credential expires (a readiness advisory).
    pub expires_at: Option<DateTime<Utc>>,
    /// Where only files tell it: what they hold, as a fingerprint. That there
    /// is a login doesn't say it is good: the same one again is the one the
    /// agent refused. `None` for an answer of the agent's own.
    pub login: Option<String>,
}

impl Default for AuthReport {
    /// `unknown`: what an ACP agent without `auth/status` reports.
    fn default() -> Self {
        Self {
            state: AuthState::Unknown,
            account: None,
            expires_at: None,
            login: None,
        }
    }
}

/// An opaque, stable account identity: a hash of the provider's account id,
/// never a name or email (those are never logged or pushed).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccountIdentity(pub String);

/// Reads whether an instance is signed in, under its [`ResolvedLaunch`].
#[async_trait]
pub trait AuthProbe: Send + Sync {
    /// Default: `unknown` (ACP without `auth/status`). `unknown` never shows
    /// as signed out and never blocks launch.
    async fn probe(&self, _launch: &ResolvedLaunch) -> AuthReport {
        AuthReport::default()
    }
}

/// A kind's native trust store (§6): asks what the CLI would ask, writes the
/// answer where the CLI keeps it, lists and revokes saved entries.
#[async_trait]
pub trait TrustStore: Send + Sync {
    /// The answer Codeg gives in the user's place, for a folder that is its
    /// own (a temporary chat's) and has nothing in it to trust: not shown,
    /// not [recorded](Self::record), passed on to the driver with the others.
    /// Default: `None`.
    async fn own_answer(
        &self,
        _launch: &ResolvedLaunch,
        _cwd: &Path,
    ) -> Result<Option<TrustAnswer>, DriverError> {
        Ok(None)
    }

    /// The next card to show before starting in `cwd`, given the cards
    /// answered so far; `None` when nothing (more) needs asking. Default:
    /// `None` (no native trust).
    async fn pending_card(
        &self,
        _launch: &ResolvedLaunch,
        _cwd: &Path,
        _answered: &[TrustAnswer],
    ) -> Result<Option<Request>, DriverError> {
        Ok(None)
    }

    /// Whether an option of the card refuses the start itself, as the CLI's
    /// own "No, exit" does: no session opens in the folder. Declining a card
    /// always does. Default: `false`, what the CLI offers beside its yes is to
    /// start without the folder's own config.
    fn ends_start(&self, _answer: &TrustAnswer) -> bool {
        false
    }

    /// Write an answer where the CLI stores it. Default: nothing to write.
    async fn record(
        &self,
        _launch: &ResolvedLaunch,
        _cwd: &Path,
        _answer: &TrustAnswer,
    ) -> Result<(), DriverError> {
        Ok(())
    }

    /// The saved entries. Default: none.
    async fn list(&self, _launch: &ResolvedLaunch) -> Result<Vec<TrustRecord>, DriverError> {
        Ok(Vec::new())
    }

    /// Default: unsupported (there are no entries to revoke).
    async fn revoke(
        &self,
        _launch: &ResolvedLaunch,
        _record: &TrustRecord,
    ) -> Result<(), DriverError> {
        Err(DriverError::Unsupported { op: "revoke_trust" })
    }
}

/// In-app sign-in (§8A).
#[async_trait]
pub trait AccountLogin: Send + Sync {
    /// Start a sign-in for the instance of `launch`. `remote`: the asking
    /// client is not on this computer, so never `Browser`. Default:
    /// unsupported, and callers offer the terminal fallback (the catalog's
    /// login command in Codeg's terminal, then re-detect).
    async fn begin(
        &self,
        _launch: &ResolvedLaunch,
        _remote: bool,
    ) -> Result<LoginStart, DriverError> {
        Err(DriverError::Unsupported { op: "sign_in" })
    }

    /// `home`, which was made for one login, is about to go: end what the
    /// driver keeps running there, and return once that is gone. Sessions
    /// have ended by then.
    async fn leave(&self, _home: &Path) {}
}

/// A started sign-in: what to show, and the attempt to drive.
pub struct LoginStart {
    pub interaction: SignInInteraction,
    pub attempt: Arc<dyn LoginAttempt>,
}

#[async_trait]
pub trait LoginAttempt: Send + Sync {
    /// Hand over a pasted code (`PasteCode`).
    async fn submit_code(&self, code: &str) -> Result<(), DriverError>;
    /// Wait for the sign-in to finish; the instance's new state.
    async fn wait(&self) -> Result<AuthReport, DriverError>;
    async fn cancel(&self);
    /// The new credential is stored, though [`Self::wait`] may still be
    /// looking at it: a cancel now comes too late.
    fn stored(&self) -> bool {
        false
    }
    /// After a code was refused: what to show now, where the agent takes one
    /// code for each link. `None`: what is shown stands.
    fn renewed(&self) -> Option<SignInInteraction> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;

    struct Plain;
    impl AuthProbe for Plain {}
    impl TrustStore for Plain {}
    impl AccountLogin for Plain {}

    fn launch() -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Gemini),
            program: PathBuf::from("gemini"),
            args: vec!["--acp".to_string()],
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new("gemini:fixture"),
            provider_binding: None,
        }
    }

    #[tokio::test]
    async fn acp_defaults_are_unknown_no_trust_and_no_in_app_sign_in() {
        let launch = launch();
        assert_eq!(Plain.probe(&launch).await.state, AuthState::Unknown);

        let cwd = Path::new("fixture-folder");
        assert!(Plain.pending_card(&launch, cwd, &[]).await.unwrap().is_none());
        assert!(Plain.list(&launch).await.unwrap().is_empty());

        let started = Plain.begin(&launch, false).await;
        assert!(matches!(
            started,
            Err(DriverError::Unsupported { op: "sign_in" })
        ));
    }

    #[test]
    fn mcp_server_debug_hides_secrets() {
        let server = McpServer::Http {
            name: "srv".to_string(),
            url: "https://me:secret-token@example.invalid/secret-token/mcp?key=secret-token"
                .to_string(),
            headers: BTreeMap::from([(
                "Authorization".to_string(),
                "Bearer secret-token".to_string(),
            )]),
        };
        let printed = format!("{server:?}");
        assert!(printed.contains("Authorization"));
        assert!(!printed.contains("secret-token"));

        let server = McpServer::Stdio {
            name: "srv".to_string(),
            command: PathBuf::from("npx"),
            args: vec!["--api-key".to_string(), "secret-token".to_string()],
            env: BTreeMap::from([("SRV_KEY".to_string(), "secret-token".to_string())]),
        };
        let printed = format!("{server:?}");
        assert!(printed.contains("npx") && printed.contains("SRV_KEY"));
        assert!(!printed.contains("secret-token"));
    }
}
