//! `RecordingHost`: ConnectionShell, the TurnController and the RequestBroker
//! as a driver sees them (`EventSink`, `TurnHandle`, `BrokerHandle`). Unlike
//! `FakeHost` it keeps one log of every call in arrival order, so a check can
//! tell what came before a turn's end, and it plays the broker's own part
//! (DESIGN §2.3): it refuses to open an id that is still open, withdraws a
//! turn's turn-scoped requests when the turn ends, and every request when
//! the session ends.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use codeg_acp::driver::{
    BrokerHandle, Dispatch, DispatchUpdate, DriverContext, EventSink, Fence, TurnEnd, TurnHandle,
    TurnHold, TurnRef,
};
use codeg_protocol::agent::{AgentEvent, CancelCause, DispatchOutcome, Request, RequestId, TurnId};

use crate::harness::eventually;

/// One entry of the log: a handle call the host accepted, or something
/// Codeg's side did.
#[derive(Debug, Clone)]
pub enum Entry {
    /// `EventSink::emit`.
    Event(AgentEvent),
    /// `BrokerHandle::open` (the broker publishes `request.open`).
    Open(Request),
    /// `BrokerHandle::open` of an id that was still open: refused.
    OpenRefused(RequestId),
    /// `BrokerHandle::withdraw`: the agent withdrew it.
    Withdraw(RequestId, CancelCause),
    /// The broker withdrew it on Codeg's side: a turn-scoped request when
    /// its turn ended, any request when the session ended.
    Settle(RequestId, CancelCause),
    /// The harness's answer won the compare-and-swap and went to `respond`.
    Resolve(RequestId),
    /// The harness's `prompt` returned.
    Dispatched {
        op_id: String,
        turn: TurnRef,
        outcome: DispatchOutcome,
    },
    AgentTurnStarted(TurnRef),
    DispatchUpdate(DispatchUpdate),
    SteerConsumed(String),
    TurnEnded(TurnEnd),
    Hold(TurnRef, Option<TurnHold>),
    /// A call with a fence other than the host's, dropped.
    Dropped(Fence),
}

impl Entry {
    /// Whether the driver made this call (rather than Codeg's side).
    pub fn is_driver_call(&self) -> bool {
        !matches!(
            self,
            Entry::Settle(..) | Entry::Resolve(_) | Entry::Dispatched { .. }
        )
    }
}

/// The handles of one connection generation.
pub struct RecordingHost {
    state: Mutex<HostState>,
}

struct HostState {
    fence: Fence,
    log: Vec<Entry>,
    /// Requests opened and not answered or withdrawn yet.
    open: BTreeMap<RequestId, Request>,
    /// Turns the agent started itself so far.
    agent_turns: u32,
}

impl HostState {
    /// Withdraw, on Codeg's side, the open requests `which` picks.
    fn settle(&mut self, cause: CancelCause, which: impl Fn(&Request) -> bool) {
        let settled: Vec<RequestId> = self
            .open
            .values()
            .filter(|&request| which(request))
            .map(|request| request.request_id.clone())
            .collect();
        for request_id in settled {
            self.open.remove(&request_id);
            self.log.push(Entry::Settle(request_id, cause));
        }
    }

    /// What the broker does when `turn_id` ends: withdraw the turn's
    /// requests that don't outlive it.
    fn settle_turn(&mut self, turn_id: &TurnId) {
        self.settle(CancelCause::TurnEnded, |request| {
            !request.outlives_turn && request.turn_id.as_ref() == Some(turn_id)
        });
    }
}

impl RecordingHost {
    pub fn new(fence: Fence) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HostState {
                fence,
                log: Vec::new(),
                open: BTreeMap::new(),
                agent_turns: 0,
            }),
        })
    }

    /// Handles for a driver of this generation.
    pub fn context(self: &Arc<Self>) -> DriverContext {
        DriverContext {
            events: self.clone(),
            turns: self.clone(),
            requests: self.clone(),
        }
    }

    pub fn fence(&self) -> Fence {
        self.lock().fence
    }

    pub fn log(&self) -> Vec<Entry> {
        self.lock().log.clone()
    }

    /// Where the next entry will go.
    pub fn cursor(&self) -> usize {
        self.lock().log.len()
    }

    /// Note what the harness's `prompt` returned.
    pub fn note_dispatch(&self, dispatch: &Dispatch, outcome: &DispatchOutcome) {
        self.lock().log.push(Entry::Dispatched {
            op_id: dispatch.op_id.clone(),
            turn: dispatch.turn.clone(),
            outcome: outcome.clone(),
        });
    }

    /// The broker's compare-and-swap for an answer: logs `Resolve` when the
    /// request was still open. A late answer resolves nothing.
    pub fn resolve(&self, request_id: &RequestId) {
        let mut state = self.lock();
        if state.open.remove(request_id).is_some() {
            state.log.push(Entry::Resolve(request_id.clone()));
        }
    }

    /// The controller admitted a prompt while the agent's own `turn` ran and
    /// closed that turn: the broker withdraws its turn-scoped requests.
    pub fn supersede(&self, turn: &TurnRef) {
        self.lock().settle_turn(&turn.turn_id);
    }

    /// The session ended (closed, or its process gone): the broker
    /// withdraws every request still open.
    pub fn end_session(&self) {
        self.lock().settle(CancelCause::SessionEnded, |_| true);
    }

    /// Wait (yielding, a bounded number of times) until `done` holds for the
    /// log. A driver that never gets there leaves it to the checks to say
    /// what is missing.
    pub async fn until(&self, done: impl Fn(&[Entry]) -> bool) {
        eventually(|| done(self.lock().log.as_slice())).await;
    }

    fn lock(&self) -> MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state when `fence` is current; otherwise the call is logged as
    /// dropped.
    fn accept(&self, fence: Fence) -> Option<MutexGuard<'_, HostState>> {
        let mut state = self.lock();
        if fence == state.fence {
            Some(state)
        } else {
            state.log.push(Entry::Dropped(fence));
            None
        }
    }

    fn record(&self, fence: Fence, entry: Entry) -> bool {
        match self.accept(fence) {
            Some(mut state) => {
                state.log.push(entry);
                true
            }
            None => false,
        }
    }
}

impl EventSink for RecordingHost {
    fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
        self.record(fence, Entry::Event(event))
    }
}

impl TurnHandle for RecordingHost {
    fn agent_turn_started(&self, fence: Fence) -> Option<TurnRef> {
        let mut state = self.accept(fence)?;
        state.agent_turns += 1;
        let turn = TurnRef {
            turn_id: TurnId::new(format!("agent-turn-{}", state.agent_turns)),
            attempt: 1,
        };
        state.log.push(Entry::AgentTurnStarted(turn.clone()));
        Some(turn)
    }

    fn dispatch_update(&self, fence: Fence, update: DispatchUpdate) {
        self.record(fence, Entry::DispatchUpdate(update));
    }

    fn steer_consumed(&self, fence: Fence, op_id: &str) {
        self.record(fence, Entry::SteerConsumed(op_id.to_string()));
    }

    fn turn_ended(&self, fence: Fence, end: TurnEnd) {
        if let Some(mut state) = self.accept(fence) {
            let turn_id = end.turn.turn_id.clone();
            state.log.push(Entry::TurnEnded(end));
            state.settle_turn(&turn_id);
        }
    }

    fn set_hold(&self, fence: Fence, turn: &TurnRef, hold: Option<TurnHold>) {
        self.record(fence, Entry::Hold(turn.clone(), hold));
    }
}

impl BrokerHandle for RecordingHost {
    fn open(&self, fence: Fence, request: Request) -> bool {
        let Some(mut state) = self.accept(fence) else {
            return false;
        };
        if state.open.contains_key(&request.request_id) {
            state.log.push(Entry::OpenRefused(request.request_id));
            return false;
        }
        state.open.insert(request.request_id.clone(), request.clone());
        state.log.push(Entry::Open(request));
        true
    }

    /// Logged whatever the request's state; the broker ignores a withdrawal
    /// of a request that already went.
    fn withdraw(&self, fence: Fence, request_id: &RequestId, cause: CancelCause) {
        if let Some(mut state) = self.accept(fence) {
            state.open.remove(request_id);
            state.log.push(Entry::Withdraw(request_id.clone(), cause));
        }
    }
}
