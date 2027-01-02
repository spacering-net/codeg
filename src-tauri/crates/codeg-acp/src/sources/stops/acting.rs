//! Acting on one stop: what becomes of it by the rules, and carrying that, or
//! an answer, out. Only whoever is alone with the conversation
//! ([`Stops::enter`]) does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, Carried, Item, ItemBody, ItemId, ItemStatus, NoticeCode,
    NoticeSeverity, OutReason, PickOutcome, PickReason, StopAction, WhenOut,
};
use tokio::sync::{oneshot, Notify};

use super::continuation::{
    continuation, plain, Continuation, Evidence, CONTINUATION_MESSAGE, RESET_MESSAGE,
};
use super::engine::Stops;
use super::row::Stop;
use crate::acp::stderr_tail::sanitize_diagnostic;
use crate::db::entities::{conversation, conversation_source};
use crate::db::error::DbError;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::conversation_stop_service::{self as rows, StopState};
use crate::db::service::personal_agent_service::stored_instance;
use crate::driver::turn::{OpenTurn, Rest, TurnController};
use crate::driver::Dispatch;
use crate::sources::switch::{SwitchError, SwitchRequest, Switched};
use crate::sources::{picker, route};
use crate::usage_limits::Exhaustion;

/// How long a switch nobody watches waits for work the agent left running in
/// the background, which ends with its session. A dev server never ends by
/// itself.
const BACKGROUND_WAIT: chrono::Duration = chrono::Duration::minutes(10);
/// How often that is looked at.
const BACKGROUND_LOOK: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1_000 });

/// Whose word something is done on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    User,
    /// The user's, ahead of the stop: the source picked for the next message.
    Next,
    Rules,
}

/// What comes in while a stop is acted on: another answer, or that it is over.
#[derive(Default)]
pub(super) struct Work {
    state: Mutex<WorkState>,
    changed: Notify,
}

#[derive(Default)]
struct WorkState {
    /// It waits for background work, and takes another answer meanwhile.
    waits: bool,
    /// The answer, and whether it is to be remembered.
    answer: Option<(StopAction, bool)>,
    over: bool,
}

impl Work {
    fn locked(&self) -> MutexGuard<'_, WorkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether it waits for background work.
    pub(super) fn waits(&self) -> bool {
        self.locked().waits
    }

    /// Do `action` instead of what waits for background work. `false` when
    /// nothing does, or another answer was first.
    pub(super) fn replace(&self, action: StopAction, remember: bool) -> bool {
        let mut state = self.locked();
        if !state.waits || state.over || state.answer.is_some() {
            return false;
        }
        state.answer = Some((action, remember));
        drop(state);
        self.changed.notify_one();
        true
    }

    /// The stop is over: nothing more is done about it.
    pub(super) fn end(&self) {
        self.locked().over = true;
        self.changed.notify_one();
    }

    fn is_over(&self) -> bool {
        self.locked().over
    }

    fn has_answer(&self) -> bool {
        self.locked().answer.is_some()
    }

    fn begin_wait(&self) {
        self.locked().waits = true;
    }

    /// An answer that came until now still counts.
    fn end_wait(&self) -> Option<(StopAction, bool)> {
        let mut state = self.locked();
        state.waits = false;
        state.answer.take()
    }
}

/// What the user answered a stop with.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Answer {
    pub(super) action: StopAction,
    /// "Do this from now on".
    pub(super) remember: bool,
    /// The stop waited for its time, and does again if this doesn't work.
    pub(super) waited: bool,
}

/// What became of an answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Reply {
    pub(super) done: bool,
    pub(super) error: Option<String>,
}

/// Why nothing went on.
enum Fault {
    /// Background work is still running.
    Busy,
    /// The stop is over: the user moved on, or the work it belongs to ended.
    Over,
    /// The source can't read the conversation however little it is given.
    Unreadable,
    Failed {
        error: String,
        /// Another source may still take it.
        elsewhere: bool,
        /// The agent may have got a message.
        sent: bool,
    },
}

impl Fault {
    fn failed(error: impl ToString) -> Self {
        Self::Failed {
            error: error.to_string(),
            elsewhere: false,
            sent: false,
        }
    }
}

/// How a wait for background work ended.
enum Waited {
    /// There was none.
    No,
    Done,
    TooLong,
    /// With another answer, and whether that is to be remembered.
    Answered(StopAction, bool),
}

pub(super) struct Acting {
    stops: Arc<Stops>,
    stop: Stop,
    /// Where the conversation is: elsewhere than it stopped, once a switch
    /// went through and nothing came of it.
    on: AgentInstanceId,
    folder_id: i32,
    /// "Stay with this connection".
    stays: bool,
    /// Its row was written: gone since, the stop is over.
    kept: bool,
    /// The controller that holds its turn open; `None` when the turn is over.
    turns: Option<Arc<TurnController>>,
    work: Arc<Work>,
    /// The answer it is acted on for.
    reply: Option<oneshot::Sender<Reply>>,
    answered: bool,
    /// What was picked for the next message when that answer was given: a pick
    /// made since is the newer word.
    picked: Option<NextSource>,
    /// As in [`Answer`].
    remember: bool,
    waited: bool,
}

impl Acting {
    /// A stop that begins now: `turns` holds its turn.
    pub(super) fn on_new(
        stops: &Arc<Stops>,
        stop: Stop,
        row: &conversation::Model,
        turns: &Arc<TurnController>,
        work: &Arc<Work>,
    ) -> Self {
        Self {
            stops: Arc::clone(stops),
            on: stop.instance.clone(),
            stop,
            folder_id: row.folder_id,
            stays: row.instance_pinned,
            kept: false,
            turns: Some(Arc::clone(turns)),
            work: Arc::clone(work),
            reply: None,
            answered: false,
            picked: None,
            remember: false,
            waited: false,
        }
    }

    /// A stop whose row was taken.
    pub(super) async fn on_taken(
        stops: &Arc<Stops>,
        stop: Stop,
        row: &conversation::Model,
        work: &Arc<Work>,
    ) -> Self {
        let (on, turns) = match stops.runtime.live(stop.conversation_id).await {
            Some(live) => (live.on, Some(live.turns)),
            None => {
                let on = stored_instance(&row.agent_type, row.agent_instance.as_deref());
                (on.unwrap_or_else(|| stop.instance.clone()), None)
            }
        };
        let turns = turns.filter(|turns| held(turns, &stop).is_some());
        Self {
            stops: Arc::clone(stops),
            on,
            stop,
            folder_id: row.folder_id,
            stays: row.instance_pinned,
            kept: true,
            turns,
            work: Arc::clone(work),
            reply: None,
            answered: false,
            picked: None,
            remember: false,
            waited: false,
        }
    }

    // ── What becomes of it ──────────────────────────────────────────────

    /// What the source picked for the next message, or the policy, says.
    /// Returns whether the conversation goes on; so do the others below.
    pub(super) async fn decide(&mut self) -> bool {
        // What may have got lost isn't sent without the user.
        let certain = self.stop.is_certain();
        if self.stop.memo.unreadable {
            // Told less, it might do again what it did already.
            let worked = self.stop.memo.evidence == Some(Evidence::Recorded { answered: true });
            if certain && !worked {
                return self.carry_on(By::Rules, StopAction::Retry).await;
            }
            return self.rest(false, None).await;
        }
        let id = self.stop.conversation_id;
        let source = self.source().await;
        // One of another agent waits for the user's next message.
        let next = source
            .as_ref()
            .and_then(conversation_source_service::next_of)
            .filter(|next| next.instance != self.stop.instance)
            .filter(|next| next.instance.kind() == self.stop.instance.kind());
        if let Some(next) = next.filter(|_| certain) {
            let work = self.stops.runtime.background_tasks(id).await;
            let stops = !work.is_empty() && next.may_end(&work);
            return self.carry_on(By::Next, switch_to(next, stops)).await;
        }
        // What started the conversation names its source: only the user changes
        // that.
        let fixed = source
            .as_ref()
            .and_then(conversation_source_service::reason_of)
            .is_some_and(|reason| reason == PickReason::Fixed);
        let by_itself = certain && !self.stays && !fixed;
        match self.stops.when_out(self.stop.instance.kind()).await {
            WhenOut::Stop => self.give_up().await,
            WhenOut::WaitForReset => self.rest(true, None).await,
            when_out if when_out.switches() && by_itself => match self.candidate().await {
                Some(action) => self.carry_on(By::Rules, action).await,
                None => self.rest(false, None).await,
            },
            _ => self.rest(false, None).await,
        }
    }

    async fn source(&self) -> Option<conversation_source::Model> {
        let id = self.stop.conversation_id;
        let source = conversation_source_service::get(self.stops.conn(), id).await;
        source.unwrap_or_else(|error| {
            warn(id, &error);
            None
        })
    }

    /// The user said what to do.
    async fn is_answered(&mut self) {
        self.answered = true;
        let source = self.source().await;
        self.picked = source.as_ref().and_then(conversation_source_service::next_of);
    }

    /// Do what the user answered.
    pub(super) async fn answer(&mut self, answer: Answer, reply: oneshot::Sender<Reply>) -> bool {
        self.reply = Some(reply);
        self.is_answered().await;
        self.remember = answer.remember;
        self.waited = answer.waited;
        self.carry_on(By::User, answer.action).await
    }

    /// `action` was carried out: do it from now on, if that was asked for.
    async fn remember(&mut self, action: &StopAction) {
        if !std::mem::take(&mut self.remember) {
            return;
        }
        let kind = self.stop.instance.kind();
        if matches!(action, StopAction::Switch { to, .. } if to.kind() != kind) {
            // No rule takes a conversation to another agent.
            return;
        }
        if let Err(error) = self.stops.remember(kind, action).await {
            tracing::warn!(target: "codeg_lib::sources::stops::acting",
                %kind, %error, "what to do next time couldn't be kept");
        }
    }

    /// The time it waited for has come: go on, unless one usage read says that
    /// the source is used up still.
    pub(super) async fn resume(&mut self) -> bool {
        self.stops.take_turn_on(&self.stop.instance).await;
        if let Some(gone) = self.gone().await {
            return self.rest_as(gone, None).await;
        }
        let still_out = self.still_out().await;
        if self.is_late() {
            return self.leave_to_next_run().await;
        }
        if let Some(reset) = still_out {
            self.stop.until = Some(reset);
            if let Some(failure) = &mut self.stop.failure {
                failure.reset_at = Some(reset);
            }
            return self.rest(true, None).await;
        }
        self.carry_on(By::Rules, StopAction::Retry).await
    }

    /// What went on with it didn't get anywhere.
    pub(super) async fn ask_again(&mut self, error: Option<String>) -> bool {
        self.rest(false, error).await
    }

    /// Nothing goes on with it: its turn ends with its own failure.
    pub(super) async fn give_up(&mut self) -> bool {
        self.clear().await;
        let id = self.stop.conversation_id;
        if let Some(turns) = &self.turns {
            if let Some(open) = held(turns, &self.stop) {
                turns.release_deferred(&open.turn);
            }
        } else if let Some(owner) = &self.stop.owner {
            if let Some(owners) = self.stops.owners_of(owner) {
                let failure = self.stop.failure_text();
                owners.gave_up(owner, id, &failure).await;
            }
        }
        self.reply(true, None);
        false
    }

    /// Nothing more happens until the time comes (`wants`, or nobody is there
    /// to ask) or someone answers.
    async fn rest(&mut self, wants: bool, error: Option<String>) -> bool {
        let id = self.stop.conversation_id;
        let unattended = self.stop.unattended;
        // It waited, and what was tried instead sent nothing: it waits on, also
        // when its time came meanwhile, and goes on at once then.
        let waited = std::mem::take(&mut self.waited);
        let as_before = waited && error.is_some() && self.stop.is_certain();
        let can_wait = self.stop.can_wait(self.stops.runtime.now());
        let waits = as_before || ((wants || unattended) && can_wait);
        if unattended && !waits {
            if let Some(error) = error {
                tracing::info!(target: "codeg_lib::sources::stops::acting",
                    conversation_id = id, %error, "a stopped conversation couldn't go on");
                self.reply(false, Some(error));
            }
            return self.give_up().await;
        }
        self.stop.memo.answer = None;
        self.stop.memo.error = error.clone();
        self.stop.memo.waits += u32::from(waits && !as_before);
        let (state, on) = match waits {
            true => (StopState::Waiting, Rest::UntilTime),
            false => (StopState::Asking, Rest::ForAnswer),
        };
        let new = !self.kept;
        if !self.put(state).await {
            return false;
        }
        if let Some(turns) = &self.turns {
            let rests = held(turns, &self.stop)
                .is_some_and(|open| turns.rest(&open.turn, Some(on)));
            // Its turn ended before anyone was asked.
            if !rests && new {
                self.end().await;
                return false;
            }
        }
        if waits {
            self.stops.waits.notify_one();
            if error.is_none() {
                self.remember(&StopAction::Wait).await;
            }
        } else {
            self.stops.announce_others(id, &self.stop.instance).await;
            if !self.answered {
                super::ask(id);
            }
        }
        self.reply(error.is_none(), error);
        false
    }

    /// The source it stopped on is `gone`: that is what the card is about now.
    async fn rest_as(&mut self, gone: OutReason, error: Option<String>) -> bool {
        self.stop.reason = gone;
        self.stop.until = None;
        self.waited = false;
        self.rest(false, error).await
    }

    /// Its automation is due again. Left as it is, waiting, the next run finds
    /// it, ends it, and starts ([`Stops::resume_due`]).
    async fn leave_to_next_run(&mut self) -> bool {
        self.stop.memo.answer = None;
        if self.put(StopState::Waiting).await {
            if let Some((turns, open)) = self.held() {
                turns.rest(&open.turn, Some(Rest::UntilTime));
            }
        }
        false
    }

    // ── Going on ────────────────────────────────────────────────────────

    async fn carry_on(&mut self, mut by: By, mut action: StopAction) -> bool {
        if !self.kept && self.held().is_none() {
            // Its turn ended before anything was done about it.
            return false;
        }
        loop {
            self.stop.memo.answer = Some(action.clone());
            self.stop.memo.error = None;
            if !self.put(StopState::Taken).await {
                return false;
            }
            if let Some((turns, open)) = self.held() {
                turns.rest(&open.turn, None);
            }
            let mut stop_tasks = false;
            let next = match &action {
                StopAction::Switch {
                    to,
                    model,
                    stop_background_work,
                    keep_all,
                    start,
                } => {
                    stop_tasks = *stop_background_work;
                    NextSource {
                        start: start.clone(),
                        keep_all: *keep_all,
                        ..NextSource::new(to.clone(), model.clone())
                    }
                }
                StopAction::Retry => {
                    if by == By::User {
                        // They say that it works again.
                        self.stops.works_again(&self.stop.instance).await;
                    }
                    NextSource::new(self.stop.instance.clone(), None)
                }
                StopAction::Wait => return self.rest(true, None).await,
                StopAction::Cancel => return self.give_up().await,
            };
            let to = next.instance.clone();
            let opens = self.opens(&to).await;
            if opens && !stop_tasks {
                match self.wait_for_background(by).await {
                    Waited::No => {}
                    // The sources aren't what they were.
                    Waited::Done if by == By::Rules && to != self.stop.instance => {
                        match self.candidate().await {
                            Some(next) if next != action => {
                                action = next;
                                continue;
                            }
                            Some(_) => {}
                            None => return self.rest(false, None).await,
                        }
                    }
                    Waited::Done => {}
                    Waited::TooLong => stop_tasks = true,
                    Waited::Answered(answer, remember) => {
                        by = By::User;
                        self.stop.said(&answer);
                        self.is_answered().await;
                        self.remember = remember;
                        action = answer;
                        continue;
                    }
                }
            }
            if self.is_over() {
                self.end().await;
                return false;
            }
            if by == By::Rules && self.is_late() {
                return self.leave_to_next_run().await;
            }
            let switches = to != self.stop.instance;
            // What it switches to is looked at by the switch.
            let gone = match switches {
                true => None,
                false => self.gone().await,
            };
            if let Some(gone) = gone {
                let error = (by == By::User).then(|| SwitchError::Gone(gone).to_string());
                return self.rest_as(gone, error).await;
            }
            let (error, elsewhere) = match self.go(by, &next, stop_tasks, opens).await {
                Ok(()) => {
                    self.remember(&action).await;
                    self.reply(true, None);
                    return true;
                }
                Err(Fault::Busy) => {
                    tokio::time::sleep(BACKGROUND_LOOK).await;
                    continue;
                }
                Err(Fault::Over) => {
                    self.end().await;
                    return false;
                }
                Err(Fault::Unreadable) => return self.give_up().await,
                Err(Fault::Failed {
                    error, elsewhere, ..
                }) => (error, elsewhere),
            };
            tracing::info!(target: "codeg_lib::sources::stops::acting",
                conversation_id = self.stop.conversation_id, %to, %error,
                "a stopped conversation couldn't go on there");
            if switches && !self.stop.memo.tried.contains(&to) {
                self.stop.memo.tried.push(to);
            }
            if by == By::Rules && switches && elsewhere {
                if let Some(next) = self.candidate().await {
                    action = next;
                    continue;
                }
            }
            return self.rest(false, Some(sanitize_diagnostic(&error))).await;
        }
    }

    /// Wait until the agent has nothing left running in the background: for as
    /// long as it takes while the user sees it, and can say "now".
    async fn wait_for_background(&mut self, by: By) -> Waited {
        let runtime = Arc::clone(&self.stops.runtime);
        let id = self.stop.conversation_id;
        let mut shown = runtime.background_tasks(id).await;
        if shown.is_empty() {
            return Waited::No;
        }
        self.work.begin_wait();
        self.reply(true, None);
        self.stops.announce(id);
        let bounded = by == By::Rules || self.stop.unattended;
        let until = runtime.now() + BACKGROUND_WAIT;
        let waited = loop {
            if self.is_over() || self.work.has_answer() {
                break Waited::Done;
            }
            let running = runtime.background_tasks(id).await;
            if running.is_empty() {
                break Waited::Done;
            }
            if bounded && runtime.now() >= until {
                break Waited::TooLong;
            }
            if running != shown {
                shown = running;
                self.stops.announce(id);
            }
            let _ = tokio::time::timeout(BACKGROUND_LOOK, self.work.changed.notified()).await;
        };
        match self.work.end_wait() {
            Some((answer, remember)) => Waited::Answered(answer, remember),
            None => waited,
        }
    }

    /// Whether going on with `to` opens another session, which ends the one
    /// there is with its background work.
    async fn opens(&self, to: &AgentInstanceId) -> bool {
        if *to != self.on || self.stop.memo.unreadable {
            return true;
        }
        let id = self.stop.conversation_id;
        if self.stops.runtime.live(id).await.is_none() {
            return false;
        }
        // The session has the login or the key that was refused, or the source
        // leads somewhere else now.
        let refused = matches!(
            self.stop.reason,
            OutReason::SignedOut | OutReason::KeyRefused
        );
        if refused && *to == self.stop.instance {
            return true;
        }
        let row = conversation_source_service::get(self.stops.conn(), id).await;
        let last = row
            .ok()
            .flatten()
            .and_then(|row| conversation_source_service::last_route_of(&row));
        let now = route::route_of(&self.stops.db, &self.stops.data_dir, to).await;
        last.zip(now).is_some_and(|(last, now)| route::moved(&last, &now))
    }

    async fn go(
        &mut self,
        by: By,
        next: &NextSource,
        stop_tasks: bool,
        opens: bool,
    ) -> Result<(), Fault> {
        let message = match next.instance == self.stop.instance {
            true => RESET_MESSAGE,
            false => CONTINUATION_MESSAGE,
        };
        let asked = self.stop.memo.asked;
        let Some(send) = continuation(self.stop.delivery(), asked, message) else {
            return Err(Fault::failed("it isn't known whether the last message arrived"));
        };
        // From here on something may be on its way: should Codeg end now, it
        // isn't sent again by itself. The user's word was for this one time.
        let before = self.stop.memo.evidence;
        self.stop.memo.evidence = Some(Evidence::Unconfirmed { absent: false });
        self.stop.memo.asked = false;
        let gone = match self.note().await {
            Ok(()) => self.go_there(by, next, stop_tasks, opens, send).await,
            Err(fault) => Err(fault),
        };
        if !matches!(gone, Ok(()) | Err(Fault::Failed { sent: true, .. })) {
            self.stop.memo.evidence = before;
            self.stop.memo.asked = asked;
        }
        gone
    }

    async fn go_there(
        &mut self,
        by: By,
        next: &NextSource,
        stop_tasks: bool,
        opens: bool,
        send: Continuation,
    ) -> Result<(), Fault> {
        let (id, to) = (self.stop.conversation_id, &next.instance);
        if to.kind() != self.stop.instance.kind() {
            return self.go_to_agent(next.clone(), stop_tasks, send.fresh).await;
        }
        let turn = self.held().map(|(_, open)| open.turn);
        if turn.is_none() {
            // It ended with its connection: the conversation goes on all the
            // same, in a turn of its own.
            self.turns = None;
        }
        let Continuation {
            native,
            fresh,
            resend,
        } = send;
        let mut message = native;
        if opens {
            let request = SwitchRequest {
                conversation_id: id,
                to: to.clone(),
                model: next.model.clone(),
                reason: match by {
                    By::User | By::Next => PickReason::ByHand,
                    By::Rules => PickReason::Switched {
                        from: self.stop.instance.clone(),
                        because: self.stop.reason,
                    },
                },
                expected_turn: turn.clone(),
                // Without a turn it goes out below, and isn't told twice.
                first_message: Some(fresh.clone()),
                first_message_id: None,
                first_written: None,
                stop_background: stop_tasks,
                failure: self.stop.failure.clone(),
                owner: None,
                start: next.start.clone(),
                goes_by: None,
                keep_all: next.keep_all,
            };
            let switched = self.switch(request).await?;
            if by == By::Next {
                let gone = conversation_source_service::clear_next(self.stops.conn(), id, next);
                if let Err(error) = gone.await {
                    warn(id, &error);
                }
            }
            if by != By::User && !switched.stopped_tasks.is_empty() {
                self.tell_stopped(&switched.stopped_tasks).await;
            }
            if switched.carried != Carried::Native {
                if turn.is_some() {
                    // It began with the message.
                    return Ok(());
                }
                message = fresh;
            }
            // Whatever becomes of the message.
            self.on = to.clone();
        }
        match self.held() {
            Some((turns, open)) if turn.is_some() => {
                let op_id = match self.stop.memo.op_id.clone().filter(|_| resend) {
                    Some(op_id) => op_id,
                    None => uuid::Uuid::new_v4().to_string(),
                };
                let Some(turn) = turns.continue_held(&open.turn, Some(&op_id)) else {
                    return Err(Fault::failed("the turn is over"));
                };
                let dispatch = Dispatch {
                    op_id: op_id.clone(),
                    turn: turn.clone(),
                    input: message,
                };
                let runtime = Arc::clone(&self.stops.runtime);
                // On its own: it may run into the next failure before the
                // agent has said that it got it.
                tokio::spawn(async move {
                    let outcome = runtime.prompt(id, dispatch).await;
                    turns.record_dispatch(&op_id, &turn, outcome);
                });
                Ok(())
            }
            _ if turn.is_some() => Err(Fault::failed("the turn is over")),
            _ => self.send(to, message).await,
        }
    }

    /// The user has it go on with another agent. `message` takes it there, as
    /// one of theirs would: the held turn ends once nothing stands in the way.
    async fn go_to_agent(
        &self,
        to: NextSource,
        stop_tasks: bool,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), Fault> {
        let id = self.stop.conversation_id;
        let runtime = &self.stops.runtime;
        let picked = self.picked.clone();
        let sent = runtime.send_to_agent(id, to, picked, stop_tasks, message).await;
        sent.map_err(Fault::failed)?;
        match conversation_source_service::unsettled(self.stops.conn(), id).await {
            // Whether the message arrived is asked in its own way from here on.
            Ok(Some(_)) => Err(Fault::Over),
            _ => Ok(()),
        }
    }

    /// Go on in a turn of its own.
    async fn send(
        &self,
        on: &AgentInstanceId,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), Fault> {
        let id = self.stop.conversation_id;
        if let Some(owner) = &self.stop.owner {
            if let Some(owners) = self.stops.owners_of(owner) {
                return match owners.go_on(owner, id, on, &plain(&message)).await {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(Fault::Over),
                    Err(error) => Err(Fault::failed(error)),
                };
            }
        }
        let sent = self.stops.runtime.send(id, on, message).await;
        sent.map_err(Fault::failed)
    }

    async fn switch(&self, request: SwitchRequest) -> Result<Switched, Fault> {
        let runtime = &self.stops.runtime;
        let to = request.to.clone();
        let result = if self.stop.memo.unreadable && to == self.stop.instance {
            let SwitchRequest {
                conversation_id,
                expected_turn,
                first_message,
                stop_background,
                failure,
                ..
            } = request;
            let less = runtime
                .carry_less(
                    conversation_id,
                    expected_turn,
                    first_message,
                    failure,
                    stop_background,
                )
                .await;
            match less {
                Ok(Some(switched)) => Ok(switched),
                Ok(None) => return Err(Fault::Unreadable),
                Err(error) => Err(error),
            }
        } else {
            runtime.switch(request).await
        };
        let error = match result {
            Ok(switched) => return Ok(switched),
            Err(error) => error,
        };
        // One that may have got the message is another matter: what failed then
        // isn't said to be the source's.
        if let SwitchError::Failed {
            failure: Some(failure),
            sent: false,
            ..
        } = &error
        {
            self.stops.failed_on(self.stop.conversation_id, &to, failure).await;
        }
        let text = error.to_string();
        Err(match error {
            SwitchError::Busy { .. } => Fault::Busy,
            // The last one is another agent's, which isn't switched to here.
            SwitchError::TurnRunning
            | SwitchError::NotOpen
            | SwitchError::Stale
            | SwitchError::Mode { .. } => Fault::failed(text),
            SwitchError::Gone(_) => Fault::Failed {
                error: text,
                elsewhere: true,
                sent: false,
            },
            SwitchError::Failed { sent, .. } => Fault::Failed {
                error: text,
                elsewhere: !sent,
                sent,
            },
        })
    }

    /// The rules stopped background work, which nobody was asked about.
    async fn tell_stopped(&self, tasks: &[String]) {
        let id = self.stop.conversation_id;
        let Some(live) = self.stops.runtime.live(id).await else {
            return;
        };
        let tasks = tasks.join("\n");
        (live.publish)(AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(format!("codeg:stop:{}", uuid::Uuid::new_v4())),
                turn_id: live.turns.current().map(|turn| turn.turn_id),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::Notice {
                    severity: NoticeSeverity::Info,
                    text: format!("Background work was stopped by the switch:\n{tasks}"),
                    detail: None,
                    code: Some(NoticeCode::BackgroundWorkStopped),
                    params: BTreeMap::from([("tasks".to_owned(), tasks)]),
                },
            },
        });
    }

    // ── What it is decided by ───────────────────────────────────────────

    /// The next one the rules take.
    async fn candidate(&self) -> Option<StopAction> {
        let tried = &self.stop.memo.tried;
        match self.stops.go_on_from(&self.stop, self.folder_id, tried).await {
            Ok(found) => match found.next {
                PickOutcome::Picked(picked) => {
                    let next = NextSource::new(picked.instance, picked.model);
                    Some(switch_to(next, false))
                }
                _ => None,
            },
            Err(error) => {
                warn(self.stop.conversation_id, &error);
                None
            }
        }
    }

    /// Why the source it stopped on can't be used here any more, however well
    /// it works.
    async fn gone(&self) -> Option<OutReason> {
        let (db, dir) = (&self.stops.db, &self.stops.data_dir);
        picker::gone(db, dir, &self.stop.instance, Some(self.folder_id))
            .await
            .unwrap_or_else(|error| {
                warn(self.stop.conversation_id, &error);
                None
            })
    }

    /// Whether it waited until its automation is due again.
    fn is_late(&self) -> bool {
        self.stop.memo.waits > 0 && self.stop.is_late(self.stops.runtime.now())
    }

    /// When the source it waited for is back, when it is used up still.
    async fn still_out(&self) -> Option<chrono::DateTime<Utc>> {
        let id = self.stop.conversation_id;
        let hit = self.stop.failure.as_ref().and_then(|failure| failure.limit.as_ref());
        let (binding, provider) = match hit {
            Some(hit) => (hit.credential_binding.clone(), hit.provider.clone()),
            None => self.stops.account(&self.stop.instance).await?,
        };
        let model = self.stops.runtime.model(id).await.model_id;
        let runtime = &self.stops.runtime;
        match runtime.confirm_limit(&binding, &provider, model.as_deref()).await {
            Exhaustion::Exhausted { until } => until.filter(|until| *until > runtime.now()),
            _ => None,
        }
    }

    // ── Its row and its turn ────────────────────────────────────────────

    fn held(&self) -> Option<(Arc<TurnController>, OpenTurn)> {
        let turns = self.turns.as_ref()?;
        Some((Arc::clone(turns), held(turns, &self.stop)?))
    }

    /// The user moved on, or stopped the turn.
    fn is_over(&self) -> bool {
        let stopped = self.turns.as_ref().is_some_and(|turns| {
            turns.status().last_terminal.is_some_and(|last| {
                last.cancel_requested && self.stop.is_of_turn(&last.turn.turn_id)
            })
        });
        stopped || self.work.is_over()
    }

    /// Write it down as it is now. `false`: it is over, or can't be kept, and
    /// its turn has ended.
    async fn put(&mut self, state: StopState) -> bool {
        match self.write(state).await {
            // Over meanwhile: what was just written is nobody's.
            Ok(true) if !self.is_over() => {
                self.stops.announce(self.stop.conversation_id);
                true
            }
            Ok(_) => {
                self.end().await;
                false
            }
            Err(error) => {
                warn(self.stop.conversation_id, &error);
                self.end().await;
                false
            }
        }
    }

    async fn write(&mut self, state: StopState) -> Result<bool, DbError> {
        let conn = self.stops.conn();
        if self.kept {
            let row = rows::get(conn, self.stop.conversation_id).await?;
            if !row.is_some_and(|row| row.attempt_id == self.stop.attempt_id) {
                return Ok(false);
            }
        }
        rows::put(conn, self.stop.row(state)?).await?;
        self.kept = true;
        Ok(true)
    }

    async fn note(&self) -> Result<(), Fault> {
        let Stop {
            conversation_id,
            attempt_id,
            memo,
            ..
        } = &self.stop;
        let conn = self.stops.conn();
        match rows::note(conn, *conversation_id, attempt_id, &memo.json()).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Fault::Over),
            Err(error) => Err(Fault::failed(error)),
        }
    }

    async fn clear(&self) {
        let id = self.stop.conversation_id;
        self.stops.clear(id, Some(&self.stop.attempt_id)).await;
    }

    /// It is over by no answer of its own: whoever waits on its turn hears the
    /// failure it stopped with, if they haven't heard of an end yet.
    async fn end(&mut self) {
        self.clear().await;
        if let Some((turns, open)) = self.held() {
            turns.release_deferred(&open.turn);
        }
        self.reply(false, None);
    }

    fn reply(&mut self, done: bool, error: Option<String>) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(Reply { done, error });
        }
    }
}

/// The turn of `stop`, while `turns` holds it open.
pub(super) fn held(turns: &TurnController, stop: &Stop) -> Option<OpenTurn> {
    let open = turns.status().open?;
    (open.deferred.is_some() && stop.is_of_turn(&open.turn.turn_id)).then_some(open)
}

fn switch_to(next: NextSource, stop_background_work: bool) -> StopAction {
    StopAction::Switch {
        to: next.instance,
        model: next.model,
        stop_background_work,
        keep_all: next.keep_all,
        start: next.start,
    }
}

pub(super) fn warn(conversation_id: i32, error: &dyn std::fmt::Display) {
    tracing::warn!(target: "codeg_lib::sources::stops::acting",
        conversation_id, %error, "a stopped conversation");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_two_answers_while_it_waits_the_first_counts() {
        let work = Work::default();
        assert!(!work.replace(StopAction::Retry, false), "nothing waits");
        work.begin_wait();
        assert!(work.replace(StopAction::Retry, true));
        assert!(!work.replace(StopAction::Cancel, false));
        assert_eq!(work.end_wait(), Some((StopAction::Retry, true)));
        // What came of it waits too, and can be thought over again.
        work.begin_wait();
        assert!(work.replace(StopAction::Cancel, false));
        assert_eq!(work.end_wait(), Some((StopAction::Cancel, false)));
        assert!(!work.replace(StopAction::Retry, false));
    }
}
