//! The scenario list, as data. `harness::run` plays a scenario against a
//! driver in each of its process modes; `checks` judges what the host
//! recorded.

use codeg_protocol::agent::StopReason;

/// How a turn ends (scenario 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEndPath {
    /// The agent finished.
    EndTurn,
    /// The harness called `cancel` and the agent stopped.
    Cancel,
    /// The turn failed on a usage limit, so a next attempt can follow.
    Failure,
    /// The agent's process went away mid-turn.
    ProcessExit,
    /// A prompt was admitted while a turn the agent started itself was
    /// running, so Codeg closed that turn.
    Superseded,
}

impl TurnEndPath {
    pub const ALL: [Self; 5] = [
        Self::EndTurn,
        Self::Cancel,
        Self::Failure,
        Self::ProcessExit,
        Self::Superseded,
    ];

    /// Whether the driver itself must report the turn's end. Codeg ends the
    /// other two: the TurnController settles an open turn when the session
    /// ends, and closes the agent's turn when it admits a prompt. A driver
    /// may still report the native end then; the controller de-duplicates.
    pub fn reported_by_driver(self) -> bool {
        !matches!(self, Self::ProcessExit | Self::Superseded)
    }

    /// Whether a turn ending this way may report `stop`.
    pub fn allows(self, stop: StopReason) -> bool {
        match self {
            Self::EndTurn => stop == StopReason::EndTurn,
            Self::Cancel => stop == StopReason::Cancelled,
            Self::Failure => stop == StopReason::Error,
            // Settled as cancelled (Pi when its stdin closes, DESIGN §16.9)
            // or as a transport failure (a crash).
            Self::ProcessExit => matches!(stop, StopReason::Cancelled | StopReason::Error),
            // The native turn winds down however the agent ends it.
            Self::Superseded => matches!(
                stop,
                StopReason::Superseded | StopReason::EndTurn | StopReason::Cancelled
            ),
        }
    }

    /// The session ends with the turn, so every request goes with it, not
    /// only the turn-scoped ones.
    pub fn ends_session(self) -> bool {
        self == Self::ProcessExit
    }
}

/// A dispatch outcome a driver must be able to report (scenario 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grade {
    /// Delivery confirmed by evidence for this operation.
    Accepted,
    /// Written but not confirmed; later evidence upgrades it to `Accepted`
    /// with the same op, turn and attempt.
    AdmittedThenAccepted,
    /// Proven not consumed: the agent refused it.
    Rejected,
    /// Sent with an older generation's fence: `Rejected` (`transport`) and
    /// never written to the agent.
    StaleFence,
    /// Handled without the model (a local command).
    Handled,
    /// Delivery unknown: never re-sent.
    Unknown,
}

impl Grade {
    pub const ALL: [Self; 6] = [
        Self::Accepted,
        Self::AdmittedThenAccepted,
        Self::Rejected,
        Self::StaleFence,
        Self::Handled,
        Self::Unknown,
    ];
}

/// One contract to check. The runner of each scenario in `harness` says
/// what it plays; `checks` says what must hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Scenario 1: a turn with a running tool call, a half-streamed tool
    /// call, a turn-scoped request and a request that outlives the turn
    /// ends this way. Before its `turn_ended`, the driver closes the tool
    /// call and retracts the half-streamed one. The turn-scoped request is
    /// withdrawn with the turn (by the broker, which needs the request to
    /// name its turn); the other one survives the turn, can still be
    /// answered, and goes when the session ends. A process that went by
    /// itself (`ProcessExit`) is reported by `exited`, once the driver has
    /// settled all that: it says nothing more after.
    TurnEnd(TurnEndPath),
    /// Scenario 2: a prompt graded this way.
    Dispatch(Grade),
    /// Scenario 3: the native protocol repeats each terminal frame, across
    /// two attempts of one turn, once late; the driver reports one
    /// `turn_ended` per `(turn_id, attempt)` and never ends the next
    /// attempt with the previous one's frame.
    RepeatedTerminalFrames,
    /// Scenario 4: the session is closed with requests open. `close`
    /// returns with the driver quiet, every request is withdrawn, and a
    /// late answer is refused: by the closed driver, and with the old fence
    /// by the next generation. The close is no exit: `exited` stays pending
    /// (held for every close of a live session, in every scenario).
    Destroy,
    /// Scenario 5: a prompt hangs in dispatch; `cancel`, `respond`,
    /// `stop_task` and `close` still return at once (DESIGN §16.8), and
    /// closing releases the hung prompt.
    StuckDispatch,
    /// Scenario 6: deltas and a close arrive for items never started (Codex
    /// rejoin replay), and a completion arrives twice (DESIGN §16.1).
    UpsertWithoutStart,
    /// Scenario 7: an optional accessor is `Some` exactly when its
    /// capability is declared (`harness::start` checks this for every
    /// session; this scenario only opens and closes one).
    CapabilityHonesty,
    /// Scenario 8: two sessions of a kind in one process mode (one pooled
    /// Codex app-server serves both); closing one leaves the other whole.
    SiblingSurvivesClose,
}

/// Every scenario every driver runs.
pub const SCENARIOS: &[Scenario] = &[
    Scenario::TurnEnd(TurnEndPath::EndTurn),
    Scenario::TurnEnd(TurnEndPath::Cancel),
    Scenario::TurnEnd(TurnEndPath::Failure),
    Scenario::TurnEnd(TurnEndPath::ProcessExit),
    Scenario::TurnEnd(TurnEndPath::Superseded),
    Scenario::Dispatch(Grade::Accepted),
    Scenario::Dispatch(Grade::AdmittedThenAccepted),
    Scenario::Dispatch(Grade::Rejected),
    Scenario::Dispatch(Grade::StaleFence),
    Scenario::Dispatch(Grade::Handled),
    Scenario::Dispatch(Grade::Unknown),
    Scenario::RepeatedTerminalFrames,
    Scenario::Destroy,
    Scenario::StuckDispatch,
    Scenario::UpsertWithoutStart,
    Scenario::CapabilityHonesty,
    Scenario::SiblingSurvivesClose,
];
