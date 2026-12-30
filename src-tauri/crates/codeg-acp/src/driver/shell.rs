//! ConnectionShell (task A2): the half of a connection that doesn't depend on
//! the driver (DESIGN §2: "lifecycle stays in ConnectionShell"; §2.3, §5B,
//! §16.8). One per connection. It holds:
//!
//! - **The generation.** A [`Fence`] minted when the shell is made and bumped
//!   with every session opened after the first; the handles drop whatever a
//!   stale generation sends.
//! - **Why the connection closed** ([`CloseCause`]), recorded before the
//!   teardown runs. A session closed by a move is not a turn end
//!   (§2.3), and lifecycle reads the cause to tell.
//! - **The command lanes.** Everything sent on `AgentConnection::cmd_tx`
//!   queues here and comes out in arrival order, except that control commands
//!   (cancel, permission answers, stop_task, close) never wait behind a
//!   dispatch the loop has outstanding or a turn start that waits (§16.8):
//!   the loop asks for [`Take::Control`] while it is busy, and dispatch
//!   commands stay queued in order behind the one that is out.
//! - **Parking** (§5B). The move engine stops the loop taking
//!   queued dispatch commands, take them out for the new instance, and resume.
//! - **The external-writer check** (§16.8): what the connection last saw of
//!   the agent's native session file, and whether someone wrote it since.
//! - **What every connection starts and ends with**: the seeded session state,
//!   the usage binding, the connection's thread, the guard that drops it from
//!   the manager's map, and the teardown.
//! - **The published stream** (phase 2). The connection's one [`EventSink`]:
//!   what its driver, its [`TurnController`] and its [`RequestBroker`]
//!   publish is fenced, sequenced, applied to the connection's
//!   [`Transcript`] and sent to clients on [`AGENT_EVENT_CHANNEL`], one
//!   `seq` counter for both (`_API.md` "Live transcript"). Status and
//!   lifecycle stay on `acp://event`.
//! - **The history** (`history`): what a hosted connection's transcript
//!   starts with, read from the saved conversation.
//! - **The feed** (`feed`): the published stream told to the rest of Codeg,
//!   which reads `SessionState` and `AcpEvent`s.
//! - **Answers** ([`ConnectionShell::respond`]): every card, through the
//!   broker's compare-and-swap, the winner handed to the driver.
//!
//! What talks to the agent (the handshake, the session requests, the update
//! loop) stays with the driver: `acp::connection` for ACP; a native driver is
//! hosted by [`ConnectionShell::host`] (`host`). Both let another session take
//! the place of the running one ([`ConnectionShell::release_session`],
//! [`ConnectionShell::open_session`]; `acp` for an ACP agent's process).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::task::{Context, Poll, Waker};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use codeg_history::history_events::native_call_id;
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, BackgroundTaskKind, CancelCause, DispatchOutcome, EventEnvelope,
    Failure, FailureClass, Item, ItemBody, ItemId, ItemStatus, MoveMethod, OlderCursor, Request,
    RequestAnswer, RequestId, RequestPayload, RespondOutcome, ResponseRoute, SessionPatch,
    TranscriptPage, TranscriptSnapshot, TurnId, TurnOrigin, UserBlock,
};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, oneshot, watch, RwLock};

use self::acp::Acp;
use self::feed::Feed;
use super::broker::{
    AnswerError, AnswerRoute, Claim, Delivery, OpenError, RequestBroker, ShellCard,
};
use super::turn::{SessionEnd, TerminalRecord, TurnController, TurnObserver, TurnStatus};
use super::{AgentDriver, BrokerHandle, Dispatch, DriverError, EventSink, Fence, TurnRef};
use crate::acp::connection::{AgentConnection, ConnectionCommand, DelegationInjection, SpawnSeed};
use crate::acp::emit::{emit_with_state, emit_with_state_built};
use crate::acp::error::AcpError;
use crate::acp::items::{delegation_body, delegation_status};
use crate::acp::rewind::{MessagePlace, Unanswered};
use crate::acp::session_state::{SessionState, StaleCursor, Transcript};
use crate::acp::types::{AcpEvent, ConnectionStatus};
use crate::models::agent::AgentType;
use crate::moves::{is_command, without_handoff};
use crate::parsers::strip_message_frames;
use crate::web::event_bridge::{emit_event, EventEmitter};

mod acp;
mod feed;
mod history;
mod host;
#[cfg(any(test, feature = "test-utils"))]
pub mod on_fake;
#[cfg(test)]
pub(crate) mod testing;

pub(crate) use self::acp::{AcpOrder, HeldEnd};
pub(crate) use self::feed::{
    contract_origin, contract_permission_origin, question_answer, question_origin, question_specs,
    request_answer,
};
pub use self::history::{
    HistoryArrival, HistoryAt, HistorySource, LiveSession, ReloadHistoryError,
};
pub use self::host::{
    HostError, HostLaunch, OpenSessionError, Reconnect, ReconnectError, ReleasedSession,
    SessionSwap, SessionTarget, SwappedSession, TrustPolicy, ORIGINAL_SEGMENT,
};
pub(crate) use self::host::selection_of;

/// The channel a connection's contract events go out on, as
/// [`EventEnvelope`]s (`_API.md` "Live transcript").
pub const AGENT_EVENT_CHANNEL: &str = "agent://event";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// Close cause
// ---------------------------------------------------------------------------

/// Why a connection closed, recorded before its teardown runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseCause {
    /// Codeg let it go: a user or manager disconnect (closing the tab, a
    /// draft switching agents, the idle sweep, shutdown), during the
    /// handshake too.
    Disconnect,
    /// It ended on its own: the agent process exited or crashed, or the
    /// connection failed (the handshake, a prompt rejection it can't outlive).
    Exited,
    /// The move engine closed it to continue the conversation under another
    /// instance (§5B).
    Move,
}

impl CloseCause {
    /// Closed so the conversation goes on elsewhere: no status write, no
    /// push, no unread mark, no phone tap for it (§2.3).
    pub fn continues_elsewhere(self) -> bool {
        matches!(self, Self::Move)
    }
}

// ---------------------------------------------------------------------------
// Command lanes
// ---------------------------------------------------------------------------

/// Which lane a command travels (§16.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// Handled while a dispatch is outstanding or a turn start waits:
    /// cancel, permission answers, stop_task, close.
    Control,
    /// Sent to the agent and waited on, one at a time in arrival order: a
    /// prompt, a steer, a fork, a rewind, the setters.
    Dispatch,
}

/// A command the lanes carry.
pub trait LaneCommand {
    fn lane(&self) -> Lane;

    /// Starts a turn (a prompt). A turn stop queued after it is aimed at that
    /// turn, so it never overtakes it.
    fn starts_turn(&self) -> bool {
        false
    }

    /// Stops the running turn.
    fn stops_turn(&self) -> bool {
        false
    }

    /// Stops the turn open in `status`, not one a queued prompt starts: only
    /// such a stop may pass the prompts before it ([`Take::StopFirst`]).
    fn stops_open_turn(&self, _status: &TurnStatus) -> bool {
        false
    }
}

impl LaneCommand for ConnectionCommand {
    fn lane(&self) -> Lane {
        match self {
            Self::Cancel
            | Self::StopWork
            | Self::CancelTurn { .. }
            | Self::RespondPermission { .. }
            | Self::RespondPermissionDecision { .. }
            | Self::StopAsyncTask { .. }
            | Self::Disconnect => Lane::Control,
            Self::Prompt { .. }
            | Self::Steer { .. }
            | Self::Fork { .. }
            | Self::SetMode { .. }
            | Self::SetConfigOption { .. }
            | Self::GoalControl { .. }
            | Self::Rewind { .. } => Lane::Dispatch,
        }
    }

    fn starts_turn(&self) -> bool {
        matches!(self, Self::Prompt { .. })
    }

    fn stops_turn(&self) -> bool {
        matches!(self, Self::Cancel | Self::StopWork | Self::CancelTurn { .. })
    }

    fn stops_open_turn(&self, status: &TurnStatus) -> bool {
        let Some(open) = &status.open else {
            return false;
        };
        match self {
            Self::Cancel | Self::StopWork => true,
            Self::CancelTurn {
                expect_turns_completed,
            } => status.completed == *expect_turns_completed && open.origin == TurnOrigin::Prompt,
            _ => false,
        }
    }
}

/// What the loop takes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    /// The next command in arrival order (control commands only while
    /// parked).
    Next,
    /// Control commands only: the loop has a dispatch outstanding, or a turn
    /// start waits. Dispatch commands stay queued in order.
    Control,
    /// [`Self::Control`] while no queued prompt can start: one waits for the
    /// open turn to end, or the connection has no session (released, or one
    /// opening or closing), where a turn may be open all the same, waiting to
    /// be carried on. A stop of the open turn doesn't wait behind them.
    StopFirst,
}

impl Take {
    /// [`Self::Control`] while the loop is busy, [`Self::Next`] otherwise.
    pub fn when_busy(busy: bool) -> Self {
        if busy {
            Self::Control
        } else {
            Self::Next
        }
    }
}

/// The one queue behind `cmd_tx`: what has been received and not yet taken,
/// in arrival order.
struct Lanes<C> {
    rx: mpsc::Receiver<C>,
    queued: VecDeque<C>,
    /// Every sender is gone; nothing more arrives.
    closed: bool,
    parked: bool,
    /// The loop waiting for a command, woken when parking ends.
    waker: Option<Waker>,
}

impl<C: LaneCommand> Lanes<C> {
    fn new(rx: mpsc::Receiver<C>) -> Self {
        Self {
            rx,
            queued: VecDeque::new(),
            closed: false,
            parked: false,
            waker: None,
        }
    }

    /// `turns`: the turns' status, for [`Take::StopFirst`].
    fn poll_take(
        &mut self,
        cx: &mut Context<'_>,
        take: Take,
        turns: Option<&TurnStatus>,
    ) -> Poll<Option<C>> {
        let control_only = take != Take::Next || self.parked;
        loop {
            if let Some(command) = self.take_queued(control_only, turns) {
                return Poll::Ready(Some(command));
            }
            if self.closed {
                // What is still queued comes out once the dispatch holding it
                // back settles (the next `Take::Next`), unless parking holds
                // it: then the loop has seen everything it will get.
                if self.queued.is_empty() || self.parked {
                    return Poll::Ready(None);
                }
                break;
            }
            // Received only until something takeable turns up. While the loop
            // takes control commands only, the dispatch commands ahead of one
            // are received too (to reach it) and wait here instead.
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(command)) => self.queued.push_back(command),
                Poll::Ready(None) => self.closed = true,
                Poll::Pending => break,
            }
        }
        self.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn take_queued(&mut self, control_only: bool, turns: Option<&TurnStatus>) -> Option<C> {
        if !control_only {
            return self.queued.pop_front();
        }
        let mut prompt_ahead = false;
        let position = self.queued.iter().position(|command| {
            let held = prompt_ahead
                && command.stops_turn()
                && !turns.is_some_and(|turns| command.stops_open_turn(turns));
            let takeable = command.lane() == Lane::Control && !held;
            prompt_ahead |= command.starts_turn();
            takeable
        })?;
        self.queued.remove(position)
    }

    /// Everything the channel holds right now, into the queue.
    fn receive_ready(&mut self) {
        while !self.closed {
            match self.rx.try_recv() {
                Ok(command) => self.queued.push_back(command),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.closed = true,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// External writers (§16.8)
// ---------------------------------------------------------------------------

/// What an external-writer check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeFileCheck {
    /// The file is as the connection last saw it.
    Unchanged,
    /// Someone wrote it since (or it can't be read).
    Changed,
    /// It is gone.
    Missing,
}

/// §16.8's fingerprint of a file, its path aside: length and mtime.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    /// `Ok(None)` when the file doesn't exist.
    fn read(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::metadata(path) {
            Ok(meta) => Ok(Some(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            })),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

struct NativeFile {
    path: PathBuf,
    /// `None`: absent (or unreadable) when last seen.
    seen: Option<FileStamp>,
}

// ---------------------------------------------------------------------------
// The published stream (phase 2)
// ---------------------------------------------------------------------------

/// The connection's [`EventSink`]: fenced, sequenced, reduced, sent.
///
/// An event of the current fence takes the next `seq` and is applied to the
/// transcript in one step under `state`, and queued for sending in that
/// order; the queue is sent with no lock held, by one caller at a time, so
/// clients get the events in `seq` order and the transcript's `seq` is the
/// one the last event sent (or about to be sent) carries.
struct Published {
    connection_id: String,
    /// Where events go: set by the first host or emitting driver
    /// ([`ConnectionShell::event_sink`]). Events before it are reduced only.
    emitter: OnceLock<EventEmitter>,
    state: Mutex<PublishedState>,
    outbox: Mutex<Outbox>,
    /// Who tells the rest of Codeg, from the first host on.
    feed: OnceLock<Feed>,
}

struct PublishedState {
    /// The generation whose events are taken; anything else is dropped.
    fence: Fence,
    transcript: Transcript,
}

#[derive(Default)]
struct Outbox {
    queue: VecDeque<EventEnvelope>,
    /// Someone is sending the queue.
    sending: bool,
}

impl Published {
    fn new(connection_id: String, fence: Fence) -> Self {
        Self {
            connection_id,
            emitter: OnceLock::new(),
            state: Mutex::new(PublishedState {
                fence,
                transcript: Transcript::new(),
            }),
            outbox: Mutex::new(Outbox::default()),
            feed: OnceLock::new(),
        }
    }

    /// Everything published so far is told to the rest of Codeg.
    async fn fed(&self) {
        if let Some(feed) = self.feed.get() {
            feed.settled().await;
        }
    }

    /// The agent went by itself; see [`Feed::exited`].
    fn exited(&self) {
        if let Some(feed) = self.feed.get() {
            feed.exited();
        }
    }

    /// Send to `emitter` from now on. The first one stays.
    fn attach(&self, emitter: &EventEmitter) {
        let _ = self.emitter.set(emitter.clone());
    }

    /// Take `fence`'s events from now on (step 3 of a new generation).
    fn set_fence(&self, fence: Fence) {
        lock(&self.state).fence = fence;
    }

    fn read<R>(&self, read: impl FnOnce(&Transcript) -> R) -> R {
        read(&lock(&self.state).transcript)
    }

    /// Put `history`, read after the event `since`, in place of the
    /// transcript's items and turns ([`Transcript::seed`]), for `fence`,
    /// when `admit` agrees to the transcript as it is. Nothing is
    /// sent: the `seq` it takes is the gap that makes attached clients
    /// load the snapshot, once an event follows. `false`: nothing changed.
    fn seed(
        &self,
        fence: Fence,
        history: Transcript,
        since: u64,
        admit: impl FnOnce(&Transcript) -> bool,
    ) -> bool {
        let mut state = lock(&self.state);
        if state.fence != fence || !admit(&state.transcript) {
            return false;
        }
        state.transcript.seed(history, since);
        true
    }

    /// `event` comes next: applied, and queued for sending in that order.
    fn push(&self, state: &mut PublishedState, event: AgentEvent) {
        let seq = state.transcript.seq() + 1;
        state.transcript.apply_event(seq, &event, Utc::now());
        // In `seq` order too.
        if let Some(feed) = self.feed.get() {
            feed.event(&event);
        }
        let envelope = EventEnvelope {
            seq,
            connection_id: self.connection_id.clone(),
            event,
        };
        // Queued before the state is let go: the queue is in `seq` order.
        lock(&self.outbox).queue.push_back(envelope);
    }

    /// Publish what `build` makes of the transcript as it is: Codeg's own
    /// word, which no generation of the agent has a part in.
    fn emit_own(&self, build: impl FnOnce(&Transcript) -> Vec<AgentEvent>) {
        {
            let mut state = lock(&self.state);
            for event in build(&state.transcript) {
                self.push(&mut state, event);
            }
        }
        self.flush();
    }

    /// Send what is queued, unless someone else is.
    fn flush(&self) {
        let mut next = {
            let mut outbox = lock(&self.outbox);
            if outbox.sending {
                return;
            }
            let next = outbox.queue.pop_front();
            outbox.sending = next.is_some();
            next
        };
        while let Some(envelope) = next {
            if let Some(emitter) = self.emitter.get() {
                emit_event(emitter, AGENT_EVENT_CHANNEL, &envelope);
            }
            let mut outbox = lock(&self.outbox);
            next = outbox.queue.pop_front();
            outbox.sending = next.is_some();
        }
    }
}

impl EventSink for Published {
    fn emit(&self, fence: Fence, mut event: AgentEvent) -> bool {
        // An agent repeats a prompt as it was sent, with what Codeg wrote
        // after the user's words; history shows it without, and one that is
        // nothing else not at all.
        let hidden = match &mut event {
            AgentEvent::ItemUpsert { item } => strip_message_frames(&mut item.body),
            _ => false,
        };
        {
            let mut state = lock(&self.state);
            if state.fence != fence {
                return false;
            }
            if !hidden {
                self.push(&mut state, event);
            }
        }
        self.flush();
        true
    }

    fn goal_runs(&self, fence: Fence, runs: bool) {
        let state = lock(&self.state);
        if state.fence != fence {
            return;
        }
        // Under the lock, as the events are: the feed hears both in order.
        if let Some(feed) = self.feed.get() {
            feed.goal(runs);
        }
    }

    fn waits_until(&self, fence: Fence, until: Option<DateTime<Utc>>) {
        let state = lock(&self.state);
        if state.fence != fence {
            return;
        }
        if let Some(feed) = self.feed.get() {
            feed.waits_until(until);
        }
    }
}

/// The publishing side of a connection no driver is hosted on: what
/// `acp::mirror` tells an ACP connection's session through. It holds the
/// shell's parts, not the shell, whose end is its connection's.
pub(crate) struct Publisher {
    published: Arc<Published>,
    pub(crate) turns: Arc<TurnController>,
    pub(crate) requests: Arc<RequestBroker>,
    pub(crate) fence: Fence,
}

impl Publisher {
    pub(crate) fn emit(&self, event: AgentEvent) {
        self.published.emit(self.fence, event);
    }

    /// [`ConnectionShell::read_transcript`].
    pub(crate) fn read<R>(&self, read: impl FnOnce(&Transcript) -> R) -> R {
        self.published.read(read)
    }

    /// [`Transcript::seed`], and a word to the clients, which load the
    /// transcript again.
    pub(crate) fn seed(&self, history: Transcript, since: u64) {
        if self.published.seed(self.fence, history, since, |_| true) {
            let patch = Box::new(SessionPatch::default());
            self.emit(AgentEvent::SessionPatch { patch });
        }
    }
}

/// What the loop hears from the TurnController.
enum Signal {
    /// The recorded outcome of the dispatch `op_id` changed: its prompt
    /// receipt may fire.
    Delivery {
        op_id: String,
        outcome: DispatchOutcome,
    },
    /// A turn settled: a prompt waiting for it can start.
    Settled(Box<TerminalRecord>),
}

/// The shell's [`TurnObserver`]: a settled turn ends its turn-scoped
/// requests, and the loop is told.
struct ShellObserver {
    requests: Arc<RequestBroker>,
    /// The running loop's signal channel.
    listener: Mutex<Option<mpsc::UnboundedSender<Signal>>>,
}

impl ShellObserver {
    fn listen(&self, signals: mpsc::UnboundedSender<Signal>) {
        *lock(&self.listener) = Some(signals);
    }

    fn stop_listening(&self) {
        lock(&self.listener).take();
    }

    fn tell(&self, signal: Signal) {
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener {
            let _ = listener.send(signal);
        }
    }
}

impl TurnObserver for ShellObserver {
    fn delivery(&self, op_id: &str, _turn: &TurnRef, outcome: &DispatchOutcome) {
        self.tell(Signal::Delivery {
            op_id: op_id.to_string(),
            outcome: outcome.clone(),
        });
    }

    fn turn_settled(&self, record: &TerminalRecord) {
        self.requests.end_turn(&record.turn.turn_id);
        self.tell(Signal::Settled(Box::new(record.clone())));
    }
}

/// A host loop is (or was) running the connection.
struct Hosting {
    /// Where [`ConnectionShell::reconnect`] and the halves of a swap reach
    /// the loop.
    orders: mpsc::UnboundedSender<SessionOrder>,
    /// Where [`ConnectionShell::dispatch_attempt`] does.
    attempts: mpsc::UnboundedSender<AttemptOrder>,
    /// Where [`ConnectionShell::reload_history`] does.
    reloads: mpsc::UnboundedSender<ReloadReply>,
    /// The current generation's driver, once created; `None` while the
    /// session is released, and after the teardown.
    driver: Option<(Fence, Arc<dyn AgentDriver>)>,
}

/// What the loop is asked to do with its session, and who waits for it.
/// A reply dropped unsent says the connection ended.
enum SessionOrder {
    Reconnect {
        request: Box<Reconnect>,
        reply: oneshot::Sender<Fence>,
    },
    Release {
        end: SessionEnd,
        withdraw: CancelCause,
        reply: oneshot::Sender<ReleasedSession>,
    },
    Open {
        swap: Box<SessionSwap>,
        reply: oneshot::Sender<Result<SwappedSession, OpenSessionError>>,
    },
}

/// An attempt the loop hands the driver.
struct AttemptOrder {
    dispatch: Dispatch,
    reply: AttemptReply,
}

/// Who waits for an attempt's outcome. Always answered: dropped before the
/// driver has the attempt it is `Rejected` (nothing was written), dropped
/// while the driver has it `Unknown`.
struct AttemptReply {
    reply: Option<oneshot::Sender<DispatchOutcome>>,
    /// The driver has it.
    writing: bool,
}

impl AttemptReply {
    fn send(mut self, outcome: DispatchOutcome) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(outcome);
        }
    }
}

impl Drop for AttemptReply {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(if self.writing {
                DispatchOutcome::Unknown
            } else {
                no_session()
            });
        }
    }
}

/// An attempt no session took: nothing was written.
fn no_session() -> DispatchOutcome {
    DispatchOutcome::Rejected {
        failure: Failure::new(
            FailureClass::Transport,
            "The message was not sent: the agent has no session open",
        ),
    }
}

/// Who waits for a history reload the host loop runs.
type ReloadReply = oneshot::Sender<Result<(), ReloadHistoryError>>;

/// Why an answer through [`ConnectionShell::respond`] didn't apply.
#[derive(Debug, thiserror::Error)]
pub enum RespondError {
    /// No native driver hosts the connection: an ACP one is answered through
    /// the manager's answer paths (`commands::transcript`).
    #[error("no native driver hosts this connection")]
    NotHosted,
    /// The request is open, but the answer doesn't fit it; the card stays.
    #[error(transparent)]
    Refused(AnswerError),
}

// ── Published request ids ───────────────────────────────────────────────

/// The id a native request `native` of generation `fence` is published (and
/// answered) under: `g<fence>:<native id>`. A protocol's ids start over with
/// its process (JSON-RPC), so a later generation may open another request
/// under the same native id; the published ids still differ, and an answer
/// names the generation it was given for.
pub fn request_id_for(fence: Fence, native: &RequestId) -> RequestId {
    RequestId::new(format!("g{}:{}", fence.0, native.as_str()))
}

/// The generation and native id of a published request id.
fn native_request(published: &RequestId) -> Option<(Fence, RequestId)> {
    let (generation, native) = published.as_str().strip_prefix('g')?.split_once(':')?;
    let generation = generation.parse().ok()?;
    Some((Fence(generation), RequestId::new(native)))
}

/// The broker as a driver sees it: the driver opens and withdraws requests
/// under its native ids, and the broker holds them under the published ones
/// ([`request_id_for`]).
struct DriverRequests(Arc<RequestBroker>);

impl BrokerHandle for DriverRequests {
    fn open(&self, fence: Fence, mut request: Request) -> bool {
        request.request_id = request_id_for(fence, &request.request_id);
        self.0.open(fence, request)
    }

    fn withdraw(&self, fence: Fence, request_id: &RequestId, cause: CancelCause) {
        self.0
            .withdraw(fence, &request_id_for(fence, request_id), cause);
    }
}

/// Settles a claimed answer's delivery exactly once: as reported, or, should
/// the delivery be dropped or panic before it reports, as not delivered.
struct SettleOnDrop {
    requests: Arc<RequestBroker>,
    claim: Option<Claim>,
}

impl SettleOnDrop {
    fn settle(&mut self, delivery: Delivery) {
        if let Some(claim) = self.claim.take() {
            self.requests.settle_delivery(claim, delivery);
        }
    }
}

impl Drop for SettleOnDrop {
    fn drop(&mut self) {
        self.settle(Delivery::Failed(CancelCause::Other));
    }
}

/// A connection's transcript could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TranscriptError {
    /// The connection's thread has ended.
    #[error("connection {0} has ended")]
    Ended(String),
    #[error(transparent)]
    StaleCursor(#[from] StaleCursor),
}

// ---------------------------------------------------------------------------
// The shell
// ---------------------------------------------------------------------------

/// The driver-independent half of one connection; see the module docs.
pub struct ConnectionShell<C = ConnectionCommand> {
    connection_id: String,
    generation: AtomicU64,
    close_cause: Mutex<Option<CloseCause>>,
    lanes: Mutex<Lanes<C>>,
    native_file: Mutex<Option<NativeFile>>,
    published: Arc<Published>,
    /// One per connection, across generations.
    turns: Arc<TurnController>,
    /// One per connection, across generations.
    requests: Arc<RequestBroker>,
    observer: Arc<ShellObserver>,
    hosting: Mutex<Option<Hosting>>,
    /// Where the session of an ACP agent stands, once its connection's thread
    /// takes orders.
    acp: Mutex<Option<Acp>>,
    /// See [`Self::last_dispatch`].
    dispatched: Mutex<Option<Dispatch>>,
    /// Whether the history awaited ([`Self::await_history`]) is in.
    history_is_in: Mutex<Option<watch::Receiver<bool>>>,
    /// See [`Self::lacks_history`].
    lacks_history: AtomicBool,
}

impl<C: LaneCommand> ConnectionShell<C> {
    /// A shell reading `commands` (the receiving end of `cmd_tx`), at the
    /// connection's first generation.
    pub fn new(connection_id: impl Into<String>, commands: mpsc::Receiver<C>) -> Self {
        let connection_id = connection_id.into();
        let fence = Fence(1);
        let published = Arc::new(Published::new(connection_id.clone(), fence));
        let events: Arc<dyn EventSink> = published.clone();
        let requests = Arc::new(RequestBroker::new(fence, Arc::clone(&events)));
        let turns = Arc::new(TurnController::new(events, fence));
        let observer = Arc::new(ShellObserver {
            requests: Arc::clone(&requests),
            listener: Mutex::new(None),
        });
        turns.set_observer(observer.clone());
        Self {
            connection_id,
            generation: AtomicU64::new(fence.0),
            close_cause: Mutex::new(None),
            lanes: Mutex::new(Lanes::new(commands)),
            native_file: Mutex::new(None),
            published,
            turns,
            requests,
            observer,
            hosting: Mutex::new(None),
            acp: Mutex::new(None),
            dispatched: Mutex::new(None),
            history_is_in: Mutex::new(None),
            lacks_history: AtomicBool::new(false),
        }
    }

    /// The next command the loop should handle; `None` once every sender is
    /// gone and nothing it may take is left. Cancel-safe: a command is taken
    /// only when this resolves.
    ///
    /// [`Take::Control`] hands out only control commands, in arrival order,
    /// and keeps dispatch commands queued. A turn stop doesn't overtake a
    /// queued prompt: it is aimed at that prompt's turn, unless it stops the
    /// open one while no prompt can start ([`Take::StopFirst`]).
    pub async fn next_command(&self, take: Take) -> Option<C> {
        std::future::poll_fn(|cx| {
            let turns = (take == Take::StopFirst).then(|| self.turns.status());
            lock(&self.lanes).poll_take(cx, take, turns.as_ref())
        })
        .await
    }

    /// Queue `command` ahead of everything else: the loop took it early and
    /// hands it to the next taker.
    pub fn put_back(&self, command: C) {
        lock(&self.lanes).queued.push_front(command);
    }

    /// Stop handing out dispatch commands (§5B): the loop keeps taking control
    /// commands, and a dispatch it already has out runs on.
    pub fn park(&self) {
        lock(&self.lanes).parked = true;
    }

    pub fn is_parked(&self) -> bool {
        lock(&self.lanes).parked
    }

    /// Take every queued dispatch command out, in arrival order, so it can go
    /// to the new instance; control commands stay. Call after [`Self::park`].
    /// The caller answers the replies of what it doesn't forward.
    pub fn take_parked(&self) -> Vec<C> {
        let mut lanes = lock(&self.lanes);
        lanes.receive_ready();
        let (taken, kept) = lanes
            .queued
            .drain(..)
            .partition::<VecDeque<C>, _>(|command| command.lane() == Lane::Dispatch);
        lanes.queued = kept;
        taken.into()
    }

    /// Hand out dispatch commands again (a move that rolled back).
    pub fn resume(&self) {
        let waker = {
            let mut lanes = lock(&self.lanes);
            lanes.parked = false;
            lanes.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<C> ConnectionShell<C> {
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    /// The current generation.
    pub fn current(&self) -> Fence {
        Fence(self.generation.load(Ordering::SeqCst))
    }

    /// Whether `fence` is the current generation; anything a stale one sends
    /// is dropped.
    pub fn is_current(&self, fence: Fence) -> bool {
        fence == self.current()
    }

    /// Start the next generation (a reconnect), making every earlier fence
    /// stale.
    pub fn begin_generation(&self) -> Fence {
        Fence(self.generation.fetch_add(1, Ordering::SeqCst) + 1)
    }

    /// Record why the connection is closing, before tearing it down. The
    /// first cause wins: the move engine records its own before it
    /// disconnects, and the teardown's own record leaves it alone.
    /// Returns the cause in effect.
    pub fn mark_closing(&self, cause: CloseCause) -> CloseCause {
        *lock(&self.close_cause).get_or_insert(cause)
    }

    /// Why the connection closed, once it is closing.
    pub fn close_cause(&self) -> Option<CloseCause> {
        *lock(&self.close_cause)
    }

    /// The teardown's record: a loop that ended cleanly was let go
    /// ([`CloseCause::Disconnect`]), a failed one ended on its own
    /// ([`CloseCause::Exited`]). An earlier cause stands.
    pub fn record_end(&self, failed: bool) -> CloseCause {
        self.mark_closing(if failed {
            CloseCause::Exited
        } else {
            CloseCause::Disconnect
        })
    }

    /// Note what the agent's native session file looks like now (§16.8):
    /// call after the connection read or wrote it. Names the file
    /// [`Self::check_native_file`] watches.
    pub fn note_native_file(&self, path: impl Into<PathBuf>) {
        let path = path.into();
        let seen = FileStamp::read(&path).ok().flatten();
        *lock(&self.native_file) = Some(NativeFile { path, seen });
    }

    /// Note the known file again after the connection's own writes (a turn
    /// ended). Nothing while no file is known.
    pub fn refresh_native_file(&self) {
        if let Some(file) = lock(&self.native_file).as_mut() {
            let seen = FileStamp::read(&file.path).ok().flatten();
            file.seen = seen;
        }
    }

    /// The watched file as it is now, for [`Self::saw_native_file`] once
    /// what is read from it after this is shown.
    fn stat_native_file(&self) -> Option<NativeFile> {
        let path = self.native_file()?;
        let seen = FileStamp::read(&path).ok().flatten();
        Some(NativeFile { path, seen })
    }

    /// The connection shows the file as it was at `seen`. Nothing when it
    /// watches another one by now.
    fn saw_native_file(&self, seen: NativeFile) {
        if let Some(file) = lock(&self.native_file).as_mut() {
            if file.path == seen.path {
                file.seen = seen.seen;
            }
        }
    }

    /// Whether the transcript goes without the conversation's history, which
    /// couldn't be read when it was to be shown: [`Self::reload_history`] may
    /// find it by now.
    pub(crate) fn lacks_history(&self) -> bool {
        self.lacks_history.load(Ordering::SeqCst)
    }

    /// The history to be shown `is_read`, or couldn't be.
    fn note_history(&self, is_read: bool) {
        self.lacks_history.store(!is_read, Ordering::SeqCst);
    }

    /// The native session file the connection watches.
    pub fn native_file(&self) -> Option<PathBuf> {
        lock(&self.native_file)
            .as_ref()
            .map(|file| file.path.clone())
    }

    /// Whether someone else wrote the native session file since the
    /// connection last saw it (another CLI, a terminal): checked before a send
    /// and before a move. `None` while the connection names no file. One stat;
    /// nothing is synced.
    pub fn check_native_file(&self) -> Option<NativeFileCheck> {
        let known = lock(&self.native_file);
        let file = known.as_ref()?;
        Some(match FileStamp::read(&file.path) {
            Ok(now) if now == file.seen => NativeFileCheck::Unchanged,
            Ok(None) => NativeFileCheck::Missing,
            Ok(Some(_)) | Err(_) => NativeFileCheck::Changed,
        })
    }

    // ── The published stream and the transcript ─────────────────────────

    /// The connection's event sink, sending to `emitter` (the first one
    /// named stays). The fence is the shell's current one.
    pub fn event_sink(&self, emitter: &EventEmitter) -> Arc<dyn EventSink> {
        self.published.attach(emitter);
        Arc::clone(&self.published) as Arc<dyn EventSink>
    }

    /// What an ACP connection publishes through, sending to `emitter`.
    pub(crate) fn publisher(&self, emitter: &EventEmitter) -> Publisher {
        self.published.attach(emitter);
        Publisher {
            published: Arc::clone(&self.published),
            turns: Arc::clone(&self.turns),
            requests: Arc::clone(&self.requests),
            fence: self.current(),
        }
    }

    /// The transcript starts with a history that is still to be read.
    pub(crate) fn await_history(&self) -> HistoryArrival {
        let (arrival, is_in) = HistoryArrival::new();
        *lock(&self.history_is_in) = Some(is_in);
        arrival
    }

    /// Wait until the history awaited, if any is, is in. `false`: the connection
    /// ended before it was.
    pub async fn has_history(&self) -> bool {
        let is_in = lock(&self.history_is_in).clone();
        match is_in {
            Some(mut is_in) => is_in.wait_for(|is_in| *is_in).await.is_ok(),
            None => true,
        }
    }

    /// The transcript as a client first loads it: the most recent turns.
    pub fn transcript_snapshot(&self) -> TranscriptSnapshot {
        self.published.read(|transcript| transcript.snapshot())
    }

    /// Up to `limit` turns before `cursor`.
    pub fn transcript_page(
        &self,
        cursor: &OlderCursor,
        limit: usize,
    ) -> Result<TranscriptPage, StaleCursor> {
        self.published
            .read(|transcript| transcript.older_page(cursor, limit))
    }

    /// The message navigator's outline of the turns before `cursor`.
    pub fn transcript_outline(&self, cursor: &OlderCursor) -> Result<TranscriptPage, StaleCursor> {
        self.published.read(|transcript| transcript.outline(cursor))
    }

    /// One item, whole (a call a snapshot trimmed).
    pub fn transcript_item(&self, item_id: &ItemId) -> Option<Item> {
        self.published
            .read(|transcript| transcript.item(item_id).cloned())
    }

    /// Read the published transcript as it is now. `read` runs under its lock:
    /// it must not call back into the shell.
    pub fn read_transcript<R>(&self, read: impl FnOnce(&Transcript) -> R) -> R {
        self.published.read(read)
    }

    /// What the TurnController knows: the open turn, the last terminal, how
    /// many turns completed. A natively hosted connection's turn state lives
    /// here, not in `SessionState`.
    pub fn turn_status(&self) -> TurnStatus {
        self.turns.status()
    }

    /// The connection's controller, which every generation shares: what a held
    /// turn goes on through.
    pub(crate) fn turns(&self) -> &Arc<TurnController> {
        &self.turns
    }

    /// The prompt last handed to a driver, word for word: what is sent again
    /// when the agent never took it.
    pub(crate) fn last_dispatch(&self) -> Option<Dispatch> {
        lock(&self.dispatched).clone()
    }

    fn note_dispatch(&self, dispatch: &Dispatch) {
        *lock(&self.dispatched) = Some(dispatch.clone());
    }

    // ── Edit-and-resend and fork on items ───────────────────────────────

    /// The `Rewind` cursor of a natively hosted connection for the edited
    /// message `item_id` (`_API.md` "Edit-and-resend and fork on items"):
    /// the item's own id, once the transcript is found to hold it as a user
    /// message whose text is `text`. An ACP agent takes a cursor of its own
    /// for the same message (`acp::rewind::resolve_rewind_cursor`).
    pub fn rewind_cursor(&self, item_id: &ItemId, text: &str) -> Result<String, AcpError> {
        let held = self
            .published
            .read(|transcript| transcript.item(item_id).and_then(user_message_text));
        let Some(held) = held else {
            return Err(AcpError::protocol(
                "The message to edit is not in the agent's history; reopen the conversation \
                 and try again",
            ));
        };
        if collapse_whitespace(&held) != collapse_whitespace(text) {
            return Err(AcpError::protocol(
                "The agent's history does not match the conversation on screen; reopen the \
                 conversation and try again",
            ));
        }
        Ok(item_id.as_str().to_string())
    }

    /// Where the message `item_id` stands among the user's messages, for
    /// finding it in the agent's own history, which has no item ids.
    pub(crate) fn message_place(&self, item_id: &ItemId) -> Option<MessagePlace> {
        self.published.read(|transcript| {
            transcript.item(item_id).and_then(user_message_text)?;
            let mut texts = transcript
                .items()
                .skip_while(|item| item.id != *item_id)
                .filter(|item| item.parent_id.is_none())
                .filter_map(user_message_text)
                .map(|text| collapse_whitespace(&text));
            let text = texts.next()?;
            let repeats = texts.filter(|later| *later == text).count();
            let unanswered = is_unanswered(transcript, item_id).then(|| {
                let earlier: Vec<String> = transcript
                    .items()
                    .take_while(|item| item.id != *item_id)
                    .filter(|item| item.parent_id.is_none())
                    .filter_map(user_message_text)
                    .map(|text| collapse_whitespace(&text))
                    .collect();
                Unanswered {
                    copies: earlier.iter().filter(|other| **other == text).count(),
                    previous: earlier.into_iter().next_back(),
                }
            });
            Some(MessagePlace {
                text,
                repeats,
                unanswered,
            })
        })
    }

    /// Whether the user message `item_id` is the transcript's last word:
    /// neither the agent nor the user said anything after it.
    pub(crate) fn is_unanswered(&self, item_id: &ItemId) -> bool {
        self.published
            .read(|transcript| is_unanswered(transcript, item_id))
    }

    /// The user's next message after the turn `turn_id`: `Some(None)` when it
    /// is the last one, `None` when the transcript has no such turn.
    pub(crate) fn message_after(&self, turn_id: &TurnId) -> Option<Option<ItemId>> {
        self.published.read(|transcript| {
            let items: Vec<&Item> = transcript.items().collect();
            let last = items
                .iter()
                .rposition(|item| item.turn_id.as_ref() == Some(turn_id))?;
            let next = items[last + 1..]
                .iter()
                .find(|item| item.parent_id.is_none() && user_message_text(item).is_some());
            Some(next.map(|item| item.id.clone()))
        })
    }

    /// Whether the transcript holds `item_id` as a user message: what a
    /// native rewind may go back to.
    pub fn is_user_message(&self, item_id: &ItemId) -> bool {
        self.published.read(|transcript| {
            transcript
                .item(item_id)
                .and_then(user_message_text)
                .is_some()
        })
    }

    /// The first item of the turn `turn_id`: where a native fork "from" that
    /// turn goes. `None` when the transcript has no item of it.
    pub fn first_item_of(&self, turn_id: &TurnId) -> Option<ItemId> {
        self.published.read(|transcript| {
            transcript
                .items()
                .find(|item| item.turn_id.as_ref() == Some(turn_id))
                .map(|item| item.id.clone())
        })
    }

    /// The last item of the turn `turn_id`.
    pub(crate) fn last_item_of(&self, turn_id: &TurnId) -> Option<ItemId> {
        self.published.read(|transcript| {
            transcript
                .items()
                .filter(|item| item.turn_id.as_ref() == Some(turn_id))
                .last()
                .map(|item| item.id.clone())
        })
    }

    /// Whether the agent, taken back to `item_id`, would know nothing of what came
    /// before the session it is in: the message that told it that would go. Never
    /// in the session the conversation began in. `keeps_turn`: the turn of `item_id`
    /// stays, as in a fork; else all of it may go, wherever in it the item is.
    ///
    /// In the agent's own history that message carries the handoff. Live it says
    /// what the user wrote, and is the session's first that is no command. One that
    /// was gone back to can have others before it, typed in a terminal: there it is
    /// the first that Codeg sent.
    pub(crate) fn would_forget(&self, item_id: &ItemId, keeps_turn: bool) -> bool {
        self.published.read(|transcript| {
            let items: Vec<&Item> = transcript.items().collect();
            let opened = items
                .iter()
                .enumerate()
                .rev()
                .find_map(|(at, item)| match &item.body {
                    ItemBody::SegmentBoundary { method, .. } if method.opens_segment() => {
                        Some((at, *method))
                    }
                    _ => None,
                });
            let Some((start, method)) = opened else {
                return false;
            };
            let Some(place) = items.iter().position(|item| item.id == *item_id) else {
                return false;
            };
            let typed_first = method == MoveMethod::ResumeWithHandoff;
            let mut first = None;
            let mut carries = None;
            for (at, item) in items.iter().enumerate().skip(start) {
                let text = user_message_text(item).filter(|_| item.parent_id.is_none());
                let Some(text) = text else {
                    continue;
                };
                if without_handoff(&text) != text {
                    carries = Some(at);
                }
                let sent = matches!(item.body, ItemBody::UserMessage { op_id: Some(_), .. });
                if (sent || !typed_first) && !is_command(text.trim_start()) {
                    first = first.or(Some(at));
                }
            }
            // It may still be to come.
            carries.or(first).is_none_or(|told| {
                let turn = items[told].turn_id.as_ref();
                let in_its_turn = turn.is_some() && turn == items[place].turn_id.as_ref();
                place < told || (!keeps_turn && (place == told || in_its_turn))
            })
        })
    }

    // ── Codeg's own sub-agents ──────────────────────────────────────────

    /// A child conversation the agent delegated to started or ended (`event`,
    /// its broker's word): shown under the call that asked for it, as on an
    /// ACP connection (`acp::items`) and in history. The driver knows nothing
    /// of it. Nothing on a connection no driver hosts.
    pub(crate) fn tell_delegation(&self, event: &AcpEvent) {
        if self.is_hosting() {
            self.published
                .emit_own(|transcript| delegation_events(transcript, event));
        }
    }

    // ── Answers and generations ─────────────────────────────────────────

    /// Whether a native driver is (or was) hosted by this shell
    /// ([`ConnectionShell::host`]).
    pub fn is_hosting(&self) -> bool {
        lock(&self.hosting).is_some()
    }

    /// The items that are not finished, in order: the open turn's, and what
    /// outlived the turn that started it (background work, its subagents). A
    /// delegated child is not among them: Codeg runs it, and it goes on
    /// whatever becomes of the session.
    fn unfinished_items(&self) -> Vec<ItemId> {
        self.published.read(|transcript| {
            transcript
                .items()
                .filter(|item| {
                    matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress)
                        && !matches!(item.body, ItemBody::Delegation { .. })
                })
                .map(|item| item.id.clone())
                .collect()
        })
    }

    /// The work that runs in the background: each task's id, and whether
    /// `stop_task` is offered for it. A turn the agent started itself is not
    /// listed.
    fn background_tasks(&self) -> Vec<(String, bool)> {
        self.published.read(|transcript| {
            transcript
                .items()
                .filter(|item| item.status == ItemStatus::InProgress)
                .filter_map(|item| match &item.body {
                    ItemBody::BackgroundTask {
                        task_id,
                        kind,
                        can_stop,
                        ..
                    } if *kind != BackgroundTaskKind::Turn => Some((task_id.clone(), *can_stop)),
                    _ => None,
                })
                .collect()
        })
    }

    /// Answer the open request `request_id` (a published id,
    /// [`request_id_for`]) as `origin`: the broker's compare-and-swap under
    /// the generation the id names, so an answer to an earlier generation's
    /// request never reaches a later one that reused its native id (`gone`).
    /// A winning answer to a driver's request goes to that driver under its
    /// native id, and the outcome is how that went; the delivery is the
    /// shell's own, run to its end and settled whatever becomes of the
    /// caller. A shell card's answer (workspace trust) goes to the host loop
    /// waiting on it. [`RespondError::NotHosted`] for a connection no native
    /// driver hosts.
    pub async fn respond(
        &self,
        request_id: &RequestId,
        answer: RequestAnswer,
        origin: AnswerOrigin,
    ) -> Result<RespondOutcome, RespondError> {
        if !self.is_hosting() {
            return Err(RespondError::NotHosted);
        }
        // An id no generation of this connection published.
        let Some((asked_under, native)) = native_request(request_id) else {
            return Ok(RespondOutcome::Gone);
        };
        let answered = match self.requests.answer(asked_under, request_id, answer, origin) {
            Ok(answered) => answered,
            Err(refused) => {
                return match refused.outcome() {
                    Some(outcome) => Ok(outcome),
                    None => Err(RespondError::Refused(refused)),
                };
            }
        };
        let AnswerRoute::Driver { fence, claim } = answered.route else {
            return Ok(RespondOutcome::Applied);
        };
        let mut settle = SettleOnDrop {
            requests: Arc::clone(&self.requests),
            claim: Some(claim),
        };
        let Some(driver) = self.driver_for(fence) else {
            settle.settle(Delivery::Failed(CancelCause::SessionEnded));
            return Ok(RespondOutcome::Gone);
        };
        let answer = answered.answer;
        let delivery = tokio::spawn(async move {
            let result = driver.respond(fence, &native, answer).await;
            settle.settle(Delivery::of(&result));
            result.is_ok()
        });
        Ok(match delivery.await {
            Ok(true) => RespondOutcome::Applied,
            // Not delivered, or the delivery panicked (its guard settled it).
            Ok(false) | Err(_) => RespondOutcome::Gone,
        })
    }

    /// Ask the user `payload` for a tool of Codeg's own, which no driver
    /// stands behind (codeg-mcp's `ask_user_question`): a card of the hosted
    /// session, answered through [`Self::respond`] like the agent's own
    /// requests. It ends with the running turn, or once the [`ShellCard`] is
    /// dropped.
    pub(crate) fn ask(
        &self,
        native: &RequestId,
        payload: RequestPayload,
    ) -> Result<ShellCard, OpenError> {
        self.requests.open_card(Request {
            request_id: request_id_for(self.current(), native),
            turn_id: self.turns.current().map(|turn| turn.turn_id),
            item_id: None,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload,
        })
    }

    /// [`AgentDriver::went_on_since`] of the hosted session. Nothing is known of
    /// an ACP agent that goes on by itself.
    pub(crate) async fn went_on_since(&self, since: DateTime<Utc>) -> Result<bool, DriverError> {
        if !self.is_hosting() {
            return Ok(false);
        }
        let fence = self.current();
        match self.driver_for(fence) {
            Some(driver) => driver.went_on_since(fence, since).await,
            None => Err(DriverError::Closed),
        }
    }

    /// Tell the hosted agent the title its session goes by now (the user
    /// renamed the conversation); [`DriverError::Unsupported`] when it keeps
    /// none.
    pub async fn set_title(&self, title: &str) -> Result<(), DriverError> {
        let fence = self.current();
        match self.driver_for(fence) {
            Some(driver) => driver.set_title(fence, title).await,
            None => Err(DriverError::Closed),
        }
    }

    /// Replace the hosted session with a new generation in one go (a
    /// restart): [`Self::release_session`], then [`Self::open_session`], with
    /// nothing of the caller's between them. Returns the new fence once its
    /// session is open. A session that doesn't open ends the connection. Not
    /// for an ACP one ([`ReconnectError::NotHosted`]).
    pub async fn reconnect(&self, request: Reconnect) -> Result<Fence, ReconnectError> {
        if !self.is_hosting() {
            return Err(ReconnectError::NotHosted);
        }
        let (reply, done) = oneshot::channel();
        let request = Box::new(request);
        self.order(SessionOrder::Reconnect { request, reply })?;
        done.await.map_err(|_| ReconnectError::Ended)
    }

    /// The first half of a swap: the session
    /// ends as `end` says, its requests are withdrawn with `withdraw`, and
    /// this returns once the driver's `close` confirmed that its writer has
    /// stopped. What the open turn left unfinished closes `cancelled`: an
    /// attempt carried on elsewhere gets no `turn.completed` of its own.
    ///
    /// On an ACP connection the agent's process is what ends, and the fence of
    /// the next session is the same.
    ///
    /// The connection stays up without a session: prompts queue, a cancel
    /// settles the turn waiting to be carried on (whatever is queued before
    /// it; one aimed at a queued prompt's turn stays behind that prompt), a
    /// history reload is refused, a disconnect ends the connection. The
    /// generation stays the current one, so events published for the
    /// connection still go out. [`Self::open_session`] must follow; a
    /// connection nobody opens a session on ends by itself after ten minutes
    /// ([`HostError::Abandoned`]), its open turn settling the way it would
    /// have without the swap.
    ///
    /// Releasing again changes nothing but the open turn's end, and answers
    /// with the same [`ReleasedSession::previous`]. A driver that can't
    /// confirm its close ends the connection ([`ReconnectError::Ended`]).
    pub async fn release_session(
        &self,
        end: SessionEnd,
        withdraw: CancelCause,
    ) -> Result<ReleasedSession, ReconnectError> {
        let (reply, done) = oneshot::channel();
        self.order(SessionOrder::Release {
            end,
            withdraw,
            reply,
        })?;
        done.await.map_err(|_| ReconnectError::Ended)
    }

    /// The second half: open `swap` on the released connection, under a new
    /// fence, which the turn controller, the broker and the sink move to in
    /// that order. The transcript stays as it is: it is whole already.
    ///
    /// On an error the new driver is closed, its generation ended, and the
    /// connection stays released: open another swap, or
    /// [`ReleasedSession::previous`]. Whether the caller still waits or not,
    /// an open that began runs to its end.
    pub async fn open_session(
        &self,
        swap: SessionSwap,
    ) -> Result<SwappedSession, OpenSessionError> {
        let (reply, done) = oneshot::channel();
        let swap = Box::new(swap);
        self.order(SessionOrder::Open { swap, reply })?;
        done.await
            .unwrap_or_else(|_| Err(ReconnectError::Ended.into()))
    }

    fn order(&self, order: SessionOrder) -> Result<(), ReconnectError> {
        match lock(&self.hosting).as_ref() {
            None => self.order_acp(order),
            Some(hosting) => hosting
                .orders
                .send(order)
                .map_err(|_| ReconnectError::Ended),
        }
    }

    /// Whether the attempt `turn` may be written now. Not when it was stopped
    /// first, which settles it `cancelled`, nor when it isn't the open one.
    #[allow(clippy::result_large_err)]
    fn admit_attempt(&self, turn: &TurnRef) -> Result<(), Failure> {
        let open = self.turns.status().open.filter(|open| open.turn == *turn);
        let stopped = open.as_ref().is_some_and(|open| open.cancel_requested);
        if stopped {
            self.turns.settle_cancelled(turn);
        } else if open.is_some_and(|open| open.deferred.is_none()) {
            return Ok(());
        }
        Err(Failure::new(
            FailureClass::Request,
            "The message was not sent: its turn was stopped first",
        ))
    }

    /// Hand `dispatch` to the current driver, for a turn that is open already
    /// (`TurnController::begin_attempt` began the attempt it names). It takes
    /// the prompt's place: it waits for a dispatch that is out, and what is
    /// queued waits for it.
    ///
    /// Nothing is written, and the outcome is `Rejected`, when the turn was
    /// stopped first (it settles `cancelled`), the attempt isn't the open one,
    /// or no session is open. `Unknown` when the session ended while the
    /// driver had it. The caller records the outcome
    /// (`TurnController::record_dispatch`); who follows the turn hears it from
    /// here.
    pub async fn dispatch_attempt(&self, dispatch: Dispatch) -> DispatchOutcome {
        let out = self.turns.attempt_out(&dispatch.op_id, &dispatch.turn);
        let (reply, done) = oneshot::channel();
        let order = AttemptOrder {
            dispatch,
            reply: AttemptReply {
                reply: Some(reply),
                writing: false,
            },
        };
        // An order that can't be sent is dropped, which answers it.
        match lock(&self.hosting).as_ref() {
            Some(hosting) => drop(hosting.attempts.send(order)),
            None => self.attempt_acp(order),
        }
        let outcome = done.await.unwrap_or(DispatchOutcome::Unknown);
        out.came_to(outcome.clone());
        outcome
    }

    /// The native session file changed outside Codeg (another CLI, a
    /// terminal): read the conversation's history again and show it in place
    /// of the transcript's. Between turns only
    /// ([`ReloadHistoryError::TurnInProgress`]); it waits for a dispatch that
    /// is out, and commands sent meanwhile wait for it. What only the live
    /// stream had goes. On an error the transcript stays as it was, and the
    /// file still counts as changed ([`Self::check_native_file`]).
    ///
    /// Refused at once with [`ReloadHistoryError::Ended`] while the session is
    /// released ([`Self::release_session`]). Opening the next one doesn't read
    /// the history again: reload once it is open.
    pub async fn reload_history(&self) -> Result<(), ReloadHistoryError> {
        if self.turns.current().is_some() {
            return Err(ReloadHistoryError::TurnInProgress);
        }
        let (reply, done) = oneshot::channel();
        let sent = lock(&self.hosting)
            .as_ref()
            .map(|hosting| hosting.reloads.send(reply).is_ok());
        match sent {
            None => return Err(ReloadHistoryError::NotHosted),
            Some(false) => return Err(ReloadHistoryError::Ended),
            Some(true) => {}
        }
        done.await.unwrap_or(Err(ReloadHistoryError::Ended))
    }

    /// Whether a driver runs the connection's session, or opens it: not while
    /// it is released ([`Self::release_session`]).
    pub(crate) fn has_session(&self) -> bool {
        self.driver_for(self.current()).is_some() || self.has_acp_session()
    }

    /// Have the agent stop what it is at, though Codeg has no turn of it open:
    /// the one it was parked in was taken from it.
    pub(crate) async fn interrupt(&self) {
        let fence = self.current();
        let Some(driver) = self.driver_for(fence) else {
            return;
        };
        if let Err(error) = driver.cancel(fence).await {
            tracing::info!(target: "codeg_lib::driver::shell",
                "[shell][{}] the agent couldn't be stopped: {error}",
                self.connection_id()
            );
        }
    }

    /// The hosted driver of generation `fence`, if it is the current one.
    fn driver_for(&self, fence: Fence) -> Option<Arc<dyn AgentDriver>> {
        lock(&self.hosting)
            .as_ref()?
            .driver
            .as_ref()
            .filter(|(at, _)| *at == fence)
            .map(|(_, driver)| Arc::clone(driver))
    }

    fn set_driver(&self, driver: Option<(Fence, Arc<dyn AgentDriver>)>) {
        if let Some(hosting) = lock(&self.hosting).as_mut() {
            hosting.driver = driver;
        }
    }
}

/// What a delegation's `event` is in `transcript`: nothing when the call that
/// asked for it is not there. The child's conversation tells its row, which
/// goes on when the child is resumed; the agent may use the call's id again
/// while the child works.
fn delegation_events(transcript: &Transcript, event: &AcpEvent) -> Vec<AgentEvent> {
    let rows = |child: i32| {
        transcript.items().filter(move |item| {
            matches!(
                item.body,
                ItemBody::Delegation { child_conversation_id: Some(id), .. } if id == child
            )
        })
    };
    match event {
        AcpEvent::DelegationStarted {
            parent_tool_use_id,
            child_conversation_id,
            ..
        } => {
            let Some(body) = delegation_body(event) else {
                return Vec::new();
            };
            let (id, turn_id, parent_id) = if let Some(row) = rows(*child_conversation_id).next() {
                (row.id.clone(), row.turn_id.clone(), row.parent_id.clone())
            } else {
                // The newest with the id the feed told the call by.
                let asked = transcript.items().filter(|item| match &item.body {
                    ItemBody::ToolCall(call) => {
                        native_call_id(call).unwrap_or(item.id.as_str()) == parent_tool_use_id
                    }
                    _ => false,
                });
                let Some(call) = asked.last() else {
                    return Vec::new();
                };
                let id = ItemId::new(format!("{}:delegation", call.id));
                (id, call.turn_id.clone(), Some(call.id.clone()))
            };
            let item = Item {
                id,
                turn_id,
                parent_id,
                status: ItemStatus::InProgress,
                at: Some(Utc::now()),
                body,
            };
            vec![AgentEvent::ItemUpsert { item }]
        }
        AcpEvent::DelegationCompleted {
            child_connection_id,
            child_conversation_id,
            result,
            ..
        } => rows(*child_conversation_id)
            .filter(|row| match &row.body {
                // Resumed since, on another connection.
                ItemBody::Delegation {
                    child_connection_id: Some(known),
                    ..
                } => known == child_connection_id,
                _ => true,
            })
            .map(|row| AgentEvent::ItemClose {
                item_id: row.id.clone(),
                status: delegation_status(result),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A user message item's text: its text blocks, joined.
fn user_message_text(item: &Item) -> Option<String> {
    let ItemBody::UserMessage { content, .. } = &item.body else {
        return None;
    };
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Some(texts.join("\n"))
}

/// [`ConnectionShell::is_unanswered`]. What Codeg or the CLI tells the user
/// (a notice, the failure of the turn) is no answer.
fn is_unanswered(transcript: &Transcript, item_id: &ItemId) -> bool {
    let mut items = transcript.items().skip_while(|item| item.id != *item_id);
    items.next().is_some_and(|item| user_message_text(item).is_some())
        && items.all(|item| {
            matches!(item.body, ItemBody::Notice { .. } | ItemBody::Error { .. })
        })
}

/// `text` with every run of whitespace one space, and none at the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// Reaching a connection's shell
// ---------------------------------------------------------------------------

static SHELLS: LazyLock<Mutex<HashMap<String, Weak<ConnectionShell>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl ConnectionShell {
    /// Make the shell reachable by its connection id ([`shell_of`],
    /// `AgentConnection::shell`) for as long as something holds it; the
    /// connection's thread does for the connection's life.
    pub fn register(self: &Arc<Self>) {
        let mut shells = lock(&*SHELLS);
        shells.retain(|_, shell| shell.strong_count() > 0);
        shells.insert(self.connection_id.clone(), Arc::downgrade(self));
    }
}

/// The shell of the live connection `connection_id`.
pub fn shell_of(connection_id: &str) -> Option<Arc<ConnectionShell>> {
    lock(&*SHELLS).get(connection_id).and_then(Weak::upgrade)
}

/// The call the approval `request_id` of a live connection waits on
/// ([`call_json`]); `None` when nothing waits under that id or the approval
/// names no call.
pub fn asked_call(connection_id: &str, request_id: &str) -> Option<serde_json::Value> {
    shell_of(connection_id)?.read_transcript(|transcript| {
        let request = transcript
            .open_requests()
            .iter()
            .find(|request| request.request_id.as_str() == request_id)?;
        let RequestPayload::Approval { title, .. } = &request.payload else {
            return None;
        };
        call_json(title, transcript.item(request.item_id.as_ref()?)?)
    })
}

/// A tool call as a list or a card outside the conversation takes it: its
/// transcript item, titled as the approval is when it has no title.
pub(crate) fn call_json(title: &str, item: &Item) -> Option<serde_json::Value> {
    let mut item = item.clone();
    let ItemBody::ToolCall(call) = &mut item.body else {
        return None;
    };
    call.title.get_or_insert_with(|| title.to_owned());
    serde_json::to_value(item).ok()
}

// ---------------------------------------------------------------------------
// Start and end of a connection
// ---------------------------------------------------------------------------

/// The session state a connection starts from, before anything about its
/// agent is known, and the receiver its first `SessionStarted` fires.
///
/// The signal is installed before the state is shared, so the first event
/// (`StatusChanged{Connecting}`) can't race the installer. What the seed
/// marks is set before anything can look, the codeg-mcp injection included:
/// a `codeg-cli` run's root (taken out of the seed), the personal agent's own
/// connection (its tool group depends on it), and the saved conversation the
/// connection is opened for (the extensions' session events name it before
/// the first prompt links the row). The folder is bound by that first prompt.
pub fn seed_state(
    connection_id: &str,
    agent_type: AgentType,
    working_dir: Option<&str>,
    owner_window_label: &str,
    seed: &mut SpawnSeed,
) -> (SessionState, oneshot::Receiver<()>) {
    let mut state = SessionState::new(
        connection_id.to_string(),
        agent_type,
        working_dir.map(PathBuf::from),
        owner_window_label.to_string(),
        None,
    );
    let session_started = state.install_session_started_signal();
    if let Some(root) = seed.cli_root.take() {
        state.cli_run = Some(root.tag);
        state.cli_output_schema = root.output_schema;
    }
    state.personal_agent = seed.personal_agent;
    state.opened_conversation_id = seed.conversation_id;
    state.opened_folder_id = seed.folder_id;
    state.from_elsewhere = seed.from_elsewhere;
    (state, session_started)
}

/// Note which usage report the agent's rate limits belong to and the login it
/// starts on, off the launch path (it reads the keychain or the auth file).
/// `env` is what the process actually got, so the binding reads the login the
/// agent itself uses.
pub fn bind_usage_limits(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    env: BTreeMap<String, String>,
) {
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    tokio::spawn(async move {
        let binding = if agent_type == AgentType::Codex {
            crate::usage_limits::codex_binding(agent_type, &env).await
        } else {
            crate::usage_limits::claude_binding(agent_type, &env).await
        };
        // Kept and told in one step, so a snapshot taken meanwhile and the
        // event agree: the composer shows the limits of the login this
        // session actually runs on.
        emit_with_state_built(&state, &emitter, move |s| {
            let report_id = binding.as_ref().map(|b| b.report_id.clone());
            s.usage_limits_binding = binding;
            report_id.map(|report_id| AcpEvent::UsageLimitsReport { report_id })
        })
        .await;
    });
}

/// Stack size for the dedicated OS thread that drives each connection (see
/// [`spawn_connection_thread`]). The ACP `run_connection` is one colossal
/// async state machine — the full per-connection message loop plus every
/// registered client-request handler — and in DEBUG builds the compiler does
/// not pack async locals, so a single poll of the connection closure needs far
/// more than a default ~2 MiB Tokio worker-thread stack. Left on the worker
/// pool it overflowed the stack and aborted the whole process under `tauri
/// dev` (release builds pack the frame small enough to fit, which is why only
/// debug crashed). 8 MiB matches the macOS main-thread stack — 4x the default
/// that overflowed, generous headroom for the debug frame as ACP features
/// accrete. The stack is reserved address space, lazily committed, so it costs
/// no physical memory beyond the pages actually touched (~the real 2-3 MiB the
/// frame uses), regardless of this cap — so the larger reservation is free. If
/// a future feature ever grows the loop past even this, split it into boxed
/// sub-futures rather than raising it further.
pub const CONNECTION_STACK_SIZE: usize = 8 * 1024 * 1024;

/// RAII guard that removes the `AgentConnection` entry from the manager
/// map when dropped. Runs on both normal task exit AND task panic, so a
/// panic inside the connection can't leak a stale map entry.
///
/// The `Mutex` is async, so we take two paths:
/// - If the lock is immediately available (`try_lock` succeeds), remove
///   the entry synchronously in the current context.
/// - Otherwise, spawn a short-lived cleanup task to acquire the lock
///   and remove the entry asynchronously. The guard must hold owned
///   `Arc<Mutex<_>>` and `String` so the spawned task has `'static`
///   captures.
///
/// That task goes through the stored `runtime` handle, never `tokio::spawn`:
/// on a normal exit the guard drops on the driver thread AFTER `block_on`
/// has returned, where no runtime context is entered, and `tokio::spawn`
/// there panics ("there is no reactor running") — killing the thread and
/// leaving the entry behind. `Handle::spawn` needs no context.
///
/// Generic over the map's value only so the tests can drive it without
/// building a whole `AgentConnection`.
pub struct ConnectionCleanupGuard<V: Send + 'static = AgentConnection> {
    pub connections: Arc<tokio::sync::Mutex<HashMap<String, V>>>,
    pub connection_id: String,
    pub runtime: tokio::runtime::Handle,
}

impl<V: Send + 'static> Drop for ConnectionCleanupGuard<V> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.connections.try_lock() {
            guard.remove(&self.connection_id);
            return;
        }
        let connections = self.connections.clone();
        let connection_id = std::mem::take(&mut self.connection_id);
        self.runtime.spawn(async move {
            connections.lock().await.remove(&connection_id);
        });
    }
}

/// Drive a connection on a dedicated, large-stack thread (see
/// [`CONNECTION_STACK_SIZE`]) rather than a Tokio worker task.
/// `Handle::block_on` runs `body` on the SAME shared runtime, so
/// `tokio::spawn`, timers and IO inside it still use the pool — only the
/// giant top-level frame moves to the roomy stack. The connection is
/// fire-and-forget (torn down from within, by its commands or its process
/// exiting; nothing joins the thread), so a thread behaves like a task.
///
/// `body` builds the future on the thread itself. `cleanup` is dropped after
/// `block_on` returns, or on a panic unwind, removing the manager's map entry;
/// if the thread fails to spawn (OS resource exhaustion), the dropped closure
/// drops it too, so the entry is never leaked.
pub fn spawn_connection_thread<V, B, F>(
    name: String,
    runtime: tokio::runtime::Handle,
    cleanup: ConnectionCleanupGuard<V>,
    body: B,
) -> std::io::Result<()>
where
    V: Send + 'static,
    B: FnOnce() -> F + Send + 'static,
    F: Future<Output = ()>,
{
    std::thread::Builder::new()
        .name(name)
        .stack_size(CONNECTION_STACK_SIZE)
        .spawn(move || {
            let _cleanup = cleanup;
            runtime.block_on(body());
        })
        // Detached: nothing joins it.
        .map(|_detached| ())
}

/// What a connection leaves for the teardown to release.
pub struct ConnectionEnd {
    pub agent_type: AgentType,
    pub state: Arc<RwLock<SessionState>>,
    pub emitter: EventEmitter,
    pub selection: Option<Arc<crate::acp::selection::SelectionPersister>>,
    pub delegation: Option<DelegationInjection>,
    /// The relay credentials of the launch's MCP servers (`ext_launch`),
    /// kept for the connection's life: the agent may start those servers
    /// again at any time.
    pub launch_credentials: crate::acp::ext_launch::McpCredentials,
}

/// What a connection's loop failed with, as the teardown reports it: the
/// message, and the stable code the frontend localizes it by.
pub trait ConnectionFailure: std::fmt::Display {
    fn failure_code(&self) -> Option<&'static str>;
}

impl ConnectionFailure for AcpError {
    fn failure_code(&self) -> Option<&'static str> {
        self.code()
    }
}

impl ConnectionFailure for HostError {
    fn failure_code(&self) -> Option<&'static str> {
        self.code()
    }
}

impl ConnectionShell {
    /// The teardown every connection ends with, once its loop (the ACP loop,
    /// or [`ConnectionShell::host`]) has returned `result`: record the close
    /// cause, release what the connection held, and tell the clients
    /// (`Error` → `Disconnected` for a failure).
    pub async fn finish<E: ConnectionFailure>(&self, end: ConnectionEnd, result: Result<(), E>) {
        let ConnectionEnd {
            agent_type,
            state,
            emitter,
            selection,
            delegation,
            launch_credentials,
        } = end;
        let conn_id = self.connection_id.as_str();
        // Before anything is told: lifecycle reads it when the events land.
        self.record_end(result.is_err());
        // The session's last words come before its end.
        self.published.fed().await;

        // The loop has ended and every command queued before the disconnect
        // was applied: close the selection admission barrier and flush the
        // conversation's final selection with the state this driver owns —
        // not from the lifecycle worker, which may never have cached it.
        if let Some(selection) = selection.as_ref() {
            selection.finalize(conn_id, &state).await;
        }

        // Revoke the per-launch token + cascade cancel any still-pending
        // delegations AND questions owned by this parent connection. All are
        // best-effort: a missing token entry is a no-op, and both
        // `cancel_by_parent` calls are safe on an empty pending map.
        if let Some(inj) = delegation {
            let token = {
                let snap = state.read().await;
                snap.delegation_token.clone()
            };
            if let Some(tok) = token {
                inj.tokens.revoke(&tok).await;
                // Extension seam (§7.7): the launch's tool bindings go with it.
                crate::acp::ext_tools::release_launch_tools(&tok);
            }
            inj.broker.cancel_by_parent(conn_id).await;
            // Reclaim a parked `ask_user_question` instead of waiting for the
            // companion's ask socket to close (which a reparented/hard-killed
            // agent may never do); the dropped sender declines the tool cleanly.
            inj.questions.cancel_questions_by_parent(conn_id).await;
            // Likewise reclaim a parked Grok `exit_plan_mode` approval; the
            // dropped sender replies disconnect so grok keeps plan mode active.
            inj.plan_approvals
                .cancel_plan_approvals_by_parent(conn_id)
                .await;
        }
        // Extension seam (§7.2): the relay credentials of the launch's and
        // its forks' MCP servers go with it (servers still running end with
        // their agent).
        drop(launch_credentials);
        crate::acp::ext_launch::release_fork_credentials(conn_id);

        if let Err(e) = &result {
            tracing::warn!(target: "codeg_lib::driver::shell",
                "[shell][{conn_id}] the connection to {agent_type} ended: {e}"
            );
        }
        // The conversation goes on at another connection, which its clients
        // were told: that is the last they hear of this one.
        if self.close_cause().is_some_and(CloseCause::continues_elsewhere) {
            drop(state.write().await.session_started_tx.take());
            return;
        }
        if let Err(e) = result {
            let code = e.failure_code().map(String::from);
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::Error {
                    message: e.to_string(),
                    agent_type: agent_type.to_string(),
                    code,
                    details: None,
                    // The only genuinely terminal emit site: the connection
                    // is unwinding and the next event is `Disconnected`.
                    // The lifecycle worker uses this flag to decide whether
                    // to flip the conversation row to Cancelled and to
                    // buffer the detail for the broker's cancel reason.
                    terminal: true,
                },
            )
            .await;
            // Drive the state machine through `Error` before `Disconnected`
            // so the frontend's error-handling effect (cancelled-on-error)
            // engages — without this hop the connection would jump straight
            // to Disconnected and look like a clean shutdown.
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::StatusChanged {
                    status: ConnectionStatus::Error,
                },
            )
            .await;
        }

        // The close cause is recorded by now ([`Self::close_cause`]); the
        // status event can't carry it until `StatusChanged` has a field for
        // it (CR).
        emit_with_state(
            &state,
            &emitter,
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            },
        )
        .await;
        // A connect that still waits for the session to open hears now that it
        // won't, whoever else keeps the state.
        drop(state.write().await.session_started_tx.take());
    }
}

/// A connection's transcript, through its shell (`_API.md` "Live
/// transcript").
impl AgentConnection {
    /// [`ConnectionShell::transcript_snapshot`].
    pub fn transcript_snapshot(&self) -> Result<TranscriptSnapshot, TranscriptError> {
        Ok(self.live_shell()?.transcript_snapshot())
    }

    /// [`ConnectionShell::transcript_page`].
    pub fn transcript_page(
        &self,
        cursor: &OlderCursor,
        limit: usize,
    ) -> Result<TranscriptPage, TranscriptError> {
        Ok(self.live_shell()?.transcript_page(cursor, limit)?)
    }

    /// [`ConnectionShell::transcript_item`].
    pub fn transcript_item(&self, item_id: &ItemId) -> Result<Option<Item>, TranscriptError> {
        Ok(self.live_shell()?.transcript_item(item_id))
    }

    fn live_shell(&self) -> Result<Arc<ConnectionShell>, TranscriptError> {
        self.shell()
            .ok_or_else(|| TranscriptError::Ended(self.id.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::connection::{GoalControlAction, SetterOutcome};
    use crate::acp::ext_permission::PermissionSettlement;
    use crate::acp::types::{PermissionAnswerOrigin, PromptInputBlock};

    /// A command as the lanes see it.
    #[derive(Debug, PartialEq, Eq)]
    enum Cmd {
        Prompt(u32),
        Setter(u32),
        Cancel(u32),
        Answer(u32),
    }

    impl LaneCommand for Cmd {
        fn lane(&self) -> Lane {
            match self {
                Self::Prompt(_) | Self::Setter(_) => Lane::Dispatch,
                Self::Cancel(_) | Self::Answer(_) => Lane::Control,
            }
        }

        fn starts_turn(&self) -> bool {
            matches!(self, Self::Prompt(_))
        }

        fn stops_turn(&self) -> bool {
            matches!(self, Self::Cancel(_))
        }
    }

    async fn shell_with(commands: Vec<Cmd>) -> (ConnectionShell<Cmd>, mpsc::Sender<Cmd>) {
        let (tx, rx) = mpsc::channel(16);
        for command in commands {
            tx.send(command).await.expect("the shell holds the receiver");
        }
        (ConnectionShell::new("conn", rx), tx)
    }

    fn prompt(text: &str) -> ConnectionCommand {
        ConnectionCommand::Prompt {
            blocks: vec![PromptInputBlock::Text { text: text.into() }],
            user_message: None,
            internal_suffix: Vec::new(),
            reply_token: None,
            receipt: None,
            extension_frames: Vec::new(),
            origin: None,
        }
    }

    // ── Generation ──────────────────────────────────────────────────────

    #[test]
    fn a_new_generation_makes_every_earlier_fence_stale() {
        let (_tx, rx) = mpsc::channel::<Cmd>(1);
        let shell = ConnectionShell::new("conn", rx);
        let first = shell.current();
        assert_eq!(first, Fence(1));
        assert!(shell.is_current(first));

        let second = shell.begin_generation();
        assert_eq!(second, Fence(2));
        assert_eq!(shell.current(), second);
        assert!(shell.is_current(second));
        assert!(!shell.is_current(first), "the old generation is stale");
        assert!(!shell.is_current(Fence(3)), "a future fence isn't current either");
    }

    // ── Close cause ─────────────────────────────────────────────────────

    #[test]
    fn a_clean_end_is_a_disconnect_and_a_failed_one_an_exit() {
        let (_tx, rx) = mpsc::channel::<Cmd>(1);
        let clean = ConnectionShell::new("clean", rx);
        assert_eq!(clean.close_cause(), None);
        assert_eq!(clean.record_end(false), CloseCause::Disconnect);
        assert_eq!(clean.close_cause(), Some(CloseCause::Disconnect));

        let (_tx, rx) = mpsc::channel::<Cmd>(1);
        let failed = ConnectionShell::new("failed", rx);
        assert_eq!(failed.record_end(true), CloseCause::Exited);
        assert_eq!(failed.close_cause(), Some(CloseCause::Exited));
    }

    #[test]
    fn a_move_recorded_first_survives_the_teardown() {
        let (_tx, rx) = mpsc::channel::<Cmd>(1);
        let shell = ConnectionShell::new("conn", rx);
        assert_eq!(shell.mark_closing(CloseCause::Move), CloseCause::Move);
        // The disconnect it triggers, or the process exiting under it.
        assert_eq!(shell.record_end(false), CloseCause::Move);
        assert_eq!(shell.record_end(true), CloseCause::Move);
        assert_eq!(shell.close_cause(), Some(CloseCause::Move));
        assert!(CloseCause::Move.continues_elsewhere());
        assert!(!CloseCause::Disconnect.continues_elsewhere());
        assert!(!CloseCause::Exited.continues_elsewhere());
    }

    async fn finish_with(result: Result<(), AcpError>) -> (ConnectionShell, Vec<AcpEvent>) {
        let (_tx, rx) = mpsc::channel::<ConnectionCommand>(1);
        let shell = ConnectionShell::new("conn-end", rx);
        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-end".to_string(),
            AgentType::ClaudeCode,
            None,
            "test-window".to_string(),
            None,
        )));
        let mut events = state.read().await.in_process_stream().subscribe();
        let end = ConnectionEnd {
            agent_type: AgentType::ClaudeCode,
            state: Arc::clone(&state),
            emitter: EventEmitter::Noop,
            selection: None,
            delegation: None,
            launch_credentials: Default::default(),
        };
        shell.finish(end, result).await;
        let mut seen = Vec::new();
        while let Ok(envelope) = events.try_recv() {
            seen.push(envelope.payload.clone());
        }
        assert_eq!(
            state.read().await.status,
            ConnectionStatus::Disconnected,
            "every teardown ends Disconnected"
        );
        (shell, seen)
    }

    #[tokio::test]
    async fn the_teardown_records_a_clean_end_as_a_disconnect() {
        let (shell, events) = finish_with(Ok(())).await;
        assert_eq!(shell.close_cause(), Some(CloseCause::Disconnect));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AcpEvent::Error { .. })),
            "a clean end reports no error: {events:?}"
        );
    }

    #[tokio::test]
    async fn the_teardown_records_a_failure_as_an_exit_and_reports_it() {
        let (shell, events) = finish_with(Err(AcpError::ProcessExited)).await;
        assert_eq!(shell.close_cause(), Some(CloseCause::Exited));
        let error = events
            .iter()
            .position(|event| matches!(event, AcpEvent::Error { terminal: true, .. }))
            .expect("a terminal error is reported");
        let disconnected = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AcpEvent::StatusChanged {
                        status: ConnectionStatus::Disconnected
                    }
                )
            })
            .expect("then Disconnected");
        assert!(error < disconnected, "{events:?}");
    }

    // ── Control lane (§16.8) ────────────────────────────────────────────

    #[tokio::test]
    async fn idle_the_loop_takes_commands_in_arrival_order() {
        let (shell, _tx) =
            shell_with(vec![Cmd::Setter(1), Cmd::Cancel(1), Cmd::Prompt(1)]).await;
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(1)));
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Cancel(1)));
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Prompt(1)));
    }

    #[tokio::test]
    async fn a_control_command_is_handled_while_a_dispatch_is_outstanding() {
        let (shell, tx) = shell_with(vec![Cmd::Setter(1), Cmd::Setter(2), Cmd::Answer(1)]).await;
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(1)));

        // Setter 1 is out; the agent hasn't answered it.
        let (agent, answered) = oneshot::channel::<()>();
        let mut outstanding = Box::pin(async move { answered.await.is_ok() });
        let mut handled = Vec::new();
        for _ in 0..2 {
            tokio::select! {
                biased;
                _ = &mut outstanding => panic!("the dispatch has no answer yet"),
                command = shell.next_command(Take::Control) => handled.push(command),
            }
            // One arrives while the loop already waits on the lane.
            if handled.len() == 1 {
                tx.send(Cmd::Cancel(1)).await.unwrap();
            }
        }
        assert_eq!(handled, vec![Some(Cmd::Answer(1)), Some(Cmd::Cancel(1))]);

        // Setter 2 waits for setter 1 to settle.
        agent.send(()).unwrap();
        assert!(outstanding.await);
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(2)));
    }

    #[tokio::test]
    async fn a_control_command_sent_later_wakes_a_loop_waiting_on_the_lane() {
        let (shell, tx) = shell_with(Vec::new()).await;
        let sender = async {
            tokio::task::yield_now().await;
            tx.send(Cmd::Setter(1)).await.unwrap();
            tx.send(Cmd::Answer(1)).await.unwrap();
        };
        let (taken, ()) = tokio::join!(shell.next_command(Take::Control), sender);
        assert_eq!(taken, Some(Cmd::Answer(1)));
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(1)));
    }

    #[tokio::test]
    async fn a_stop_never_overtakes_the_prompt_it_is_aimed_at() {
        let (shell, _tx) = shell_with(vec![
            Cmd::Setter(1),
            Cmd::Prompt(1),
            Cmd::Cancel(1),
            Cmd::Answer(1),
        ])
        .await;
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(1)));
        // While the setter is out: the answer goes, the stop stays behind
        // the prompt it was sent after.
        assert_eq!(shell.next_command(Take::Control).await, Some(Cmd::Answer(1)));
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            shell.next_command(Take::Control),
        )
        .await;
        assert!(blocked.is_err(), "the stop waits for its prompt");
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Prompt(1)));
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Cancel(1)));
    }

    #[tokio::test]
    async fn stop_first_lets_only_a_stop_of_the_open_turn_pass_a_queued_prompt() {
        let (tx, rx) = mpsc::channel(16);
        let shell = ConnectionShell::new("conn", rx);
        let stop_after = |expect_turns_completed| ConnectionCommand::CancelTurn {
            expect_turns_completed,
        };
        for command in [prompt("next"), stop_after(0), stop_after(1)] {
            tx.send(command).await.unwrap();
        }
        let wait = std::time::Duration::from_millis(20);
        let none = |take| tokio::time::timeout(wait, shell.next_command(take));
        assert!(none(Take::StopFirst).await.is_err(), "no turn is open");
        shell.turns.begin_prompt("op-1").expect("a turn");
        assert!(none(Take::Control).await.is_err(), "control keeps the order");
        assert!(matches!(
            shell.next_command(Take::StopFirst).await,
            Some(ConnectionCommand::CancelTurn {
                expect_turns_completed: 0
            })
        ));
        assert!(none(Take::StopFirst).await.is_err(), "aimed at the next turn");
        tx.send(ConnectionCommand::Cancel).await.unwrap();
        assert!(matches!(
            shell.next_command(Take::StopFirst).await,
            Some(ConnectionCommand::Cancel)
        ));
        assert!(matches!(
            shell.next_command(Take::Next).await,
            Some(ConnectionCommand::Prompt { .. })
        ));
        assert!(matches!(
            shell.next_command(Take::Next).await,
            Some(ConnectionCommand::CancelTurn {
                expect_turns_completed: 1
            })
        ));
    }

    #[tokio::test]
    async fn a_command_put_back_is_taken_first() {
        let (shell, _tx) = shell_with(vec![Cmd::Setter(1)]).await;
        shell.put_back(Cmd::Cancel(1));
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Cancel(1)));
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(1)));
    }

    #[tokio::test]
    async fn a_closed_channel_ends_once_nothing_takeable_is_left() {
        let (shell, tx) = shell_with(vec![Cmd::Setter(1), Cmd::Answer(1)]).await;
        drop(tx);
        assert_eq!(shell.next_command(Take::Control).await, Some(Cmd::Answer(1)));
        // The setter still comes out after the dispatch it waits for...
        let waiting = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            shell.next_command(Take::Control),
        )
        .await;
        assert!(waiting.is_err(), "queued dispatch work isn't dropped");
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Setter(1)));
        // ...and then the loop is told the channel is done.
        assert_eq!(shell.next_command(Take::Next).await, None);
        assert_eq!(shell.next_command(Take::Control).await, None);
    }

    /// The real commands: a Cancel and a permission answer are handled, the
    /// answer's reply sent, while a setter's reply is still outstanding.
    #[tokio::test]
    async fn cancel_and_a_permission_answer_go_while_a_setter_waits_for_the_agent() {
        let (tx, rx) = mpsc::channel(8);
        let shell: ConnectionShell = ConnectionShell::new("conn", rx);
        let (setter_reply, mut setter_answer) = oneshot::channel();
        let (permission_reply, permission_answer) = oneshot::channel();
        tx.send(ConnectionCommand::SetConfigOption {
            config_id: "model".into(),
            value_id: "fast".into(),
            reply: Some(setter_reply),
        })
        .await
        .unwrap();
        tx.send(ConnectionCommand::Cancel).await.unwrap();
        tx.send(prompt("next")).await.unwrap();
        tx.send(ConnectionCommand::RespondPermission {
            request_id: "req-1".into(),
            option_id: "allow".into(),
            origin: PermissionAnswerOrigin::User,
            reply: permission_reply,
        })
        .await
        .unwrap();

        let Some(ConnectionCommand::SetConfigOption {
            reply: Some(setter_reply),
            ..
        }) = shell.next_command(Take::Next).await
        else {
            panic!("the setter comes first");
        };

        // The setter is out: control commands only.
        assert!(matches!(
            shell.next_command(Take::Control).await,
            Some(ConnectionCommand::Cancel)
        ));
        match shell.next_command(Take::Control).await {
            Some(ConnectionCommand::RespondPermission { request_id, reply, .. }) => {
                assert_eq!(request_id, "req-1");
                reply.send(PermissionSettlement::Settled).unwrap();
            }
            _ => panic!("the permission answer is next on the control lane"),
        }
        assert_eq!(permission_answer.await.unwrap(), PermissionSettlement::Settled);
        assert!(
            setter_answer.try_recv().is_err(),
            "the setter's own reply is still outstanding"
        );

        // The agent answers the setter; the prompt comes next.
        setter_reply
            .send(Ok(SetterOutcome::Confirmed {
                current: "fast".into(),
            }))
            .unwrap();
        assert!(setter_answer.await.unwrap().is_ok());
        assert!(matches!(
            shell.next_command(Take::Next).await,
            Some(ConnectionCommand::Prompt { .. })
        ));
    }

    #[test]
    fn every_command_has_its_lane() {
        use crate::acp::connection::SteerOutcome;
        let control = [
            ConnectionCommand::Cancel,
            ConnectionCommand::StopWork,
            ConnectionCommand::CancelTurn {
                expect_turns_completed: 0,
            },
            ConnectionCommand::RespondPermission {
                request_id: "r".into(),
                option_id: "o".into(),
                origin: PermissionAnswerOrigin::User,
                reply: oneshot::channel().0,
            },
            ConnectionCommand::RespondPermissionDecision {
                request_id: "r".into(),
                decision: codeg_extension::hooks::PermissionDecision::AllowOnce,
                reason: None,
                origin: PermissionAnswerOrigin::User,
                reply: oneshot::channel().0,
            },
            ConnectionCommand::StopAsyncTask {
                task_id: "t".into(),
                reply: oneshot::channel().0,
            },
            ConnectionCommand::Disconnect,
        ];
        let dispatch = [
            prompt("p"),
            ConnectionCommand::Steer {
                note_id: "note".to_string(),
                admitted_turns_completed: 0,
                blocks: Vec::new(),
                expect_turns_completed: None,
                extension_frames: Vec::new(),
                reply: oneshot::channel::<Result<SteerOutcome, AcpError>>().0,
                recorded: oneshot::channel().1,
            },
            ConnectionCommand::Fork {
                fork_point: None,
                extensions: Default::default(),
                reply: oneshot::channel().0,
            },
            ConnectionCommand::SetMode {
                mode_id: "m".into(),
                reply: None,
            },
            ConnectionCommand::SetConfigOption {
                config_id: "c".into(),
                value_id: "v".into(),
                reply: None,
            },
            ConnectionCommand::GoalControl {
                action: GoalControlAction::Pause,
                reply: None,
            },
            ConnectionCommand::Rewind {
                cursor_id: "u".into(),
                restore_files: false,
                reply: oneshot::channel().0,
            },
        ];
        for command in &control {
            assert_eq!(command.lane(), Lane::Control);
            assert!(!command.starts_turn());
        }
        for command in &dispatch {
            assert_eq!(command.lane(), Lane::Dispatch);
            assert!(!command.stops_turn());
        }
        assert!(dispatch[0].starts_turn());
        let stops: Vec<bool> = control.iter().map(LaneCommand::stops_turn).collect();
        assert_eq!(stops, [true, true, true, false, false, false, false]);
    }

    // ── Parking (§5B) ───────────────────────────────────────────────────

    #[tokio::test]
    async fn parking_keeps_order_and_loses_nothing() {
        let (shell, tx) = shell_with(vec![
            Cmd::Prompt(1),
            Cmd::Answer(1),
            Cmd::Setter(1),
        ])
        .await;
        shell.park();
        assert!(shell.is_parked());
        // Parked, the idle loop gets control commands only.
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Answer(1)));
        // Still arriving after the park, some of it not received yet.
        tx.send(Cmd::Prompt(2)).await.unwrap();
        tx.send(Cmd::Answer(2)).await.unwrap();

        let taken = shell.take_parked();
        assert_eq!(
            taken,
            vec![Cmd::Prompt(1), Cmd::Setter(1), Cmd::Prompt(2)],
            "every queued dispatch, in arrival order"
        );
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Answer(2)));
        assert!(shell.take_parked().is_empty());

        shell.resume();
        assert!(!shell.is_parked());
        tx.send(Cmd::Prompt(3)).await.unwrap();
        assert_eq!(shell.next_command(Take::Next).await, Some(Cmd::Prompt(3)));
    }

    #[tokio::test]
    async fn resuming_hands_a_waiting_loop_the_dispatch_it_held_back() {
        let (shell, _tx) = shell_with(vec![Cmd::Setter(1)]).await;
        shell.park();
        let resumer = async {
            tokio::task::yield_now().await;
            shell.resume();
        };
        let (taken, ()) = tokio::join!(shell.next_command(Take::Next), resumer);
        assert_eq!(taken, Some(Cmd::Setter(1)));
    }

    #[tokio::test]
    async fn a_parked_loop_whose_channel_closed_is_told_it_is_done() {
        let (shell, tx) = shell_with(vec![Cmd::Setter(1)]).await;
        shell.park();
        drop(tx);
        assert_eq!(shell.next_command(Take::Next).await, None);
        assert_eq!(shell.take_parked(), vec![Cmd::Setter(1)]);
    }

    // ── External writers (§16.8) ────────────────────────────────────────

    #[test]
    fn the_native_file_check_tells_unchanged_changed_and_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, "{\"type\":\"user\"}\n").unwrap();
        let (_tx, rx) = mpsc::channel::<Cmd>(1);
        let shell = ConnectionShell::new("conn", rx);
        assert_eq!(shell.check_native_file(), None, "no file named yet");

        shell.note_native_file(&path);
        assert_eq!(shell.native_file(), Some(path.clone()));
        assert_eq!(shell.check_native_file(), Some(NativeFileCheck::Unchanged));

        // Another writer appends a line.
        let mut grown = std::fs::read(&path).unwrap();
        grown.extend_from_slice(b"{\"type\":\"assistant\"}\n");
        std::fs::write(&path, grown).unwrap();
        assert_eq!(shell.check_native_file(), Some(NativeFileCheck::Changed));

        // The connection's own write, noted again.
        shell.refresh_native_file();
        assert_eq!(shell.check_native_file(), Some(NativeFileCheck::Unchanged));

        std::fs::remove_file(&path).unwrap();
        assert_eq!(shell.check_native_file(), Some(NativeFileCheck::Missing));
    }

    #[test]
    fn a_native_file_noted_before_it_exists_changes_when_it_appears() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("not-yet.jsonl");
        let (_tx, rx) = mpsc::channel::<Cmd>(1);
        let shell = ConnectionShell::new("conn", rx);
        shell.note_native_file(&path);
        assert_eq!(shell.check_native_file(), Some(NativeFileCheck::Unchanged));
        std::fs::write(&path, "x").unwrap();
        assert_eq!(shell.check_native_file(), Some(NativeFileCheck::Changed));
    }

    // ── Reaching the shell ──────────────────────────────────────────────

    #[test]
    fn a_registered_shell_is_reachable_while_it_is_held() {
        let (_tx, rx) = mpsc::channel::<ConnectionCommand>(1);
        let shell = Arc::new(ConnectionShell::new("conn-registry-test", rx));
        assert!(shell_of("conn-registry-test").is_none());
        shell.register();
        let reached = shell_of("conn-registry-test").expect("registered");
        assert!(Arc::ptr_eq(&reached, &shell));
        drop(reached);
        drop(shell);
        assert!(shell_of("conn-registry-test").is_none(), "gone with its holders");
    }
}
