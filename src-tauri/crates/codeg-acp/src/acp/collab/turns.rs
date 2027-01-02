//! The end of a turn, and what it means for the run it was of.
//!
//! What a turn came to is put down as it ends, in the same step that lets the
//! next one begin (`SessionState::ended_turns`), so two that end close together
//! never pass for one another, and a broadcast that gets lost loses nothing:
//! whoever comes next finds it there.

use std::future::Future;

use chrono::{DateTime, Utc};

use super::render::GO_ON;
use super::sessions::{LeftRunning, Look};
use super::{log, Begun, Collab, Flight};
use crate::db::entities::collab_run::RunState;
use crate::db::error::DbError;
use crate::db::service::collab_service::{self as svc, RunEnd, RunRow};
use crate::db::service::pending_question_service;

/// In place of a delivery's id, of a turn that goes on with the one before it
/// once its limit has reset: it is of the same run.
pub(crate) const GOES_ON: &str = "goes-on";

const ENDED_REFUSED: &str = "It ended without a reply, after requests nobody answered.";

/// A turn that ended, as the connection put it down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedTurn {
    /// The delivery it began with.
    pub delivery_id: Option<String>,
    /// Not one the agent began by itself.
    pub prompted: bool,
    pub stop_reason: String,
    /// What it failed on, in the agent's words.
    pub error: Option<String>,
    pub reply: Option<String>,
    /// The tool calls it finished.
    pub steps: usize,
    pub at: DateTime<Utc>,
}

impl EndedTurn {
    /// Whether how it ended shows that the agent had what it began with.
    fn was_taken_up(&self) -> bool {
        let ends = ["empty", "refusal", "max_tokens", "max_turn_requests"];
        let reason = self.stop_reason.as_str();
        ends.contains(&reason) || (reason == "end_turn" && self.error.is_none())
    }

    /// What became of it; `None`: it was called off.
    fn outcome(&self) -> Option<Result<String, String>> {
        let reply = || self.reply.clone().unwrap_or_default();
        let failed = |why: &str| Some(Err(self.error.clone().unwrap_or_else(|| why.to_owned())));
        match self.stop_reason.as_str() {
            "end_turn" => match &self.error {
                Some(error) => Some(Err(error.clone())),
                None => Some(Ok(reply())),
            },
            "cancelled" => None,
            "refusal" => failed("The agent's model refused to go on."),
            "max_tokens" => failed("It reached the most its model may write in one go."),
            "max_turn_requests" => failed("It reached the most steps a turn may have."),
            // It ended without a word; what that means is the run's to say.
            "empty" if self.error.is_none() => Some(Ok(String::new())),
            "auth_required" => failed("The agent needs signing in."),
            "rejected" => failed("The agent did not take the message."),
            _ => failed("The turn ended in an error."),
        }
    }
}

/// A reply with what was added to it once the work behind it was through.
fn joined(reply: &str, added: Option<&str>) -> String {
    let reply = reply.trim_end();
    let added = added.map(str::trim).unwrap_or_default();
    // A turn that said nothing leaves the words of the one before.
    if added.is_empty() || added == reply.trim_start() {
        return reply.to_owned();
    }
    match reply.is_empty() {
        true => added.to_owned(),
        false => format!("{reply}\n\n{added}"),
    }
}

impl Collab {
    /// Turns of `conversation_id` ended: `ended` takes them off its connection.
    pub async fn turns_ended(
        &self,
        conversation_id: i32,
        ended: impl Future<Output = Vec<EndedTurn>>,
    ) {
        self.look_at_turns(conversation_id, ended).await;
        self.wake(conversation_id);
    }

    /// Look at the turns of `conversation_id` that ended, and that nobody told
    /// of yet.
    pub(super) async fn drain(&self, conversation_id: i32) {
        let ended = self.sessions().ended_turns(conversation_id);
        self.look_at_turns(conversation_id, ended).await;
    }

    async fn look_at_turns(
        &self,
        conversation_id: i32,
        ended: impl Future<Output = Vec<EndedTurn>>,
    ) {
        // One after the other, whoever brings them; and taken only now, so that
        // nobody finds none left and begins a turn while they are looked at.
        let order = self.order_of(conversation_id);
        let _held = order.lock().await;
        if self.is_leaving() {
            return;
        }
        for turn in ended.await {
            if let Err(error) = self.after_turn(conversation_id, turn).await {
                log("the end of a turn was not kept", conversation_id, &error);
            }
        }
    }

    /// The calls of `id` that asked the user before `at` wait no longer: the
    /// answers go to it as messages.
    pub(crate) async fn calls_gone(&self, id: i32, at: DateTime<Utc>) {
        match pending_question_service::detach_asked_before(self.db(), id, at).await {
            Ok(true) => self.questions_changed(id).await,
            Ok(false) => {}
            Err(error) => log("the questions were not kept for later", id, &error),
        }
    }

    /// The turn that `delivery_id` began is over: what is known of it.
    fn landed(&self, id: i32, delivery_id: &str) -> (Option<Flight>, Option<Begun>) {
        let mut state = self.state();
        let flies = state.flights.get(&id);
        let flies = flies.is_some_and(|flight| flight.claimed.delivery_id == delivery_id);
        let flight = if flies { state.flights.remove(&id) } else { None };
        let begun = state.begun.get(&id);
        let begun = begun.is_some_and(|begun| begun.delivery_id == delivery_id);
        let begun = if begun { state.begun.remove(&id) } else { None };
        (flight, begun)
    }

    /// Whether something the agent asked for in the run was refused, as nobody
    /// answered.
    async fn was_refused(&self, run_id: Option<&str>) -> Result<bool, DbError> {
        let run = match run_id {
            Some(run_id) => svc::run(self.db(), run_id).await?,
            None => None,
        };
        Ok(run.is_some_and(|run| !svc::denied_of(&run).is_empty()))
    }

    async fn after_turn(&self, id: i32, turn: EndedTurn) -> Result<(), DbError> {
        self.take_offer_back(id).await;
        self.calls_gone(id, turn.at).await;
        let mut of_run = None;
        if let Some(delivery_id) = &turn.delivery_id {
            let (flight, begun) = self.landed(id, delivery_id);
            of_run = begun.and_then(|begun| begun.run_id);
            let nothing_came = turn.reply.is_none()
                && !turn.was_taken_up()
                && !self.was_refused(of_run.as_deref()).await?
                && !self.waits_for_limit(id).await;
            match flight {
                // It was stopped before anything was written.
                Some(flight) if !flight.attempted => {
                    svc::unclaim(self.db(), &flight.claimed).await?;
                    self.changed(svc::root_of(self.db(), id).await?).await;
                    return Ok(());
                }
                // Or as it was being written, and nothing came of it: only the
                // agent knows.
                Some(flight) if nothing_came => {
                    let by_run = flight.claimed.run_id.is_some();
                    self.resolve(id, delivery_id, by_run).await?;
                }
                _ => self.received(delivery_id).await,
            }
        }
        let Some(own) = svc::session(self.db(), id).await? else {
            return Ok(());
        };
        let run = svc::open_run_of(self.db(), id).await?;
        // The root works on nothing of anyone's.
        let Some(run) = run.filter(|_| own.parent_id.is_some()) else {
            self.changed(own.root_id).await;
            return Ok(());
        };
        let of_the_run = match turn.delivery_id.as_deref() {
            // The user's, when it was only waiting.
            Some(GOES_ON) => run.state == RunState::Running,
            Some(_) => of_run.as_ref() == Some(&run.id),
            None => !turn.prompted,
        };
        if !of_the_run {
            // The user's, or one of a run that was stopped.
            return Ok(());
        }
        svc::add_steps(self.db(), &run.id, turn.steps).await?;
        let outcome = turn.outcome();
        if let Some(said) = self.state().held.get_mut(&run.id) {
            // The run ends once what runs is through, with what it said last.
            // Work that was asked for meanwhile and came to nothing ends it now.
            if matches!(outcome, Some(Ok(_))) || turn.delivery_id.is_none() {
                *said = turn.reply.clone().or(said.take());
                return Ok(());
            }
        }
        if run.state == RunState::WaitingForAgents {
            // One it began by itself while it waits: its last words, so far.
            return match outcome {
                Some(Ok(reply)) if !reply.trim().is_empty() => self.said(&run, reply).await,
                _ => Ok(()),
            };
        }
        // It goes on by itself, at its time.
        if matches!(outcome, Some(Err(_))) && self.waits_for_limit(id).await {
            return Ok(());
        }
        match outcome {
            // Some agents do that by themselves when a request is refused: told
            // so, they go on.
            None if !run.nudged && !svc::denied_of(&run).is_empty() => {
                self.said(&run, String::new()).await
            }
            None => {
                let error = match svc::denied_of(&run).is_empty() {
                    true => "Its turn was called off before it was done.",
                    false => ENDED_REFUSED,
                };
                let error = error.to_owned();
                self.end_run(&run, RunEnd::Failed { error, reply: turn.reply })
                    .await
            }
            Some(Err(error)) => {
                self.end_run(&run, RunEnd::Failed { error, reply: turn.reply })
                    .await
            }
            Some(Ok(reply)) => match self.sessions().left_running(id).await {
                Some(left) => {
                    self.hold(run, reply, left);
                    Ok(())
                }
                None => self.said(&run, reply).await,
            },
        }
    }

    /// The turn is over and what it left running isn't: the run goes on until
    /// that is through.
    fn hold(&self, run: RunRow, reply: String, mut left: Box<dyn LeftRunning>) {
        self.state().held.insert(run.id.clone(), None);
        let this = self.clone();
        tokio::spawn(async move {
            let settled = left.settled().await;
            // Its last turn may not have been looked at yet.
            this.drain(run.conversation_id).await;
            let order = this.order_of(run.conversation_id);
            let _held = order.lock().await;
            let (said, goes_on) = {
                let mut state = this.state();
                let said = state.held.remove(&run.id).flatten();
                let begun = state.begun.get(&run.conversation_id);
                (said, begun.is_some_and(|begun| begun.run_id.as_ref() == Some(&run.id)))
            };
            // Gone with its connection: that end is told by itself. So is the
            // one of a turn that began for it meanwhile.
            let Some(settled) = settled.filter(|_| !goes_on) else {
                return;
            };
            let mut reply = joined(&reply, said.or(settled.said).as_deref());
            if !settled.leftover.is_empty() {
                reply.push_str(&format!(
                    "\n\n(Still running behind this, without a sign of it for a long time: {}.)",
                    settled.leftover.join(", ")
                ));
            }
            if let Err(error) = this.said(&run, reply).await {
                log("the end of a run was not kept", run.conversation_id, &error);
            }
            this.wake(run.conversation_id);
        });
    }

    /// The agent is through with its turn, `reply` being its last words.
    async fn said(&self, run: &RunRow, reply: String) -> Result<(), DbError> {
        let id = run.conversation_id;
        // Stopped meanwhile, it has no more to say.
        let now = svc::run(self.db(), &run.id).await?;
        let Some(now) = now.filter(|run| run.state.is_open()) else {
            return Ok(());
        };
        if !svc::waits_of(self.db(), id).await?.is_empty() {
            let to = RunState::WaitingForAgents;
            let said = Some(reply.as_str()).filter(|reply| !reply.trim().is_empty());
            svc::move_run(self.db(), &run.id, &RunState::OPEN, to, said).await?;
            self.changed(run.root_id).await;
            self.wake(id);
            return Ok(());
        }
        if !reply.trim().is_empty() {
            return self.end_run(run, RunEnd::Completed(reply)).await;
        }
        // Some agents end their turn when a request is refused. Told so, they
        // go on.
        let refused = !svc::denied_of(&now).is_empty();
        if refused && svc::nudge(self.db(), &now, GO_ON).await? {
            self.changed(run.root_id).await;
            self.wake(id);
            return Ok(());
        }
        let error = match refused {
            true => ENDED_REFUSED,
            false => "It ended without a reply.",
        };
        let error = error.to_owned();
        self.end_run(run, RunEnd::Failed { error, reply: None }).await
    }

    pub(super) async fn end_run(&self, run: &RunRow, end: RunEnd) -> Result<(), DbError> {
        self.end_run_from(run, &RunState::OPEN, end).await
    }

    /// [`Self::end_run`], unless the run has gone on from `states`.
    async fn end_run_from(
        &self,
        run: &RunRow,
        states: &[RunState],
        end: RunEnd,
    ) -> Result<(), DbError> {
        let completed = match &end {
            RunEnd::Completed(reply) => Some(reply.clone()),
            RunEnd::Failed { .. } => None,
        };
        let Some(told) = svc::finish_run_from(self.db(), &run.id, states, end).await? else {
            return Ok(());
        };
        self.inner
            .starts
            .ended(run.conversation_id, completed.as_deref())
            .await;
        self.changed(run.root_id).await;
        for id in told {
            self.wake(id);
        }
        // The run of its parent, or of the one that set it going, may have
        // waited for no more than this.
        let parent = svc::session(self.db(), run.conversation_id).await?;
        if let Some(parent) = parent.and_then(|own| own.parent_id) {
            self.settle_if_through(parent).await;
        }
        if let Some(run_id) = &run.asked_in {
            self.settle_asker(run_id).await;
        }
        Ok(())
    }

    /// [`Self::settle_if_through`], of the one that set another going while it
    /// was at the run `run_id`.
    pub(super) async fn settle_asker(&self, run_id: &str) {
        match svc::run(self.db(), run_id).await {
            Ok(Some(run)) => self.settle_if_through(run.conversation_id).await,
            Ok(None) => {}
            Err(error) => log("who asked was not read", 0, &error),
        }
    }

    /// The run of `conversation_id` waited for agents, and nothing comes from
    /// them any more: what it said last is its report.
    pub(super) async fn settle_if_through(&self, conversation_id: i32) {
        let settled = async {
            let run = svc::open_run_of(self.db(), conversation_id).await?;
            let Some(run) = run.filter(|run| run.state == RunState::WaitingForAgents) else {
                return Ok(());
            };
            if !svc::waits_of(self.db(), conversation_id).await?.is_empty() {
                return Ok(());
            }
            let end = match run.reply.clone().filter(|reply| !reply.trim().is_empty()) {
                Some(reply) => RunEnd::Completed(reply),
                None => RunEnd::Failed {
                    error: "It ended without a reply.".to_owned(),
                    reply: None,
                },
            };
            Box::pin(self.end_run_from(&run, &[RunState::WaitingForAgents], end)).await
        };
        if let Err(error) = settled.await {
            log("a run was not settled", conversation_id, &error);
        }
    }

    /// It is at something and nothing works on it, for a while now: the word of
    /// its end got lost, or what it waited for was given up.
    pub(super) async fn end_if_adrift(&self, id: i32) {
        let Ok(run) = svc::open_run_of(self.db(), id).await else {
            return;
        };
        let at_it = {
            let state = self.state();
            state.begun.contains_key(&id)
                || state.flights.contains_key(&id)
                || state.offers.contains_key(&id)
                || run.is_some_and(|run| {
                    run.state == RunState::Running && !state.held.contains_key(&run.id)
                })
        };
        let works =
            !at_it || matches!(self.sessions().look(id).await, Look::Running(_) | Look::Held);
        let since = {
            let mut state = self.state();
            if works {
                state.adrift.remove(&id);
                return;
            }
            let now = tokio::time::Instant::now();
            *state.adrift.entry(id).or_insert(now)
        };
        if since.elapsed() < self.inner.timing.adrift {
            return;
        }
        self.state().adrift.remove(&id);
        self.lost_track(id, "nothing was heard of it any more").await;
        self.wake(id);
    }

    /// The connection `conversation_id` was on is gone, and nothing took its
    /// place. The agents it started go on.
    pub async fn connection_ended(&self, conversation_id: i32, why: Option<&str>) {
        // Its next runtime settles what was left as this one went; and what
        // another runs by now is none of ours.
        if self.is_leaving() || !self.takes_on(conversation_id).await {
            return;
        }
        self.drain(conversation_id).await;
        self.calls_gone(conversation_id, Utc::now()).await;
        self.lost_track(conversation_id, why.unwrap_or("its agent ended")).await;
        self.wake(conversation_id);
    }

    /// Nobody hears from the turn of `id` any more.
    pub(super) async fn lost_track(&self, id: i32, why: &str) {
        let order = self.order_of(id);
        let _held = order.lock().await;
        let flight = {
            let mut state = self.state();
            state.begun.remove(&id);
            state.flights.remove(&id)
        };
        self.take_offer_back(id).await;
        let settled = async {
            let mut arrived = true;
            match flight {
                Some(flight) if flight.attempted => {
                    let by_run = flight.claimed.run_id.is_some();
                    let delivery_id = &flight.claimed.delivery_id;
                    arrived = self.resolve(id, delivery_id, by_run).await?;
                }
                Some(flight) => svc::unclaim(self.db(), &flight.claimed).await?,
                None => {}
            }
            let run = svc::open_run_of(self.db(), id).await?;
            let Some(run) = run.filter(|run| run.state == RunState::Running) else {
                return Ok(());
            };
            // It goes on by itself, at its time.
            if self.waits_for_limit(id).await {
                return Ok(());
            }
            let error = match arrived {
                true => format!("It was cut off before it was done: {why}"),
                false => format!(
                    "It was cut off as the message went out: {why}\nIt is not known whether it \
                     began on it."
                ),
            };
            self.end_run(&run, RunEnd::Failed { error, reply: None }).await
        };
        if let Err(error) = settled.await {
            log("the end of a connection was not kept", id, &error);
        }
        if let Ok(root_id) = svc::root_of(self.db(), id).await {
            self.changed(root_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::joined;

    #[test]
    fn what_was_added_follows_the_reply() {
        assert_eq!(joined("Started it.\n", Some(" Done. ")), "Started it.\n\nDone.");
        assert_eq!(joined("Done.", Some("Done.")), "Done.");
        assert_eq!(joined("", Some("Done.")), "Done.");
        assert_eq!(joined("Done.", None), "Done.");
    }
}
