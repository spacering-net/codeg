//! RequestBroker (task A4): the one holder of a connection's open requests
//! (DESIGN §2.3 request lifecycle, §2.4, §6, §16.1).
//!
//! Drivers open and withdraw requests through [`BrokerHandle`]; ConnectionShell
//! answers them, lists them for clients that attach late, ends them with their
//! turn or session, and opens cards of its own (the workspace-trust and hooks
//! cards of §6) that no driver stands behind. The broker publishes the request
//! events — `request.open`, then exactly one of `request.resolved` /
//! `request.withdrawn` — through the shell's [`EventSink`] with its fence.
//!
//! # Answering
//!
//! An answer is a compare-and-swap: the first one that fits the request wins,
//! a later one learns which answer won ([`AnswerError::AlreadyResolved`]), and
//! one to a request that went away learns why ([`AnswerError::Withdrawn`]).
//! Every card can be declined. An answer that doesn't fit (an option the
//! approval doesn't offer, a form answer to a question) is refused and the card
//! stays open.
//!
//! An answer names the generation (fence) it was given under. A request id is
//! the protocol's own and a later generation may use it again (JSON-RPC ids
//! start over with the process): that is another request, which an answer
//! given under the earlier generation never reaches.
//!
//! The winner of a driver's request is claimed, not settled: the shell hands it
//! to [`AgentDriver::respond`](super::AgentDriver::respond) on its control lane
//! and reports how that went with [`RequestBroker::settle_delivery`], naming
//! the [`Claim`] it got. Only then is `request.resolved` published, so the
//! answer reported is the one the agent got; an answer the agent never got
//! ends the request as withdrawn. A shell card's answer goes to the shell's
//! waiting [`ShellCard`] and settles at once; a card whose waiter goes away
//! unanswered is withdrawn (`other`).
//!
//! Published answers and the remembered winners have secret question answers
//! (`is_secret`) redacted; only the asker (the driver, a shell card's waiter)
//! gets them.
//!
//! # Ending
//!
//! A turn's end withdraws the requests of that turn that don't outlive it; a
//! destroyed or replaced session withdraws everything, whatever its
//! `outlives_turn` or `response_route` (Codeg doesn't carry response routes
//! across sessions). From then on the old fence opens nothing, and late answers
//! find the request withdrawn.
//!
//! Every event goes out under the fence of the generation it belongs to,
//! never a later one. So the shell changes generations in this order:
//! [`RequestBroker::end_session`], then [`RequestBroker::begin_session`] with
//! the new fence (it returns once everything queued under the old fence has
//! gone out under it), then it moves the sink to the new fence, then it starts
//! the new generation's driver. The shell's host loop drives these on its own
//! task: neither must be called from inside an [`EventSink`] delivery
//! (debug-asserts; in release it is refused and logged, and changes nothing).
//!
//! # Locks
//!
//! Nothing is called while the broker's state is locked, bar an answer's
//! check. A change queues its events in the order the state changed; once the
//! lock is let go they are sent to the sink in that order, by one caller at a
//! time, whoever's they are (an `open` is never overtaken by its own
//! `resolved`). A call may return before its events are out while another
//! caller is sending; opening (which reports the sink's verdict),
//! `end_session` and `begin_session` wait for them. The sink may call back
//! into the broker, except to end or begin a session: what that call
//! publishes goes out right after the event being sent, and such a call
//! doesn't wait. An open the sink refuses (its fence moved on before the
//! broker's) leaves nothing behind. A shell card dropped while the lock is
//! taken (on another thread, or by an answer's check on this one) is withdrawn
//! by whoever holds it, before letting go.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::thread::{self, ThreadId};

use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, CancelCause, QuestionReply, Request, RequestAnswer, RequestId,
    RequestPayload, RespondOutcome, TurnId,
};
use tokio::sync::oneshot;

use crate::acp::question::REDACTED_SECRET;

use super::{BrokerHandle, DriverError, EventSink, Fence};

/// How many settled requests the broker remembers, so a late answer learns
/// which answer won or why the request went away.
const SETTLED_LOG_CAP: usize = 512;

/// The open requests of one connection (all its generations).
pub struct RequestBroker {
    inner: Arc<Inner>,
}

/// `abandoned`, `outbox` and `sender` are held only for a moment, never while
/// calling out or taking another lock.
struct Inner {
    events: Arc<dyn EventSink>,
    state: Mutex<BrokerState>,
    /// Shell cards whose waiter went away unanswered (by their open's
    /// number), for whoever holds `state` next.
    abandoned: Mutex<VecDeque<u64>>,
    /// Events waiting to be sent, in the order the state changed: queued
    /// while `state` is held, sent once it is let go.
    outbox: Mutex<VecDeque<Outgoing>>,
    /// Held by whoever is sending the outbox, one caller at a time (see
    /// [`Gate`]): the opens the sink refused whose end is still queued.
    sending: Mutex<HashSet<u64>>,
    /// The thread holding `sending`.
    sender: Mutex<Option<ThreadId>>,
}

/// An event in the outbox.
struct Outgoing {
    /// The open of the request it is about.
    seq: u64,
    request_id: RequestId,
    fence: Fence,
    event: AgentEvent,
    /// Set for a `request.open`: cleared when the sink refuses it, for the
    /// caller waiting on its verdict.
    accepted: Option<Arc<AtomicBool>>,
}

/// The sending, held: only its holder sends the outbox. Its thread is known
/// while it's held, so a call back from the sink doesn't wait for it.
struct Gate<'a> {
    inner: &'a Inner,
    /// The opens the sink refused whose end is still queued.
    refused: MutexGuard<'a, HashSet<u64>>,
}

struct BrokerState {
    /// The current generation.
    fence: Fence,
    /// `false` between [`RequestBroker::end_session`] and the next
    /// [`RequestBroker::begin_session`]: nothing opens.
    live: bool,
    /// The number the next open gets; never reused.
    next_seq: u64,
    /// In the order they opened.
    open: Vec<Entry>,
    settled: SettledLog,
}

struct Entry {
    request: Request,
    /// The generation it was opened under.
    fence: Fence,
    /// This open's number: tells it apart from an earlier or later request
    /// with the same id.
    seq: u64,
    /// Where a shell card's outcome goes; `None` for a driver's request.
    card: Option<oneshot::Sender<CardOutcome>>,
    /// The winning answer, while it is on its way to the driver.
    delivering: Option<Delivering>,
    /// Its `request.open` isn't out ([`RequestBroker::open_unseen`]).
    unseen: bool,
}

struct Delivering {
    /// The winner as it is published.
    shown: Resolution,
    /// The agent withdrew the request while the answer was on its way.
    withdrawn: Option<CancelCause>,
}

/// How a request ended, as a late answer is told.
#[derive(Debug, Clone, PartialEq)]
enum Settled {
    Resolved(Resolution),
    Withdrawn(CancelCause),
}

/// Settled requests by generation and id.
#[derive(Default)]
struct SettledLog {
    order: VecDeque<(Fence, RequestId)>,
    by_key: HashMap<(Fence, RequestId), Settled>,
}

/// The broker's state, locked. Letting go of it first withdraws the shell
/// cards abandoned meanwhile, then sends the queued events.
struct Locked<'a> {
    inner: &'a Inner,
    /// `Some` until dropped.
    guard: Option<MutexGuard<'a, BrokerState>>,
}

/// An answer and who gave it.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolution {
    pub answer: RequestAnswer,
    pub origin: AnswerOrigin,
}

/// The answer that won a request.
#[must_use = "a driver's answer must be handed to `AgentDriver::respond` and settled"]
#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    /// The request it answers (its item and options, for an approval record).
    pub request: Request,
    /// As given, secrets included.
    pub answer: RequestAnswer,
    pub origin: AnswerOrigin,
    pub route: AnswerRoute,
}

/// Where a winning answer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerRoute {
    /// To the driver: `AgentDriver::respond(fence, …)`, then
    /// [`RequestBroker::settle_delivery`] with `claim`. Nothing is published
    /// before that.
    Driver { fence: Fence, claim: Claim },
    /// To the shell, which opened the card; already settled and published.
    Shell,
}

/// The one open of a request: what is told of an earlier request with the same
/// id settles nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Claim(u64);

/// Why an answer didn't take effect.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AnswerError {
    /// Another answer won first (it may still be on its way to the agent).
    #[error("request {request_id} was already answered")]
    AlreadyResolved {
        request_id: RequestId,
        /// The winner as it was published.
        winner: Box<Resolution>,
    },
    #[error("request {request_id} was withdrawn ({cause:?})")]
    Withdrawn {
        request_id: RequestId,
        cause: CancelCause,
    },
    /// Never open under that generation, or settled too long ago to remember.
    #[error("no open request {0}")]
    Unknown(RequestId),
    /// The request is still open, but this answer doesn't fit it (or the
    /// caller's check refused it); the card stays.
    #[error("answer to request {request_id} refused: {reason}")]
    Invalid {
        request_id: RequestId,
        reason: String,
    },
}

impl AnswerError {
    /// The wire outcome; `None` for [`Self::Invalid`], where the request is
    /// still open.
    pub fn outcome(&self) -> Option<RespondOutcome> {
        match self {
            Self::AlreadyResolved { .. } => Some(RespondOutcome::AlreadyResolved),
            Self::Withdrawn { .. } | Self::Unknown(_) => Some(RespondOutcome::Gone),
            Self::Invalid { .. } => None,
        }
    }
}

/// How handing a winning answer to the driver went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The agent got it: `request.resolved`.
    Delivered,
    /// It never got it: `request.withdrawn` with this cause, or with the
    /// agent's own when it withdrew the request meanwhile.
    Failed(CancelCause),
}

impl Delivery {
    /// From what `AgentDriver::respond` returned.
    pub fn of(result: &Result<(), DriverError>) -> Self {
        match result {
            Ok(()) => Self::Delivered,
            Err(DriverError::UnknownRequest(_)) => Self::Failed(CancelCause::AgentWithdrew),
            Err(DriverError::StaleFence { .. } | DriverError::Closed) => {
                Self::Failed(CancelCause::SessionEnded)
            }
            Err(_) => Self::Failed(CancelCause::Other),
        }
    }
}

/// Why a shell card didn't open.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    #[error("request {0} is already open")]
    AlreadyOpen(RequestId),
    #[error("the session has ended or been replaced")]
    SessionEnded,
}

/// A card the shell opened, to wait on. Dropping it unanswered (or dropping
/// [`Self::outcome`] before it resolves) withdraws the card (`other`).
pub struct ShellCard {
    request_id: RequestId,
    rx: oneshot::Receiver<CardOutcome>,
    guard: CardGuard,
}

/// Withdraws a shell card whose waiter goes away.
struct CardGuard {
    inner: Weak<Inner>,
    seq: u64,
}

/// How a shell card ended.
#[derive(Debug, Clone, PartialEq)]
pub enum CardOutcome {
    /// As given, secrets included.
    Answered(Resolution),
    Withdrawn(CancelCause),
}

impl ShellCard {
    pub fn request_id(&self) -> &RequestId {
        &self.request_id
    }

    /// Wait until the card is answered or withdrawn.
    pub async fn outcome(self) -> CardOutcome {
        let Self { rx, guard, .. } = self;
        let outcome = rx
            .await
            .unwrap_or(CardOutcome::Withdrawn(CancelCause::SessionEnded));
        // Settled by now: letting go of it finds nothing to withdraw.
        drop(guard);
        outcome
    }
}

impl fmt::Debug for ShellCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellCard")
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

impl Drop for CardGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.abandon(self.seq);
        }
    }
}

impl RequestBroker {
    /// A broker for a connection whose current generation is `fence`.
    pub fn new(fence: Fence, events: Arc<dyn EventSink>) -> Self {
        Self {
            inner: Arc::new(Inner {
                events,
                state: Mutex::new(BrokerState {
                    fence,
                    live: true,
                    next_seq: 0,
                    open: Vec::new(),
                    settled: SettledLog::default(),
                }),
                abandoned: Mutex::new(VecDeque::new()),
                outbox: Mutex::new(VecDeque::new()),
                sending: Mutex::new(HashSet::new()),
                sender: Mutex::new(None),
            }),
        }
    }

    /// Answer `request_id` of generation `fence` as `origin`: the first
    /// answer that fits wins. `fence` is the generation the answer was given
    /// under — the shell's current fence when it took the answer.
    pub fn answer(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
        origin: AnswerOrigin,
    ) -> Result<Answered, AnswerError> {
        self.answer_if(fence, request_id, answer, origin, |_| Ok(()))
    }

    /// [`Self::answer`], refused ([`AnswerError::Invalid`], the card stays)
    /// when `check` says no. `check` runs in the compare-and-swap's critical
    /// section, after the answer was found to fit: what may answer is decided
    /// in the same step that claims the request (an extension's answer, plan
    /// §7.4). It must not block or call into the broker.
    pub fn answer_if(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
        origin: AnswerOrigin,
        check: impl FnOnce(&Request) -> Result<(), String>,
    ) -> Result<Answered, AnswerError> {
        let mut state = self.inner.lock();
        let Some(index) = state.find(fence, request_id) else {
            return Err(state.settled.late_answer(fence, request_id));
        };
        self.claim(&mut state, index, answer, origin, check)
    }

    /// [`Self::answer`] the one open `claim` of a driver's request, whatever has
    /// its id by now. `None` when it has an answer already, or went away.
    pub fn answer_open(
        &self,
        claim: Claim,
        answer: RequestAnswer,
        origin: AnswerOrigin,
    ) -> Option<Answered> {
        let mut state = self.inner.lock();
        let index = state.open.iter().position(|entry| entry.seq == claim.0)?;
        self.claim(&mut state, index, answer, origin, |_| Ok(())).ok()
    }

    /// The first answer that fits the open at `index` wins.
    fn claim(
        &self,
        state: &mut BrokerState,
        index: usize,
        answer: RequestAnswer,
        origin: AnswerOrigin,
        check: impl FnOnce(&Request) -> Result<(), String>,
    ) -> Result<Answered, AnswerError> {
        let entry = &mut state.open[index];
        let (fence, request_id) = (entry.fence, entry.request.request_id.clone());
        if let Some(delivering) = &entry.delivering {
            return Err(AnswerError::AlreadyResolved {
                request_id,
                winner: Box::new(delivering.shown.clone()),
            });
        }
        if let Err(reason) =
            fits(&entry.request.payload, &answer).and_then(|()| check(&entry.request))
        {
            return Err(AnswerError::Invalid { request_id, reason });
        }
        let shown = Resolution {
            answer: shown_answer(&entry.request.payload, &answer),
            origin: origin.clone(),
        };
        let Some(card) = entry.card.take() else {
            // A driver's request: claimed until the shell settles its delivery.
            entry.delivering = Some(Delivering {
                shown,
                withdrawn: None,
            });
            return Ok(Answered {
                request: entry.request.clone(),
                answer,
                origin,
                route: AnswerRoute::Driver {
                    fence,
                    claim: Claim(entry.seq),
                },
            });
        };
        let entry = state.open.remove(index);
        let given = Resolution { answer, origin };
        if card.send(CardOutcome::Answered(given.clone())).is_err() {
            // The shell stopped waiting for this card: nothing took the answer.
            let cause = CancelCause::Other;
            self.inner.conclude(state, &entry, Settled::Withdrawn(cause));
            return Err(AnswerError::Withdrawn {
                request_id: entry.request.request_id,
                cause,
            });
        }
        self.inner.conclude(state, &entry, Settled::Resolved(shown));
        Ok(Answered {
            request: entry.request,
            answer: given.answer,
            origin: given.origin,
            route: AnswerRoute::Shell,
        })
    }

    /// How handing the answer of `claim` to the driver went: publishes its
    /// request's one terminal event. `false` when that open isn't waiting on
    /// a delivery any more (its session ended meanwhile, or it was settled
    /// already), whatever is open under the same id now.
    pub fn settle_delivery(&self, claim: Claim, delivery: Delivery) -> bool {
        let mut state = self.inner.lock();
        let Some(index) = state.open.iter().position(|entry| entry.seq == claim.0) else {
            return false;
        };
        let Some(delivering) = state.open[index].delivering.take() else {
            return false;
        };
        let entry = state.open.remove(index);
        match delivery {
            Delivery::Delivered => {
                let settled = Settled::Resolved(delivering.shown);
                self.inner.conclude(&mut state, &entry, settled);
            }
            Delivery::Failed(cause) => {
                let cause = delivering.withdrawn.unwrap_or(cause);
                self.inner.retire(&mut state, entry, cause);
            }
        }
        true
    }

    /// The requests still waiting for an answer, in the order they opened: a
    /// snapshot for a client that attaches late. One whose answer is on its
    /// way to the agent is no longer listed.
    pub fn open_requests(&self) -> Vec<Request> {
        self.inner
            .lock()
            .open
            .iter()
            .filter(|entry| entry.delivering.is_none())
            .map(|entry| entry.request.clone())
            .collect()
    }

    /// [`BrokerHandle::open`], naming the open; `None` where that is `false`.
    pub fn open_request(&self, fence: Fence, request: Request) -> Option<Claim> {
        let accepted = Arc::new(AtomicBool::new(true));
        let claim = self.admit_request(fence, request, Some(accepted.clone()))?;
        self.inner.deliver_all();
        accepted.load(Ordering::Acquire).then_some(claim)
    }

    /// [`Self::open_request`], without a word to anyone while it is decided who
    /// answers it: [`Self::show`] tells of it then. One that is answered first
    /// is told of with its answer, one that goes away first never.
    pub fn open_unseen(&self, fence: Fence, request: Request) -> Option<Claim> {
        self.admit_request(fence, request, None)
    }

    /// Publish `request.open` of the unseen open `claim`; nothing when it is
    /// over, or was shown.
    pub fn show(&self, claim: Claim) {
        {
            let mut state = self.inner.lock();
            let mut open = state.open.iter_mut();
            let Some(entry) = open.find(|entry| entry.seq == claim.0 && entry.unseen) else {
                return;
            };
            entry.unseen = false;
            self.inner.post_open(entry, Arc::new(AtomicBool::new(true)));
        }
        self.inner.deliver_all();
    }

    fn admit_request(
        &self,
        fence: Fence,
        request: Request,
        accepted: Option<Arc<AtomicBool>>,
    ) -> Option<Claim> {
        let mut state = self.inner.lock();
        if !state.accepts(fence) {
            tracing::debug!(target: "codeg_lib::driver::broker",
                "request {} not opened: fence {fence:?} is stale (current {:?}, live {})",
                request.request_id,
                state.fence,
                state.live
            );
            return None;
        }
        if state.position(&request.request_id).is_some() {
            return None;
        }
        let seq = self.inner.admit(&mut state, request, None, accepted);
        Some(Claim(seq))
    }

    /// Open a card of the shell's own, with no driver behind it: the
    /// workspace-trust and hooks cards (§6) shown before the driver starts.
    /// Its answer comes back through the returned [`ShellCard`].
    /// [`OpenError::SessionEnded`] too when the sink refuses its open (nothing
    /// is left of it); see [`BrokerHandle::open`] for a call from the sink.
    pub fn open_card(&self, request: Request) -> Result<ShellCard, OpenError> {
        let request_id = request.request_id.clone();
        let (tx, rx) = oneshot::channel();
        let accepted = Arc::new(AtomicBool::new(true));
        let seq = {
            let mut state = self.inner.lock();
            if !state.live {
                return Err(OpenError::SessionEnded);
            }
            if state.position(&request_id).is_some() {
                return Err(OpenError::AlreadyOpen(request_id));
            }
            self.inner
                .admit(&mut state, request, Some(tx), Some(accepted.clone()))
        };
        self.inner.deliver_all();
        if !accepted.load(Ordering::Acquire) {
            return Err(OpenError::SessionEnded);
        }
        Ok(ShellCard {
            request_id,
            rx,
            guard: CardGuard {
                inner: Arc::downgrade(&self.inner),
                seq,
            },
        })
    }

    /// The logical turn `turn_id` ended: withdraw its requests that don't
    /// outlive it (`turn_ended`). One whose answer is on its way to the agent
    /// is left to its delivery. Returns the withdrawn ids.
    pub fn end_turn(&self, turn_id: &TurnId) -> Vec<RequestId> {
        let mut state = self.inner.lock();
        let (ended, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut state.open)
            .into_iter()
            .partition(|entry| entry.ends_with(turn_id));
        state.open = kept;
        self.inner
            .retire_all(&mut state, ended, CancelCause::TurnEnded)
    }

    /// The session was destroyed or replaced (process exit, a move, a
    /// reconnect): withdraw every request with `cause`, shell cards and
    /// answers on their way included, and open nothing more until
    /// [`Self::begin_session`]. Call it while the sink still accepts the
    /// ending generation's fence: its events are out when it returns (it
    /// waits for another caller's sending). Must not be called from inside an
    /// [`EventSink`] delivery (debug-asserts; in release it is refused and
    /// logged, and changes nothing). Returns the withdrawn ids.
    pub fn end_session(&self, cause: CancelCause) -> Vec<RequestId> {
        let Some(mut gate) = self.inner.gate() else {
            return refuse_from_sink("end_session");
        };
        let withdrawn = {
            let mut state = self.inner.lock();
            state.live = false;
            let ended = std::mem::take(&mut state.open);
            self.inner.retire_all(&mut state, ended, cause)
        };
        self.inner.send_queued(&mut gate);
        drop(gate);
        // What was queued while the gate was held.
        self.inner.deliver();
        withdrawn
    }

    /// A new generation starts. Anything the previous one left open (its end
    /// was never reported) is withdrawn as `session_ended`; then everything
    /// queued under the old fence — those withdrawals, and the ends of
    /// requests settled just before — goes out under it, waiting for another
    /// caller's sending; only then is `fence` installed, from when on only it
    /// opens. Move the sink to `fence` after this returns (see the module
    /// docs). Must not be called from inside an [`EventSink`] delivery
    /// (debug-asserts; in release it is refused and logged, and changes
    /// nothing). Returns the withdrawn ids.
    pub fn begin_session(&self, fence: Fence) -> Vec<RequestId> {
        let Some(mut gate) = self.inner.gate() else {
            return refuse_from_sink("begin_session");
        };
        let withdrawn = {
            let mut state = self.inner.lock();
            state.live = false;
            let leftover = std::mem::take(&mut state.open);
            self.inner
                .retire_all(&mut state, leftover, CancelCause::SessionEnded)
        };
        self.inner.send_queued(&mut gate);
        {
            let mut state = self.inner.lock();
            state.fence = fence;
            state.live = true;
        }
        drop(gate);
        // What was queued while the gate was held (nothing of the old
        // generation: it has nothing open any more).
        self.inner.deliver();
        withdrawn
    }
}

impl BrokerHandle for RequestBroker {
    /// `false` when `fence` isn't the broker's live generation, the id is
    /// open, or the sink refuses the open (its fence moved on before the
    /// broker's) — which leaves nothing behind. It waits for the sink's
    /// verdict (and for another caller's sending before it). Called from
    /// inside the sink there is no verdict to wait for: `true`, and should the
    /// sink refuse it, it is taken back unseen. Drivers never call it from
    /// there (they don't implement a sink); only shell code could.
    fn open(&self, fence: Fence, request: Request) -> bool {
        self.open_request(fence, request).is_some()
    }

    fn withdraw(&self, fence: Fence, request_id: &RequestId, cause: CancelCause) {
        let mut state = self.inner.lock();
        if !state.accepts(fence) {
            tracing::debug!(target: "codeg_lib::driver::broker",
                "withdrawal of request {request_id} ignored: fence {fence:?} is stale"
            );
            return;
        }
        let Some(index) = state.find(fence, request_id) else {
            return;
        };
        let entry = &mut state.open[index];
        // A shell card is not a driver's to withdraw.
        if entry.card.is_some() {
            return;
        }
        if let Some(delivering) = entry.delivering.as_mut() {
            // The answer is already on its way; its delivery settles the
            // request, with this cause if it fails.
            if delivering.withdrawn.is_none() {
                delivering.withdrawn = Some(cause);
            }
            return;
        }
        let entry = state.open.remove(index);
        self.inner.retire(&mut state, entry, cause);
    }
}

impl Inner {
    fn lock(&self) -> Locked<'_> {
        Locked {
            inner: self,
            guard: Some(hold(&self.state)),
        }
    }

    /// The next abandoned card; the list's lock is let go on return.
    fn next_abandoned(&self) -> Option<u64> {
        hold(&self.abandoned).pop_front()
    }

    fn nothing_abandoned(&self) -> bool {
        hold(&self.abandoned).is_empty()
    }

    /// A shell card's waiter went away: withdraw the card now, or leave it to
    /// whoever holds the lock (they sweep before letting go).
    fn abandon(&self, seq: u64) {
        hold(&self.abandoned).push_back(seq);
        if let Some(guard) = try_hold(&self.state) {
            drop(Locked {
                inner: self,
                guard: Some(guard),
            });
        }
    }

    /// Withdraw the abandoned cards that are still open.
    fn sweep(&self, state: &mut BrokerState) {
        while let Some(seq) = self.next_abandoned() {
            let Some(index) = state
                .open
                .iter()
                .position(|entry| entry.seq == seq && entry.card.is_some())
            else {
                continue;
            };
            let entry = state.open.remove(index);
            self.retire(state, entry, CancelCause::Other);
        }
    }

    /// Keep the request under the current generation and queue its
    /// `request.open`; returns its open's number. `accepted` is cleared if the
    /// sink refuses the open; without it, the open stays unseen.
    fn admit(
        &self,
        state: &mut BrokerState,
        request: Request,
        card: Option<oneshot::Sender<CardOutcome>>,
        accepted: Option<Arc<AtomicBool>>,
    ) -> u64 {
        let fence = state.fence;
        let seq = state.next_seq;
        state.next_seq += 1;
        state.settled.forget(fence, &request.request_id);
        let entry = Entry {
            request,
            fence,
            seq,
            card,
            delivering: None,
            unseen: accepted.is_none(),
        };
        if let Some(accepted) = accepted {
            self.post_open(&entry, accepted);
        }
        state.open.push(entry);
        seq
    }

    fn post_open(&self, entry: &Entry, accepted: Arc<AtomicBool>) {
        self.post(Outgoing {
            seq: entry.seq,
            request_id: entry.request.request_id.clone(),
            fence: entry.fence,
            event: AgentEvent::RequestOpen {
                request: entry.request.clone(),
            },
            accepted: Some(accepted),
        });
    }

    /// End `entry` (already taken out of `open`) as withdrawn.
    fn retire(&self, state: &mut BrokerState, mut entry: Entry, cause: CancelCause) {
        // A withdrawal the agent sent while the answer was on its way says
        // why the request really went away.
        let cause = entry
            .delivering
            .as_ref()
            .and_then(|delivering| delivering.withdrawn)
            .unwrap_or(cause);
        if let Some(card) = entry.card.take() {
            let _ = card.send(CardOutcome::Withdrawn(cause));
        }
        self.conclude(state, &entry, Settled::Withdrawn(cause));
    }

    fn retire_all(
        &self,
        state: &mut BrokerState,
        entries: Vec<Entry>,
        cause: CancelCause,
    ) -> Vec<RequestId> {
        entries
            .into_iter()
            .map(|entry| {
                let request_id = entry.request.request_id.clone();
                self.retire(state, entry, cause);
                request_id
            })
            .collect()
    }

    /// Queue the one terminal event of `entry`, under its generation's fence,
    /// and remember how it ended.
    fn conclude(&self, state: &mut BrokerState, entry: &Entry, settled: Settled) {
        let request_id = entry.request.request_id.clone();
        if entry.unseen {
            if matches!(settled, Settled::Withdrawn(_)) {
                state.settled.record(entry.fence, request_id, settled);
                return;
            }
            self.post_open(entry, Arc::new(AtomicBool::new(true)));
        }
        let event = match &settled {
            Settled::Resolved(shown) => AgentEvent::RequestResolved {
                request_id: request_id.clone(),
                answer: shown.answer.clone(),
                origin: Some(shown.origin.clone()),
            },
            Settled::Withdrawn(cause) => AgentEvent::RequestWithdrawn {
                request_id: request_id.clone(),
                cause: *cause,
            },
        };
        self.post(Outgoing {
            seq: entry.seq,
            request_id: request_id.clone(),
            fence: entry.fence,
            event,
            accepted: None,
        });
        state.settled.record(entry.fence, request_id, settled);
    }

    /// Queue an event, to be sent once the state's lock is let go.
    fn post(&self, outgoing: Outgoing) {
        hold(&self.outbox).push_back(outgoing);
    }

    fn next_outgoing(&self) -> Option<Outgoing> {
        hold(&self.outbox).pop_front()
    }

    fn nothing_queued(&self) -> bool {
        hold(&self.outbox).is_empty()
    }

    /// The gate, waiting for whoever holds it; `None` when this thread does
    /// (the sink calling back), which must not wait for itself.
    fn gate(&self) -> Option<Gate<'_>> {
        if self.sending_here() {
            return None;
        }
        Some(Gate::new(self, hold(&self.sending)))
    }

    /// The gate, unless someone holds it.
    fn try_gate(&self) -> Option<Gate<'_>> {
        try_hold(&self.sending).map(|refused| Gate::new(self, refused))
    }

    /// Whether this thread holds the gate.
    fn sending_here(&self) -> bool {
        *hold(&self.sender) == Some(thread::current().id())
    }

    /// Send the queued events, unless another caller holds the gate (who
    /// sends what was queued meanwhile before letting go).
    fn deliver(&self) {
        while !self.nothing_queued() {
            let Some(mut gate) = self.try_gate() else {
                return;
            };
            self.send_queued(&mut gate);
        }
    }

    /// [`Self::deliver`], waiting for another caller's sending to end: the
    /// events queued before the call are out when it returns. From inside
    /// the sink it doesn't wait for itself; they go out right after the event
    /// being sent.
    fn deliver_all(&self) {
        if let Some(mut gate) = self.gate() {
            self.send_queued(&mut gate);
        }
        self.deliver();
    }

    /// Send every queued event, in order.
    fn send_queued(&self, gate: &mut Gate<'_>) {
        while let Some(outgoing) = self.next_outgoing() {
            self.send(&mut gate.refused, outgoing);
        }
    }

    /// Publish one queued event. An open the sink refuses leaves nothing
    /// behind: the request is taken back, and its end, if already queued,
    /// isn't published either.
    fn send(&self, refused: &mut HashSet<u64>, outgoing: Outgoing) {
        let Outgoing {
            seq,
            request_id,
            fence,
            event,
            accepted,
        } = outgoing;
        if let Some(accepted) = accepted {
            if self.events.emit(fence, event) {
                return;
            }
            tracing::debug!(target: "codeg_lib::driver::broker",
                "request {request_id} not opened: the sink refused fence {fence:?}"
            );
            accepted.store(false, Ordering::Release);
            if !self.retract(seq) {
                refused.insert(seq);
            }
            return;
        }
        if refused.remove(&seq) {
            return;
        }
        if !self.events.emit(fence, event) {
            tracing::warn!(target: "codeg_lib::driver::broker",
                "request {request_id}: the sink refused its terminal event (fence {fence:?})"
            );
        }
    }

    /// Take back the request of open `seq`, whose `request.open` the sink
    /// refused: no client saw it, so it ends without an event or a record (a
    /// shell card's waiter learns `session_ended`). `false` when it had ended
    /// already (its end is queued).
    fn retract(&self, seq: u64) -> bool {
        let mut state = self.lock();
        let Some(index) = state.open.iter().position(|entry| entry.seq == seq) else {
            return false;
        };
        let entry = state.open.remove(index);
        if let Some(card) = entry.card {
            let _ = card.send(CardOutcome::Withdrawn(CancelCause::SessionEnded));
        }
        true
    }
}

impl<'a> Gate<'a> {
    fn new(inner: &'a Inner, refused: MutexGuard<'a, HashSet<u64>>) -> Self {
        *hold(&inner.sender) = Some(thread::current().id());
        Self { inner, refused }
    }
}

impl Drop for Gate<'_> {
    fn drop(&mut self) {
        // Before `refused` (the sending) is let go.
        *hold(&self.inner.sender) = None;
    }
}

impl Deref for Locked<'_> {
    type Target = BrokerState;

    fn deref(&self) -> &BrokerState {
        self.guard.as_deref().expect("held until dropped")
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut BrokerState {
        self.guard.as_deref_mut().expect("held until dropped")
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        let inner = self.inner;
        while let Some(mut guard) = self.guard.take() {
            inner.sweep(&mut guard);
            drop(guard);
            // A card dropped after the sweep, while the lock was still held,
            // found it taken: take it again for that one, unless someone else
            // holds it now (who sweeps before letting go).
            if inner.nothing_abandoned() {
                break;
            }
            self.guard = try_hold(&inner.state);
        }
        // With the lock let go: the sink may call back into the broker.
        inner.deliver();
    }
}

impl BrokerState {
    fn accepts(&self, fence: Fence) -> bool {
        self.live && fence == self.fence
    }

    /// The open request `request_id`, of any generation.
    fn position(&self, request_id: &RequestId) -> Option<usize> {
        self.open
            .iter()
            .position(|entry| entry.request.request_id == *request_id)
    }

    /// The open request `request_id` of generation `fence`.
    fn find(&self, fence: Fence, request_id: &RequestId) -> Option<usize> {
        self.position(request_id)
            .filter(|&index| self.open[index].fence == fence)
    }
}

impl Entry {
    /// Withdrawn when `turn_id` ends.
    fn ends_with(&self, turn_id: &TurnId) -> bool {
        self.delivering.is_none()
            && !self.request.outlives_turn
            && self.request.turn_id.as_ref() == Some(turn_id)
    }
}

impl SettledLog {
    fn record(&mut self, fence: Fence, request_id: RequestId, settled: Settled) {
        let key = (fence, request_id);
        if self.by_key.insert(key.clone(), settled).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > SETTLED_LOG_CAP {
            if let Some(oldest) = self.order.pop_front() {
                self.by_key.remove(&oldest);
            }
        }
    }

    /// A request id opened again in the same generation starts afresh.
    fn forget(&mut self, fence: Fence, request_id: &RequestId) {
        let key = (fence, request_id.clone());
        if self.by_key.remove(&key).is_some() {
            self.order.retain(|logged| *logged != key);
        }
    }

    /// What an answer under `fence` to a request that isn't open is told.
    fn late_answer(&self, fence: Fence, request_id: &RequestId) -> AnswerError {
        match self.by_key.get(&(fence, request_id.clone())) {
            Some(Settled::Resolved(winner)) => AnswerError::AlreadyResolved {
                request_id: request_id.clone(),
                winner: Box::new(winner.clone()),
            },
            Some(Settled::Withdrawn(cause)) => AnswerError::Withdrawn {
                request_id: request_id.clone(),
                cause: *cause,
            },
            None => AnswerError::Unknown(request_id.clone()),
        }
    }
}

/// A generation change called from inside an [`EventSink`] delivery: it
/// couldn't send the old generation's events before the fence moved on, so it
/// is refused and changes nothing (see the module docs).
fn refuse_from_sink(call: &str) -> Vec<RequestId> {
    tracing::error!(target: "codeg_lib::driver::broker",
        "RequestBroker::{call} called from inside EventSink::emit: refused"
    );
    debug_assert!(
        false,
        "RequestBroker::{call} must not be called from inside EventSink::emit"
    );
    Vec::new()
}

/// Lock `mutex`, whatever a panic left in it.
fn hold<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [`hold`], unless someone holds it (this thread included).
fn try_hold<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Whether `answer` can answer `payload`: a decline always can; an approval
/// takes one of the options it offers; otherwise the answer's kind must match
/// (answers to a question, values to a form, accept to a URL).
fn fits(payload: &RequestPayload, answer: &RequestAnswer) -> Result<(), String> {
    match (payload, answer) {
        (_, RequestAnswer::Decline { .. }) => Ok(()),
        (RequestPayload::Approval { options, .. }, RequestAnswer::Option { option_id, .. }) => {
            if options.iter().any(|offered| offered.option_id == *option_id) {
                Ok(())
            } else {
                Err(format!("option {option_id} is not offered"))
            }
        }
        (RequestPayload::Question { .. }, RequestAnswer::Answers { .. })
        | (RequestPayload::Form { .. }, RequestAnswer::Form { .. })
        | (RequestPayload::Url { .. }, RequestAnswer::Accept) => Ok(()),
        _ => Err("the answer does not fit the request".to_owned()),
    }
}

/// `answer` as it may be published and kept: the reply to a question that
/// asks for a secret reads [`REDACTED_SECRET`] (as `redacted_outcome` does
/// for today's question records).
fn shown_answer(payload: &RequestPayload, answer: &RequestAnswer) -> RequestAnswer {
    let (RequestPayload::Question { questions }, RequestAnswer::Answers { answers }) =
        (payload, answer)
    else {
        return answer.clone();
    };
    let answers: Vec<QuestionReply> = answers
        .iter()
        .map(|reply| {
            let secret = questions
                .iter()
                .any(|question| question.id == reply.question_id && question.is_secret);
            if secret && !reply.labels.is_empty() {
                QuestionReply {
                    question_id: reply.question_id.clone(),
                    labels: vec![REDACTED_SECRET.to_string()],
                }
            } else {
                reply.clone()
            }
        })
        .collect();
    RequestAnswer::Answers { answers }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{mpsc, Barrier, OnceLock};
    use std::time::Duration;

    use codeg_protocol::acp::question::QuestionSpec;
    use codeg_protocol::agent::{
        ApprovalOption, ApprovalSubject, DispatchOutcome, Failure, FailureClass, ResponseRoute,
    };

    use super::*;
    use crate::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeHost, FakeStep};
    use crate::driver::{AgentDriver, Dispatch, DriverContext, TurnRef};

    fn rid(id: &str) -> RequestId {
        RequestId::new(id)
    }

    fn option(id: &str) -> ApprovalOption {
        ApprovalOption {
            option_id: id.to_string(),
            label: id.to_string(),
            description: None,
            intent: None,
            target_mode: None,
            subject: None,
        }
    }

    /// A tool approval of `turn`, offering `allow` and `deny`.
    fn approval(id: &str, turn: Option<&str>) -> Request {
        Request {
            request_id: rid(id),
            turn_id: turn.map(TurnId::from),
            item_id: None,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload: RequestPayload::Approval {
                subject: ApprovalSubject::Tool,
                title: "Run tests?".to_string(),
                detail: None,
                path: None,
                entries: Vec::new(),
                options: vec![option("allow"), option("deny")],
            },
        }
    }

    /// A card the shell opens before the session starts, offering `trust`
    /// and `restricted`.
    fn card_request(id: &str, subject: ApprovalSubject) -> Request {
        Request {
            request_id: rid(id),
            turn_id: None,
            item_id: None,
            response_route: ResponseRoute::NotResumable,
            outlives_turn: false,
            payload: RequestPayload::Approval {
                subject,
                title: "Trust this folder?".to_string(),
                detail: None,
                path: Some("fixture-folder".to_string()),
                entries: Vec::new(),
                options: vec![option("trust"), option("restricted")],
            },
        }
    }

    fn trust_card(id: &str) -> Request {
        card_request(id, ApprovalSubject::WorkspaceTrust)
    }

    fn question(id: &str, is_secret: bool) -> QuestionSpec {
        QuestionSpec {
            id: id.to_string(),
            question: format!("{id}?"),
            header: id.to_string(),
            multi_select: false,
            options: Vec::new(),
            is_secret,
            allow_other: true,
        }
    }

    /// Asks for a key (a secret) and a name.
    fn questions(id: &str) -> Request {
        Request {
            request_id: rid(id),
            turn_id: Some(TurnId::new("t1")),
            item_id: None,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload: RequestPayload::Question {
                questions: vec![question("key", true), question("name", false)],
            },
        }
    }

    fn reply(question_id: &str, label: &str) -> QuestionReply {
        QuestionReply {
            question_id: question_id.to_string(),
            labels: vec![label.to_string()],
        }
    }

    fn pick(id: &str) -> RequestAnswer {
        RequestAnswer::Option {
            option_id: id.to_string(),
            feedback: None,
        }
    }

    fn decline() -> RequestAnswer {
        RequestAnswer::Decline { feedback: None }
    }

    /// The claim of a driver's request.
    fn claim(answered: &Answered) -> Claim {
        match answered.route {
            AnswerRoute::Driver { claim, .. } => claim,
            AnswerRoute::Shell => panic!("a driver's request goes to the driver"),
        }
    }

    fn opened(request: Request) -> AgentEvent {
        AgentEvent::RequestOpen { request }
    }

    fn resolved(id: &str, answer: RequestAnswer, origin: AnswerOrigin) -> AgentEvent {
        AgentEvent::RequestResolved {
            request_id: rid(id),
            answer,
            origin: Some(origin),
        }
    }

    fn withdrawn(id: &str, cause: CancelCause) -> AgentEvent {
        AgentEvent::RequestWithdrawn {
            request_id: rid(id),
            cause,
        }
    }

    fn setup(fence: Fence) -> (Arc<FakeHost>, Arc<RequestBroker>) {
        let host = FakeHost::new(fence);
        let broker = Arc::new(RequestBroker::new(fence, host.clone()));
        (host, broker)
    }

    /// The host's events, the broker's only.
    fn request_events(host: &FakeHost) -> Vec<AgentEvent> {
        host.log()
            .events
            .into_iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::RequestOpen { .. }
                        | AgentEvent::RequestResolved { .. }
                        | AgentEvent::RequestWithdrawn { .. }
                )
            })
            .collect()
    }

    /// The ids of the terminal events, in order.
    fn terminal_ids(host: &FakeHost) -> Vec<RequestId> {
        host.log()
            .events
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::RequestResolved { request_id, .. }
                | AgentEvent::RequestWithdrawn { request_id, .. } => Some(request_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_unseen_request_is_told_of_when_it_is_shown_or_answered() {
        let (host, broker) = setup(Fence(1));
        let open = |id: &str| broker.open_unseen(Fence(1), approval(id, Some("t1"))).unwrap();
        let shown = open("r1");
        let gave = open("r2");
        open("r3");
        assert!(broker.open_unseen(Fence(1), approval("r1", None)).is_none());
        assert_eq!(request_events(&host), Vec::new());

        broker.show(shown);
        broker.show(shown);
        // Answered first: told of with its answer.
        let answered = broker.answer_open(gave, pick("allow"), AnswerOrigin::Parent);
        assert!(broker.settle_delivery(claim(&answered.unwrap()), Delivery::Delivered));
        // Gone first: never.
        broker.end_turn(&TurnId::new("t1"));
        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                opened(approval("r2", Some("t1"))),
                resolved("r2", pick("allow"), AnswerOrigin::Parent),
                withdrawn("r1", CancelCause::TurnEnded),
            ]
        );
    }

    #[tokio::test]
    async fn a_driver_request_is_answered_once_and_the_answer_reaches_the_driver() {
        let (host, broker) = setup(Fence(1));
        let ctx = DriverContext {
            events: host.clone(),
            turns: host.clone(),
            requests: broker.clone(),
        };
        let driver = Arc::new(FakeDriver::new(Fence(1), ctx));
        let request_id = rid("r1");
        driver.script(
            FakeCall::Prompt,
            vec![
                FakeStep::OpenRequest(approval("r1", Some("t1"))),
                FakeStep::Emit(AgentEvent::ThreadReset),
            ],
        );
        let running = tokio::spawn({
            let driver = driver.clone();
            async move {
                let dispatch = Dispatch {
                    op_id: "op1".to_string(),
                    turn: TurnRef {
                        turn_id: TurnId::new("t1"),
                        attempt: 1,
                    },
                    input: Vec::new(),
                };
                driver.prompt(Fence(1), dispatch).await
            }
        });
        while !driver.waiting_requests().contains(&request_id) {
            tokio::task::yield_now().await;
        }
        assert_eq!(broker.open_requests(), vec![approval("r1", Some("t1"))]);

        let answered = broker
            .answer(Fence(1), &request_id, pick("allow"), AnswerOrigin::User)
            .unwrap();
        assert!(matches!(
            answered.route,
            AnswerRoute::Driver {
                fence: Fence(1),
                ..
            }
        ));
        assert_eq!(answered.request, approval("r1", Some("t1")));
        // Claimed: no longer listed, a second answer loses to the first, and
        // nothing is published until the driver has it.
        assert!(broker.open_requests().is_empty());
        let late = broker
            .answer(
                Fence(1),
                &request_id,
                pick("deny"),
                AnswerOrigin::ChatChannel,
            )
            .unwrap_err();
        assert_eq!(
            late,
            AnswerError::AlreadyResolved {
                request_id: request_id.clone(),
                winner: Box::new(Resolution {
                    answer: pick("allow"),
                    origin: AnswerOrigin::User,
                }),
            }
        );
        assert_eq!(late.outcome(), Some(RespondOutcome::AlreadyResolved));
        assert_eq!(
            request_events(&host),
            vec![opened(approval("r1", Some("t1")))]
        );

        let AnswerRoute::Driver { fence, claim: held } = answered.route else {
            panic!("a driver's request goes to the driver");
        };
        let delivery = driver
            .respond(fence, &answered.request.request_id, answered.answer.clone())
            .await;
        assert!(broker.settle_delivery(held, Delivery::of(&delivery)));
        assert_eq!(running.await.unwrap(), DispatchOutcome::Accepted);

        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                resolved("r1", pick("allow"), AnswerOrigin::User),
            ]
        );
        // The script went on once the driver had the answer.
        assert!(host.log().events.contains(&AgentEvent::ThreadReset));
        assert!(driver.commands().contains(&FakeCommand::Respond {
            request_id: request_id.clone(),
            answer: pick("allow"),
        }));
        // Settled once: nothing settles it again or answers it later.
        assert!(!broker.settle_delivery(held, Delivery::Delivered));
        assert!(matches!(
            broker.answer(Fence(1), &request_id, decline(), AnswerOrigin::User),
            Err(AnswerError::AlreadyResolved { .. })
        ));
        assert_eq!(terminal_ids(&host), vec![request_id]);
    }

    #[test]
    fn concurrent_answers_resolve_a_request_once() {
        let (host, broker) = setup(Fence(1));
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        let answerers = 8;
        let barrier = Barrier::new(answerers);
        let results: Vec<Result<Answered, AnswerError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..answerers)
                .map(|i| {
                    let broker = &broker;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let choice = if i % 2 == 0 { "allow" } else { "deny" };
                        let origin = AnswerOrigin::Assistant { bot_id: i as i32 };
                        barrier.wait();
                        broker.answer(Fence(1), &rid("r1"), pick(choice), origin)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });

        let winners: Vec<&Answered> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(winners.len(), 1);
        let winner = winners[0];
        let expected = Resolution {
            answer: winner.answer.clone(),
            origin: winner.origin.clone(),
        };
        for result in &results {
            match result {
                Ok(_) => {}
                Err(AnswerError::AlreadyResolved { winner, .. }) => {
                    assert_eq!(**winner, expected)
                }
                Err(other) => panic!("expected AlreadyResolved, got {other:?}"),
            }
        }

        assert!(broker.settle_delivery(claim(winner), Delivery::Delivered));
        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                AgentEvent::RequestResolved {
                    request_id: rid("r1"),
                    answer: expected.answer,
                    origin: Some(expected.origin),
                },
            ]
        );
    }

    #[test]
    fn answers_after_a_withdrawal_or_to_unknown_requests_are_refused() {
        let (host, broker) = setup(Fence(1));
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        broker.withdraw(Fence(1), &rid("r1"), CancelCause::AgentWithdrew);

        let late = broker
            .answer(Fence(1), &rid("r1"), pick("allow"), AnswerOrigin::User)
            .unwrap_err();
        assert_eq!(
            late,
            AnswerError::Withdrawn {
                request_id: rid("r1"),
                cause: CancelCause::AgentWithdrew,
            }
        );
        assert_eq!(late.outcome(), Some(RespondOutcome::Gone));
        let unknown = broker
            .answer(Fence(1), &rid("nope"), decline(), AnswerOrigin::User)
            .unwrap_err();
        assert_eq!(unknown, AnswerError::Unknown(rid("nope")));
        assert_eq!(unknown.outcome(), Some(RespondOutcome::Gone));

        // A second withdrawal finds nothing: still one terminal event.
        broker.withdraw(Fence(1), &rid("r1"), CancelCause::TimedOut);
        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                withdrawn("r1", CancelCause::AgentWithdrew),
            ]
        );
    }

    #[test]
    fn a_withdrawal_while_the_answer_is_on_its_way_waits_for_the_delivery() {
        let (host, broker) = setup(Fence(1));
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        assert!(broker.open(Fence(1), approval("r2", Some("t1"))));
        let first = broker
            .answer(Fence(1), &rid("r1"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        let second = broker
            .answer(Fence(1), &rid("r2"), pick("allow"), AnswerOrigin::User)
            .unwrap();

        // The agent takes both back while the answers are being handed over.
        broker.withdraw(Fence(1), &rid("r1"), CancelCause::TimedOut);
        broker.withdraw(Fence(1), &rid("r2"), CancelCause::TimedOut);
        assert!(terminal_ids(&host).is_empty());

        // r1's answer landed all the same: it took effect.
        assert!(broker.settle_delivery(claim(&first), Delivery::Delivered));
        // r2's didn't: it went away for the agent's own reason.
        let failed = Delivery::Failed(CancelCause::AgentWithdrew);
        assert!(broker.settle_delivery(claim(&second), failed));
        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                opened(approval("r2", Some("t1"))),
                resolved("r1", pick("allow"), AnswerOrigin::User),
                withdrawn("r2", CancelCause::TimedOut),
            ]
        );
    }

    #[test]
    fn a_turn_end_withdraws_only_that_turns_turn_scoped_requests() {
        let (host, broker) = setup(Fence(1));
        let outliving = Request {
            outlives_turn: true,
            ..approval("r2", Some("t1"))
        };
        for request in [
            approval("r1", Some("t1")),
            outliving.clone(),
            approval("r3", Some("t2")),
            approval("r4", None),
            approval("r5", Some("t1")),
        ] {
            assert!(broker.open(Fence(1), request));
        }
        let in_flight = broker
            .answer(Fence(1), &rid("r5"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        let _card = broker.open_card(trust_card("trust-1")).unwrap();

        assert_eq!(broker.end_turn(&TurnId::new("t1")), vec![rid("r1")]);
        assert_eq!(terminal_ids(&host), vec![rid("r1")]);
        assert!(request_events(&host).contains(&withdrawn("r1", CancelCause::TurnEnded)));
        assert_eq!(
            broker.open_requests(),
            vec![
                outliving,
                approval("r3", Some("t2")),
                approval("r4", None),
                trust_card("trust-1"),
            ]
        );

        // The answer on its way settles on its own.
        assert!(broker.settle_delivery(claim(&in_flight), Delivery::Delivered));
        assert_eq!(terminal_ids(&host), vec![rid("r1"), rid("r5")]);
    }

    #[tokio::test]
    async fn a_session_end_withdraws_everything_with_its_cause() {
        let (host, broker) = setup(Fence(1));
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        assert!(broker.open(
            Fence(1),
            Request {
                outlives_turn: true,
                ..approval("r2", Some("t1"))
            }
        ));
        let card = broker.open_card(trust_card("trust-1")).unwrap();
        assert!(broker.open(Fence(1), approval("r3", Some("t1"))));
        let in_flight = broker
            .answer(Fence(1), &rid("r3"), pick("allow"), AnswerOrigin::User)
            .unwrap();

        let ended = broker.end_session(CancelCause::Moved);
        assert_eq!(ended, vec![rid("r1"), rid("r2"), rid("trust-1"), rid("r3")]);
        assert_eq!(card.outcome().await, CardOutcome::Withdrawn(CancelCause::Moved));
        assert!(broker.open_requests().is_empty());
        let terminal: Vec<AgentEvent> = request_events(&host)
            .into_iter()
            .filter(|event| matches!(event, AgentEvent::RequestWithdrawn { .. }))
            .collect();
        assert_eq!(
            terminal,
            ["r1", "r2", "trust-1", "r3"].map(|id| withdrawn(id, CancelCause::Moved))
        );

        // A late delivery and late answers find nothing.
        assert!(!broker.settle_delivery(claim(&in_flight), Delivery::Delivered));
        assert_eq!(
            broker.answer(Fence(1), &rid("r1"), pick("allow"), AnswerOrigin::User),
            Err(AnswerError::Withdrawn {
                request_id: rid("r1"),
                cause: CancelCause::Moved,
            })
        );
        // Nothing opens until the next session, and then only under its fence.
        assert!(!broker.open(Fence(1), approval("r4", Some("t2"))));
        assert_eq!(
            broker.open_card(trust_card("trust-2")).unwrap_err(),
            OpenError::SessionEnded
        );
        assert!(broker.begin_session(Fence(2)).is_empty());
        host.set_fence(Fence(2));
        assert!(!broker.open(Fence(1), approval("r4", Some("t2"))));
        assert!(broker.open(Fence(2), approval("r4", Some("t2"))));
        assert_eq!(terminal_ids(&host).len(), 4);
    }

    #[test]
    fn a_reused_request_id_is_bound_to_its_generation() {
        let (host, broker) = setup(Fence(1));
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        let old = broker
            .answer(Fence(1), &rid("r1"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        assert_eq!(
            broker.end_session(CancelCause::SessionEnded),
            vec![rid("r1")]
        );
        assert!(broker.begin_session(Fence(2)).is_empty());
        host.set_fence(Fence(2));
        // The next process numbers its requests from the start again.
        assert!(broker.open(Fence(2), approval("r1", Some("t2"))));

        // An answer given under the old generation doesn't reach the new
        // request, and the old delivery settles nothing.
        assert_eq!(
            broker.answer(Fence(1), &rid("r1"), pick("deny"), AnswerOrigin::User),
            Err(AnswerError::Withdrawn {
                request_id: rid("r1"),
                cause: CancelCause::SessionEnded,
            })
        );
        assert!(!broker.settle_delivery(claim(&old), Delivery::Delivered));
        assert_eq!(broker.open_requests(), vec![approval("r1", Some("t2"))]);

        let new = broker
            .answer(Fence(2), &rid("r1"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        assert_ne!(claim(&new), claim(&old));
        assert!(!broker.settle_delivery(claim(&old), Delivery::Delivered));
        assert!(broker.settle_delivery(claim(&new), Delivery::Delivered));
        // Still told apart once both have ended.
        assert!(matches!(
            broker.answer(Fence(1), &rid("r1"), decline(), AnswerOrigin::User),
            Err(AnswerError::Withdrawn { .. })
        ));
        assert!(matches!(
            broker.answer(Fence(2), &rid("r1"), decline(), AnswerOrigin::User),
            Err(AnswerError::AlreadyResolved { .. })
        ));
        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                withdrawn("r1", CancelCause::SessionEnded),
                opened(approval("r1", Some("t2"))),
                resolved("r1", pick("allow"), AnswerOrigin::User),
            ]
        );
    }

    #[test]
    fn stale_fences_open_nothing_and_withdraw_nothing() {
        let (host, broker) = setup(Fence(2));
        assert!(!broker.open(Fence(1), approval("r1", Some("t1"))));
        assert!(host.log().events.is_empty());
        assert!(broker.open(Fence(2), approval("r1", Some("t1"))));

        // An older driver's withdrawal is ignored.
        broker.withdraw(Fence(1), &rid("r1"), CancelCause::AgentWithdrew);
        assert_eq!(broker.open_requests(), vec![approval("r1", Some("t1"))]);

        // A sink that has moved on before the broker was told refuses the
        // opens: the driver and the shell are told so, and nothing is left of
        // either request.
        host.set_fence(Fence(9));
        assert!(!broker.open(Fence(2), approval("r2", Some("t1"))));
        assert_eq!(
            broker.open_card(trust_card("trust-1")).unwrap_err(),
            OpenError::SessionEnded
        );
        assert_eq!(broker.open_requests(), vec![approval("r1", Some("t1"))]);
        assert_eq!(
            broker.answer(Fence(2), &rid("r2"), pick("allow"), AnswerOrigin::User),
            Err(AnswerError::Unknown(rid("r2")))
        );
        host.set_fence(Fence(2));

        // The next generation: what the old one left open goes out withdrawn,
        // under the old fence, before `begin_session` returns; then the shell
        // moves the sink on.
        assert_eq!(broker.begin_session(Fence(3)), vec![rid("r1")]);
        host.set_fence(Fence(3));
        assert_eq!(
            request_events(&host),
            vec![
                opened(approval("r1", Some("t1"))),
                withdrawn("r1", CancelCause::SessionEnded),
            ]
        );
        assert!(!broker.open(Fence(2), approval("r2", Some("t1"))));
        assert!(broker.open(Fence(3), approval("r2", Some("t1"))));
        assert_eq!(broker.open_requests(), vec![approval("r2", Some("t1"))]);
        // The two refused opens.
        assert_eq!(host.log().dropped, 2);
    }

    /// A sink at one fence that holds back the first terminal event it gets
    /// until told to let it through, and keeps what it accepted.
    struct HoldingSink {
        fence: Mutex<Fence>,
        accepted: Mutex<Vec<(Fence, AgentEvent)>>,
        armed: AtomicBool,
        /// Met once a terminal event is held back, then to let it through.
        held: Barrier,
        release: Barrier,
    }

    impl EventSink for HoldingSink {
        fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
            let terminal = !matches!(event, AgentEvent::RequestOpen { .. });
            if terminal && self.armed.swap(false, Ordering::SeqCst) {
                self.held.wait();
                self.release.wait();
            }
            if fence != *hold(&self.fence) {
                return false;
            }
            hold(&self.accepted).push((fence, event));
            true
        }
    }

    #[test]
    fn a_new_generation_waits_for_the_old_ones_events() {
        let sink = Arc::new(HoldingSink {
            fence: Mutex::new(Fence(1)),
            accepted: Mutex::new(Vec::new()),
            armed: AtomicBool::new(true),
            held: Barrier::new(2),
            release: Barrier::new(2),
        });
        let broker = RequestBroker::new(Fence(1), sink.clone());
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        assert!(broker.open(Fence(1), approval("r2", Some("t1"))));
        let answered = broker
            .answer(Fence(1), &rid("r1"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        let held = claim(&answered);
        let (done_tx, done_rx) = mpsc::channel();
        let (broker, sink) = (&broker, &*sink);

        let early = std::thread::scope(|scope| {
            // A: r1's answer was delivered; the sink holds its `resolved` back.
            let a = scope.spawn(move || broker.settle_delivery(held, Delivery::Delivered));
            sink.held.wait();
            // B: the shell starts the next generation, then moves the sink on.
            let b = scope.spawn(move || {
                let withdrawn = broker.begin_session(Fence(2));
                *hold(&sink.fence) = Fence(2);
                done_tx.send(()).unwrap();
                withdrawn
            });
            // B isn't done while the old generation's event is held back.
            let early = done_rx.recv_timeout(Duration::from_millis(200));
            sink.release.wait();
            assert!(a.join().unwrap());
            assert_eq!(b.join().unwrap(), vec![rid("r2")]);
            early
        });
        assert_eq!(early, Err(mpsc::RecvTimeoutError::Timeout));

        // Nothing was lost, and nothing went out under the wrong fence.
        assert!(broker.open(Fence(2), approval("r3", Some("t2"))));
        assert_eq!(
            *hold(&sink.accepted),
            vec![
                (Fence(1), opened(approval("r1", Some("t1")))),
                (Fence(1), opened(approval("r2", Some("t1")))),
                (Fence(1), resolved("r1", pick("allow"), AnswerOrigin::User)),
                (Fence(1), withdrawn("r2", CancelCause::SessionEnded)),
                (Fence(2), opened(approval("r3", Some("t2")))),
            ]
        );
    }

    #[tokio::test]
    async fn a_shell_card_is_answered_without_a_driver() {
        let (host, broker) = setup(Fence(1));
        let card = broker.open_card(trust_card("trust-1")).unwrap();
        assert_eq!(card.request_id(), &rid("trust-1"));
        assert_eq!(
            broker.open_card(trust_card("trust-1")).unwrap_err(),
            OpenError::AlreadyOpen(rid("trust-1"))
        );
        // Not a driver's to withdraw, nor a turn's to end.
        broker.withdraw(Fence(1), &rid("trust-1"), CancelCause::AgentWithdrew);
        assert!(broker.end_turn(&TurnId::new("t1")).is_empty());
        assert_eq!(broker.open_requests(), vec![trust_card("trust-1")]);

        let answered = broker
            .answer(Fence(1), &rid("trust-1"), pick("trust"), AnswerOrigin::User)
            .unwrap();
        assert_eq!(answered.route, AnswerRoute::Shell);
        assert_eq!(
            card.outcome().await,
            CardOutcome::Answered(Resolution {
                answer: pick("trust"),
                origin: AnswerOrigin::User,
            })
        );

        // "Hooks need review", declined (from the phone, say).
        let hooks = broker
            .open_card(card_request("hooks-1", ApprovalSubject::Hooks))
            .unwrap();
        let declined = broker
            .answer(Fence(1), &rid("hooks-1"), decline(), AnswerOrigin::User)
            .unwrap();
        assert_eq!(declined.route, AnswerRoute::Shell);
        assert_eq!(
            hooks.outcome().await,
            CardOutcome::Answered(Resolution {
                answer: decline(),
                origin: AnswerOrigin::User,
            })
        );

        // Both settled once: their waiters letting go withdrew nothing.
        assert_eq!(
            request_events(&host),
            vec![
                opened(trust_card("trust-1")),
                resolved("trust-1", pick("trust"), AnswerOrigin::User),
                opened(card_request("hooks-1", ApprovalSubject::Hooks)),
                resolved("hooks-1", decline(), AnswerOrigin::User),
            ]
        );
    }

    #[test]
    fn a_shell_card_dropped_unanswered_is_withdrawn_once() {
        let (host, broker) = setup(Fence(1));
        let card = broker.open_card(trust_card("trust-1")).unwrap();
        drop(card);
        assert!(broker.open_requests().is_empty());
        assert_eq!(
            request_events(&host),
            vec![
                opened(trust_card("trust-1")),
                withdrawn("trust-1", CancelCause::Other),
            ]
        );
        assert_eq!(
            broker.answer(Fence(1), &rid("trust-1"), pick("trust"), AnswerOrigin::User),
            Err(AnswerError::Withdrawn {
                request_id: rid("trust-1"),
                cause: CancelCause::Other,
            })
        );

        // Dropped while this thread holds the broker's lock (inside an
        // answer's check): withdrawn when the call lets go, no deadlock.
        let card = broker.open_card(trust_card("trust-2")).unwrap();
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        let answered = broker
            .answer_if(
                Fence(1),
                &rid("r1"),
                pick("allow"),
                AnswerOrigin::User,
                move |_| {
                    drop(card);
                    Ok(())
                },
            )
            .unwrap();
        assert!(broker.open_requests().is_empty());
        assert!(broker.settle_delivery(claim(&answered), Delivery::Delivered));

        // Nothing ends them twice.
        assert!(broker.end_session(CancelCause::SessionEnded).is_empty());
        assert_eq!(
            request_events(&host),
            vec![
                opened(trust_card("trust-1")),
                withdrawn("trust-1", CancelCause::Other),
                opened(trust_card("trust-2")),
                opened(approval("r1", Some("t1"))),
                withdrawn("trust-2", CancelCause::Other),
                resolved("r1", pick("allow"), AnswerOrigin::User),
            ]
        );
    }

    /// A sink that calls back into the broker from `emit`, as a chat channel
    /// answering what it is shown would: it lists what's open and answers
    /// each approval it sees open with its first option.
    #[derive(Default)]
    struct AnsweringSink {
        broker: OnceLock<Weak<RequestBroker>>,
        events: Mutex<Vec<AgentEvent>>,
        /// How many requests were open as each event went out.
        listed: Mutex<Vec<usize>>,
        answered: Mutex<Vec<Answered>>,
    }

    impl EventSink for AnsweringSink {
        fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
            let broker = self
                .broker
                .get()
                .and_then(Weak::upgrade)
                .expect("the broker is set");
            let open = broker.open_requests().len();
            hold(&self.listed).push(open);
            if let AgentEvent::RequestOpen { request } = &event {
                if let RequestPayload::Approval { options, .. } = &request.payload {
                    let first = pick(&options[0].option_id);
                    let origin = AnswerOrigin::ChatChannel;
                    let result = broker.answer(fence, &request.request_id, first, origin);
                    if let Ok(answered) = result {
                        hold(&self.answered).push(answered);
                    }
                }
            }
            hold(&self.events).push(event);
            true
        }
    }

    #[tokio::test]
    async fn a_sink_may_call_back_into_the_broker() {
        let sink = Arc::new(AnsweringSink::default());
        let broker = Arc::new(RequestBroker::new(Fence(1), sink.clone()));
        sink.broker.set(Arc::downgrade(&broker)).unwrap();

        // Answered from inside the sink as its open goes out: claimed, with
        // no deadlock, and nothing more published until it is settled.
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        let answered = std::mem::take(&mut *hold(&sink.answered));
        assert_eq!(answered.len(), 1);
        assert!(broker.open_requests().is_empty());
        assert_eq!(hold(&sink.events).len(), 1);
        assert!(broker.settle_delivery(claim(&answered[0]), Delivery::Delivered));

        // A shell card answered from inside the sink: its answer goes out
        // right after its open, and reaches the card's waiter.
        let card = broker.open_card(trust_card("trust-1")).unwrap();
        assert_eq!(
            card.outcome().await,
            CardOutcome::Answered(Resolution {
                answer: pick("trust"),
                origin: AnswerOrigin::ChatChannel,
            })
        );

        assert_eq!(
            *hold(&sink.events),
            vec![
                opened(approval("r1", Some("t1"))),
                resolved("r1", pick("allow"), AnswerOrigin::ChatChannel),
                opened(trust_card("trust-1")),
                resolved("trust-1", pick("trust"), AnswerOrigin::ChatChannel),
            ]
        );
        // The sink saw the state as of each event: none sent under the lock.
        assert_eq!(*hold(&sink.listed), vec![1, 0, 1, 0]);
    }

    #[test]
    fn every_card_can_be_declined_and_other_answers_must_fit() {
        let approval_payload = approval("r", None).payload;
        let question_payload = questions("q").payload;
        let form = RequestPayload::Form {
            server: None,
            message: "Sign in".to_string(),
            fields: Vec::new(),
        };
        let url = RequestPayload::Url {
            server: None,
            message: "Finish in the browser".to_string(),
            url: "https://example.invalid/done".to_string(),
        };
        let unknown = RequestPayload::Unknown;
        for payload in [&approval_payload, &question_payload, &form, &url, &unknown] {
            assert_eq!(fits(payload, &decline()), Ok(()));
        }
        assert_eq!(fits(&approval_payload, &pick("allow")), Ok(()));
        assert!(fits(&approval_payload, &pick("never-offered")).is_err());
        assert!(fits(&approval_payload, &RequestAnswer::Accept).is_err());
        let answers = RequestAnswer::Answers {
            answers: vec![reply("name", "Ada")],
        };
        assert_eq!(fits(&question_payload, &answers), Ok(()));
        assert!(fits(&question_payload, &pick("allow")).is_err());
        let values = RequestAnswer::Form {
            values: BTreeMap::new(),
        };
        assert_eq!(fits(&form, &values), Ok(()));
        assert_eq!(fits(&url, &RequestAnswer::Accept), Ok(()));
        assert!(fits(&unknown, &RequestAnswer::Accept).is_err());

        // A refused answer leaves the card open…
        let (host, broker) = setup(Fence(1));
        assert!(broker.open(Fence(1), approval("r1", Some("t1"))));
        let refused = broker
            .answer(
                Fence(1),
                &rid("r1"),
                pick("never-offered"),
                AnswerOrigin::User,
            )
            .unwrap_err();
        assert!(matches!(refused, AnswerError::Invalid { .. }));
        assert_eq!(refused.outcome(), None);
        // …and so does one the caller's own check refuses in the same step
        // (an extension's allow while its chain is still deciding).
        let vetoed = broker
            .answer_if(
                Fence(1),
                &rid("r1"),
                pick("allow"),
                AnswerOrigin::Extension {
                    instance: "fixture-extension".to_string(),
                },
                |_| Err("an extension is still deciding".to_string()),
            )
            .unwrap_err();
        assert_eq!(
            vetoed,
            AnswerError::Invalid {
                request_id: rid("r1"),
                reason: "an extension is still deciding".to_string(),
            }
        );
        assert_eq!(broker.open_requests(), vec![approval("r1", Some("t1"))]);
        assert_eq!(
            request_events(&host),
            vec![opened(approval("r1", Some("t1")))]
        );
        // The decline still wins.
        let declined = broker
            .answer(Fence(1), &rid("r1"), decline(), AnswerOrigin::User)
            .unwrap();
        assert_eq!(declined.answer, decline());
    }

    #[tokio::test]
    async fn secret_answers_reach_the_asker_but_are_published_redacted() {
        let (host, broker) = setup(Fence(1));
        let given = RequestAnswer::Answers {
            answers: vec![reply("key", "sk-fixture"), reply("name", "Ada")],
        };
        let shown = RequestAnswer::Answers {
            answers: vec![reply("key", REDACTED_SECRET), reply("name", "Ada")],
        };

        // A driver's question: the driver gets the secret.
        assert!(broker.open(Fence(1), questions("q1")));
        let answered = broker
            .answer(Fence(1), &rid("q1"), given.clone(), AnswerOrigin::User)
            .unwrap();
        assert_eq!(answered.answer, given);
        match broker.answer(Fence(1), &rid("q1"), decline(), AnswerOrigin::User) {
            Err(AnswerError::AlreadyResolved { winner, .. }) => assert_eq!(winner.answer, shown),
            other => panic!("expected AlreadyResolved, got {other:?}"),
        }
        assert!(broker.settle_delivery(claim(&answered), Delivery::Delivered));

        // A question the shell asks itself (Codeg's own ask tool): its waiter
        // gets the secret.
        let card = broker.open_card(questions("ask-1")).unwrap();
        let answered = broker
            .answer(Fence(1), &rid("ask-1"), given.clone(), AnswerOrigin::User)
            .unwrap();
        assert_eq!(answered.route, AnswerRoute::Shell);
        assert_eq!(
            card.outcome().await,
            CardOutcome::Answered(Resolution {
                answer: given,
                origin: AnswerOrigin::User,
            })
        );

        assert_eq!(
            request_events(&host),
            vec![
                opened(questions("q1")),
                resolved("q1", shown.clone(), AnswerOrigin::User),
                opened(questions("ask-1")),
                resolved("ask-1", shown, AnswerOrigin::User),
            ]
        );
    }

    #[test]
    fn every_request_ends_with_exactly_one_terminal_event() {
        let (host, broker) = setup(Fence(1));
        for id in ["r1", "r2", "r3", "r4", "r5"] {
            assert!(broker.open(Fence(1), approval(id, Some("t1"))));
        }
        let _card = broker.open_card(trust_card("trust-1")).unwrap();

        // r1: answered and delivered; then everything else tries to end it.
        let first = broker
            .answer(Fence(1), &rid("r1"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        assert!(broker.settle_delivery(claim(&first), Delivery::Delivered));
        broker.withdraw(Fence(1), &rid("r1"), CancelCause::AgentWithdrew);
        // r2: withdrawn; then answered and withdrawn again.
        broker.withdraw(Fence(1), &rid("r2"), CancelCause::TimedOut);
        assert!(broker
            .answer(Fence(1), &rid("r2"), decline(), AnswerOrigin::User)
            .is_err());
        broker.withdraw(Fence(1), &rid("r2"), CancelCause::AgentWithdrew);
        // r3: answered, the delivery failed; then settled again.
        let third = broker
            .answer(Fence(1), &rid("r3"), decline(), AnswerOrigin::User)
            .unwrap();
        let failed = Delivery::Failed(CancelCause::SessionEnded);
        assert!(broker.settle_delivery(claim(&third), failed));
        assert!(!broker.settle_delivery(claim(&third), Delivery::Delivered));
        // r4 ends with its turn; r5 is on its way then, and the session ends.
        let fifth = broker
            .answer(Fence(1), &rid("r5"), pick("allow"), AnswerOrigin::User)
            .unwrap();
        assert_eq!(broker.end_turn(&TurnId::new("t1")), vec![rid("r4")]);
        assert_eq!(
            broker.end_session(CancelCause::SessionEnded),
            vec![rid("r5"), rid("trust-1")]
        );
        assert!(broker.end_turn(&TurnId::new("t1")).is_empty());
        assert!(broker.end_session(CancelCause::SessionEnded).is_empty());
        assert!(!broker.settle_delivery(claim(&fifth), Delivery::Delivered));

        let mut ended = terminal_ids(&host);
        ended.sort();
        assert_eq!(ended, ["r1", "r2", "r3", "r4", "r5", "trust-1"].map(rid));
    }

    #[test]
    fn a_respond_result_maps_to_a_delivery() {
        assert_eq!(Delivery::of(&Ok(())), Delivery::Delivered);
        assert_eq!(
            Delivery::of(&Err(DriverError::UnknownRequest(rid("r1")))),
            Delivery::Failed(CancelCause::AgentWithdrew)
        );
        assert_eq!(
            Delivery::of(&Err(DriverError::StaleFence {
                current: Fence(2),
                got: Fence(1),
            })),
            Delivery::Failed(CancelCause::SessionEnded)
        );
        assert_eq!(
            Delivery::of(&Err(DriverError::Closed)),
            Delivery::Failed(CancelCause::SessionEnded)
        );
        assert_eq!(
            Delivery::of(&Err(DriverError::failed(Failure::new(
                FailureClass::Transport,
                "broken pipe",
            )))),
            Delivery::Failed(CancelCause::Other)
        );
    }
}
