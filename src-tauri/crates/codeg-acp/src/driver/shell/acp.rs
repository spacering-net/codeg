//! A swap of the agent's process on an ACP connection: the orders
//! [`ConnectionShell::host`] takes for a native driver's session, here for the
//! process the connection's thread runs (`acp::connection`).
//!
//! The shell keeps where the session stands, takes the orders, and answers
//! them; the thread does the work and says how far it is. The generation stays
//! the connection's first one: the old process is gone before the next starts,
//! so nothing of it is left to be told apart.
//!
//! - **Between two processes** the connection stands without a session, as a
//!   hosted one does, for as long as [`ConnectionShell::released_until`] says.
//! - **A turn whose end is held back** ([`ConnectionShell::hold_end`]) stays
//!   open for everybody. What says so when it ends after all is kept here
//!   ([`HeldEnd`]) and handed back with the turn's end
//!   ([`AcpOrder::Settled`]), in whatever process, or in none.

use std::collections::HashSet;
use std::pin::pin;

use tokio::sync::Notify;
use tokio::time::Instant;

use super::host::{carry_options, segment_event, RELEASED_GRACE};
use super::*;
use crate::acp::items::MODE_OPTION_ID;
use crate::driver::{TurnEnd, TurnHandle};
use codeg_protocol::agent::{InitialOption, InitialOptionResult, OptionValue, StopReason};

/// Where the connection's session stands.
enum Phase {
    /// The agent starts: for the connection itself, or for the swap whose
    /// caller waits.
    Opening(Option<Box<OpeningSwap>>),
    Open,
    /// The process is to end, and `reply` waits for that.
    Closing {
        reply: oneshot::Sender<ReleasedSession>,
        withdrawn: usize,
    },
    Released,
    /// The connection's thread runs no process any more.
    Over,
}

struct OpeningSwap {
    swap: SessionSwap,
    /// It was here before: the conversation goes back to it.
    again: bool,
    reply: oneshot::Sender<Result<SwappedSession, OpenSessionError>>,
}

/// How a turn whose end is held back is told as ended, if it ends there.
pub(crate) struct HeldEnd {
    /// The attempt that failed.
    pub(crate) turn: TurnRef,
    /// What it failed with, as the transcript has it.
    pub(crate) message: String,
    /// What the rest of Codeg is told of the failure, before the turn's end.
    pub(crate) events: Vec<AcpEvent>,
    pub(crate) stop_reason: String,
    /// The agent's session it failed in.
    pub(crate) session_id: String,
    pub(crate) started_at_ms: u64,
}

pub(super) struct Acp {
    phase: Phase,
    /// What the session is, or was last, opened with.
    on: SessionSwap,
    /// What opens the session again that was let go of first.
    previous: Option<SessionSwap>,
    /// Since when no session is open.
    since: Instant,
    /// The options set on this connection.
    picked: HashSet<String>,
    /// Something was sent into the session.
    prompted: bool,
    /// The boundary the last move shows, for going back on it.
    boundary: Option<ItemId>,
    orders: VecDeque<SessionOrder>,
    attempts: VecDeque<AttemptOrder>,
    /// The attempt the agent has, by its op id, and who waits to hear.
    attempt: Option<(String, AttemptReply)>,
    signals: mpsc::UnboundedReceiver<Signal>,
    waker: Option<Waker>,
    /// The open turn's failed attempts.
    held: Vec<HeldEnd>,
    /// The open turn, while no process works on it: whoever settles it, the
    /// loop has yet to say so.
    holding: Option<TurnId>,
    /// The end of the turn that was held back is being told.
    telling: bool,
    told: Arc<Notify>,
}

/// What the connection's thread is asked to do, or told.
pub(crate) enum AcpOrder {
    /// End the process ([`ConnectionShell::begin_release`]).
    Release(ReleaseOrder),
    /// Start another, for this.
    Open(Box<SessionSwap>),
    /// Send this to the agent, in the turn it names.
    Attempt(Dispatch),
    /// The turn that was held back ended, with what tells of its failure when
    /// it is one of its attempts'.
    Settled(Box<TerminalRecord>, Option<HeldEnd>),
}

/// See [`AcpOrder::Release`].
pub(crate) struct ReleaseOrder {
    end: SessionEnd,
    withdraw: CancelCause,
    reply: oneshot::Sender<ReleasedSession>,
}

enum Step {
    Signal(Signal),
    Order(SessionOrder),
    Attempt(AttemptOrder),
}

impl Acp {
    fn poll_step(&mut self, cx: &mut Context<'_>) -> Poll<Step> {
        if let Poll::Ready(Some(signal)) = self.signals.poll_recv(cx) {
            return Poll::Ready(Step::Signal(signal));
        }
        // They wait while a session opens or closes.
        if matches!(self.phase, Phase::Open | Phase::Released) {
            if let Some(order) = self.orders.pop_front() {
                return Poll::Ready(Step::Order(order));
            }
            if let Some(attempt) = self.attempts.pop_front() {
                return Poll::Ready(Step::Attempt(attempt));
            }
        }
        self.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn wake(&mut self) {
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    /// The attempt `op_id` came to `outcome`.
    fn answer_attempt(&mut self, op_id: &str, outcome: DispatchOutcome) {
        if let Some((_, reply)) = self.attempt.take_if(|(waits, _)| waits.as_str() == op_id) {
            reply.send(outcome);
        }
    }

    /// What was kept of the attempts of `record`'s turn; the one `record` ends
    /// the way of comes back (the turn may end as an earlier attempt left it).
    fn take_held(&mut self, record: &TerminalRecord) -> Option<HeldEnd> {
        let (mut held, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|end| end.turn.turn_id == record.turn.turn_id);
        self.held = others;
        let failure = record.outcome.failure.as_ref()?;
        let nth = held
            .iter()
            .position(|end| end.message == failure.message)
            .or_else(|| held.iter().position(|end| end.turn == record.turn))?;
        Some(held.swap_remove(nth))
    }
}

impl<C> ConnectionShell<C> {
    /// Take the orders of whoever moves the conversation from now on: the
    /// agent starts with `on`.
    pub(crate) fn serve_swaps(&self, on: SessionSwap) {
        let (told, signals) = mpsc::unbounded_channel();
        *lock(&self.acp) = Some(Acp {
            phase: Phase::Opening(None),
            on,
            previous: None,
            since: Instant::now(),
            picked: HashSet::new(),
            prompted: false,
            boundary: None,
            orders: VecDeque::new(),
            attempts: VecDeque::new(),
            attempt: None,
            signals,
            waker: None,
            held: Vec::new(),
            holding: None,
            telling: false,
            told: Arc::default(),
        });
        self.observer.listen(told);
    }

    /// The connection's thread is done: whoever still waits is told so.
    pub(crate) fn stop_serving(&self) {
        self.observer.stop_listening();
        let left = lock(&self.acp).as_mut().map(|acp| {
            acp.phase = Phase::Over;
            (
                std::mem::take(&mut acp.orders),
                std::mem::take(&mut acp.attempts),
                acp.attempt.take(),
            )
        });
        // Dropped with nothing locked: each answers its caller.
        drop(left);
    }

    /// Whether the agent's process can be replaced here.
    pub(crate) fn serves_swaps(&self) -> bool {
        lock(&self.acp).is_some()
    }

    pub(super) fn order_acp(&self, order: SessionOrder) -> Result<(), ReconnectError> {
        let mut acp = lock(&self.acp);
        let Some(acp) = acp.as_mut() else {
            return Err(ReconnectError::NotHosted);
        };
        if matches!(acp.phase, Phase::Over) {
            return Err(ReconnectError::Ended);
        }
        acp.orders.push_back(order);
        acp.wake();
        Ok(())
    }

    /// An attempt nobody takes is dropped, which answers it.
    pub(super) fn attempt_acp(&self, order: AttemptOrder) {
        if let Some(acp) = lock(&self.acp).as_mut() {
            if !matches!(acp.phase, Phase::Over) {
                acp.attempts.push_back(order);
                acp.wake();
            }
        }
    }

    pub(super) fn has_acp_session(&self) -> bool {
        self.phase_is(|phase| matches!(phase, Phase::Opening(_) | Phase::Open))
    }

    fn phase_is(&self, is: impl FnOnce(&Phase) -> bool) -> bool {
        lock(&self.acp).as_ref().is_some_and(|acp| is(&acp.phase))
    }

    // ── The thread's side ───────────────────────────────────────────────

    /// The next order the thread has to act on; the rest is answered here.
    /// Never ready on a connection that takes none. Cancel-safe.
    pub(crate) async fn next_order(&self) -> AcpOrder {
        loop {
            let step = std::future::poll_fn(|cx| match lock(&self.acp).as_mut() {
                Some(acp) => acp.poll_step(cx),
                None => Poll::Pending,
            })
            .await;
            if let Some(order) = self.take_step(step) {
                return order;
            }
        }
    }

    fn take_step(&self, step: Step) -> Option<AcpOrder> {
        match step {
            Step::Signal(Signal::Delivery { op_id, outcome }) => {
                if let Some(acp) = lock(&self.acp).as_mut() {
                    acp.answer_attempt(&op_id, outcome);
                }
                None
            }
            Step::Signal(Signal::Settled(record)) => self.turn_settled(record),
            Step::Order(SessionOrder::Release {
                end,
                withdraw,
                reply,
            }) => {
                let release = ReleaseOrder {
                    end,
                    withdraw,
                    reply,
                };
                if self.is_released() {
                    self.release_again(release);
                    return None;
                }
                Some(AcpOrder::Release(release))
            }
            Step::Order(SessionOrder::Open { swap, reply }) => self.begin_open(*swap, reply),
            // Dropped, which says that the connection doesn't do it.
            Step::Order(SessionOrder::Reconnect { .. }) => None,
            Step::Attempt(order) => self.start_attempt(order).map(AcpOrder::Attempt),
        }
    }

    fn turn_settled(&self, record: Box<TerminalRecord>) -> Option<AcpOrder> {
        let mut acp = lock(&self.acp);
        let acp = acp.as_mut()?;
        if let Some(dispatch) = &record.dispatch {
            // The agent ended the turn without a word. One that was stopped
            // never said whether it had the message.
            let outcome = match &record.outcome.failure {
                Some(failure) => DispatchOutcome::Rejected {
                    failure: failure.clone(),
                },
                None if record.outcome.stop_reason == StopReason::Cancelled => {
                    DispatchOutcome::Unknown
                }
                None => DispatchOutcome::Accepted,
            };
            acp.answer_attempt(&dispatch.op_id, outcome);
        }
        let held = acp.take_held(&record);
        // The loop told everybody itself, unless the turn was held back.
        acp.holding.take_if(|turn_id| *turn_id == record.turn.turn_id)?;
        acp.telling = true;
        Some(AcpOrder::Settled(record, held))
    }

    /// What [`AcpOrder::Settled`] asked to tell is told.
    pub(crate) fn turn_told(&self) {
        if let Some(acp) = lock(&self.acp).as_mut() {
            acp.telling = false;
            acp.told.notify_one();
        }
    }

    /// Resolves once no turn's end is being told any more: the next turn comes
    /// after it.
    pub(crate) async fn all_told(&self) {
        loop {
            let told = match lock(&self.acp).as_ref() {
                Some(acp) if acp.telling => Arc::clone(&acp.told),
                _ => return,
            };
            told.notified().await;
        }
    }

    /// A turn that was held back is over, and not everybody has heard of it.
    pub(crate) fn owes_end(&self) -> bool {
        let open = self.turns.current();
        lock(&self.acp).as_ref().is_some_and(|acp| {
            let over = |turn_id: &TurnId| {
                !open.as_ref().is_some_and(|open| open.turn_id == *turn_id)
            };
            !matches!(acp.phase, Phase::Over)
                && (acp.telling || acp.holding.as_ref().is_some_and(over))
        })
    }

    /// The end of a turn that was held back, when one was told since; for a
    /// thread that waits for nothing any more.
    pub(crate) fn settled(&self) -> Option<AcpOrder> {
        loop {
            let signal = lock(&self.acp).as_mut()?.signals.try_recv().ok()?;
            if let Some(order) = self.take_step(Step::Signal(signal)) {
                return Some(order);
            }
        }
    }

    /// `wait`, while a swap opens its session and nothing else takes what it
    /// waits for; never ready otherwise. Cancel-safe when `wait` is.
    pub(crate) async fn while_opening<T>(&self, wait: impl Future<Output = T>) -> T {
        let mut wait = pin!(wait);
        std::future::poll_fn(|cx| {
            if self.opens_swap() {
                wait.as_mut().poll(cx)
            } else {
                Poll::Pending
            }
        })
        .await
    }

    /// Whether the agent opened a session here before, or has one now.
    pub(crate) fn opened_once(&self) -> bool {
        self.phase_is(|phase| !matches!(phase, Phase::Opening(None)))
    }

    /// A swap waits for the session that is being opened.
    pub(crate) fn opens_swap(&self) -> bool {
        self.phase_is(|phase| matches!(phase, Phase::Opening(Some(_))))
    }

    /// [`Self::opens_swap`], of the session the conversation goes back to.
    pub(crate) fn goes_back(&self) -> bool {
        self.phase_is(|phase| matches!(phase, Phase::Opening(Some(opening)) if opening.again))
    }

    pub(crate) fn is_releasing(&self) -> bool {
        self.phase_is(|phase| matches!(phase, Phase::Closing { .. }))
    }

    fn is_released(&self) -> bool {
        self.phase_is(|phase| matches!(phase, Phase::Released))
    }

    /// How long a released connection may still wait for its next session.
    pub(crate) fn released_until(&self) -> Instant {
        let since = lock(&self.acp).as_ref().map(|acp| acp.since);
        since.unwrap_or_else(Instant::now) + RELEASED_GRACE
    }

    // ── Release ─────────────────────────────────────────────────────────

    /// The process ends for `order`: from here on the open turn waits, or
    /// ended, as it says, and the requests are withdrawn.
    pub(crate) fn begin_release(&self, order: ReleaseOrder) {
        let ReleaseOrder {
            end,
            withdraw,
            reply,
        } = order;
        self.leave_turn(end);
        let withdrawn = self.requests.end_session(withdraw).len();
        if let Some(acp) = lock(&self.acp).as_mut() {
            acp.phase = Phase::Closing { reply, withdrawn };
            // Nothing more comes of it.
            acp.attempt = None;
        }
    }

    /// The process ended, or was given up on: the connection stands without a
    /// session, and whoever released it goes on. `mode` is the one it was in.
    pub(crate) fn released(&self, mode: Option<String>) {
        // Work it left running in the background ended with it.
        for item_id in self.unfinished_items() {
            let status = ItemStatus::Cancelled;
            let event = AgentEvent::ItemClose { item_id, status };
            self.published.emit(self.current(), event);
        }
        let previous = self.running_session(mode);
        let mut acp = lock(&self.acp);
        let Some(acp) = acp.as_mut() else { return };
        let (reply, withdrawn) = match std::mem::replace(&mut acp.phase, Phase::Released) {
            Phase::Closing { reply, withdrawn } => (reply, withdrawn),
            other => {
                acp.phase = other;
                return;
            }
        };
        acp.since = Instant::now();
        // One that didn't open leaves the session before it to go back to.
        acp.previous = acp.previous.take().or(previous);
        let _ = reply.send(ReleasedSession {
            withdrawn_requests: u32::try_from(withdrawn).unwrap_or(u32::MAX),
            previous: acp.previous.clone(),
        });
    }

    fn release_again(&self, order: ReleaseOrder) {
        self.turns.session_ended(order.end);
        let mut acp = lock(&self.acp);
        let Some(acp) = acp.as_mut() else { return };
        acp.since = Instant::now();
        let _ = order.reply.send(ReleasedSession {
            withdrawn_requests: 0,
            previous: acp.previous.clone(),
        });
    }

    /// The session as it is now (a fork may have replaced the one opened),
    /// with the options set since. An agent that has other options doesn't
    /// list its `mode` among them.
    fn running_session(&self, mode: Option<String>) -> Option<SessionSwap> {
        let (options, current) = self.published.read(|transcript| {
            let session = transcript.session();
            (
                session.options.clone().unwrap_or_default(),
                session.session_id.clone(),
            )
        });
        let acp = lock(&self.acp);
        let acp = acp.as_ref()?;
        let mut swap = acp.on.clone();
        swap.boundary = None;
        let own = &mut swap.initial_options;
        let is_mode = |id: &str| id == MODE_OPTION_ID;
        let asked = acp.picked.contains(MODE_OPTION_ID) || own.iter().any(|own| is_mode(&own.id));
        let listed = options.iter().any(|option| is_mode(&option.id));
        if let Some(mode) = mode.filter(|_| asked && !listed) {
            own.retain(|own| !is_mode(&own.id));
            own.push(InitialOption {
                id: MODE_OPTION_ID.to_owned(),
                value: OptionValue::String(mode),
            });
        }
        carry_options(options, &acp.picked, own);
        // One nothing was said in is saved nowhere.
        if swap.session != SessionTarget::New || acp.prompted {
            swap.session = SessionTarget::Resume {
                session_id: current?,
                store: None,
            };
        }
        Some(swap)
    }

    // ── Open ────────────────────────────────────────────────────────────

    fn begin_open(
        &self,
        swap: SessionSwap,
        reply: oneshot::Sender<Result<SwappedSession, OpenSessionError>>,
    ) -> Option<AcpOrder> {
        if !self.is_released() {
            let _ = reply.send(Err(ReconnectError::NotReleased.into()));
            return None;
        }
        let fence = self.current();
        self.turns.set_fence(fence);
        self.requests.begin_session(fence);
        let mut acp = lock(&self.acp);
        let acp = acp.as_mut()?;
        let again = acp.previous.as_ref().is_some_and(|previous| {
            previous.launch == swap.launch && previous.session == swap.session
        });
        let opening = Box::new(swap.clone());
        acp.phase = Phase::Opening(Some(Box::new(OpeningSwap { swap, again, reply })));
        Some(AcpOrder::Open(opening))
    }

    /// The agent opened its session `session_id`, and `options` became of what
    /// it was to open with.
    pub(crate) fn opened(&self, session_id: &str, options: Vec<InitialOptionResult>) {
        let fence = self.current();
        let (event, reply) = {
            let mut acp = lock(&self.acp);
            let Some(acp) = acp.as_mut() else { return };
            let opening = match std::mem::replace(&mut acp.phase, Phase::Open) {
                Phase::Opening(opening) => opening,
                // Another session of the same process (a fork).
                other => {
                    acp.phase = other;
                    return;
                }
            };
            let Some(opening) = opening else { return };
            let OpeningSwap { swap, reply, .. } = *opening;
            let segment = std::mem::replace(&mut acp.on, swap).segment;
            let boundary = acp.on.boundary.take();
            acp.previous = None;
            acp.prompted = false;
            let event = (acp.on.segment != segment)
                .then(|| segment_event(boundary, &acp.on.segment, &mut acp.boundary))
                .flatten();
            (event, reply)
        };
        if let Some(event) = event {
            self.published.emit(fence, event);
        }
        let _ = reply.send(Ok(SwappedSession {
            fence,
            session_id: session_id.to_owned(),
            initial_options: options,
        }));
    }

    /// The session of the swap didn't open, and its process is gone: the
    /// connection is released as before.
    pub(crate) fn refuse_open(&self, error: AcpError) {
        self.leave_turn(SessionEnd::Continued);
        self.requests.end_session(CancelCause::SessionEnded);
        let mut acp = lock(&self.acp);
        let Some(acp) = acp.as_mut() else { return };
        match std::mem::replace(&mut acp.phase, Phase::Released) {
            Phase::Opening(Some(opening)) => {
                acp.since = Instant::now();
                let _ = opening.reply.send(Err(OpenSessionError::Agent(error)));
            }
            other => acp.phase = other,
        }
    }

    /// The options the session was to open with.
    pub(crate) fn wanted_options(&self) -> Vec<InitialOption> {
        match lock(&self.acp).as_ref().map(|acp| &acp.phase) {
            Some(Phase::Opening(Some(opening))) => opening.swap.initial_options.clone(),
            _ => Vec::new(),
        }
    }

    /// The option `id` was set on this connection: the next session opens with
    /// it as it is then.
    pub(crate) fn note_picked(&self, id: &str) {
        if let Some(acp) = lock(&self.acp).as_mut() {
            acp.picked.insert(id.to_owned());
        }
    }

    // ── The turn ────────────────────────────────────────────────────────

    /// `input` goes to the agent for the open turn, word for word.
    pub(crate) fn note_input(&self, input: Vec<crate::acp::types::PromptInputBlock>) {
        let Some(open) = self.turns.status().open else {
            return;
        };
        {
            let mut acp = lock(&self.acp);
            let Some(acp) = acp.as_mut() else { return };
            acp.prompted = true;
        }
        if let Some(sent) = open.dispatch {
            self.note_dispatch(&Dispatch {
                op_id: sent.op_id,
                turn: open.turn,
                input,
            });
        }
    }

    fn start_attempt(&self, order: AttemptOrder) -> Option<Dispatch> {
        // Dropped, it says that no session is open.
        if self.is_released() {
            return None;
        }
        let AttemptOrder {
            dispatch,
            mut reply,
        } = order;
        if let Err(failure) = self.admit_attempt(&dispatch.turn) {
            reply.send(DispatchOutcome::Rejected { failure });
            return None;
        }
        reply.writing = true;
        let mut acp = lock(&self.acp);
        let acp = acp.as_mut()?;
        acp.attempt = Some((dispatch.op_id.clone(), reply));
        acp.holding = None;
        Some(dispatch)
    }

    /// The running attempt failed on `failure`, which is looked at before
    /// anybody hears of it: `end` waits for what becomes of the turn.
    /// `refused`: nothing came of the prompt.
    pub(crate) fn hold_end(&self, end: HeldEnd, failure: Failure, refused: bool) {
        let turn = end.turn.clone();
        if let Some(acp) = lock(&self.acp).as_mut() {
            acp.holding = Some(turn.turn_id.clone());
            acp.held.push(end);
        }
        let sent = self.turns.status().open.and_then(|open| open.dispatch);
        match sent.filter(|sent| refused && sent.outcome.is_none()) {
            Some(sent) => {
                let outcome = DispatchOutcome::Rejected { failure };
                self.turns.record_dispatch(&sent.op_id, &turn, outcome);
            }
            None => self.turns.turn_ended(
                self.current(),
                TurnEnd {
                    turn,
                    stop_reason: StopReason::Error,
                    failure: Some(failure),
                },
            ),
        }
    }

    /// The open turn loses the process that works on it, and ends or waits as
    /// `end` says. One the agent started itself is nobody's to carry on.
    fn leave_turn(&self, end: SessionEnd) {
        let open = self.turns.status().open;
        let own = open.as_ref().is_some_and(|open| open.origin == TurnOrigin::Agent);
        if let (Some(open), Some(acp)) = (open, lock(&self.acp).as_mut()) {
            acp.holding = Some(open.turn.turn_id);
        }
        self.turns.session_ended(if own {
            SessionEnd::Closed { failure: None }
        } else {
            end
        });
    }

    /// A turn is open that no process works on: it waits to go on, or for its
    /// end to be told.
    pub(crate) fn holds_turn(&self) -> bool {
        lock(&self.acp).as_ref().is_some_and(|acp| acp.holding.is_some())
    }
}
