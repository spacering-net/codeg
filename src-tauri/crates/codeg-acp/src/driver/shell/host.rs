//! The native host loop (task A2, phase 2): ConnectionShell running a native
//! driver (DESIGN §2.1–§2.3, §6, §16.8).
//!
//! [`ConnectionShell::host`] owns one connection's driver for as long as the
//! connection lives:
//!
//! 1. **Start.** Create the driver with the current fence, `initialize` it,
//!    start the transcript with the conversation's history
//!    ([`super::history`]; the first session only), settle the folder's trust
//!    questions (§6), open the session (new, load or resume, with the initial
//!    options),
//!    and publish what it reported (`session.patch`). The clients hear
//!    `StatusChanged{Connected}` and `SessionStarted` on `acp://event`, as
//!    from the ACP loop; [`super::feed`] tells the second. A trust card is a
//!    shell card on the broker: the loop waits for its answer, writes it to
//!    the kind's store and asks again until nothing is pending. Declining,
//!    or an option that refuses the start ([`TrustStore::ends_start`]), fails
//!    it with [`HostError::TrustDeclined`]; an unattended run (assistant, work
//!    board, automation, a delegated child) never shows one and runs without
//!    the folder's own config instead. A session the agent has nothing of
//!    ([`SessionTarget::NOT_FOUND`]) fails the start, except in a chat that
//!    was never prompted, which starts afresh.
//! 2. **Serve.** Commands come off the shell's lanes. A prompt starts its turn
//!    in the TurnController before it goes to the driver (one at a time: a
//!    prompt sent while a turn is open waits for it to settle); a steer is
//!    injected when the session steers, and goes out as the next prompt when
//!    it doesn't or no turn takes it (a turn being stopped turns it away, and
//!    its sender keeps it); cancel, permission answers and stop_task run on
//!    the control lane, also while a dispatch is out; a prompt stopped before
//!    it was written never goes. An option change follows the option's
//!    `apply`. Requests are published under per-generation
//!    ids ([`super::request_id_for`]), and answers delivered by the shell
//!    whatever becomes of their caller. Edits and forks
//!    name items (`_API.md` "Edit-and-resend and fork on items"): a rewind
//!    goes back to before the `user_message` item its cursor names, a fork
//!    from a turn goes at the turn's first item, both looked up in the
//!    connection's transcript. A capability the session lacks answers the
//!    same "not supported" errors the ACP loop gives. A stopped turn whose
//!    end doesn't come within [`CANCEL_GRACE`] is the driver's to judge
//!    ([`AgentDriver::stop_verdict`]): settled, waited for, or, when the agent
//!    let the stop go unanswered, its process is replaced
//!    ([`Host::restart`]). A turn that waits for its usage limit to reset has
//!    no agent at work: it settles at once, and the driver hears nothing.
//!    Background work outlives a cancel; `StopWork` stops each of its tasks
//!    too, a turn running or not.
//! 3. **Swap the session.** Two halves. Release
//!    ([`ConnectionShell::release_session`]): the session ends
//!    (TurnController and RequestBroker) and its driver closes; once it says
//!    so, the connection stands without a session. Dispatch commands stay
//!    queued, control commands are handled, history reloads refused. Open
//!    ([`ConnectionShell::open_session`]): the TurnController, the
//!    RequestBroker and then the sink move to the next fence, and a new driver
//!    starts under it; one that doesn't open is closed again, and the
//!    connection is as released as before. Nobody opening one within
//!    [`RELEASED_GRACE`] ends the connection. The transcript stays as it is,
//!    but for the `segment_boundary` of a segment that starts. A reconnect
//!    ([`ConnectionShell::reconnect`]) is both halves at once, resuming the
//!    native session the connection is on now. A fork replaces the session on
//!    the same fence, and the transcript with the fork's history.
//! 4. **End.** The close cause is recorded first; then the session ends (a
//!    move hands its open turn over instead of ending it) and the
//!    driver is closed. The caller runs [`ConnectionShell::finish`] after.
//!    Whenever the loop waits on a live driver it also waits for its process
//!    to go by itself ([`AgentDriver::exited`]): the connection then ends with
//!    [`HostError::Exited`], unless it was closing already; the next send
//!    connects again. Only a process that goes while a turn is being stopped
//!    is replaced here, as one that never answered the stop.
//!
//! The loop runs on the connection's own thread
//! ([`super::spawn_connection_thread`]), like the ACP loop: its futures are
//! not `Send`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use codeg_extension::hooks::PermissionDecision;
use codeg_history::segments::Boundary;
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, ApprovalOption, ApprovalSubject, CancelCause, ConfigOption,
    DispatchOutcome, Failure, FailureClass, ForkSupport, GoalAction, InitialOption,
    InitialOptionResult, IntentAction, IntentScope, Item, ItemBody, ItemId, ItemStatus, NoticeCode,
    NoticeSeverity, OptionApply, OptionCategory, OptionIntent, OptionKind, OptionValue, Request,
    RequestAnswer, RequestId, RequestPayload, ResolvedLaunch, RespondOutcome, RewindSupport,
    SessionCapabilities, SessionPatch, SetterOutcome as DriverSetterOutcome,
    SteerOutcome as DriverSteerOutcome, SteeringMode, StopReason, TurnId, TurnOrigin, ValueSource,
};
use futures::future::LocalBoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use futures::FutureExt;
use tokio::sync::{mpsc, RwLock};
use tokio::time::Instant;

use super::feed::Feed;
use super::{
    lock, request_id_for, AttemptOrder, CloseCause, ConnectionShell, DriverRequests,
    HistoryArrival, HistoryAt, HistorySource, LiveSession, NativeFileCheck, ReloadHistoryError,
    ReloadReply, RespondError, SessionOrder, Signal, Take,
};
use crate::acp::agent_mentions::{append_agent_routes, append_assistant_routes};
use crate::acp::connection::{
    hosted, ConnectionCommand, DelegationInjection, GoalControlAction, SetterOutcome, SetterReply,
    SteerOutcome, GOAL_CONTROL_FAILED_ERROR_CODE,
};
use crate::acp::emit::emit_with_state;
use crate::acp::error::{AcpError, SOURCE_NOT_IN_EFFECT};
use crate::acp::ext_permission::{DecisionSettlement, PermissionSettlement};
use crate::acp::prompt_admission::{agent_bound_suffix, steer_wire_blocks};
use crate::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};
use crate::acp::rewind::{RewindOutcome, REASON_UNAVAILABLE};
use crate::acp::session_state::{SessionState, Transcript};
use crate::acp::types::{
    AcpEvent, ConnectionStatus, ForkProtocolResult, PermissionAnswerOrigin, PromptInputBlock,
};
use crate::app_error::AppCommandError;
use crate::driver::broker::{CardOutcome, OpenError};
use crate::driver::capabilities;
use crate::driver::registry::trust_store_for;
use crate::driver::turn::{SessionEnd, TerminalRecord, TurnController};
use crate::driver::{
    create_driver, AgentDriver, BrokerHandle, Dispatch, DispatchUpdate, DriverContext, DriverError,
    DriverFactory, EventSink, Fence, Forked, McpServer, OneShot, OpenSession, ResumeSession,
    StopVerdict, TrustAnswer, TrustDecision, TrustStore, TurnEnd, TurnHandle, TurnHold, TurnRef,
};
use crate::drivers::claude::control::VERSION_BELOW_FLOOR;
use crate::models::ConversationSelection;
use crate::native_cutover::to_native;
use crate::web::event_bridge::EventEmitter;

/// How long a cancelled turn waits for the driver's own end before the shell
/// decides what becomes of it ([`AgentDriver::stop_verdict`]).
const CANCEL_GRACE: Duration = Duration::from_secs(10);

/// How often a driver that answered [`StopVerdict::Wait`] is asked again.
const STOP_RECHECK: Duration = Duration::from_secs(1);

/// How long a connection stands without a session, from its release or the
/// last one that didn't open. Longer than a move takes (a session that doesn't
/// open, then a new one, with their programs to start): whoever released it is
/// gone by then.
pub(super) const RELEASED_GRACE: Duration = Duration::from_secs(10 * 60);

// ---------------------------------------------------------------------------
// What a host is started with
// ---------------------------------------------------------------------------

/// The session a host opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionTarget {
    /// `new_session`.
    New,
    /// `load_session`: an existing native session, its history replayed as
    /// items. With a [`HostLaunch::history`] the host has the history
    /// already, and this resumes like [`Self::Resume`].
    Load {
        session_id: String,
        store: Option<PathBuf>,
    },
    /// `resume_session`: an existing native session, not replayed.
    Resume {
        session_id: String,
        store: Option<PathBuf>,
    },
    /// [`Self::Resume`] of one whose files were just copied to where the agent
    /// keeps its sessions; it goes on from `ancestors`
    /// ([`AgentDriver::learn_sessions`]).
    Copied {
        session_id: String,
        store: Option<PathBuf>,
        ancestors: Vec<String>,
    },
}

impl SessionTarget {
    /// The [`Failure::native_code`] of a driver's `load_session` or
    /// `resume_session` refused because the agent has nothing saved under the
    /// id. The driver must still take a `new_session` after it: a chat never
    /// prompted starts afresh with one.
    pub const NOT_FOUND: &'static str = "session_not_found";
}

/// Who is there to answer the folder's trust questions (§6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrustPolicy {
    /// Someone watches the conversation: the cards are shown and waited on.
    #[default]
    Interactive,
    /// Nobody does (an assistant's, the work board's or an automation's run,
    /// a delegated child): no card is shown, nothing blocks, and a folder
    /// whose trust is undecided runs without its own config.
    Unattended,
}

/// Everything [`ConnectionShell::host`] needs.
pub struct HostLaunch {
    pub factory: Arc<dyn DriverFactory>,
    pub launch: ResolvedLaunch,
    pub cwd: PathBuf,
    pub session: SessionTarget,
    /// The conversation's current transcript segment, which the session's
    /// item ids are keyed under ([`OpenSession::segment`]).
    pub segment: String,
    pub initial_options: Vec<InitialOption>,
    pub mcp_servers: Vec<McpServer>,
    /// Text Codeg adds to the agent's system prompt.
    pub instructions: Option<String>,
    pub trust: TrustPolicy,
    /// The kind's native trust store; `None` asks nothing.
    pub trust_store: Option<Arc<dyn TrustStore>>,
    pub state: Arc<RwLock<SessionState>>,
    pub emitter: EventEmitter,
    pub delegation: Option<DelegationInjection>,
    /// Where the conversation's history is read: the transcript starts with
    /// it. `None`: it starts empty, and holds what the driver replays.
    pub history: Option<Arc<dyn HistorySource>>,
    /// Who shows the transcript waits for that
    /// ([`ConnectionShell::await_history`]).
    pub history_arrival: Option<HistoryArrival>,
    /// The session writes one text and ends ([`OpenSession::one_shot`]).
    pub one_shot: Option<OneShot>,
}

/// A conversation's original transcript segment. The move segments
/// (`s<move seq>` after a `FreshWithHandoff` move) are the launcher's to fill
/// in.
pub const ORIGINAL_SEGMENT: &str = "s0";

impl HostLaunch {
    /// A new session in `cwd` and the conversation's original segment,
    /// interactive, a conversation's, with no MCP servers, no initial options,
    /// no history and the kind's trust store
    /// ([`trust_store_for`](crate::driver::registry::trust_store_for)).
    pub fn new(
        factory: Arc<dyn DriverFactory>,
        launch: ResolvedLaunch,
        cwd: impl Into<PathBuf>,
        state: Arc<RwLock<SessionState>>,
        emitter: EventEmitter,
    ) -> Self {
        let trust_store = trust_store_for(launch.instance.kind());
        Self {
            factory,
            launch,
            cwd: cwd.into(),
            session: SessionTarget::New,
            segment: ORIGINAL_SEGMENT.to_owned(),
            initial_options: Vec::new(),
            mcp_servers: Vec::new(),
            instructions: None,
            trust: TrustPolicy::Interactive,
            trust_store,
            state,
            emitter,
            delegation: None,
            history: None,
            history_arrival: None,
            one_shot: None,
        }
    }
}

/// Why a hosted connection ended on its own.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The driver failed `op` (creating it, the handshake, opening the
    /// session), or its session closed under it. Shown in the agent's words.
    #[error("{source}")]
    Driver {
        op: &'static str,
        #[source]
        source: DriverError,
    },
    /// The agent's process went away by itself. In the driver's words.
    #[error("{0}")]
    Exited(Box<Failure>),
    /// The user declined to trust the folder (§6): nothing was started in it.
    #[error("the folder {path} is not trusted")]
    TrustDeclined { path: String },
    #[error("the trust question could not be shown: {0}")]
    TrustCard(OpenError),
    #[error("the trust question went away unanswered ({0:?})")]
    TrustWithdrawn(CancelCause),
    #[error("this connection already hosts a driver")]
    AlreadyHosting,
    /// The session was released for a swap, and nobody opened another within
    /// [`RELEASED_GRACE`].
    #[error("the agent's session was closed to be moved, and none was opened after it")]
    Abandoned,
}

impl HostError {
    /// The stable code the frontend localizes the failure by.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Driver {
                source: DriverError::Failed(failure),
                ..
            } if failure.class == FailureClass::Auth => Some("agent_auth_required"),
            // Checked at the launch too; a CLI replaced since then is refused
            // by its driver, in the same form.
            Self::Driver {
                source: DriverError::Failed(failure),
                ..
            } if failure.native_code.as_deref() == Some(VERSION_BELOW_FLOOR) => {
                Some("agent_runtime_outdated")
            }
            Self::Driver {
                source: DriverError::Failed(failure),
                ..
            } if failure.native_code.as_deref() == Some(SOURCE_NOT_IN_EFFECT) => {
                Some(SOURCE_NOT_IN_EFFECT)
            }
            Self::Driver {
                source: DriverError::Closed,
                ..
            }
            | Self::Exited(_) => Some("process_exited"),
            Self::TrustDeclined { .. } => Some("workspace_trust_declined"),
            _ => None,
        }
    }

    /// What the open turn settles with when the connection ends on this.
    fn failure(&self) -> Option<Failure> {
        match self {
            Self::Driver {
                source: DriverError::Failed(failure),
                ..
            }
            | Self::Exited(failure) => Some(failure.as_ref().clone()),
            Self::Driver {
                source: DriverError::Closed,
                ..
            } => Some(Failure::new(
                FailureClass::Transport,
                "the agent process exited",
            )),
            _ => None,
        }
    }
}

/// Both halves of a swap at once ([`ConnectionShell::reconnect`]).
#[derive(Debug, Clone)]
pub struct Reconnect {
    /// How the old session's open turn ends: [`SessionEnd::Continued`] when
    /// the conversation goes on in the new one (a move).
    pub end: SessionEnd,
    /// Why the old session's open requests are withdrawn.
    pub withdraw: CancelCause,
    /// The new generation's launch (another account, another instance);
    /// `None` keeps the current one.
    pub launch: Option<ResolvedLaunch>,
    /// What to open; `None` resumes the current native session.
    pub session: Option<SessionTarget>,
}

impl Default for Reconnect {
    /// A plain restart: the open turn settles, the requests are withdrawn
    /// `session_ended`, the same launch resumes the same session.
    fn default() -> Self {
        Self {
            end: SessionEnd::Closed { failure: None },
            withdraw: CancelCause::SessionEnded,
            launch: None,
            session: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReconnectError {
    #[error("the connection isn't hosted natively")]
    NotHosted,
    /// The connection ended before (or while) it reconnected.
    #[error("the connection ended before it reconnected")]
    Ended,
    /// [`ConnectionShell::open_session`] on a connection that has a session.
    #[error("the connection has a session open: it must be released first")]
    NotReleased,
}

/// What [`ConnectionShell::release_session`] let go.
#[derive(Debug, Clone)]
pub struct ReleasedSession {
    /// The open requests it withdrew.
    pub withdrawn_requests: u32,
    /// Opens exactly what was released again; `None` when no native session
    /// was open.
    pub previous: Option<SessionSwap>,
}

/// The session [`ConnectionShell::open_session`] opens on a released
/// connection. The rest (folder, MCP servers, instructions, trust) is the
/// connection's.
#[derive(Debug, Clone)]
pub struct SessionSwap {
    pub launch: ResolvedLaunch,
    pub session: SessionTarget,
    /// The transcript segment its item ids are keyed under.
    pub segment: String,
    pub initial_options: Vec<InitialOption>,
    /// The move that opens `segment`, when that is another one than the
    /// connection is on: its `segment_boundary` shows once the session is
    /// open, as history gives it. Changing the segment with none goes back on
    /// the move before (a rollback to [`ReleasedSession::previous`]), whose
    /// boundary goes again. Unused while the segment stays.
    pub boundary: Option<Boundary>,
}

/// What [`ConnectionShell::open_session`] opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwappedSession {
    pub fence: Fence,
    pub session_id: String,
    /// What became of each of [`SessionSwap::initial_options`].
    pub initial_options: Vec<InitialOptionResult>,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenSessionError {
    /// The connection can't take a session.
    #[error(transparent)]
    Connection(#[from] ReconnectError),
    /// The session didn't open. The connection is still released.
    #[error(transparent)]
    Host(HostError),
    /// The same, on an ACP connection.
    #[error(transparent)]
    Agent(AcpError),
}

// ---------------------------------------------------------------------------
// The loop
// ---------------------------------------------------------------------------

impl ConnectionShell {
    /// Run `launch`'s driver for this connection until it disconnects or
    /// ends on its own (see the module docs). Once per shell. The caller
    /// emits `Connecting` before and runs [`ConnectionShell::finish`] with the
    /// result after; the close cause is recorded by then.
    pub async fn host(&self, launch: HostLaunch) -> Result<(), HostError> {
        let (signal_tx, signals) = mpsc::unbounded_channel();
        let (order_tx, orders) = mpsc::unbounded_channel();
        let (attempt_tx, attempts) = mpsc::unbounded_channel();
        let (reload_tx, reloads) = mpsc::unbounded_channel();
        {
            let mut hosting = lock(&self.hosting);
            if hosting.is_some() {
                return Err(HostError::AlreadyHosting);
            }
            *hosting = Some(super::Hosting {
                orders: order_tx,
                attempts: attempt_tx,
                reloads: reload_tx,
                driver: None,
            });
        }
        self.observer.listen(signal_tx);
        self.published.attach(&launch.emitter);
        let _ = self.published.feed.set(Feed::start(
            Arc::clone(&launch.state),
            launch.emitter.clone(),
            launch.launch.instance.kind(),
        ));
        let inbox = Inbox {
            signals,
            orders,
            attempts,
            reloads,
        };
        let (mut host, target) = Host::new(self, launch, inbox);
        let result = match host.run(target).await {
            Ok(()) | Err(Halt::Stopped) => match self.untold_exit() {
                Some(failure) => Err(HostError::Exited(Box::new(failure))),
                None => Ok(()),
            },
            Err(Halt::Failed(error)) => Err(error),
        };
        host.teardown(&result).await;
        result
    }

    /// The exit the last turn ended on, which that end left to the
    /// connection's error (the feed): whoever waited for the turn may
    /// disconnect before the loop hears of the exit.
    fn untold_exit(&self) -> Option<Failure> {
        let moving = self.close_cause().is_some_and(CloseCause::continues_elsewhere);
        let last = self.turns.status().last_terminal?;
        if moving || last.cancel_requested {
            return None;
        }
        last.outcome.failure.filter(Failure::is_process_exit)
    }

    /// The session of `fence` was replaced on the same generation (a fork):
    /// what it left open ends, and the same fence opens the next one. The
    /// order of a new generation, with the fence kept.
    fn replace_session(&self, fence: Fence) {
        self.turns.session_ended(SessionEnd::Closed { failure: None });
        self.requests.end_session(CancelCause::SessionEnded);
        self.turns.set_fence(fence);
        self.requests.begin_session(fence);
    }
}

/// Whether opening a session failed for [`SessionTarget::NOT_FOUND`].
fn session_not_found(error: &DriverError) -> bool {
    matches!(
        error,
        DriverError::Failed(failure)
            if failure.native_code.as_deref() == Some(SessionTarget::NOT_FOUND)
    )
}

/// Why the loop stops.
enum Halt {
    /// Disconnected (or every sender went away): a clean end.
    Stopped,
    Failed(HostError),
}

/// The mode and options `options` stand at, as a conversation's row keeps them
/// (and a fork inherits them). Nobody chose what is a default: it is kept apart,
/// so that nobody asks for it when the conversation is opened again.
pub(crate) fn selection_of(options: Vec<ConfigOption>) -> ConversationSelection {
    let mut selection = ConversationSelection::default();
    for option in options {
        let value = match option.kind {
            OptionKind::Select {
                value: Some(value), ..
            } => value,
            OptionKind::Boolean { value } => value.to_string(),
            OptionKind::Select { value: None, .. } => continue,
        };
        let is_mode = option.category == OptionCategory::Mode;
        if option.value_source == ValueSource::Default {
            let id = if is_mode {
                ConversationSelection::MODE.to_owned()
            } else {
                option.id
            };
            selection.unchosen.insert(id, value);
        } else if is_mode {
            selection.mode_id = Some(value);
        } else {
            selection.config_values.insert(option.id, value);
        }
    }
    selection
}

impl From<HostError> for Halt {
    fn from(error: HostError) -> Self {
        Self::Failed(error)
    }
}

/// What a dispatch the loop had out left behind.
enum Done {
    Idle,
    /// The fork's session is the connection's now.
    Forked { session_id: String },
    /// The driver said its session is gone (`op` found out).
    Lost(&'static str),
}

impl Done {
    fn after(error: &DriverError, op: &'static str) -> Self {
        if matches!(error, DriverError::Closed) {
            Self::Lost(op)
        } else {
            Self::Idle
        }
    }
}

/// What a command asked of the loop.
enum Next<'a> {
    Continue,
    /// The dispatch to hold out (one at a time).
    Dispatch(LocalBoxFuture<'a, Done>),
    Stop,
}

/// What runs beside the loop; one that waited on a stop says when it is due.
type Ops<'a> = FuturesUnordered<LocalBoxFuture<'a, Option<StopDue>>>;

/// The stop of `turn` had its time: the loop decides what becomes of it.
struct StopDue {
    turn: TurnRef,
    /// The driver was asked before, and said to wait.
    again: bool,
}

/// `work`, beside the loop.
fn aside<'a>(work: impl Future<Output = ()> + 'a) -> LocalBoxFuture<'a, Option<StopDue>> {
    async move {
        work.await;
        None
    }
    .boxed_local()
}

/// The TurnController as a driver reports to it. That the agent's process went
/// is no end for a turn someone is stopping: the turn stays open until the
/// loop has given the session another process ([`Host::restart`]), or settles
/// it as the stop falls due.
struct DriverTurns {
    turns: Arc<TurnController>,
    /// The turn last left open that way.
    cut_off: Mutex<Option<TurnRef>>,
}

impl DriverTurns {
    /// Record what `prompt` returned.
    fn record_dispatch(&self, op_id: &str, turn: &TurnRef, outcome: DispatchOutcome) {
        if let DispatchOutcome::Rejected { failure } = &outcome {
            if self.cuts_off(turn, Some(failure)) {
                return;
            }
        }
        self.turns.record_dispatch(op_id, turn, outcome);
    }

    /// Whether `failure` is the process going while `turn` is being stopped,
    /// noted if so.
    fn cuts_off(&self, turn: &TurnRef, failure: Option<&Failure>) -> bool {
        let went = failure.is_some_and(|failure| failure.class == FailureClass::Transport);
        let open = self.turns.status().open;
        let cut_off = went && open.is_some_and(|open| open.turn == *turn && open.cancel_requested);
        if cut_off {
            *lock(&self.cut_off) = Some(turn.clone());
        }
        cut_off
    }

    /// Whether the driver is done with `turn`, which was left open.
    fn is_cut_off(&self, turn: &TurnRef) -> bool {
        lock(&self.cut_off).as_ref() == Some(turn)
    }
}

impl TurnHandle for DriverTurns {
    fn agent_turn_started(&self, fence: Fence) -> Option<TurnRef> {
        self.turns.agent_turn_started(fence)
    }

    fn dispatch_update(&self, fence: Fence, update: DispatchUpdate) {
        self.turns.dispatch_update(fence, update);
    }

    fn steer_consumed(&self, fence: Fence, op_id: &str) {
        self.turns.steer_consumed(fence, op_id);
    }

    fn turn_ended(&self, fence: Fence, end: TurnEnd) {
        if !self.cuts_off(&end.turn, end.failure.as_ref()) {
            self.turns.turn_ended(fence, end);
        }
    }

    fn set_hold(&self, fence: Fence, turn: &TurnRef, hold: Option<TurnHold>) {
        self.turns.set_hold(fence, turn, hold);
    }
}

/// The current generation's driver.
#[derive(Clone)]
struct Live {
    fence: Fence,
    driver: Arc<dyn AgentDriver>,
}

/// The connection stands without a session (module docs, 3).
struct Released {
    /// The driver that was closed: it refuses what a control command still
    /// asks of one.
    closed: Live,
    /// [`ReleasedSession::previous`].
    previous: Option<SessionSwap>,
    /// Since when nobody did anything about it.
    since: Instant,
}

/// What reaches the loop beside the command lanes.
struct Inbox {
    signals: mpsc::UnboundedReceiver<Signal>,
    orders: mpsc::UnboundedReceiver<SessionOrder>,
    attempts: mpsc::UnboundedReceiver<AttemptOrder>,
    reloads: mpsc::UnboundedReceiver<ReloadReply>,
}

struct Host<'a> {
    shell: &'a ConnectionShell,
    factory: Arc<dyn DriverFactory>,
    launch: ResolvedLaunch,
    cwd: PathBuf,
    segment: String,
    mcp_servers: Vec<McpServer>,
    instructions: Option<String>,
    initial_options: Vec<InitialOption>,
    /// The options changed on this connection, by id: the next generation
    /// opens with them as they are then ([`Host::carry_options`]).
    picked: HashSet<String>,
    trust: TrustPolicy,
    trust_store: Option<Arc<dyn TrustStore>>,
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
    delegation: Option<DelegationInjection>,
    history: Option<Arc<dyn HistorySource>>,
    /// Until the transcript starts with it.
    history_arrival: Option<HistoryArrival>,
    one_shot: Option<OneShot>,
    /// The transcript has started with the history: a reconnect leaves it.
    seeded: bool,
    signals: mpsc::UnboundedReceiver<Signal>,
    orders: mpsc::UnboundedReceiver<SessionOrder>,
    attempts: mpsc::UnboundedReceiver<AttemptOrder>,
    reloads: mpsc::UnboundedReceiver<ReloadReply>,
    live: Option<Live>,
    /// The close of the live driver a disconnect came during: the connection
    /// ends once it is done ([`Host::teardown`]).
    closing: Option<LocalBoxFuture<'static, Result<(), DriverError>>>,
    /// Set from a release until a session is open again.
    released: Option<Released>,
    /// The boundary item published as the current segment opened.
    boundary: Option<ItemId>,
    /// The native session the connection is on, once one is open.
    native: Option<NativeSession>,
    /// The session's effective capabilities.
    caps: SessionCapabilities,
    /// Receipts of prompts written to the driver, until delivery evidence
    /// settles them ([`settle_receipt`]).
    receipts: Receipts,
    /// A prompt is back in the queue, waiting for the open turn to settle.
    waiting_turn: bool,
    /// The turn whose prompt is admitted but not written to the driver yet
    /// (its sender's receipt is still being asked): a cancel meanwhile
    /// settles it without reaching the driver, and the prompt never goes.
    unsent: Arc<Mutex<Option<(TurnRef, String)>>>,
    /// The turn of the prompt dispatch held out, while it is out.
    prompt_turn: Option<TurnRef>,
    /// A prompt began its turn on this connection.
    prompted: bool,
    /// What the drivers report turns to.
    turns: Arc<DriverTurns>,
    /// The session, when this connection opened it new.
    new_session: Option<NewSession>,
    /// The next session is opened for a restart, and may be an empty one in
    /// the place of one the agent has nothing of: nothing was said in it but
    /// the message that was stopped.
    restarting: Option<bool>,
    /// The stopped turn the driver said to wait for: told, and asked about
    /// every [`STOP_RECHECK`].
    waited_for: Option<TurnRef>,
    /// The last stop, until its turn settled.
    stop: Option<Stop>,
}

/// A stop somebody asked for, for the log.
struct Stop {
    turn: TurnRef,
    since: Instant,
    /// Whether the agent ended the turn itself; `None`: it wasn't asked to.
    answered: Option<bool>,
}

/// A native session the connection opened new.
struct NewSession {
    session_id: String,
    /// The turn of its first message, once one was sent.
    first: Option<TurnId>,
}

/// A native session and the file it was opened from, while it is the same
/// session.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeSession {
    session_id: String,
    store: Option<PathBuf>,
}

impl<'a> Host<'a> {
    fn new(
        shell: &'a ConnectionShell,
        launch: HostLaunch,
        inbox: Inbox,
    ) -> (Self, SessionTarget) {
        let Inbox {
            signals,
            orders,
            attempts,
            reloads,
        } = inbox;
        let HostLaunch {
            factory,
            launch,
            cwd,
            session,
            segment,
            initial_options,
            mcp_servers,
            instructions,
            trust,
            trust_store,
            state,
            emitter,
            delegation,
            history,
            history_arrival,
            one_shot,
        } = launch;
        let host = Self {
            shell,
            factory,
            launch,
            cwd,
            segment,
            mcp_servers,
            instructions,
            initial_options,
            picked: HashSet::new(),
            trust,
            trust_store,
            state,
            emitter,
            delegation,
            history,
            history_arrival,
            one_shot,
            seeded: false,
            signals,
            orders,
            attempts,
            reloads,
            live: None,
            closing: None,
            released: None,
            boundary: None,
            native: None,
            caps: SessionCapabilities::default(),
            receipts: Arc::new(Mutex::new(HashMap::new())),
            waiting_turn: false,
            unsent: Arc::new(Mutex::new(None)),
            prompt_turn: None,
            prompted: false,
            turns: Arc::new(DriverTurns {
                turns: Arc::clone(&shell.turns),
                cut_off: Mutex::new(None),
            }),
            new_session: None,
            restarting: None,
            waited_for: None,
            stop: None,
        };
        (host, session)
    }

    async fn run(&mut self, target: SessionTarget) -> Result<(), Halt> {
        let fence = self.shell.current();
        self.start(fence, target).await?;
        self.serve().await
    }

    // ── Start ───────────────────────────────────────────────────────────

    /// Create the driver of `fence` and open its session (module docs, 1).
    /// Control commands are answered meanwhile; a disconnect stops it. What
    /// became of the initial options.
    async fn start(
        &mut self,
        fence: Fence,
        target: SessionTarget,
    ) -> Result<Vec<InitialOptionResult>, Halt> {
        let shell = self.shell;
        let began = Instant::now();
        // Read before anything waits: a first prompt typed while the session
        // opens links the chat's row, and is still its first.
        let never_prompted = self.never_prompted().await;
        let restarting = self.restarting.take();
        // The host shows the history itself: nothing to replay.
        let target = match target {
            SessionTarget::Load { session_id, store } if self.history.is_some() => {
                SessionTarget::Resume { session_id, store }
            }
            target => target,
        };
        // Before the agent starts: the conversation shows meanwhile, while a
        // trust card waits too, and what the driver says lands on top.
        if !self.seeded {
            self.seed(fence, &target).await?;
            self.seeded = true;
            if let Some(arrival) = self.history_arrival.take() {
                arrival.arrived();
            }
        }
        // The driver's native request ids, published per generation.
        let requests: Arc<dyn BrokerHandle> = Arc::new(DriverRequests(Arc::clone(&shell.requests)));
        let ctx = DriverContext {
            events: Arc::clone(&shell.published) as Arc<dyn EventSink>,
            turns: Arc::clone(&self.turns) as Arc<dyn TurnHandle>,
            requests,
        };
        let created = during(
            shell,
            &self.state,
            None,
            create_driver(self.factory.as_ref(), fence, self.launch.clone(), ctx),
        )
        .await?;
        let driver = created.map_err(|source| HostError::Driver { op: "create", source })?;
        shell.set_driver(Some((fence, Arc::clone(&driver))));
        self.live = Some(Live {
            fence,
            driver: Arc::clone(&driver),
        });

        let init = during(shell, &self.state, self.live.as_ref(), driver.initialize(fence))
            .await?
            .map_err(|source| HostError::Driver {
                op: "initialize",
                source,
            })?;
        // As the ACP loop does after its handshake: the composer shows the
        // cached selectors and takes prompts, queued until the session is up.
        // A turn that goes on in the new session is still running.
        shell.published.fed().await;
        if shell.turns.current().is_none() {
            emit_with_state(
                &self.state,
                &self.emitter,
                AcpEvent::StatusChanged {
                    status: ConnectionStatus::Connected,
                },
            )
            .await;
        }

        let trust = self.settle_trust().await?;
        let open = OpenSession {
            cwd: self.cwd.clone(),
            segment: self.segment.clone(),
            mcp_servers: self.mcp_servers.clone(),
            initial_options: self.initial_options.clone(),
            instructions: self.instructions.clone(),
            trust,
            one_shot: self.one_shot.clone(),
            suggest_prompts: self.state.read().await.wants_prompt_suggestions,
        };
        if let SessionTarget::Copied { ancestors, .. } = &target {
            let learning = driver.learn_sessions(fence, ancestors, &open);
            during(shell, &self.state, self.live.as_ref(), learning)
                .await?
                .map_err(|source| HostError::Driver {
                    op: "learn_sessions",
                    source,
                })?;
        }
        let mut opens_new = target == SessionTarget::New;
        let may_be_empty = restarting.unwrap_or(never_prompted);
        let fresh = (may_be_empty && !opens_new).then(|| open.clone());
        // Something was said in it: an agent that has nothing of it says so.
        if !may_be_empty && !opens_new {
            driver.expect_saved();
        }
        let mut store = match &target {
            SessionTarget::New => None,
            SessionTarget::Load { store, .. }
            | SessionTarget::Resume { store, .. }
            | SessionTarget::Copied { store, .. } => store.clone(),
        };
        let opening = match target {
            SessionTarget::New => driver.new_session(fence, open),
            SessionTarget::Load { session_id, store } => driver.load_session(
                fence,
                ResumeSession {
                    session_id,
                    store,
                    open,
                },
            ),
            SessionTarget::Resume { session_id, store }
            | SessionTarget::Copied {
                session_id, store, ..
            } => driver.resume_session(
                fence,
                ResumeSession {
                    session_id,
                    store,
                    open,
                },
            ),
        };
        let mut opened = during(shell, &self.state, self.live.as_ref(), opening).await?;
        if let Some(open) = fresh {
            if opened.as_ref().is_err_and(session_not_found) {
                tracing::info!(target: "codeg_lib::driver::shell::host",
                    "[shell][{}] the agent saved nothing of this chat, and nothing it \
                     answered is lost: starting it afresh",
                    shell.connection_id()
                );
                store = None;
                opens_new = true;
                let opening = driver.new_session(fence, open);
                opened = during(shell, &self.state, self.live.as_ref(), opening).await?;
            }
        }
        let opened = opened.map_err(|source| HostError::Driver {
            op: "open_session",
            source,
        })?;

        self.caps = capabilities::effective(
            &self.factory.declared(),
            &init.capabilities,
            Some(&opened.capabilities),
        );
        self.native = Some(NativeSession {
            session_id: opened.session_id.clone(),
            store,
        });
        self.new_session = opens_new.then(|| NewSession {
            session_id: opened.session_id.clone(),
            first: None,
        });
        tracing::info!(target: "codeg_lib::driver::shell::host",
            instance = %self.launch.instance,
            cli = %self.launch.program.display(),
            version = init.version.as_deref(),
            session = %opened.session_id,
            ms = began.elapsed().as_millis() as u64,
            "[shell][{}] session {}",
            shell.connection_id(),
            if opens_new { "opened" } else { "reopened" }
        );
        let options = if opened.options.is_empty() {
            init.options
        } else {
            opened.options
        };
        shell.published.emit(
            fence,
            AgentEvent::SessionPatch {
                patch: Box::new(SessionPatch {
                    session_id: Some(opened.session_id),
                    options: Some(options),
                    capabilities: Some(self.caps),
                    ..SessionPatch::default()
                }),
            },
        );
        shell.published.fed().await;
        Ok(opened.initial_options)
    }

    /// Whether nothing was ever said in this chat, so a session the agent
    /// doesn't know loses nothing: no prompt began on this connection, and no
    /// saved conversation is known for it. A chat's row is linked by its
    /// first prompt (`ConversationLinked`), and a connection opened for a
    /// saved one names it from the start.
    async fn never_prompted(&self) -> bool {
        if self.prompted {
            return false;
        }
        self.state.read().await.known_conversation_id().is_none()
    }

    /// Start the transcript with the conversation's history, `target` being
    /// the session its current segment is about to open. One that can't be
    /// read opens the session all the same, with an empty transcript.
    async fn seed(&self, fence: Fence, target: &SessionTarget) -> Result<(), Halt> {
        let shell = self.shell;
        let Some(history) = &self.history else {
            return Ok(());
        };
        let session_id = match target {
            SessionTarget::New => None,
            SessionTarget::Load { session_id, .. }
            | SessionTarget::Resume { session_id, .. }
            | SessionTarget::Copied { session_id, .. } => Some(session_id.clone()),
        };
        let reading = async {
            let at = history_at(&self.state, &self.launch, session_id).await;
            history.read(at).await
        };
        let read = during(shell, &self.state, None, reading).await?;
        let read = readable(shell, read);
        if !read.is_empty() {
            // What Codeg said already stays, after it.
            shell.published.seed(fence, read, 0, |_| true);
        }
        Ok(())
    }

    /// The folder's trust questions, before the session starts (§6).
    async fn settle_trust(&self) -> Result<TrustDecision, Halt> {
        let shell = self.shell;
        let live = self.live.as_ref();
        let Some(store) = self.trust_store.clone() else {
            return Ok(TrustDecision::NotAsked);
        };
        let own = store.own_answer(&self.launch, &self.cwd);
        let own = during(shell, &self.state, live, own)
            .await?
            .map_err(|source| HostError::Driver { op: "trust", source });
        if self.trust == TrustPolicy::Unattended {
            if matches!(own, Ok(Some(_))) {
                return Ok(TrustDecision::Unattended);
            }
            // Never block: a folder with nothing to ask keeps its saved
            // answer; one with a question runs without its own config.
            let asked = store.pending_card(&self.launch, &self.cwd, &[]);
            let pending = during(shell, &self.state, live, asked).await?;
            return Ok(match pending {
                Ok(None) => TrustDecision::NotAsked,
                Ok(Some(_)) | Err(_) => TrustDecision::Unattended,
            });
        }
        let mut answered: Vec<TrustAnswer> = own?.into_iter().collect();
        loop {
            let asked = store.pending_card(&self.launch, &self.cwd, &answered);
            let pending = during(shell, &self.state, live, asked)
                .await?
                .map_err(|source| HostError::Driver { op: "trust", source })?;
            let Some(mut card) = pending else {
                break;
            };
            // Published per generation, like a driver's requests.
            card.request_id = request_id_for(shell.current(), &card.request_id);
            let subject = match &card.payload {
                RequestPayload::Approval { subject, .. } => *subject,
                _ => ApprovalSubject::WorkspaceTrust,
            };
            let opened = shell.requests.open_card(card).map_err(HostError::TrustCard)?;
            // The client can show the card only once its connect has returned:
            // that one doesn't wait for the session any longer.
            let connecting = self.state.write().await.session_started_tx.take();
            if let Some(connecting) = connecting {
                let _ = connecting.send(());
            }
            let mut waiting = std::pin::pin!(opened.outcome());
            let outcome = match during(shell, &self.state, live, waiting.as_mut()).await {
                Ok(outcome) => outcome,
                Err(halt) => {
                    // Before its waiter goes, which would withdraw it as a
                    // card let go of: it ends with its session.
                    shell.requests.end_session(ending_cause(shell.close_cause()));
                    return Err(halt);
                }
            };
            let answer = match outcome {
                CardOutcome::Answered(resolution) => resolution.answer,
                CardOutcome::Withdrawn(cause) => {
                    return Err(HostError::TrustWithdrawn(cause).into());
                }
            };
            let answer = TrustAnswer { subject, answer };
            if matches!(answer.answer, RequestAnswer::Decline { .. }) || store.ends_start(&answer) {
                return Err(HostError::TrustDeclined {
                    path: self.cwd.display().to_string(),
                }
                .into());
            }
            during(shell, &self.state, live, store.record(&self.launch, &self.cwd, &answer))
                .await?
                .map_err(|source| HostError::Driver {
                    op: "record_trust",
                    source,
                })?;
            answered.push(answer);
        }
        Ok(if answered.is_empty() {
            TrustDecision::NotAsked
        } else {
            TrustDecision::Answered(answered)
        })
    }

    // ── Serve ───────────────────────────────────────────────────────────

    async fn serve(&mut self) -> Result<(), Halt> {
        let shell = self.shell;
        let mut in_flight: Option<LocalBoxFuture<'a, Done>> = None;
        let mut ops: Ops<'a> = FuturesUnordered::new();
        loop {
            // A prompt that waits for the open turn doesn't hold back the
            // stop of that turn.
            let waiting = self.waiting_turn && in_flight.is_none();
            let take = if self.released.is_some() || waiting {
                Take::StopFirst
            } else {
                Take::when_busy(in_flight.is_some())
            };
            tokio::select! {
                biased;
                Some(signal) = self.signals.recv() => {
                    if self.on_signal(signal, &mut ops) {
                        // The held prompt's turn was stopped and settled, but
                        // its call may never return: it finishes on the side
                        // (its delivery evidence still lands) and no longer
                        // holds the next dispatch back.
                        if let Some(dispatch) = in_flight.take() {
                            ops.push(aside(async move {
                                let _ = dispatch.await;
                            }));
                        }
                    }
                }
                Some(order) = self.orders.recv() => {
                    // A waiter learns `Ended` from its dropped reply.
                    match order {
                        SessionOrder::Reconnect { request, reply } => {
                            // The dispatch out belongs to the old session.
                            in_flight = None;
                            let fence = self.reconnect(*request, &mut ops).await?;
                            let _ = reply.send(fence);
                        }
                        SessionOrder::Release {
                            end,
                            withdraw,
                            reply,
                        } => {
                            in_flight = None;
                            let released = self.release(end, withdraw, &mut ops).await?;
                            let _ = reply.send(released);
                        }
                        SessionOrder::Open { swap, reply } => {
                            let opened = self.open_released(*swap, &mut ops).await?;
                            let _ = reply.send(opened);
                        }
                    }
                }
                // Ahead of the queued prompts: its turn is open already.
                Some(order) = self.attempts.recv(), if in_flight.is_none() => {
                    in_flight = self.attempt(order);
                }
                // Held out like a dispatch: no prompt starts while it reads.
                // Released, it is refused at once.
                Some(reply) = self.reloads.recv(), if in_flight.is_none() => {
                    in_flight = self.reload_history(reply);
                }
                Some(due) = ops.next(), if !ops.is_empty() => {
                    let restart = due.and_then(|due| self.stop_is_due(due, &mut ops));
                    // In this same step: nothing queued reaches the agent
                    // that didn't answer.
                    if let Some(turn) = restart {
                        in_flight = None;
                        self.restart(turn, &mut ops).await?;
                    }
                }
                done = async { in_flight.as_mut().expect("guarded by is_some").await },
                    if in_flight.is_some() =>
                {
                    in_flight = None;
                    self.prompt_turn = None;
                    match done {
                        Done::Idle => {}
                        Done::Forked { session_id } => {
                            self.native = Some(NativeSession {
                                session_id,
                                store: None,
                            });
                        }
                        Done::Lost(op) => {
                            if let Some(turn) = self.restarts_on_exit() {
                                self.restart(turn, &mut ops).await?;
                                continue;
                            }
                            // Its process may be why: then in its words.
                            if let Some(failure) = exited(self.live.as_ref()).now_or_never() {
                                return Err(self.on_exit(failure, None, &mut ops));
                            }
                            return Err(HostError::Driver {
                                op,
                                source: DriverError::Closed,
                            }
                            .into());
                        }
                    }
                }
                // After what the driver said before it went, and before a
                // command would reach a driver that is gone.
                failure = exited(self.live.as_ref()) => {
                    let Some(turn) = self.restarts_on_exit() else {
                        return Err(self.on_exit(failure, in_flight.take(), &mut ops));
                    };
                    in_flight = None;
                    self.restart(turn, &mut ops).await?;
                }
                command = shell.next_command(take) => {
                    // Every sender is gone: nobody can reach the connection.
                    let Some(command) = command else {
                        return Ok(());
                    };
                    match self.on_command(command, &mut ops) {
                        Next::Continue => {}
                        Next::Dispatch(dispatch) => in_flight = Some(dispatch),
                        Next::Stop => return Ok(()),
                    }
                }
                () = abandoned(self.released.as_ref()) => {
                    return Err(HostError::Abandoned.into());
                }
            }
        }
    }

    /// The live driver's process is gone by itself: why the loop stops.
    fn on_exit(
        &mut self,
        failure: Failure,
        in_flight: Option<LocalBoxFuture<'a, Done>>,
        ops: &mut Ops<'a>,
    ) -> Halt {
        // Told before the process went, after the loop last looked: a settled
        // turn, delivery evidence, the answer of the dispatch held out.
        while let Ok(signal) = self.signals.try_recv() {
            self.on_signal(signal, ops);
        }
        if let Some(dispatch) = in_flight {
            let _ = dispatch.now_or_never();
        }
        // A disconnect already sent is a close: the rest of what is queued
        // has no driver to go to.
        while let Some(command) = self.shell.next_command(Take::Control).now_or_never() {
            if matches!(command, None | Some(ConnectionCommand::Disconnect)) {
                self.shell.mark_closing(CloseCause::Disconnect);
                break;
            }
        }
        exit_halt(self.shell, failure)
    }

    /// `true` when the turn of the prompt dispatch held out settled after a
    /// cancel: the dispatch is to be let go.
    fn on_signal(&mut self, signal: Signal, ops: &mut Ops<'a>) -> bool {
        match signal {
            Signal::Delivery { op_id, outcome } => {
                self.on_delivery(&op_id, &outcome);
                false
            }
            Signal::Settled(record) => {
                self.waiting_turn = false;
                self.shell.refresh_native_file();
                self.log_end(&record);
                self.after_turn(&record);
                // As the ACP loop: a turn that didn't end normally detaches
                // its delegation bookkeeping (its running children stay).
                if record.outcome.stop_reason != StopReason::EndTurn {
                    if let Some(delegation) = self.delegation.clone() {
                        let parent = self.shell.connection_id().to_string();
                        ops.push(aside(async move {
                            delegation.broker.detach_parent_turn(&parent).await
                        }));
                    }
                }
                let release =
                    record.cancel_requested && self.prompt_turn.as_ref() == Some(&record.turn);
                if release {
                    self.prompt_turn = None;
                }
                release
            }
        }
    }

    /// How a turn ended, and what became of its stop, for the log. In codes
    /// only: a failure's message may quote what the user wrote.
    fn log_end(&mut self, record: &TerminalRecord) {
        let shell = self.shell;
        let connection = shell.connection_id();
        let session = self.native_session().map(|native| native.session_id);
        if let Some(stop) = self.stop.take_if(|stop| stop.turn == record.turn) {
            tracing::info!(target: "codeg_lib::driver::shell::host",
                instance = %self.launch.instance,
                session,
                stop_answered = stop.answered,
                ms = stop.since.elapsed().as_millis() as u64,
                "[shell][{connection}] turn stopped"
            );
        }
        let failure = record.outcome.failure.as_ref();
        tracing::info!(target: "codeg_lib::driver::shell::host",
            instance = %self.launch.instance,
            session,
            outcome = ?record.outcome.stop_reason,
            class = failure.map(|failure| tracing::field::debug(failure.class)),
            code = failure.and_then(|failure| failure.native_code.as_deref()),
            ms = (record.at - record.started_at).num_milliseconds(),
            "[shell][{connection}] turn ended"
        );
    }

    /// Someone stops `turn`; `asked`: the agent is told.
    fn note_stop(&mut self, turn: &TurnRef, asked: bool) {
        // Stopping it again doesn't make it another stop.
        if self.stop.as_ref().is_none_or(|stop| stop.turn != *turn) {
            self.stop = Some(Stop {
                turn: turn.clone(),
                since: Instant::now(),
                answered: asked.then_some(true),
            });
        }
    }

    /// Codeg is about to end the turn that is open, not the agent: its stop, if
    /// one was asked for, went unanswered.
    fn stop_unanswered(&mut self) {
        let open = self.shell.turns.current();
        if let Some(stop) = &mut self.stop {
            if open.as_ref() == Some(&stop.turn) {
                stop.answered = stop.answered.and(Some(false));
            }
        }
    }

    /// What a settled turn's failure leaves outside the session: a usage
    /// limit it hit is recorded, and a credential it was refused shows the
    /// account signed out. Not of one that was held for its failure: that was
    /// done as it was, and the key may be another one since. On a task of its
    /// own, which nothing that ends the loop cancels.
    fn after_turn(&self, record: &TerminalRecord) {
        let Some(failure) = record.outcome.failure.clone() else {
            return;
        };
        let state = Arc::clone(&self.state);
        let emitter = self.emitter.clone();
        let instance = self.launch.instance.clone();
        let refused = failure.class == FailureClass::Auth && !record.deferred;
        tokio::spawn(async move {
            let conversation_id = state.read().await.conversation_id;
            if refused {
                crate::drivers::startup::report_auth_failure(&instance);
            }
            crate::usage_limits::record_failure(&failure, conversation_id, &emitter);
        });
    }

    /// The recorded outcome of the dispatch `op_id` changed.
    fn on_delivery(&self, op_id: &str, outcome: &DispatchOutcome) {
        // Not settled yet: later evidence decides.
        if let Some(via) = receipt_settles(outcome) {
            // Whoever learns of the evidence first settles it, once.
            settle_receipt(&self.receipts, op_id, via);
        }
    }

    /// What is queued when a session ends: a driver may have recorded a
    /// confirmation after the loop last looked and before the session
    /// ended. Its receipt settles the usual way before what is left is let
    /// go; every other signal is handed back, in order, for the loop to read
    /// as it would have.
    fn drain_deliveries(&mut self) -> Vec<Signal> {
        let mut rest = Vec::new();
        while let Ok(signal) = self.signals.try_recv() {
            match signal {
                Signal::Delivery { op_id, outcome } => self.on_delivery(&op_id, &outcome),
                signal => rest.push(signal),
            }
        }
        rest
    }

    fn on_command(&mut self, command: ConnectionCommand, ops: &mut Ops<'a>) -> Next<'a> {
        let shell = self.shell;
        // Released, only control commands come: a turn they stop settles in
        // the controller, and the closed driver refuses the rest.
        let closed = self.released.as_ref().map(|released| &released.closed);
        let Some(Live { fence, driver }) = self.live.as_ref().or(closed).cloned() else {
            return Next::Stop;
        };
        match command {
            ConnectionCommand::Disconnect => {
                shell.mark_closing(CloseCause::Disconnect);
                Next::Stop
            }
            ConnectionCommand::Prompt {
                blocks,
                user_message,
                internal_suffix,
                reply_token,
                receipt,
                extension_frames,
                origin,
            } => {
                // The dispatch id the driver stamps on the prompt's
                // `user_message` item, which the frontend matches its
                // optimistic prompt by: the sender's client message id (its
                // `UserMessage` echo's), else the receipt's; minted only when
                // the sender gave none.
                let op_id = match (&user_message, &receipt) {
                    (Some((client_message_id, _)), _) => client_message_id.clone(),
                    (None, Some(receipt)) => receipt.op_id.clone(),
                    (None, None) => new_op_id(),
                };
                let Some(turn) = shell.turns.begin_prompt(&op_id) else {
                    // A turn is still open: this prompt starts the next one.
                    shell.put_back(ConnectionCommand::Prompt {
                        blocks,
                        user_message,
                        internal_suffix,
                        reply_token,
                        receipt,
                        extension_frames,
                        origin,
                    });
                    self.waiting_turn = true;
                    return Next::Continue;
                };
                self.warn_external_writer();
                let state = Arc::clone(&self.state);
                let emitter = self.emitter.clone();
                let receipts = Arc::clone(&self.receipts);
                let unsent = Arc::clone(&self.unsent);
                let turns = Arc::clone(&self.turns);
                *lock(unsent.as_ref()) = Some((turn.clone(), op_id.clone()));
                self.prompt_turn = Some(turn.clone());
                self.note_message(&turn);
                Next::Dispatch(
                    async move {
                        // The turn before it is told to its end, and its own
                        // start, so all that follows is this prompt's: its
                        // sender finds the reply under its token.
                        shell.published.fed().await;
                        if let Some(token) = reply_token {
                            let mut s = state.write().await;
                            if s.personal_agent {
                                s.reply_turns.open(token);
                            }
                        }
                        // Before the request, so its seq precedes the turn's.
                        if let Some((message_id, blocks)) = user_message {
                            emit_with_state(
                                &state,
                                &emitter,
                                AcpEvent::UserMessage {
                                    message_id,
                                    blocks,
                                    origin,
                                },
                            )
                            .await;
                        }
                        if let Some(receipt) = &receipt {
                            if let Err(why) = receipt.attempted().await {
                                tracing::warn!(target: "codeg_lib::driver::shell::host",
                                    "[shell][{}] a prompt was not written: its sender withdrew it ({why})",
                                    shell.connection_id()
                                );
                                let failure = Failure::new(
                                    FailureClass::Request,
                                    format!("The message was not sent: {why}"),
                                );
                                clear_unsent(&unsent, &turn);
                                shell.turns.record_dispatch(
                                    &op_id,
                                    &turn,
                                    DispatchOutcome::Rejected { failure },
                                );
                                return Done::Idle;
                            }
                        }
                        // Right before the write, in the same step as it: a
                        // stop that came meanwhile means it never goes.
                        clear_unsent(&unsent, &turn);
                        let still_open = shell.turns.status().open.is_some_and(|open| {
                            open.turn == turn && !open.cancel_requested
                        });
                        if !still_open {
                            settle_unsent(shell, &op_id, &turn);
                            return Done::Idle;
                        }
                        if let Some(receipt) = receipt {
                            lock(receipts.as_ref()).insert(op_id.clone(), receipt);
                        }
                        let mut input = blocks;
                        // Who the prompt mentions, as the ACP path tells it.
                        let delegation_enabled = state.read().await.delegation_enabled;
                        append_agent_routes(&mut input, delegation_enabled);
                        append_assistant_routes(&mut input, delegation_enabled);
                        input.extend(agent_bound_suffix(internal_suffix, extension_frames));
                        let dispatch = Dispatch {
                            op_id: op_id.clone(),
                            turn: turn.clone(),
                            input,
                        };
                        shell.note_dispatch(&dispatch);
                        let outcome = driver.prompt(fence, dispatch).await;
                        turns.record_dispatch(&op_id, &turn, outcome.clone());
                        // Its own answer settles its receipt, whatever the
                        // controller still holds of its turn by now (a
                        // stopped prompt's call may return turns later).
                        if let Some(via) = receipt_settles(&outcome) {
                            settle_receipt(&receipts, &op_id, via);
                        }
                        Done::Idle
                    }
                    .boxed_local(),
                )
            }
            ConnectionCommand::Steer {
                note_id: op_id,
                admitted_turns_completed,
                blocks,
                expect_turns_completed,
                extension_frames,
                reply,
                recorded,
            } => {
                let status = shell.turns.status();
                // Aimed at a turn that is over, or being stopped (the session
                // may not outlive that, nor what waits in it): the idle
                // answer. The message stays with the caller, who sends it
                // after the turn.
                let wrong_turn = status.completed != admitted_turns_completed
                    || expect_turns_completed.is_some_and(|expect| status.completed != expect);
                if wrong_turn || stopping(shell) {
                    let _ = reply.send(Err(AcpError::NoActiveTurn));
                    return Next::Continue;
                }
                let injects =
                    self.caps.steering == SteeringMode::Inject && driver.steering().is_some();
                let running = status.open.map(|open| open.turn);
                let turn = match running.as_ref() {
                    Some(running) if injects => shell.turns.begin_steer(&op_id, Some(running)),
                    _ => None,
                };
                let input = steer_wire_blocks(&blocks, extension_frames).into_owned();
                let Some(turn) = turn else {
                    // No turn takes it (idle, or the agent queues mid-turn
                    // prompts): it goes out as the next prompt.
                    let _ = reply.send(Ok(SteerOutcome::Submitted));
                    return Next::Dispatch(resend_as_prompt(shell, input, op_id, recorded));
                };
                Next::Dispatch(
                    async move {
                        let dispatch = Dispatch {
                            op_id: op_id.clone(),
                            turn: turn.clone(),
                            input: input.clone(),
                        };
                        let result = match driver.steering() {
                            Some(steering) => steering.steer(fence, dispatch).await,
                            None => Err(DriverError::Unsupported { op: "steer" }),
                        };
                        match result {
                            Ok(outcome) => {
                                shell.turns.record_steer(&op_id, &turn, outcome);
                                match outcome {
                                    DriverSteerOutcome::Injected => {
                                        let _ = reply.send(Ok(SteerOutcome::Injected));
                                        let _ = recorded.await;
                                        Done::Idle
                                    }
                                    // Not consumed, and the turn is being
                                    // stopped by now: as above, the caller's.
                                    DriverSteerOutcome::PromptRequired if stopping(shell) => {
                                        let _ = reply.send(Err(AcpError::NoActiveTurn));
                                        Done::Idle
                                    }
                                    // The turn settled first: not consumed, so
                                    // it goes out as the next prompt.
                                    DriverSteerOutcome::PromptRequired => {
                                        let _ = reply.send(Ok(SteerOutcome::Submitted));
                                        resend_as_prompt(shell, input, op_id, recorded).await
                                    }
                                }
                            }
                            Err(error) => {
                                let done = Done::after(&error, "steer");
                                let _ = reply.send(Err(AcpError::protocol(error.to_string())));
                                let _ = recorded.await;
                                done
                            }
                        }
                    }
                    .boxed_local(),
                )
            }
            command @ (ConnectionCommand::Cancel
            | ConnectionCommand::StopWork
            | ConnectionCommand::CancelTurn { .. }) => {
                let stop_work = matches!(command, ConnectionCommand::StopWork);
                let stopped = match command {
                    // Only the prompt turn it was aimed at.
                    ConnectionCommand::CancelTurn {
                        expect_turns_completed,
                    } => {
                        let status = shell.turns.status();
                        match status.open {
                            Some(open)
                                if status.completed == expect_turns_completed
                                    && open.origin == TurnOrigin::Prompt =>
                            {
                                let stopped = shell.turns.request_cancel(Some(&open.turn));
                                if stopped.is_some() {
                                    let state = Arc::clone(&self.state);
                                    ops.push(aside(async move {
                                        state.write().await.cancel_applied_for_turn =
                                            Some(expect_turns_completed);
                                    }));
                                }
                                stopped
                            }
                            _ => None,
                        }
                    }
                    _ => shell.turns.request_cancel(None),
                };
                if stop_work {
                    if let Some(delegation) = self.delegation.clone() {
                        let parent = shell.connection_id().to_string();
                        ops.push(aside(async move {
                            delegation.broker.cancel_children_of_parent(&parent).await
                        }));
                    }
                    self.stop_background(&driver, fence, ops);
                }
                if let Some(turn) = stopped {
                    let unsent = lock(self.unsent.as_ref())
                        .clone()
                        .filter(|(at, _)| *at == turn);
                    // Over at once: the agent has no part in its end.
                    let over = shell.turns.current().as_ref() != Some(&turn);
                    self.note_stop(&turn, !over && unsent.is_none());
                    if let Some((_, op_id)) = unsent {
                        // Its prompt hasn't reached the driver, which has
                        // nothing to stop: the turn settles now, recorded as
                        // never sent, and the prompt sees it and never goes.
                        settle_unsent(shell, &op_id, &turn);
                    } else if !rested(shell, &turn) {
                        ops.push(cancel_turn(driver, fence, turn, stop_work));
                    }
                }
                Next::Continue
            }
            ConnectionCommand::RespondPermission {
                request_id,
                option_id,
                origin,
                reply,
            } => {
                ops.push(aside(async move {
                    let settled = answer_option(shell, request_id, option_id, origin);
                    let _ = reply.send(settled.await);
                }));
                Next::Continue
            }
            ConnectionCommand::RespondPermissionDecision {
                request_id,
                decision,
                reason,
                origin,
                reply,
            } => {
                ops.push(aside(async move {
                    let settled = answer_decision(shell, request_id, decision, reason, origin);
                    let _ = reply.send(settled.await);
                }));
                Next::Continue
            }
            command @ (ConnectionCommand::SetMode { .. }
            | ConnectionCommand::SetConfigOption { .. }) => self.on_setter(command, fence, driver),
            ConnectionCommand::GoalControl { action, reply } => {
                if !self.caps.goal || driver.goals().is_none() {
                    if let Some(reply) = reply {
                        let _ = reply.send(false);
                    }
                    return Next::Continue;
                }
                let action = match action {
                    GoalControlAction::Pause => GoalAction::Pause,
                    GoalControlAction::Resume => GoalAction::Resume,
                    GoalControlAction::Clear => GoalAction::Clear,
                };
                let state = Arc::clone(&self.state);
                let emitter = self.emitter.clone();
                let agent_type = self.launch.instance.kind();
                Next::Dispatch(
                    async move {
                        let result = match driver.goals() {
                            Some(goals) => goals.goal(fence, action).await,
                            None => Err(DriverError::Unsupported { op: "goal" }),
                        };
                        let done = match &result {
                            Ok(()) => Done::Idle,
                            Err(error) => {
                                // Whoever pressed the button hears of it.
                                emit_with_state(
                                    &state,
                                    &emitter,
                                    AcpEvent::Error {
                                        message: format!("Failed to control goal: {error}"),
                                        agent_type: agent_type.to_string(),
                                        code: Some(GOAL_CONTROL_FAILED_ERROR_CODE.to_string()),
                                        details: None,
                                        terminal: false,
                                    },
                                )
                                .await;
                                Done::after(error, "goal")
                            }
                        };
                        if let Some(reply) = reply {
                            let _ = reply.send(result.is_ok());
                        }
                        done
                    }
                    .boxed_local(),
                )
            }
            ConnectionCommand::StopAsyncTask { task_id, reply } => {
                if !self.caps.async_tasks || driver.task_control().is_none() {
                    let unsupported = DriverError::Unsupported { op: "stop_task" };
                    let _ = reply.send(Err(AcpError::protocol(unsupported.to_string())));
                    return Next::Continue;
                }
                // Not turn-scoped: background work outlives its turn.
                ops.push(aside(async move {
                    let result = match driver.task_control() {
                        Some(tasks) => tasks.stop_task(fence, &task_id).await,
                        None => Err(DriverError::Unsupported { op: "stop_task" }),
                    };
                    let _ =
                        reply.send(result.map_err(|error| AcpError::protocol(error.to_string())));
                }));
                Next::Continue
            }
            ConnectionCommand::Rewind {
                cursor_id,
                restore_files,
                reply,
            } => {
                if self.caps.rewind == RewindSupport::None || driver.rewinding().is_none() {
                    let _ = reply.send(Err(AcpError::protocol(
                        "This agent does not support editing a sent message",
                    )));
                    return Next::Continue;
                }
                if shell.turns.current().is_some() {
                    let _ = reply.send(Err(AcpError::TurnInProgress));
                    return Next::Continue;
                }
                // The cursor is the contract id of the `user_message` item
                // being replaced ([`ConnectionShell::rewind_cursor`]).
                let before = ItemId::new(cursor_id);
                if !shell.is_user_message(&before) {
                    let _ = reply.send(Ok(RewindOutcome {
                        rewound: false,
                        reason: Some(REASON_UNAVAILABLE.to_string()),
                    }));
                    return Next::Continue;
                }
                Next::Dispatch(
                    async move {
                        let result = match driver.rewinding() {
                            Some(rewinding) => {
                                rewinding.rewind(fence, before.clone(), restore_files).await
                            }
                            None => Err(DriverError::Unsupported { op: "rewind" }),
                        };
                        // Stopped before the agent wrote it down, and nothing
                        // was said since: only the transcript has it to cut.
                        let result = match result {
                            Err(DriverError::NotRecorded) if shell.is_unanswered(&before) => {
                                let cut = AgentEvent::ThreadTruncate { item_id: before };
                                shell.published.emit(fence, cut);
                                Ok(())
                            }
                            result => result,
                        };
                        let done = match &result {
                            Ok(()) => Done::Idle,
                            Err(error) => Done::after(error, "rewind"),
                        };
                        let outcome = match result {
                            Ok(()) => RewindOutcome {
                                rewound: true,
                                reason: None,
                            },
                            Err(error) => RewindOutcome {
                                rewound: false,
                                reason: Some(error.to_string()),
                            },
                        };
                        let _ = reply.send(Ok(outcome));
                        done
                    }
                    .boxed_local(),
                )
            }
            ConnectionCommand::Fork {
                fork_point,
                extensions: _,
                reply,
            } => {
                if self.caps.fork == ForkSupport::None || driver.forking().is_none() {
                    let _ = reply.send(Err(AcpError::protocol(
                        "This agent does not support session/fork",
                    )));
                    return Next::Continue;
                }
                if shell.turns.current().is_some() {
                    let _ = reply.send(Err(AcpError::TurnInProgress));
                    return Next::Continue;
                }
                // The fork point names the contract turn to fork from
                // (`ForkPoint::message_id`): the fork goes at the turn's first
                // item. No turn, or a tip-only fork: the tip.
                let at = match (self.caps.fork, fork_point) {
                    (ForkSupport::Checkpoint, Some(point)) => {
                        let turn_id = TurnId::new(point.message_id);
                        let Some(first) = shell.first_item_of(&turn_id) else {
                            let _ = reply.send(Err(AcpError::protocol(format!(
                                "The turn {turn_id} to fork from is not in this session"
                            ))));
                            return Next::Continue;
                        };
                        Some(first)
                    }
                    _ => None,
                };
                let original_session_id = self
                    .native_session()
                    .map(|native| native.session_id)
                    .unwrap_or_default();
                let selection = selection_of(self.options());
                let state = Arc::clone(&self.state);
                let history = self.history.clone();
                let launch = self.launch.clone();
                Next::Dispatch(
                    async move {
                        let result = match driver.forking() {
                            Some(forking) => forking.fork(fence, at).await,
                            None => Err(DriverError::Unsupported { op: "fork" }),
                        };
                        match result {
                            Ok(Forked { session_id }) => {
                                // The fork's session is the connection's now,
                                // on the same generation.
                                shell.replace_session(fence);
                                // Its items have ids of their own: the
                                // parent's name nothing in it.
                                if let Some(history) = history {
                                    // Up to here it was the parent's, the end
                                    // of its session included; from here on
                                    // it is the fork's, and stays.
                                    let since = shell.published.read(Transcript::seq);
                                    let session = Some(session_id.clone());
                                    let at = history_at(&state, &launch, session).await;
                                    let read = readable(shell, history.read(at).await);
                                    shell.published.seed(fence, read, since, |_| true);
                                }
                                shell.published.emit(
                                    fence,
                                    AgentEvent::SessionPatch {
                                        patch: Box::new(SessionPatch {
                                            session_id: Some(session_id.clone()),
                                            ..SessionPatch::default()
                                        }),
                                    },
                                );
                                // Before the caller hears of it: its session
                                // is known by then.
                                shell.published.fed().await;
                                let (composer_mode_id, picked_mode) = {
                                    let state = state.read().await;
                                    (state.composer_mode_id.clone(), state.picked_mode.clone())
                                };
                                let _ = reply.send(Ok(ForkProtocolResult {
                                    forked_session_id: session_id.clone(),
                                    original_session_id,
                                    inherited_selection: ConversationSelection {
                                        composer_mode_id,
                                        picked_mode,
                                        ..selection
                                    },
                                }));
                                Done::Forked { session_id }
                            }
                            Err(error) => {
                                let done = Done::after(&error, "fork");
                                let _ = reply.send(Err(AcpError::protocol(error.to_string())));
                                done
                            }
                        }
                    }
                    .boxed_local(),
                )
            }
        }
    }

    /// A mode or option change, applied as the option says (DESIGN §2.1,
    /// §2.5 `apply`): `live` at once; `idle_only` at once between turns, and
    /// not at all while one runs (nothing waits for the turn: answered
    /// `turn_runs`); `new_session` not on this session but on the next
    /// one the connection opens (answered `not_executed`: nothing was sent).
    /// A turn held open after its end ([`TurnController::is_deferred`])
    /// doesn't run: the agent is done with it.
    fn on_setter(
        &mut self,
        command: ConnectionCommand,
        fence: Fence,
        driver: Arc<dyn AgentDriver>,
    ) -> Next<'a> {
        let mut change = ConversationSelection::default();
        match &command {
            ConnectionCommand::SetMode { mode_id, .. } => change.mode_id = Some(mode_id.clone()),
            ConnectionCommand::SetConfigOption {
                config_id,
                value_id,
                ..
            } => {
                change
                    .config_values
                    .insert(config_id.clone(), value_id.clone());
            }
            _ => return Next::Continue,
        }
        // An old client still sends the adapters' ids.
        let change = to_native(self.launch.instance.kind(), change);
        let change = match change.mode_id {
            Some(mode) => Some((self.mode_option_id(), mode)),
            None => change.config_values.into_iter().next(),
        };
        let Some((id, value)) = change else {
            return Next::Continue;
        };
        let value = self.option_value(&id, value);
        let apply = self
            .options()
            .iter()
            .find(|option| option.id == id)
            .map_or(OptionApply::Live, |option| option.apply);
        let turns = &self.shell.turns;
        let running = turns
            .current()
            .is_some_and(|turn| !turns.is_deferred(&turn));
        match apply {
            OptionApply::NewSession => {
                self.initial_options.retain(|option| option.id != id);
                self.initial_options.push(InitialOption { id, value });
                reply_setter(command, Ok(SetterOutcome::NotExecuted));
                Next::Continue
            }
            OptionApply::IdleOnly if running => {
                reply_setter(command, Ok(SetterOutcome::TurnRuns));
                Next::Continue
            }
            OptionApply::Live | OptionApply::IdleOnly => {
                self.picked.insert(id.clone());
                let reply = match command {
                    ConnectionCommand::SetMode { reply, .. }
                    | ConnectionCommand::SetConfigOption { reply, .. } => reply,
                    _ => None,
                };
                Next::Dispatch(set_option(driver, fence, id, value, reply))
            }
        }
    }

    /// [`ConnectionShell::reload_history`]: the dispatch that reads the
    /// history and shows it, or `None` when it is refused.
    fn reload_history(&mut self, reply: ReloadReply) -> Option<LocalBoxFuture<'a, Done>> {
        let shell = self.shell;
        let Some(history) = self.history.clone() else {
            let _ = reply.send(Err(ReloadHistoryError::NoSource));
            return None;
        };
        // Released: which session comes next isn't known, and its opening
        // reads nothing, so this can't be promised for later either.
        let Some(Live { fence, .. }) = self.live.clone() else {
            let _ = reply.send(Err(ReloadHistoryError::Ended));
            return None;
        };
        if shell.turns.current().is_some() {
            let _ = reply.send(Err(ReloadHistoryError::TurnInProgress));
            return None;
        }
        let session_id = self.native_session().map(|native| native.session_id);
        let state = Arc::clone(&self.state);
        let launch = self.launch.clone();
        Some(
            async move {
                // Taken before the read: a write during it still counts as
                // one the connection hasn't seen.
                let file = shell.stat_native_file();
                let (since, last_turn) = shell.published.read(|transcript| {
                    (transcript.seq(), transcript.turns().last().cloned())
                });
                let at = history_at(&state, &launch, session_id.clone()).await;
                let result = match history.read(at).await {
                    Ok(read) => {
                        // An item that changed meanwhile stays; a turn the
                        // agent started refuses the reload.
                        let seeded = shell.published.seed(fence, read, since, |transcript| {
                            transcript.current_turn().is_none()
                                && transcript.turns().last() == last_turn.as_ref()
                        });
                        if seeded {
                            Ok(())
                        } else {
                            Err(ReloadHistoryError::TurnInProgress)
                        }
                    }
                    Err(error) => Err(ReloadHistoryError::Unreadable(error)),
                };
                shell.note_history(result.is_ok());
                if result.is_ok() {
                    if let Some(file) = file {
                        shell.saw_native_file(file);
                    }
                    // Changes nothing: the event after the gap, which has the
                    // clients load the snapshot now and not at the next prompt.
                    shell.published.emit(
                        fence,
                        AgentEvent::SessionPatch {
                            patch: Box::new(SessionPatch {
                                session_id,
                                ..SessionPatch::default()
                            }),
                        },
                    );
                }
                let _ = reply.send(result);
                Done::Idle
            }
            .boxed_local(),
        )
    }

    /// The native session the connection is on now: the one opened, or the
    /// one a later `session.patch` moved it to (`/clear`, a rewind), whose
    /// store isn't known.
    fn native_session(&mut self) -> Option<NativeSession> {
        let current = self
            .shell
            .published
            .read(|transcript| transcript.session().session_id.clone());
        if let Some(session_id) = current {
            let moved = match &self.native {
                Some(known) => known.session_id != session_id,
                None => true,
            };
            if moved {
                self.native = Some(NativeSession {
                    session_id,
                    store: None,
                });
            }
        }
        self.native.clone()
    }

    /// §16.8: told, not synced.
    fn warn_external_writer(&self) {
        if let Some(seen @ (NativeFileCheck::Changed | NativeFileCheck::Missing)) =
            self.shell.check_native_file()
        {
            tracing::warn!(target: "codeg_lib::driver::shell::host",
                "[shell][{}] the agent's session file {:?} is {seen:?} since this connection last saw it",
                self.shell.connection_id(),
                self.shell.native_file()
            );
        }
    }

    /// The session's options as last published.
    fn options(&self) -> Vec<ConfigOption> {
        self.shell
            .published
            .read(|transcript| transcript.session().options.clone())
            .unwrap_or_default()
    }

    /// Have the next generation open with the options as they are now: the
    /// ones this connection opened with or changed since, at their published
    /// values. An option that waits for a new session keeps the value picked
    /// for it.
    fn carry_options(&mut self) {
        carry_options(self.options(), &self.picked, &mut self.initial_options);
    }

    /// The option a mode change sets: the session's mode option.
    fn mode_option_id(&self) -> String {
        self.options()
            .into_iter()
            .find(|option| option.category == OptionCategory::Mode)
            .map(|option| option.id)
            .unwrap_or_else(|| "mode".to_string())
    }

    /// `value` as the option `id` takes it: a toggle's `true` / `false`.
    fn option_value(&self, id: &str, value: String) -> OptionValue {
        let toggle = self
            .options()
            .iter()
            .any(|option| option.id == id && matches!(option.kind, OptionKind::Boolean { .. }));
        match (toggle, value.as_str()) {
            (true, "true") => OptionValue::Bool(true),
            (true, "false") => OptionValue::Bool(false),
            _ => OptionValue::String(value),
        }
    }

    /// A message begins `turn`.
    fn note_message(&mut self, turn: &TurnRef) {
        self.prompted = true;
        if let Some(new) = &mut self.new_session {
            new.first.get_or_insert_with(|| turn.turn_id.clone());
        }
    }

    /// Stop each background task by itself, which a turn's cancel leaves
    /// running. Its item closes when the agent says that it ended: a stop that
    /// was taken is no proof (Claude takes one for a task it doesn't know).
    fn stop_background(&self, driver: &Arc<dyn AgentDriver>, fence: Fence, ops: &mut Ops<'a>) {
        if !self.caps.async_tasks {
            return;
        }
        let shell = self.shell;
        for (task_id, can_stop) in shell.background_tasks() {
            if !can_stop {
                continue;
            }
            let driver = Arc::clone(driver);
            ops.push(aside(async move {
                let Some(tasks) = driver.task_control() else {
                    return;
                };
                let stopped = tasks.stop_task(fence, &task_id).await;
                if !matches!(stopped, Ok(true)) {
                    tracing::info!(target: "codeg_lib::driver::shell::host",
                        "[shell][{}] the background task {task_id} was not stopped: {stopped:?}",
                        shell.connection_id()
                    );
                }
            }));
        }
    }

    // ── Unanswered stops ────────────────────────────────────────────────

    /// What becomes of a turn whose stop had its time: the turn, when the
    /// agent is to be restarted for it, in the step the loop asks. Nothing
    /// here waits.
    fn stop_is_due(&mut self, due: StopDue, ops: &mut Ops<'a>) -> Option<TurnRef> {
        let shell = self.shell;
        let StopDue { turn, again } = due;
        if shell.turns.current().as_ref() != Some(&turn) {
            // It ended meanwhile.
            return None;
        }
        let verdict = match &self.live {
            Some(live) if self.can_restart() && !self.turns.is_cut_off(&turn) => {
                live.driver.stop_verdict(live.fence)
            }
            _ => StopVerdict::Settle,
        };
        match verdict {
            StopVerdict::Settle => {
                self.stop_unanswered();
                shell.turns.settle_cancelled(&turn);
                None
            }
            StopVerdict::Restart => Some(turn),
            StopVerdict::Wait => {
                let waits = self.waited_for.as_ref() == Some(&turn);
                // A second stop of a turn already waited for.
                if waits && !again {
                    return None;
                }
                if !waits {
                    self.waited_for = Some(turn.clone());
                    let text = format!(
                        "{} is still ending this turn. Your next message goes out after it.",
                        self.launch.instance
                    );
                    self.tell(&turn, NoticeSeverity::Info, NoticeCode::StopWaiting, text, None);
                }
                ops.push(
                    async move {
                        tokio::time::sleep(STOP_RECHECK).await;
                        Some(StopDue { turn, again: true })
                    }
                    .boxed_local(),
                );
                None
            }
        }
    }

    /// Whether the agent's process may be replaced under the session: it has
    /// one, somebody goes on with it, and it isn't on its way elsewhere.
    fn can_restart(&self) -> bool {
        self.live.is_some()
            && self.one_shot.is_none()
            && self.shell.close_cause().is_none()
            && hosted::of(self.shell.connection_id()).is_none_or(|hosted| !hosted.is_moving())
    }

    /// The turn whose stop the agent's process leaves unanswered by going now,
    /// which another process ends as the driver's own [`StopVerdict::Restart`]
    /// would.
    fn restarts_on_exit(&self) -> Option<TurnRef> {
        let open = self.shell.turns.status().open?;
        (open.cancel_requested && self.can_restart()).then_some(open.turn)
    }

    /// Give the session another process, for a stop of `turn` the agent let go
    /// unanswered: its own is closed, the same session opens again under the
    /// next generation, and only then the stopped turn ends. Until then the
    /// connection is as busy as in any turn: what is sent meanwhile is turned
    /// away and stays with its sender, so none of it is lost should the
    /// session not open, which ends the connection.
    ///
    /// The turn may have ended just now, on the driver's own threads: the
    /// process goes all the same, as a [`StopVerdict::Restart`] promises.
    async fn restart(&mut self, turn: TurnRef, ops: &mut Ops<'a>) -> Result<(), Halt> {
        let shell = self.shell;
        tracing::warn!(target: "codeg_lib::driver::shell::host",
            "[shell][{}] the agent left a stop unanswered: restarting it",
            shell.connection_id()
        );
        let tasks = shell.background_tasks().len();
        let session = self.native_session().map(|native| native.session_id);
        self.restarting = Some(self.new_session.as_ref().is_some_and(|new| {
            Some(&new.session_id) == session.as_ref() && new.first.as_ref() == Some(&turn.turn_id)
        }));
        let restart = Reconnect {
            end: SessionEnd::Restarting,
            ..Reconnect::default()
        };
        self.reconnect(restart, ops).await?;
        let mut text = format!(
            "{} didn't respond to the stop, so it was restarted. The conversation can go on.",
            self.launch.instance
        );
        if tasks > 0 {
            text.push_str(&format!(" Background tasks stopped with it: {tasks}."));
        }
        let count = (tasks > 0).then_some(tasks);
        self.tell(&turn, NoticeSeverity::Warning, NoticeCode::AgentRestarted, text, count);
        shell.turns.settle_cancelled(&turn);
        Ok(())
    }

    /// One of Codeg's own notices about the agent, in `turn`.
    fn tell(
        &self,
        turn: &TurnRef,
        severity: NoticeSeverity,
        code: NoticeCode,
        text: String,
        count: Option<usize>,
    ) {
        let instance = self.launch.instance.to_string();
        let mut params = BTreeMap::from([("instance".to_owned(), instance)]);
        if let Some(count) = count {
            params.insert("count".to_owned(), count.to_string());
        }
        let item = Item {
            id: ItemId::new(format!("codeg:stop:{}", uuid::Uuid::new_v4())),
            turn_id: Some(turn.turn_id.clone()),
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(Utc::now()),
            body: ItemBody::Notice {
                severity,
                text,
                detail: None,
                code: Some(code),
                params,
            },
        };
        let shell = self.shell;
        shell.published.emit(shell.current(), AgentEvent::ItemUpsert { item });
    }

    // ── Generations ─────────────────────────────────────────────────────

    /// Both halves of a swap (module docs, 3).
    async fn reconnect(&mut self, request: Reconnect, ops: &mut Ops<'a>) -> Result<Fence, Halt> {
        let Reconnect {
            end,
            withdraw,
            launch,
            session,
        } = request;
        let previous = self.release(end, withdraw, ops).await?.previous;
        let session = session
            .or(previous.map(|previous| previous.session))
            .unwrap_or(SessionTarget::New);
        let swap = SessionSwap {
            launch: launch.unwrap_or_else(|| self.launch.clone()),
            session,
            segment: self.segment.clone(),
            initial_options: self.initial_options.clone(),
            boundary: None,
        };
        Ok(self.open(swap).await?.fence)
    }

    /// The first half (module docs, 3). Without a live session only what is
    /// open ends as `end` says.
    async fn release(
        &mut self,
        end: SessionEnd,
        withdraw: CancelCause,
        ops: &mut Ops<'a>,
    ) -> Result<ReleasedSession, Halt> {
        let shell = self.shell;
        self.stop_unanswered();
        // What the session left open ends, under its fence.
        shell.turns.session_ended(end);
        let withdrawn = shell.requests.end_session(withdraw);
        if let Some(old) = self.live.clone() {
            // It lets its session go, and says so, before a new one opens it:
            // never two writers on one native session. Closing is bounded by
            // the driver's own shutdown policy, not here; a driver that can't
            // confirm it ends the connection instead.
            let mut closing = close(&old);
            match during(shell, &self.state, None, &mut closing).await {
                Ok(Ok(()) | Err(DriverError::Closed)) => {}
                Ok(Err(source)) => return Err(HostError::Driver { op: "close", source }.into()),
                Err(halt) => {
                    // A second close would find nothing left to end, and not
                    // wait for the process that still goes.
                    self.closing = Some(closing);
                    return Err(halt);
                }
            }
            self.live = None;
            shell.set_driver(None);
            // The jobs it scheduled went with its process.
            shell.published.waits_until(shell.current(), None);
            // What it didn't finish itself on its way out. Work it left
            // running in the background ended with it.
            for item_id in shell.unfinished_items() {
                let status = ItemStatus::Cancelled;
                let event = AgentEvent::ItemClose { item_id, status };
                shell.published.emit(shell.current(), event);
            }
            // One that didn't open leaves the session before it to go back to.
            if self.released.is_none() {
                self.carry_options();
                let previous = self.current_session();
                self.released = Some(Released {
                    closed: old,
                    previous,
                    since: Instant::now(),
                });
            }
        }
        // The session will say nothing more. Evidence it recorded before it
        // ended settles first; what is left was never confirmed: let go
        // untold, as the ACP loop does.
        let queued = self.drain_deliveries();
        lock(self.receipts.as_ref()).clear();
        *lock(self.unsent.as_ref()) = None;
        self.prompt_turn = None;
        self.waiting_turn = false;
        // The rest is read as the loop would have (no dispatch is held out,
        // so none is let go).
        for signal in queued {
            self.on_signal(signal, ops);
        }
        let previous = self.released.as_mut().and_then(|released| {
            released.since = Instant::now();
            released.previous.clone()
        });
        Ok(ReleasedSession {
            withdrawn_requests: u32::try_from(withdrawn.len()).unwrap_or(u32::MAX),
            previous,
        })
    }

    /// What opens the session the connection is on now again: as it is now
    /// (`/clear` or a rewind may have replaced the one opened),
    /// with its store while it is the same.
    fn current_session(&mut self) -> Option<SessionSwap> {
        let NativeSession { session_id, store } = self.native_session()?;
        Some(SessionSwap {
            launch: self.launch.clone(),
            session: SessionTarget::Resume { session_id, store },
            segment: self.segment.clone(),
            initial_options: self.initial_options.clone(),
            boundary: None,
        })
    }

    /// The second half (module docs, 3), on a connection with no live
    /// session. On an error the connection's launch, segment and options are
    /// as before, and the new generation is still to be ended.
    async fn open(&mut self, swap: SessionSwap) -> Result<SwappedSession, Halt> {
        let shell = self.shell;
        let SessionSwap {
            launch,
            session,
            segment,
            initial_options,
            boundary,
        } = swap;
        // (1) The next generation: the controller, then the broker.
        let fence = shell.begin_generation();
        shell.turns.set_fence(fence);
        shell.requests.begin_session(fence);
        // (2) The sink: whatever the old driver still says is dropped.
        shell.published.set_fence(fence);
        // (3) Only then the new driver.
        let launch = std::mem::replace(&mut self.launch, launch);
        let segment = std::mem::replace(&mut self.segment, segment);
        let options = std::mem::replace(&mut self.initial_options, initial_options);
        let initial_options = match self.start(fence, session).await {
            Ok(initial_options) => initial_options,
            Err(halt) => {
                self.launch = launch;
                self.segment = segment;
                self.initial_options = options;
                return Err(halt);
            }
        };
        self.released = None;
        if self.segment != segment {
            self.mark_segment(fence, boundary);
        }
        let session_id = self.native.as_ref().map(|native| native.session_id.clone());
        Ok(SwappedSession {
            fence,
            session_id: session_id.unwrap_or_default(),
            initial_options,
        })
    }

    /// [`ConnectionShell::open_session`]: a session that doesn't open leaves
    /// the connection released.
    async fn open_released(
        &mut self,
        swap: SessionSwap,
        ops: &mut Ops<'a>,
    ) -> Result<Result<SwappedSession, OpenSessionError>, Halt> {
        let shell = self.shell;
        if self.released.is_none() {
            return Ok(Err(ReconnectError::NotReleased.into()));
        }
        let waiting = shell.turns.current();
        let error = match self.open(swap).await {
            Ok(opened) => return Ok(Ok(opened)),
            Err(Halt::Stopped) => return Err(Halt::Stopped),
            Err(Halt::Failed(error)) => error,
        };
        self.release(SessionEnd::Continued, CancelCause::SessionEnded, ops)
            .await?;
        // A turn its agent started as it opened is nobody's to carry on.
        if let Some(turn) = shell.turns.current() {
            if waiting.as_ref() != Some(&turn) {
                shell.turns.release_deferred(&turn);
            }
        }
        Ok(Err(OpenSessionError::Host(error)))
    }

    /// The connection is on another segment ([`SessionSwap::boundary`]).
    fn mark_segment(&mut self, fence: Fence, boundary: Option<Boundary>) {
        if let Some(event) = segment_event(boundary, &self.segment, &mut self.boundary) {
            self.shell.published.emit(fence, event);
        }
    }

    /// [`ConnectionShell::dispatch_attempt`]: the dispatch that hands it to
    /// the driver, in the prompt's place. `None` when no session is open: the
    /// order's dropped reply says so.
    fn attempt(&mut self, order: AttemptOrder) -> Option<LocalBoxFuture<'a, Done>> {
        let shell = self.shell;
        let AttemptOrder {
            dispatch,
            mut reply,
        } = order;
        let Live { fence, driver } = self.live.clone()?;
        let turn = dispatch.turn.clone();
        self.prompt_turn = Some(turn.clone());
        self.note_message(&turn);
        Some(
            async move {
                // In the same step as the write: a stop that came first means
                // it never goes.
                if let Err(failure) = shell.admit_attempt(&turn) {
                    reply.send(DispatchOutcome::Rejected { failure });
                    return Done::Idle;
                }
                reply.writing = true;
                shell.note_dispatch(&dispatch);
                let outcome = driver.prompt(fence, dispatch).await;
                reply.send(outcome);
                Done::Idle
            }
            .boxed_local(),
        )
    }

    // ── End ─────────────────────────────────────────────────────────────

    /// Module docs, 4.
    async fn teardown(&mut self, result: &Result<(), HostError>) {
        let shell = self.shell;
        // Recorded before anything ends: a move recorded its own.
        let cause = shell.mark_closing(if result.is_err() {
            CloseCause::Exited
        } else {
            CloseCause::Disconnect
        });
        self.stop_unanswered();
        if cause.continues_elsewhere() {
            shell.turns.session_ended(SessionEnd::Continued);
        } else {
            let failure = result.as_ref().err().and_then(HostError::failure);
            if cause == CloseCause::Exited {
                shell.published.exited();
            }
            shell.turns.session_ended(SessionEnd::Closed { failure });
        }
        shell.requests.end_session(ending_cause(Some(cause)));
        if let Some(live) = self.live.take() {
            // Bounded by the driver's own shutdown policy.
            let closing = self.closing.take().unwrap_or_else(|| close(&live));
            if let Err(error) = closing.await {
                tracing::debug!(target: "codeg_lib::driver::shell::host",
                    "[shell][{}] closing the driver of {:?} failed: {error}",
                    shell.connection_id(),
                    live.fence
                );
            }
        }
        shell.set_driver(None);
        shell.observer.stop_listening();
        // Evidence recorded before the session ended settles first (of what
        // else is queued only the log hears: the loop is over); what is left
        // was never confirmed: let go untold.
        for signal in self.drain_deliveries() {
            if let Signal::Settled(record) = signal {
                self.log_end(&record);
            }
        }
        lock(self.receipts.as_ref()).clear();
    }
}

/// Have `initial`, what a session opened with, open the next one with the
/// options as they are now: `options` as last published, those in `initial`
/// or `picked` since. An option that waits for a new session keeps the value
/// picked for it.
pub(super) fn carry_options(
    options: Vec<ConfigOption>,
    picked: &HashSet<String>,
    initial: &mut Vec<InitialOption>,
) {
    for option in options {
        let ours = picked.contains(&option.id) || initial.iter().any(|own| own.id == option.id);
        if !ours || option.apply == OptionApply::NewSession {
            continue;
        }
        let value = match option.kind {
            OptionKind::Select { value, .. } => value.map(OptionValue::String),
            OptionKind::Boolean { value } => Some(OptionValue::Bool(value)),
        };
        let Some(value) = value else { continue };
        initial.retain(|own| own.id != option.id);
        initial.push(InitialOption {
            id: option.id,
            value,
        });
    }
}

/// What shows that the connection went to `segment`: the boundary of the move
/// that opened it, noted in `shown`; or, going back, that boundary gone.
pub(super) fn segment_event(
    boundary: Option<Boundary>,
    segment: &str,
    shown: &mut Option<ItemId>,
) -> Option<AgentEvent> {
    Some(match boundary {
        Some(boundary) => {
            let item = boundary.item(segment);
            *shown = Some(item.id.clone());
            AgentEvent::ItemUpsert { item }
        }
        None => AgentEvent::ItemClose {
            item_id: shown.take()?,
            status: ItemStatus::Retracted,
        },
    })
}

/// What a [`HistorySource`] is asked for: the conversation `state` is on now
/// (the one the connection was opened for until its first prompt links it),
/// whose current segment is `session_id` under `launch`.
async fn history_at(
    state: &RwLock<SessionState>,
    launch: &ResolvedLaunch,
    session_id: Option<String>,
) -> HistoryAt {
    let state = state.read().await;
    HistoryAt {
        conversation_id: state.known_conversation_id(),
        session: session_id.map(|session_id| LiveSession {
            session_id,
            launch: launch.clone(),
        }),
    }
}

/// The history `read` gave, or an empty one: a history that can't be read
/// never fails the session, which `lacks_history` until it can be.
fn readable(shell: &ConnectionShell, read: Result<Transcript, AppCommandError>) -> Transcript {
    shell.note_history(read.is_ok());
    read.unwrap_or_else(|error| {
        tracing::warn!(target: "codeg_lib::driver::shell::host",
            "[shell][{}] the conversation's history can't be read, its transcript starts \
             empty: {error} ({})",
            shell.connection_id(),
            error.detail.as_deref().unwrap_or("no detail")
        );
        Transcript::new()
    })
}

/// The close of `live`, which goes on for whoever holds it.
fn close(live: &Live) -> LocalBoxFuture<'static, Result<(), DriverError>> {
    let Live { fence, driver } = live.clone();
    async move { driver.close(fence).await }.boxed_local()
}

/// The process of `live` gone by itself, and why; never while no driver is
/// live. Cancel-safe.
async fn exited(live: Option<&Live>) -> Failure {
    match live {
        Some(live) => live.driver.exited(live.fence).await,
        None => std::future::pending().await,
    }
}

/// [`RELEASED_GRACE`] ran out; never while a session is open. Cancel-safe.
async fn abandoned(released: Option<&Released>) {
    match released {
        Some(released) => tokio::time::sleep_until(released.since + RELEASED_GRACE).await,
        None => std::future::pending().await,
    }
}

/// What the requests still open are withdrawn with when the session ends, the
/// connection closing for `cause` (`None`: nothing recorded one yet).
fn ending_cause(cause: Option<CloseCause>) -> CancelCause {
    if cause.is_some_and(|cause| cause.continues_elsewhere()) {
        CancelCause::Moved
    } else {
        CancelCause::SessionEnded
    }
}

/// Why the loop stops when the live driver's process went by itself: a clean
/// end when the connection was closing already, else an error.
fn exit_halt(shell: &ConnectionShell, failure: Failure) -> Halt {
    if shell.close_cause().is_some() {
        Halt::Stopped
    } else {
        Halt::Failed(HostError::Exited(Box::new(failure)))
    }
}

/// `work`, answering control commands meanwhile (no turn runs; one may wait
/// to be carried on by the next session, and a stop settles it, or have been
/// stopped already); a disconnect stops it, and so does the process of `live`
/// going by itself (`None`: no driver yet, or one being closed).
async fn during<T>(
    shell: &ConnectionShell,
    state: &Arc<RwLock<SessionState>>,
    live: Option<&Live>,
    work: impl Future<Output = T>,
) -> Result<T, Halt> {
    tokio::pin!(work);
    let mut stop_work = false;
    loop {
        tokio::select! {
            biased;
            command = shell.next_command(Take::StopFirst) => match command {
                None => return Err(Halt::Stopped),
                Some(ConnectionCommand::Disconnect) => {
                    shell.mark_closing(CloseCause::Disconnect);
                    return Err(Halt::Stopped);
                }
                Some(command) => {
                    stop_work |= matches!(command, ConnectionCommand::StopWork);
                    startup_control(shell, state, command).await;
                }
            },
            // Before `work`, which fails with a bare `Closed` when the process
            // goes under it: the end is told in the driver's words.
            failure = exited(live) => return Err(exit_halt(shell, failure)),
            out = &mut work => {
                // Its other half, the delegated children, is the loop's.
                if stop_work {
                    shell.put_back(ConnectionCommand::StopWork);
                }
                return Ok(out);
            }
        }
    }
}

async fn startup_control(
    shell: &ConnectionShell,
    state: &Arc<RwLock<SessionState>>,
    command: ConnectionCommand,
) {
    match command {
        ConnectionCommand::RespondPermission {
            request_id,
            option_id,
            origin,
            reply,
        } => {
            let _ = reply.send(answer_option(shell, request_id, option_id, origin).await);
        }
        ConnectionCommand::RespondPermissionDecision {
            request_id,
            decision,
            reason,
            origin,
            reply,
        } => {
            let _ = reply.send(answer_decision(shell, request_id, decision, reason, origin).await);
        }
        ConnectionCommand::StopAsyncTask { reply, .. } => {
            let _ = reply.send(Ok(false));
        }
        ConnectionCommand::Cancel | ConnectionCommand::StopWork => {
            shell.turns.request_cancel(None);
        }
        ConnectionCommand::CancelTurn {
            expect_turns_completed,
        } => {
            // Only the prompt turn it was aimed at.
            let status = shell.turns.status();
            let aimed = status.open.filter(|open| {
                status.completed == expect_turns_completed && open.origin == TurnOrigin::Prompt
            });
            let stopped =
                aimed.and_then(|open| shell.turns.request_cancel(Some(&open.turn)));
            if stopped.is_some() {
                // Not awaited here: `work` may wait for the same lock, and
                // only goes on once this returns.
                let state = Arc::clone(state);
                tokio::spawn(async move {
                    state.write().await.cancel_applied_for_turn = Some(expect_turns_completed);
                });
            }
        }
        // Dispatch commands aren't taken meanwhile.
        _ => {}
    }
}

/// Whether `turn` was stopped as it rested, held for an answer or a reset: the
/// agent had ended its part in it.
fn rested(shell: &ConnectionShell, turn: &TurnRef) -> bool {
    let last = shell.turns.status().last_terminal;
    last.is_some_and(|last| last.rested && last.turn == *turn)
}

/// Cancel the driver's turn (with `all`, [`AgentDriver::cancel_all`]), and say
/// when `turn` had [`CANCEL_GRACE`] to end (a cancel call that hangs included),
/// or at once when the call fails.
fn cancel_turn(
    driver: Arc<dyn AgentDriver>,
    fence: Fence,
    turn: TurnRef,
    all: bool,
) -> LocalBoxFuture<'static, Option<StopDue>> {
    async move {
        let _ = tokio::time::timeout(CANCEL_GRACE, async {
            let cancelled = if all {
                driver.cancel_all(fence).await
            } else {
                driver.cancel(fence).await
            };
            if cancelled.is_ok() {
                // Its end settles the turn meanwhile, or the grace runs out.
                std::future::pending::<()>().await;
            }
        })
        .await;
        Some(StopDue { turn, again: false })
    }
    .boxed_local()
}

fn set_option<'a>(
    driver: Arc<dyn AgentDriver>,
    fence: Fence,
    id: String,
    value: OptionValue,
    reply: Option<SetterReply>,
) -> LocalBoxFuture<'a, Done> {
    async move {
        let result = driver.set_option(fence, &id, value).await;
        let done = match &result {
            Ok(_) => Done::Idle,
            Err(error) => Done::after(error, "set_option"),
        };
        if let Some(reply) = reply {
            let _ = reply.send(result.map(setter_outcome).map_err(|error| error.to_string()));
        }
        done
    }
    .boxed_local()
}

/// Answer a mode or option change's waiting caller, if one waits.
fn reply_setter(command: ConnectionCommand, outcome: Result<SetterOutcome, String>) {
    if let ConnectionCommand::SetMode {
        reply: Some(reply), ..
    }
    | ConnectionCommand::SetConfigOption {
        reply: Some(reply), ..
    } = command
    {
        let _ = reply.send(outcome);
    }
}

fn setter_outcome(outcome: DriverSetterOutcome) -> SetterOutcome {
    match outcome {
        DriverSetterOutcome::Confirmed { current } => SetterOutcome::Confirmed {
            current: match current {
                OptionValue::Bool(value) => value.to_string(),
                OptionValue::String(value) => value,
            },
        },
        DriverSetterOutcome::Accepted => SetterOutcome::Accepted,
        DriverSetterOutcome::NotExecuted => SetterOutcome::NotExecuted,
        DriverSetterOutcome::Refused { message } => SetterOutcome::Refused { message },
    }
}

/// The receipts of prompts written to the driver, by dispatch id: present
/// while unconfirmed.
type Receipts = Arc<Mutex<HashMap<String, PromptReceipt>>>;

/// Settle the receipt of `op_id` with `via` (`None`: the agent never got the
/// prompt, nothing to tell). Taken out of the map in the same step that
/// learns of the evidence, by whoever learns of it first (the prompt's own
/// answer, a delivery update); its sink is then told on a task of its own,
/// which no reconnect, teardown or dropped future cancels: once, to the
/// end. The host loop runs inside the connection's runtime, so the task
/// goes there.
fn settle_receipt(
    receipts: &Mutex<HashMap<String, PromptReceipt>>,
    op_id: &str,
    via: Option<ReceiptVia>,
) {
    let taken = lock(receipts).remove(op_id);
    if let (Some(receipt), Some(via)) = (taken, via) {
        tokio::spawn(async move { receipt.received(via).await });
    }
}

/// Whether `outcome` settles a prompt's receipt (`None`: not yet), and how
/// (`Some(None)`: the agent never got it, nothing to report).
fn receipt_settles(outcome: &DispatchOutcome) -> Option<Option<ReceiptVia>> {
    match outcome {
        DispatchOutcome::Accepted | DispatchOutcome::Handled => {
            Some(Some(ReceiptVia::PromptResponse))
        }
        DispatchOutcome::Rejected { failure } if failure.class != FailureClass::Transport => {
            Some(Some(ReceiptVia::PromptRejected))
        }
        DispatchOutcome::Rejected { .. } => Some(None),
        _ => None,
    }
}

/// The prompt of `turn` is written (or will never be): no longer unsent. A
/// later prompt's mark stays.
fn clear_unsent(unsent: &Mutex<Option<(TurnRef, String)>>, turn: &TurnRef) {
    let mut unsent = lock(unsent);
    if unsent.as_ref().is_some_and(|(at, _)| at == turn) {
        *unsent = None;
    }
}

/// A prompt stopped before it was written: its turn settles `cancelled`
/// (once: `false` when the stop settled it already), and its dispatch is
/// recorded as never sent right after, on the turn just settled (a repeat
/// changes nothing: the record is final).
fn settle_unsent(shell: &ConnectionShell, op_id: &str, turn: &TurnRef) {
    shell.turns.settle_cancelled(turn);
    let failure = Failure::new(
        FailureClass::Request,
        "The message was not sent: the turn was stopped first",
    );
    shell
        .turns
        .record_dispatch(op_id, turn, DispatchOutcome::Rejected { failure });
}

/// Whether the open turn is being stopped.
fn stopping(shell: &ConnectionShell) -> bool {
    let open = shell.turns.status().open;
    open.is_some_and(|open| open.cancel_requested)
}

/// A steer no turn took, sent as the next prompt, under the id of its note,
/// which the frontend matches the note's `user_message` by. Queued at once:
/// its sender was told that it goes out, whatever becomes of the session
/// meanwhile. It waits there until the manager has `recorded` the note, held
/// out as the dispatch, so nothing else is taken before it.
fn resend_as_prompt<'a>(
    shell: &'a ConnectionShell,
    blocks: Vec<PromptInputBlock>,
    note_id: String,
    recorded: tokio::sync::oneshot::Receiver<String>,
) -> LocalBoxFuture<'a, Done> {
    shell.put_back(prompt_command(blocks, Some(note_id)));
    async move {
        let _ = recorded.await;
        Done::Idle
    }
    .boxed_local()
}

/// A prompt the host loop sends itself, under `op_id` when it has one.
fn prompt_command(blocks: Vec<PromptInputBlock>, op_id: Option<String>) -> ConnectionCommand {
    let receipt = op_id.map(|op_id| PromptReceipt {
        op_id,
        sink: Arc::new(OwnPrompt),
    });
    ConnectionCommand::Prompt {
        blocks,
        user_message: None,
        internal_suffix: Vec::new(),
        reply_token: None,
        receipt,
        extension_frames: Vec::new(),
        origin: None,
    }
}

/// The receipt of a prompt the host loop sends itself: it carries the
/// prompt's dispatch id on the command (wherever the command ends up: a move
/// takes queued commands to the next instance), and nobody waits for proof.
struct OwnPrompt;

#[async_trait::async_trait]
impl PromptReceiptSink for OwnPrompt {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn received(&self, _op_id: &str, _via: ReceiptVia) {}
}

fn new_op_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---------------------------------------------------------------------------
// The old permission commands, on the broker
// ---------------------------------------------------------------------------

/// `RespondPermission`: the option `option_id`.
async fn answer_option(
    shell: &ConnectionShell,
    request_id: String,
    option_id: String,
    origin: PermissionAnswerOrigin,
) -> PermissionSettlement {
    let answer = RequestAnswer::Option {
        option_id,
        feedback: None,
    };
    let result = shell
        .respond(&RequestId::new(request_id), answer, answer_origin(origin))
        .await;
    settlement(result)
}

/// `RespondPermissionDecision`: the one option of the request `decision`
/// picks (a rejection with no reject option declines it).
async fn answer_decision(
    shell: &ConnectionShell,
    request_id: String,
    decision: PermissionDecision,
    reason: Option<String>,
    origin: PermissionAnswerOrigin,
) -> DecisionSettlement {
    let request_id = RequestId::new(request_id);
    let request = shell
        .requests
        .open_requests()
        .into_iter()
        .find(|request| request.request_id == request_id);
    let Some(request) = request else {
        return (PermissionSettlement::NotFound, None);
    };
    let (answer, picked) = match decision_answer(&request, decision, reason) {
        Ok(picked) => picked,
        Err(reason) => return (PermissionSettlement::InvalidState { reason }, None),
    };
    let result = shell
        .respond(&request_id, answer, answer_origin(origin))
        .await;
    (settlement(result), picked)
}

/// The answer `decision` gives `request`, and the option it picked.
fn decision_answer(
    request: &Request,
    decision: PermissionDecision,
    reason: Option<String>,
) -> Result<(RequestAnswer, Option<String>), String> {
    let (action, scope) = match decision {
        PermissionDecision::AllowOnce => (IntentAction::Allow, IntentScope::Once),
        PermissionDecision::AllowAlways => (IntentAction::Allow, IntentScope::Always),
        PermissionDecision::RejectOnce => (IntentAction::Reject, IntentScope::Once),
        PermissionDecision::RejectAlways => (IntentAction::Reject, IntentScope::Always),
        PermissionDecision::Ask => return Err("no decision: the user decides".to_string()),
    };
    let wanted = OptionIntent { action, scope };
    let options: &[ApprovalOption] = match &request.payload {
        RequestPayload::Approval { options, .. } => options,
        _ => &[],
    };
    let mut matching = options.iter().filter(|option| option.intent == Some(wanted));
    match (matching.next(), matching.next()) {
        (Some(option), None) => {
            let feedback = if action == IntentAction::Reject {
                reason
            } else {
                None
            };
            let option_id = option.option_id.clone();
            Ok((
                RequestAnswer::Option {
                    option_id: option_id.clone(),
                    feedback,
                },
                Some(option_id),
            ))
        }
        // Every card can be declined.
        (None, _) if action == IntentAction::Reject => {
            Ok((RequestAnswer::Decline { feedback: reason }, None))
        }
        _ => Err(format!(
            "request {} offers no single option for {decision:?}",
            request.request_id
        )),
    }
}

fn settlement(result: Result<RespondOutcome, RespondError>) -> PermissionSettlement {
    match result {
        Ok(RespondOutcome::Applied) => PermissionSettlement::Settled,
        Ok(_) | Err(RespondError::NotHosted) => PermissionSettlement::NotFound,
        Err(RespondError::Refused(refused)) => PermissionSettlement::InvalidState {
            reason: refused.to_string(),
        },
    }
}

fn answer_origin(origin: PermissionAnswerOrigin) -> AnswerOrigin {
    match origin {
        PermissionAnswerOrigin::User => AnswerOrigin::User,
        PermissionAnswerOrigin::ChatChannel => AnswerOrigin::ChatChannel,
        PermissionAnswerOrigin::CliPolicy { run_id } => AnswerOrigin::CliPolicy { run_id },
        PermissionAnswerOrigin::Assistant { bot_id } => AnswerOrigin::Assistant { bot_id },
        PermissionAnswerOrigin::AssistantPage => AnswerOrigin::AssistantPage,
        PermissionAnswerOrigin::Extension { instance } => AnswerOrigin::Extension {
            instance: instance.to_string(),
        },
    }
}

#[cfg(test)]
mod tests;
