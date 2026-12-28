//! codex driver: `turn` (task D2).
//!
//! The root thread's turns as the TurnController needs them (DESIGN §2.2,
//! §16.3, §16.9):
//!
//! - **Dispatch grading.** A `turn/start` answered with a turn is
//!   `Admitted` and binds that native turn to the dispatch; the prompt's
//!   user-message echo (`clientId` = the dispatch's op id, sent as
//!   `clientUserMessageId`; the turn's first user message when Codex leaves
//!   `clientId` null) makes it `Accepted`, at once when it comes within
//!   [`ECHO_WAIT`], later through `dispatch_update`. Frames of a native turn
//!   nobody bound yet belong to the oldest dispatch without one, so a
//!   `turn/completed` that beats the `turn/start` response ends the right
//!   turn. A response names the turn of the dispatch it answers, also when
//!   the host has given that one up and sent the next. A turn that Codex says
//!   goes back to an earlier one (`rootTurnId`, a sub-agent's end woke it) is
//!   no dispatch's, unless a prompt sent meanwhile went into it: then its
//!   answer or its echo names that turn ([`Turns::adopt`]). Nor is one the
//!   driver started by itself ([`Turns::starts_own`]).
//! - **Turn ends.** `turn/completed` ends the native turn once ([`Turns::end`]
//!   ignores repeats): `completed` → `end_turn`, `interrupted` → `cancelled`,
//!   `failed` → `error` with D3's classification
//!   (`limits`, applied by the caller). A thread that goes
//!   `systemError` stops its turn: the turn ends `error` when no
//!   `turn/completed` follows within [`SYSTEM_ERROR_GRACE`]. One whose thread
//!   goes idle without it is looked up after [`IDLE_GRACE`].
//! - **Steers** join the running turn only with its settings and while no
//!   approval of it is open; otherwise the shell queues a prompt
//!   (`PromptRequired`).

use std::collections::VecDeque;
use std::time::Duration;

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{Failure, FailureClass, ItemStatus, StopReason};

use super::session::Settings;
use super::types::{ImageInput, TurnStatus, UserInput};
use crate::driver::{TurnEnd, TurnRef};

/// How long `prompt` waits for the user-message echo after the `turn/start`
/// response before it returns `Admitted`.
pub const ECHO_WAIT: Duration = Duration::from_secs(2);
/// How long a turn whose thread went `systemError` waits for its
/// `turn/completed` before it is ended as failed.
pub const SYSTEM_ERROR_GRACE: Duration = Duration::from_secs(2);
/// How long a turn whose thread went idle waits for its `turn/completed`
/// before Codex is asked about it.
pub const IDLE_GRACE: Duration = Duration::from_secs(2);

/// One native turn of the root thread.
#[derive(Debug, Clone)]
pub struct NativeTurn {
    pub id: String,
    /// The contract turn; `None` when the controller had no turn for it (the
    /// activity belongs to the turn already running).
    pub turn: Option<TurnRef>,
    /// The dispatch it carries.
    pub op_id: Option<String>,
    /// A review that hasn't begun: an error now is its end
    /// ([`Turns::fail_review`]).
    pub review: bool,
    /// The dispatch's echo came.
    pub echoed: bool,
    /// `prompt` returned `Admitted`: the echo goes as `dispatch_update`.
    pub admitted: bool,
    /// The settings it runs with (steers must match).
    pub settings: Settings,
    /// Steers sent into it, waiting for their echo.
    pub steers: VecDeque<String>,
    /// The native ids of the user messages it showed so far.
    pub user_messages: Vec<String>,
    /// A failure an `error{willRetry: false}` reported.
    pub failure: Option<Failure>,
    /// The thread went `systemError` while it ran.
    pub system_error: bool,
    /// A retry status is showing (`session.patch.retry`).
    pub retrying: bool,
    /// An interrupt was sent and Codex hasn't answered it.
    pub interrupting: bool,
    pub ended: bool,
    /// How it ended while it carried no dispatch: the answer to a prompt that
    /// went into it may still come ([`Turns::take_end`]).
    own_end: Option<(StopReason, Option<Failure>)>,
}

impl NativeTurn {
    pub fn new(id: &str, turn: Option<TurnRef>, op_id: Option<String>, settings: Settings) -> Self {
        Self {
            id: id.to_owned(),
            turn,
            op_id,
            review: false,
            echoed: false,
            admitted: false,
            settings,
            steers: VecDeque::new(),
            user_messages: Vec::new(),
            failure: None,
            system_error: false,
            retrying: false,
            interrupting: false,
            ended: false,
            own_end: None,
        }
    }

    /// Open, and nothing else is about to end it: a stop has its own rules
    /// (`stop_verdict`), and so has a system error.
    pub fn awaits_end(&self) -> bool {
        !self.ended && !self.interrupting && !self.system_error
    }
}

/// A prompt in flight.
#[derive(Debug, Clone)]
pub struct Dispatching {
    pub op_id: String,
    pub turn: TurnRef,
    pub settings: Settings,
    /// It is a review (`review/start`).
    pub review: bool,
    /// The native turn it was bound to, once one was.
    pub native: Option<String>,
    /// `cancel` came before a native turn was bound: interrupt it once it
    /// is (a frame or the `turn/start` response names it,
    /// [`Turns::take_cancel`]).
    pub cancel: bool,
}

/// What a user message echoed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Echo {
    /// The turn's prompt: report `Accepted` (as an update when `prompt`
    /// returned `Admitted` already).
    Prompt {
        op_id: String,
        turn: TurnRef,
        late: bool,
    },
    /// A steer the turn consumed.
    Steer(String),
    None,
}

/// Where a frame of a native turn belongs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// The driver knows the turn.
    Known,
    /// It was unknown and now carries a dispatch in flight.
    Bound,
    /// Unknown with no dispatch waiting for one: the agent started it; ask
    /// the controller for a turn.
    Agent,
}

/// The root thread's turns.
#[derive(Debug, Default)]
pub struct Turns {
    turns: Vec<NativeTurn>,
    /// The dispatches in flight, oldest first. More than one when a stopped
    /// one's `turn/start` is still unanswered as the next is sent.
    pub dispatching: Vec<Dispatching>,
    /// The error of a review that never began, which Codex reports again as
    /// the next turn's.
    review_error: Option<String>,
    /// The `turn/start` nobody dispatched, until its turn is known.
    own_start: Option<OwnStart>,
}

/// A turn the driver started by itself (`ended`), which isn't known yet.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnStart {
    /// Codex hasn't answered.
    Sent,
    /// Codex named the turn.
    Named(String),
}

impl Turns {
    pub fn get(&self, native: &str) -> Option<&NativeTurn> {
        self.turns.iter().find(|turn| turn.id == native)
    }

    pub fn get_mut(&mut self, native: &str) -> Option<&mut NativeTurn> {
        self.turns.iter_mut().find(|turn| turn.id == native)
    }

    /// The running native turn (the newest not ended).
    pub fn active(&self) -> Option<&NativeTurn> {
        self.turns.iter().rev().find(|turn| !turn.ended)
    }

    pub fn active_mut(&mut self) -> Option<&mut NativeTurn> {
        self.turns.iter_mut().rev().find(|turn| !turn.ended)
    }

    /// The newest native turn, ended or not.
    pub fn latest(&self) -> Option<&NativeTurn> {
        self.turns.last()
    }

    /// The model sent with the newest turn that carried one.
    pub fn latest_model(&self) -> Option<String> {
        self.turns
            .iter()
            .rev()
            .find_map(|turn| turn.settings.model.clone())
    }

    /// Every native turn not ended.
    pub fn open(&self) -> Vec<String> {
        self.turns
            .iter()
            .filter(|turn| !turn.ended)
            .map(|turn| turn.id.clone())
            .collect()
    }

    /// Every native turn whose own end alone closes it
    /// ([`NativeTurn::awaits_end`]).
    pub fn awaiting_end(&self) -> Vec<String> {
        self.turns
            .iter()
            .filter(|turn| turn.awaits_end())
            .map(|turn| turn.id.clone())
            .collect()
    }

    /// The contract turn of a native one.
    pub fn turn_ref(&self, native: &str) -> Option<TurnRef> {
        self.get(native).and_then(|turn| turn.turn.clone())
    }

    /// Who owns a frame of `native`; binds an unknown turn to the oldest
    /// dispatch in flight that has none, unless Codex started it by itself
    /// (`woken`), or the driver did.
    pub fn owner(&mut self, native: &str, woken: bool) -> Owner {
        if self.get(native).is_some() {
            return Owner::Known;
        }
        if !woken && !self.is_own_start(native) && self.bind(native, |_| true) {
            Owner::Bound
        } else {
            Owner::Agent
        }
    }

    /// The driver is about to start a turn no dispatch asked for. A prompt
    /// sent before Codex names it may go into it, and is told then
    /// ([`Self::adopt`]).
    pub fn starts_own(&mut self) {
        self.own_start = Some(OwnStart::Sent);
    }

    /// Codex answered that start with `native`, or refused it.
    pub fn own_started(&mut self, native: Option<&str>) {
        self.own_start = native
            .filter(|native| self.get(native).is_none())
            .map(|native| OwnStart::Named(native.to_owned()));
    }

    /// Whether the unknown turn `native` is the one the driver started: the
    /// next after its start, until Codex has named it.
    fn is_own_start(&mut self, native: &str) -> bool {
        let own = match &self.own_start {
            Some(OwnStart::Sent) => true,
            Some(OwnStart::Named(named)) => named == native,
            None => false,
        };
        if own {
            self.own_start = None;
        }
        own
    }

    /// Bind the new turn `native` to the oldest dispatch without one that
    /// `takes` it.
    fn bind(&mut self, native: &str, takes: impl Fn(&Dispatching) -> bool) -> bool {
        let dispatch = self
            .dispatching
            .iter_mut()
            .find(|dispatch| dispatch.native.is_none() && takes(dispatch));
        let Some(dispatch) = dispatch else {
            return false;
        };
        dispatch.native = Some(native.to_owned());
        let mut turn = NativeTurn::new(
            native,
            Some(dispatch.turn.clone()),
            Some(dispatch.op_id.clone()),
            dispatch.settings.clone(),
        );
        turn.review = dispatch.review;
        self.turns.push(turn);
        true
    }

    /// `native` failed with `message` (no retry). Whether that ends it: Codex
    /// reports no end of a review that failed before it began (0.179.0, as
    /// codex-acp 2.17.0 has it).
    pub fn fail_review(&mut self, native: &str, message: &str) -> bool {
        let failed = self
            .get(native)
            .is_some_and(|turn| turn.review && !turn.ended);
        if failed {
            self.review_error = Some(message.to_owned());
        }
        failed
    }

    /// Whether the error `message` of the ending turn `native` is only that
    /// of the review before it.
    pub fn take_review_error(&mut self, native: &str, message: Option<&str>) -> bool {
        let Some(turn) = self.get(native).filter(|turn| !turn.ended) else {
            return false;
        };
        let failed = turn.failure.is_some();
        let Some(leaked) = self.review_error.take() else {
            return false;
        };
        !failed && message == Some(leaked.as_str())
    }

    /// Mark the dispatches in flight that no native turn is bound to yet for
    /// interrupting.
    pub fn cancel_unbound(&mut self) {
        for dispatch in &mut self.dispatching {
            dispatch.cancel |= dispatch.native.is_none();
        }
    }

    /// The native turn just bound to a dispatch in flight, when a `cancel`
    /// waits for it; the wait is over.
    pub fn take_cancel(&mut self) -> Option<String> {
        let bound = |dispatch: &&mut Dispatching| dispatch.cancel && dispatch.native.is_some();
        let dispatch = self.dispatching.iter_mut().find(bound)?;
        dispatch.cancel = false;
        dispatch.native.clone()
    }

    /// Whether Codex left a stop unanswered: the interrupt of an open turn, or
    /// the start of one that has no name to interrupt it by, or whose
    /// interrupt still waits for the answer ([`Self::take_cancel`]).
    pub fn stop_unanswered(&self) -> bool {
        let unnamed = |dispatch: &Dispatching| dispatch.native.is_none() || dispatch.cancel;
        let interrupting = |turn: &NativeTurn| turn.interrupting && !turn.ended;
        self.dispatching.iter().any(unnamed) || self.turns.iter().any(interrupting)
    }

    /// Record a turn the agent started (`turn` from the controller).
    pub fn agent_turn(&mut self, native: &str, turn: Option<TurnRef>, settings: Settings) {
        if self.get(native).is_none() {
            self.turns.push(NativeTurn::new(native, turn, None, settings));
        }
    }

    /// The response to the dispatch `op_id` named `native`: bind it unless a
    /// frame did already.
    pub fn bind_response(&mut self, op_id: &str, native: &str) {
        if self.get(native).is_none() {
            self.bind(native, |dispatch| dispatch.op_id == op_id);
        } else {
            self.adopt(op_id, native);
        }
    }

    /// The prompt of the dispatch `op_id` went into `native`, a turn that runs
    /// without one: what comes of it now is the prompt's, its end too. A
    /// contract turn it had was closed to make room for the prompt.
    fn adopt(&mut self, op_id: &str, native: &str) {
        let dispatch = self
            .dispatching
            .iter_mut()
            .find(|dispatch| dispatch.op_id == op_id && dispatch.native.is_none());
        let turn = self
            .turns
            .iter_mut()
            .find(|turn| turn.id == native && turn.op_id.is_none());
        if let (Some(dispatch), Some(turn)) = (dispatch, turn) {
            dispatch.native = Some(native.to_owned());
            turn.turn = Some(dispatch.turn.clone());
            turn.op_id = Some(dispatch.op_id.clone());
            turn.settings = dispatch.settings.clone();
        }
    }

    /// A user message of `native` came (`item_id` its native id,
    /// `client_id` its `clientId`). `None` when it came before (its
    /// started and completed frames).
    pub fn user_message(
        &mut self,
        native: &str,
        item_id: &str,
        client_id: Option<&str>,
    ) -> Option<Echo> {
        if let Some(op_id) = client_id {
            self.adopt(op_id, native);
        }
        let turn = self.get_mut(native)?;
        if turn.user_messages.iter().any(|seen| seen == item_id) {
            return None;
        }
        turn.user_messages.push(item_id.to_owned());
        Some(turn_echo(turn, client_id))
    }

    /// End `native` once: its contract turn, when it has one and wasn't
    /// ended before.
    pub fn end(&mut self, native: &str) -> Option<Option<TurnRef>> {
        let turn = self.get_mut(native)?;
        if turn.ended {
            return None;
        }
        turn.ended = true;
        Some(turn.turn.clone())
    }

    /// `native` ended so: keep it for a prompt that may turn out to have gone
    /// into it.
    pub fn keep_end(&mut self, native: &str, stop: StopReason, failure: Option<Failure>) {
        if let Some(turn) = self.get_mut(native).filter(|turn| turn.op_id.is_none()) {
            turn.own_end = Some((stop, failure));
        }
    }

    /// The end of the prompt whose answer named `native` only after that had
    /// ended.
    pub fn take_end(&mut self, native: &str) -> Option<TurnEnd> {
        let native = self.get_mut(native).filter(|turn| turn.op_id.is_some())?;
        let turn = native.turn.clone()?;
        let (stop_reason, failure) = native.own_end.take()?;
        Some(TurnEnd {
            turn,
            stop_reason,
            failure,
        })
    }

    /// Forget `natives` (reverted).
    pub fn forget(&mut self, natives: &[String]) {
        self.turns.retain(|turn| !natives.contains(&turn.id));
    }
}

/// What a new user message of `turn` echoes.
fn turn_echo(turn: &mut NativeTurn, client_id: Option<&str>) -> Echo {
    let first = turn.user_messages.len() == 1;
    let prompt = match (client_id, turn.op_id.as_deref()) {
        (Some(client), Some(op_id)) => client == op_id,
        (None, Some(_)) => first,
        _ => false,
    };
    if prompt && !turn.echoed {
        turn.echoed = true;
        return match (turn.op_id.clone(), turn.turn.clone()) {
            (Some(op_id), Some(turn_ref)) => Echo::Prompt {
                op_id,
                turn: turn_ref,
                late: turn.admitted,
            },
            _ => Echo::None,
        };
    }
    if prompt {
        return Echo::None;
    }
    let steer = match client_id {
        Some(client) => turn
            .steers
            .iter()
            .position(|op_id| op_id == client)
            .and_then(|at| turn.steers.remove(at)),
        None => turn.steers.pop_front(),
    };
    steer.map_or(Echo::None, Echo::Steer)
}

/// How a `turn/completed` ends the contract turn; `error` is the turn's
/// error as D3's `limits::classify_turn_error` read it.
pub fn stop_of(
    status: &TurnStatus,
    error: Option<Failure>,
    turn: Option<&NativeTurn>,
) -> (StopReason, Option<Failure>) {
    let stored = turn.and_then(|turn| turn.failure.clone());
    let system_error = turn.is_some_and(|turn| turn.system_error);
    match status {
        TurnStatus::Completed if system_error => (
            StopReason::Error,
            Some(stored.unwrap_or_else(system_error_failure)),
        ),
        TurnStatus::Completed => (StopReason::EndTurn, None),
        TurnStatus::Interrupted => (StopReason::Cancelled, None),
        TurnStatus::Failed => {
            let failure = error
                .or(stored)
                .unwrap_or_else(|| Failure::new(FailureClass::Other, "the turn failed"));
            (StopReason::Error, Some(failure))
        }
        TurnStatus::InProgress | TurnStatus::Unknown(_) => (StopReason::Other, None),
    }
}

/// What a turn's open items close as when it ends with `stop`.
pub fn settle_status(stop: StopReason) -> ItemStatus {
    match stop {
        StopReason::EndTurn => ItemStatus::Completed,
        StopReason::Cancelled | StopReason::Superseded => ItemStatus::Cancelled,
        _ => ItemStatus::Failed,
    }
}

/// The failure of a turn whose thread went `systemError` without saying
/// more.
pub fn system_error_failure() -> Failure {
    Failure::new(
        FailureClass::Other,
        "codex app-server stopped the thread with a system error",
    )
}

/// A dispatch's blocks as Codex input.
pub fn prompt_input(blocks: &[PromptInputBlock]) -> Vec<UserInput> {
    blocks.iter().filter_map(input_of).collect()
}

fn input_of(block: &PromptInputBlock) -> Option<UserInput> {
    match block {
        PromptInputBlock::Text { text } => Some(UserInput::text(text.clone())),
        PromptInputBlock::Image {
            data, mime_type, ..
        } => Some(image(mime_type, data)),
        PromptInputBlock::Resource {
            uri,
            mime_type,
            text,
            blob,
        } => match (text, blob, mime_type) {
            (Some(text), _, _) => Some(UserInput::text(format!(
                "<context ref=\"{uri}\">\n{text}\n</context>"
            ))),
            (None, Some(blob), Some(mime)) if mime.starts_with("image/") => {
                Some(image(mime, blob))
            }
            _ => Some(UserInput::text(uri.clone())),
        },
        PromptInputBlock::ResourceLink { uri, name, .. } => {
            Some(UserInput::text(format!("[@{name}]({uri})")))
        }
    }
}

fn image(mime_type: &str, data: &str) -> UserInput {
    UserInput::Image(ImageInput {
        url: Some(format!("data:{mime_type};base64,{data}")),
        file_id: None,
        detail: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::TurnId;

    fn turn_ref(id: &str) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt: 1,
        }
    }

    fn dispatching(op_id: &str, turn: &str) -> Dispatching {
        Dispatching {
            op_id: op_id.to_owned(),
            turn: turn_ref(turn),
            settings: Settings::default(),
            review: false,
            native: None,
            cancel: false,
        }
    }

    #[test]
    fn an_unknown_turn_binds_to_the_dispatch_in_flight_once() {
        let mut turns = Turns {
            dispatching: vec![dispatching("op-1", "t1")],
            ..Turns::default()
        };
        assert_eq!(turns.owner("n1", false), Owner::Bound);
        assert_eq!(turns.owner("n1", false), Owner::Known);
        // The dispatch has its turn: a second unknown one is the agent's.
        assert_eq!(turns.owner("n2", false), Owner::Agent);
        assert_eq!(turns.turn_ref("n1"), Some(turn_ref("t1")));
    }

    /// Codex woke up by itself while the prompt was on its way: that turn is
    /// not the prompt's, unless the prompt went into it.
    #[test]
    fn a_turn_codex_woke_up_for_takes_a_prompt_only_when_told() {
        let turns = || {
            let mut turns = Turns {
                dispatching: vec![dispatching("op-1", "t1")],
                ..Turns::default()
            };
            assert_eq!(turns.owner("woken", true), Owner::Agent);
            // The conversation's turn is the prompt's already.
            turns.agent_turn("woken", None, Settings::default());
            assert_eq!(turns.turn_ref("woken"), None);
            turns
        };

        let mut apart = turns();
        assert_eq!(apart.end("woken"), Some(None));
        apart.bind_response("op-1", "n1");
        assert_eq!(apart.turn_ref("n1"), Some(turn_ref("t1")));

        let mut answered = turns();
        answered.bind_response("op-1", "woken");
        let mut echoed = turns();
        let echo = echoed.user_message("woken", "m1", Some("op-1"));
        assert!(matches!(echo, Some(Echo::Prompt { .. })), "{echo:?}");
        for mut turns in [answered, echoed] {
            assert_eq!(turns.dispatching[0].native.as_deref(), Some("woken"));
            assert_eq!(turns.end("woken"), Some(Some(turn_ref("t1"))));
        }
    }

    /// The driver started a turn, and a prompt went out before Codex said
    /// which: it isn't the prompt's, unless the prompt went into it.
    #[test]
    fn a_turn_the_driver_started_takes_a_prompt_only_when_told() {
        let started = |named_first: bool| {
            let mut turns = Turns::default();
            turns.starts_own();
            turns.dispatching.push(dispatching("op-1", "t1"));
            if named_first {
                turns.own_started(Some("own"));
            }
            assert_eq!(turns.owner("own", false), Owner::Agent);
            turns.agent_turn("own", None, Settings::default());
            turns.own_started(Some("own"));
            assert_eq!(turns.turn_ref("own"), None);
            turns
        };
        for named_first in [true, false] {
            let mut apart = started(named_first);
            assert_eq!(apart.end("own"), Some(None));
            // The next one is the prompt's.
            assert_eq!(apart.owner("n1", false), Owner::Bound);
            assert_eq!(apart.turn_ref("n1"), Some(turn_ref("t1")));

            let mut joined = started(named_first);
            joined.bind_response("op-1", "own");
            assert_eq!(joined.end("own"), Some(Some(turn_ref("t1"))));
            assert_eq!(joined.take_end("own"), None);

            // It ended before the answer that names it was read.
            let mut late = started(named_first);
            assert_eq!(late.end("own"), Some(None));
            late.keep_end("own", StopReason::EndTurn, None);
            assert_eq!(late.take_end("own"), None);
            late.bind_response("op-1", "own");
            let end = TurnEnd {
                turn: turn_ref("t1"),
                stop_reason: StopReason::EndTurn,
                failure: None,
            };
            assert_eq!(late.take_end("own"), Some(end));
            assert_eq!(late.take_end("own"), None);
        }

        let mut refused = Turns::default();
        refused.starts_own();
        refused.own_started(None);
        refused.dispatching.push(dispatching("op-1", "t1"));
        assert_eq!(refused.owner("n1", false), Owner::Bound);
    }

    /// Stopped before the prompt had a turn, and its echo names one: the stop
    /// is still to be sent, with Codex's answer.
    #[test]
    fn a_stop_waits_for_the_answer_also_when_an_echo_came_first() {
        let mut turns = Turns {
            dispatching: vec![dispatching("op-1", "t1")],
            ..Turns::default()
        };
        turns.agent_turn("woken", None, Settings::default());
        turns.cancel_unbound();
        turns.user_message("woken", "m1", Some("op-1"));
        assert!(turns.stop_unanswered());
        turns.bind_response("op-1", "woken");
        assert_eq!(turns.take_cancel().as_deref(), Some("woken"));
        assert_eq!(turns.take_cancel(), None);
        assert!(!turns.stop_unanswered());
    }

    #[test]
    fn a_response_names_the_turn_of_its_own_dispatch() {
        let mut turns = Turns {
            dispatching: vec![dispatching("op-1", "t1")],
            ..Turns::default()
        };
        turns.cancel_unbound();
        assert!(turns.stop_unanswered());
        turns.dispatching.push(dispatching("op-2", "t2"));
        turns.bind_response("op-2", "n2");
        assert_eq!(turns.take_cancel(), None);
        // The stopped one's answer comes last.
        turns.bind_response("op-1", "n1");
        assert_eq!(turns.turn_ref("n1"), Some(turn_ref("t1")));
        assert_eq!(turns.turn_ref("n2"), Some(turn_ref("t2")));
        assert_eq!(turns.take_cancel().as_deref(), Some("n1"));
        assert!(!turns.stop_unanswered());
    }

    #[test]
    fn a_review_that_never_began_ends_with_its_error_once() {
        let mut turns = Turns {
            dispatching: vec![Dispatching {
                review: true,
                ..dispatching("op-1", "t1")
            }],
            ..Turns::default()
        };
        assert_eq!(turns.owner("n1", false), Owner::Bound);
        assert!(turns.fail_review("n1", "no such branch"));
        turns.end("n1");
        assert!(!turns.fail_review("n1", "no such branch"));

        // Codex says it again about the next turn, which did not fail.
        turns.agent_turn("n2", None, Settings::default());
        assert!(!turns.fail_review("n2", "no such branch"));
        assert!(turns.take_review_error("n2", Some("no such branch")));
        assert!(!turns.take_review_error("n2", Some("no such branch")));
    }

    #[test]
    fn the_prompt_echo_is_the_correlated_or_first_user_message() {
        let mut turns = Turns {
            dispatching: vec![dispatching("op-1", "t1")],
            ..Turns::default()
        };
        turns.bind_response("op-1", "n1");
        assert_eq!(
            turns.user_message("n1", "u0", Some("someone-else")),
            Some(Echo::None)
        );
        assert_eq!(
            turns.user_message("n1", "u1", Some("op-1")),
            Some(Echo::Prompt {
                op_id: "op-1".to_owned(),
                turn: turn_ref("t1"),
                late: false,
            })
        );
        // Its completion is the same message.
        assert_eq!(turns.user_message("n1", "u1", Some("op-1")), None);

        let mut nulls = Turns {
            dispatching: vec![dispatching("op-2", "t2")],
            ..Turns::default()
        };
        nulls.bind_response("op-2", "n2");
        nulls.get_mut("n2").expect("bound").admitted = true;
        assert!(matches!(
            nulls.user_message("n2", "u1", None),
            Some(Echo::Prompt { late: true, .. })
        ));
        nulls
            .get_mut("n2")
            .expect("bound")
            .steers
            .push_back("op-3".to_owned());
        assert_eq!(
            nulls.user_message("n2", "u2", None),
            Some(Echo::Steer("op-3".to_owned()))
        );
    }

    #[test]
    fn a_turn_ends_once() {
        let mut turns = Turns {
            dispatching: vec![dispatching("op-1", "t1")],
            ..Turns::default()
        };
        turns.bind_response("op-1", "n1");
        assert_eq!(turns.end("n1"), Some(Some(turn_ref("t1"))));
        assert_eq!(turns.end("n1"), None);
        assert_eq!(turns.end("unknown"), None);
        assert!(turns.active().is_none());
    }

    #[test]
    fn turn_statuses_map_to_stop_reasons() {
        assert_eq!(
            stop_of(&TurnStatus::Completed, None, None),
            (StopReason::EndTurn, None)
        );
        assert_eq!(
            stop_of(&TurnStatus::Interrupted, None, None).0,
            StopReason::Cancelled
        );
        let (stop, failure) = stop_of(&TurnStatus::Failed, None, None);
        assert_eq!(stop, StopReason::Error);
        assert!(failure.is_some());
        let mut errored = NativeTurn::new("n1", None, None, Settings::default());
        errored.system_error = true;
        assert_eq!(
            stop_of(&TurnStatus::Completed, None, Some(&errored)).0,
            StopReason::Error
        );
    }

    #[test]
    fn prompt_blocks_become_codex_input() {
        let input = prompt_input(&[
            PromptInputBlock::Text {
                text: "hi".to_owned(),
            },
            PromptInputBlock::Image {
                data: "AAAA".to_owned(),
                mime_type: "image/png".to_owned(),
                uri: None,
            },
        ]);
        assert_eq!(input[0], UserInput::text("hi"));
        match &input[1] {
            UserInput::Image(image) => {
                assert_eq!(image.url.as_deref(), Some("data:image/png;base64,AAAA"))
            }
            other => panic!("not an image: {other:?}"),
        }
    }
}
