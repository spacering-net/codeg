//! Handing over what waits for a conversation.
//!
//! One worker looks after a conversation from the moment something waits for it
//! until nothing does. It looks how the conversation stands, does what the
//! first line that applies says, and looks again when it is woken, or after a
//! while:
//!
//! | the conversation | |
//! |---|---|
//! | deleted | let the messages go, tell who sent them |
//! | stopped by the user, moving, waiting for a limit, a card holds up its turn | wait |
//! | an agent's, in a turn the user began | wait: the user's answer and the report don't mix |
//! | an agent's, in a turn that is being called off | wait |
//! | in a turn that can be written into | write into it |
//! | in one where the agent picks messages up | lay them out for it; back at the turn's end |
//! | in any other turn | wait |
//! | idle | begin a turn |
//! | open nowhere | open it |
//!
//! Nothing here ever breaks into a turn.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tokio::sync::Notify;

use super::render::{self, Told, Who};
use super::sessions::{Look, Outgoing, Running, SendError, Takes};
use super::{log, Begun, Collab, Flight, Offer, GOES_ON};
use crate::db::entities::collab_message::{Channel, MessageKind};
use crate::db::entities::collab_run::RunState;
use crate::db::error::DbError;
use crate::db::service::collab_service::{self as svc, MessageRow, SessionRow};

/// The most text one delivery carries, in bytes. What is over goes next.
const DELIVERY_CAP: usize = 256 * 1024;

/// How often an agent that ends before it takes its message is opened.
const OPENS: u32 = 3;

/// How often a receipt the database didn't take is written again.
const RECEIPT_TRIES: u32 = 30;

/// What a worker does next.
enum Next {
    /// Nothing waits any more.
    Done,
    /// Look again when woken, or after this long.
    Look(Duration),
    Now,
}

impl Collab {
    /// Something may wait for `conversation_id`, or it may take it now.
    pub fn wake(&self, conversation_id: i32) {
        let mut state = self.state();
        if let Some(bell) = state.workers.get(&conversation_id) {
            bell.notify_one();
            return;
        }
        let bell = Arc::new(Notify::new());
        state.workers.insert(conversation_id, Arc::clone(&bell));
        drop(state);
        let this = self.clone();
        tokio::spawn(async move { this.work(conversation_id, bell).await });
    }

    async fn work(&self, to: i32, bell: Arc<Notify>) {
        loop {
            let next = match self.step(to).await {
                Ok(next) => next,
                Err(error) => {
                    log("what waits for the conversation was not read", to, &error);
                    Next::Look(self.inner.timing.look)
                }
            };
            match next {
                Next::Now => tokio::task::yield_now().await,
                Next::Look(within) => {
                    let _ = tokio::time::timeout(within, bell.notified()).await;
                }
                Next::Done => {
                    // Woken since it looked: whoever did found this worker, and
                    // counts on it.
                    let mut state = self.state();
                    let woken = futures::FutureExt::now_or_never(bell.notified()).is_some();
                    if !woken {
                        state.workers.remove(&to);
                        return;
                    }
                }
            }
        }
    }

    async fn step(&self, to: i32) -> Result<Next, DbError> {
        let timing = self.inner.timing;
        if self.is_leaving() {
            return Ok(Next::Done);
        }
        let inbox = svc::inbox(self.db(), to).await?;
        let Some(oldest) = inbox.first() else {
            return Ok(Next::Done);
        };
        if !self.runs(oldest.root_id).await {
            return Ok(Next::Done);
        }
        let Some(own) = svc::session(self.db(), to).await? else {
            return Ok(Next::Done);
        };
        if !self.is_there(to).await? {
            self.wont_reach(to, None, "it was deleted.").await?;
            return Ok(Next::Done);
        }
        if own.paused_at.is_some() {
            // Whoever has it go on wakes it.
            return Ok(Next::Done);
        }

        // A task goes at once: nothing else comes for an agent that is new.
        let waited = (Utc::now() - oldest.created_at).to_std().unwrap_or_default();
        let new = inbox.iter().any(|row| row.kind == MessageKind::Task);
        if !new && waited < timing.gather {
            return Ok(Next::Look(timing.gather - waited));
        }

        let look = self.sessions().look(to).await;
        // The end of its last turn comes first: it says what run this is.
        self.drain(to).await;
        let at_rest = matches!(look, Look::Closed | Look::Idle { .. });
        if at_rest && self.state().begun.contains_key(&to) {
            // How its last turn ended is still to come, off a connection that
            // is gone; or it never does.
            self.end_if_adrift(to).await;
            return Ok(Next::Look(timing.look));
        }
        match look {
            Look::Held => Ok(Next::Look(timing.look)),
            Look::Closed if self.opened_in_vain(to) => {
                let why = "its agent ended as soon as it was open, time and again.";
                self.not_opened(&own, why).await?;
                Ok(Next::Done)
            }
            Look::Closed => match self.sessions().open(&own).await {
                Ok(()) => {
                    *self.state().opens.entry(to).or_default() += 1;
                    // Deleted as it was being opened: whoever did found nothing
                    // to close.
                    if !self.is_there(to).await? {
                        self.sessions().discard(to).await;
                    }
                    Ok(Next::Now)
                }
                // For the next start to open.
                Err(_) if self.is_leaving() => Ok(Next::Done),
                Err(why) => {
                    self.not_opened(&own, &why).await?;
                    Ok(Next::Done)
                }
            },
            Look::Idle { connection_id } => {
                self.begin_turn(&own, &connection_id, inbox).await
            }
            Look::Running(turn) => {
                if turn.takes == Takes::Nothing || !self.may_join(&own, &turn).await? {
                    return Ok(Next::Look(timing.look));
                }
                self.join_turn(&own, turn, inbox).await
            }
        }
    }

    /// Whether `to` was opened a few times since a message last got as far as
    /// its agent. Then it is counted anew.
    fn opened_in_vain(&self, to: i32) -> bool {
        let mut state = self.state();
        let in_vain = state.opens.get(&to).is_some_and(|opens| *opens >= OPENS);
        if in_vain {
            state.opens.remove(&to);
        }
        in_vain
    }

    /// Whether a message may go into `turn`. An agent's has to be of the run it
    /// is at: not one the user began, nor one that is being called off.
    async fn may_join(&self, own: &SessionRow, turn: &Running) -> Result<bool, DbError> {
        if own.parent_id.is_none() {
            return Ok(true);
        }
        let Some(run) = svc::open_run_of(self.db(), own.conversation_id).await? else {
            return Ok(false);
        };
        Ok(match turn.delivery_id.as_deref() {
            None => turn.own,
            Some(GOES_ON) => run.state == RunState::Running,
            Some(delivery_id) => {
                let state = self.state();
                let begun = state.begun.get(&own.conversation_id);
                begun.is_some_and(|begun| {
                    begun.delivery_id == delivery_id && begun.run_id.as_ref() == Some(&run.id)
                })
            }
        })
    }

    /// The agent of `own` can't be opened.
    async fn not_opened(&self, own: &SessionRow, why: &str) -> Result<(), DbError> {
        let id = own.conversation_id;
        // One that never had its task is gone.
        let run = svc::open_run_of(self.db(), id).await?;
        if run.is_some_and(|run| run.state == RunState::Starting) {
            self.not_started(own, why).await?;
        } else {
            self.wont_reach(id, None, why).await?;
        }
        Ok(())
    }

    pub(super) async fn not_started(&self, own: &SessionRow, why: &str) -> Result<(), DbError> {
        let id = own.conversation_id;
        if !svc::fail_start(self.db(), id, why).await? {
            // Stopped meanwhile.
            return Ok(());
        }
        self.sessions().discard(id).await;
        self.changed(own.root_id).await;
        self.sessions()
            .tell_lists(&[id, own.parent_id.unwrap_or(own.root_id)])
            .await;
        if let Some(parent) = own.parent_id {
            self.wake(parent);
        }
        Ok(())
    }

    /// What waits for `to`, or `only` these of it, goes nowhere.
    async fn wont_reach(&self, to: i32, only: Option<&[i32]>, why: &str) -> Result<(), DbError> {
        let told = svc::undeliverable(self.db(), to, only, why).await?;
        let root_id = svc::root_of(self.db(), to).await?;
        self.changed(root_id).await;
        for id in told {
            self.wake(id);
        }
        // Its run may have waited for no more than that.
        self.settle_if_through(to).await;
        Ok(())
    }

    /// `messages` were refused. An extension has a say in what asks for work
    /// only: what came along and only tells goes without it.
    async fn refused(&self, to: i32, messages: &[MessageRow], why: &str) -> Result<(), DbError> {
        let asks = messages.iter().filter(|row| !row.kind.only_tells());
        let mut ids: Vec<i32> = asks.map(|row| row.id).collect();
        if ids.is_empty() {
            ids = messages.iter().map(|row| row.id).collect();
        }
        self.wont_reach(to, Some(&ids), why).await
    }

    /// The first of `inbox` that go together, and what they say.
    async fn batch(
        &self,
        own: &SessionRow,
        inbox: Vec<MessageRow>,
    ) -> Result<(Vec<MessageRow>, String), DbError> {
        let mut taken = Vec::new();
        let mut told: Vec<Told> = Vec::new();
        let mut size = 0;
        // Extensions may refuse or rewrite what asks for work, and what comes
        // along with it: then nothing that only tells does.
        let apart = self.sessions().screens();
        let tells = inbox.first().is_some_and(|row| row.kind.only_tells());
        for row in inbox {
            size += row.body.len();
            let over = size > DELIVERY_CAP || (apart && row.kind.only_tells() != tells);
            if over && !taken.is_empty() {
                break;
            }
            told.push(self.told(own, &row).await?);
            taken.push(row);
        }
        let mut text = render::text(&told);
        if taken.iter().any(|row| row.kind == MessageKind::Task) {
            text = format!("{}\n\n{text}", self.introduction(own).await?);
        }
        Ok((taken, text))
    }

    async fn introduction(&self, own: &SessionRow) -> Result<String, DbError> {
        let id = own.conversation_id;
        let parent = own.parent_id.unwrap_or(own.root_id);
        let title = svc::title_of(self.db(), parent).await?.unwrap_or_default();
        let copy = self.copy_of(own).await?;
        Ok(render::introduction(&render::Introduced {
            id,
            parent: (parent, &title),
            copy: copy.as_ref().map(|copy| render::OwnCopy {
                of: copy.of.as_deref().unwrap_or("the repository"),
                directory: &copy.directory,
                branch: &copy.branch,
            }),
            reaches_others: self.sessions().reaches_others(id).await,
            picks_up: self.sessions().takes(id).await == Takes::Pull,
        }))
    }

    async fn told(&self, own: &SessionRow, row: &MessageRow) -> Result<Told, DbError> {
        let session = match row.about_id.or(row.from_id) {
            Some(id) => Some(self.who(id, row.kind).await?),
            None => None,
        };
        let report = match (row.kind, &row.run_id) {
            (MessageKind::Report, Some(run_id)) => {
                svc::run(self.db(), run_id).await?.map(|run| render::Report {
                    state: run.state,
                    user_spoke: run.user_spoke,
                    denied: svc::denied_of(&run),
                })
            }
            _ => None,
        };
        Ok(Told {
            kind: row.kind,
            body: row.body.clone(),
            session,
            from_parent: own.parent_id.is_some() && row.from_id == own.parent_id,
            can_answer: self.sessions().reaches_others(own.conversation_id).await,
            again: row.again,
            crossed: row.crossed,
            report,
        })
    }

    /// Who `id` is to the one that hears from it. Where its work is only
    /// matters with a report.
    async fn who(&self, id: i32, kind: MessageKind) -> Result<Who, DbError> {
        let copy = match svc::session(self.db(), id).await? {
            Some(row) if kind == MessageKind::Report => self.copy_of(&row).await?,
            _ => None,
        };
        let (directory, branch) =
            copy.map_or((None, None), |copy| (Some(copy.directory), Some(copy.branch)));
        Ok(Who {
            id,
            title: svc::title_of(self.db(), id).await?.unwrap_or_default(),
            directory,
            branch,
        })
    }

    async fn begin_turn(
        &self,
        own: &SessionRow,
        connection_id: &str,
        inbox: Vec<MessageRow>,
    ) -> Result<Next, DbError> {
        let (to, epoch) = (own.conversation_id, own.stop_epoch);
        let (taken, text) = self.batch(own, inbox).await?;
        let claimed = {
            // No turn's end is looked at in between: it would end the run this
            // goes on with.
            let order = self.order_of(to);
            let _held = order.lock().await;
            let claimed = svc::claim(self.db(), &taken, Channel::Turn, epoch).await?;
            let Some(claimed) = claimed else {
                return Ok(Next::Now);
            };
            let mut state = self.state();
            state.begun.insert(
                to,
                Begun {
                    delivery_id: claimed.delivery_id.clone(),
                    run_id: claimed.run_id.clone(),
                    epoch,
                },
            );
            state.flights.insert(
                to,
                Flight {
                    claimed: claimed.clone(),
                    attempted: false,
                },
            );
            claimed
        };
        let delivery_id = claimed.delivery_id.clone();
        self.changed(own.root_id).await;
        let task = taken.iter().find(|row| row.kind == MessageKind::Task);
        let message = Outgoing {
            conversation_id: to,
            delivery_id: delivery_id.clone(),
            text,
            asks: taken.iter().any(|row| !row.kind.only_tells()),
        };
        let sent = self.sessions().send(connection_id, &message).await;
        if sent.is_err() && self.is_leaving() {
            // The next start finds out whether it got there.
            return Ok(Next::Done);
        }
        match sent {
            Ok(()) => {
                // Stopped as it went out: the turn it began is called off, and
                // nobody is told that it never arrived.
                let now = svc::session(self.db(), to).await?;
                if now.is_none_or(|now| now.stop_epoch != epoch) {
                    self.state().begun.remove(&to);
                    self.sessions().cancel(to, own.parent_id.is_some()).await;
                }
                Ok(Next::Look(self.inner.timing.look))
            }
            Err(SendError::NotNow) => {
                self.take_back(to, &claimed).await?;
                self.changed(own.root_id).await;
                Ok(Next::Look(self.inner.timing.look / 4))
            }
            Err(SendError::Refused(why)) => {
                self.take_back(to, &claimed).await?;
                let now = svc::session(self.db(), to).await?;
                if now.is_none_or(|now| now.stop_epoch != epoch) {
                    // For the stop: what it left waits for the user.
                    return Ok(Next::Now);
                }
                if task.is_some() {
                    self.not_started(own, &why).await?;
                } else {
                    self.refused(to, &taken, &why).await?;
                }
                Ok(Next::Now)
            }
            Err(SendError::Unknown(why)) => {
                self.lost_track(to, &why).await;
                Ok(Next::Look(self.inner.timing.look))
            }
        }
    }

    /// `claimed` never went out.
    pub(super) async fn take_back(&self, to: i32, claimed: &svc::Claimed) -> Result<(), DbError> {
        {
            let mut state = self.state();
            state.flights.remove(&to);
            state.begun.remove(&to);
        }
        svc::unclaim(self.db(), claimed).await
    }

    async fn join_turn(
        &self,
        own: &SessionRow,
        turn: Running,
        inbox: Vec<MessageRow>,
    ) -> Result<Next, DbError> {
        let (to, timing) = (own.conversation_id, self.inner.timing);
        if turn.takes == Takes::Pull && self.state().offers.contains_key(&to) {
            return Ok(Next::Look(timing.look));
        }
        let channel = match turn.takes {
            Takes::Pull => Channel::Pull,
            _ => Channel::Steer,
        };
        let (taken, mut text) = self.batch(own, inbox).await?;
        let asks = taken.iter().any(|row| !row.kind.only_tells());
        if channel == Channel::Pull {
            let message = Outgoing {
                conversation_id: to,
                delivery_id: String::new(),
                text,
                asks,
            };
            match self.sessions().screened(&turn.connection_id, &message).await {
                Ok(screened) => text = screened,
                Err(SendError::Refused(why)) => {
                    self.refused(to, &taken, &why).await?;
                    return Ok(Next::Now);
                }
                Err(_) => return Ok(Next::Look(timing.look)),
            }
        }
        let claimed = svc::claim(self.db(), &taken, channel, own.stop_epoch).await?;
        let Some(claimed) = claimed else {
            return Ok(Next::Now);
        };
        self.changed(own.root_id).await;
        if channel == Channel::Pull {
            let offer = Offer {
                connection_id: turn.connection_id.clone(),
                claimed,
                text,
                handed_out: false,
            };
            self.state().offers.insert(to, offer);
            // The turn may have ended as it was laid out, and taken nothing
            // back.
            let over = match self.sessions().look(to).await {
                Look::Running(now) => {
                    (now.turn, now.connection_id) != (turn.turn, turn.connection_id)
                }
                Look::Held => false,
                Look::Idle { .. } | Look::Closed => true,
            };
            if over {
                self.take_offer_back(to).await;
                return Ok(Next::Now);
            }
            return Ok(Next::Look(timing.look));
        }
        let message = Outgoing {
            conversation_id: to,
            delivery_id: claimed.delivery_id.clone(),
            text,
            asks,
        };
        let steered = self
            .sessions()
            .steer(&turn.connection_id, turn.turn, &message)
            .await;
        match steered {
            Ok(()) => self.received(&claimed.delivery_id).await,
            Err(SendError::NotNow) => {
                svc::unclaim(self.db(), &claimed).await?;
                self.changed(own.root_id).await;
                return Ok(Next::Look(timing.look / 4));
            }
            Err(SendError::Refused(why)) => {
                svc::unclaim(self.db(), &claimed).await?;
                self.refused(to, &taken, &why).await?;
            }
            Err(SendError::Unknown(_)) => {
                self.resolve(to, &claimed.delivery_id, false).await?;
            }
        }
        self.changed(own.root_id).await;
        Ok(Next::Now)
    }

    /// Whether the agent got `delivery_id`, now that nobody can say: by its own
    /// record, else what the rules make of not knowing.
    pub(super) async fn resolve(
        &self,
        to: i32,
        delivery_id: &str,
        told_by_run: bool,
    ) -> Result<bool, DbError> {
        if self.sessions().own_record_names(to, delivery_id).await {
            svc::confirm(self.db(), delivery_id).await?;
            return Ok(true);
        }
        for id in svc::lose(self.db(), delivery_id, told_by_run).await? {
            self.wake(id);
        }
        Ok(false)
    }

    // -----------------------------------------------------------------------
    // What the connection says of a delivery
    // -----------------------------------------------------------------------

    /// The request is about to be written to the agent. An error keeps it from
    /// being written.
    pub async fn attempted(&self, conversation_id: i32, delivery_id: &str) -> Result<(), String> {
        let row = svc::session(self.db(), conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = self.state();
        let begun = state.begun.get(&conversation_id);
        let begun = begun.filter(|begun| begun.delivery_id == delivery_id);
        let epoch = begun.map(|begun| begun.epoch);
        if epoch.is_none() || epoch != row.map(|row| row.stop_epoch) {
            return Err("the conversation was stopped".to_owned());
        }
        state.opens.remove(&conversation_id);
        match state.flights.get_mut(&conversation_id) {
            Some(flight) if flight.claimed.delivery_id == delivery_id => {
                flight.attempted = true;
                Ok(())
            }
            _ => Err("the message was called off".to_owned()),
        }
    }

    /// The agent has it.
    pub async fn received(&self, delivery_id: &str) {
        self.state()
            .flights
            .retain(|_, flight| flight.claimed.delivery_id != delivery_id);
        if self.keep_receipt(delivery_id).await {
            return;
        }
        // Nobody else knows of it: left so, it would count as on its way.
        let (this, delivery_id) = (self.clone(), delivery_id.to_owned());
        tokio::spawn(async move {
            for _ in 0..RECEIPT_TRIES {
                tokio::time::sleep(this.inner.timing.look).await;
                if this.keep_receipt(&delivery_id).await {
                    return;
                }
            }
        });
    }

    async fn keep_receipt(&self, delivery_id: &str) -> bool {
        match svc::confirm(self.db(), delivery_id).await {
            Ok(true) => {
                if let Some(root_id) = self.root_of_delivery(delivery_id).await {
                    self.changed(root_id).await;
                }
                true
            }
            Ok(false) => true,
            Err(error) => {
                log("a receipt was not kept", 0, &error);
                false
            }
        }
    }

    async fn root_of_delivery(&self, delivery_id: &str) -> Option<i32> {
        use crate::db::entities::collab_message::{Column, Entity};
        Entity::find()
            .filter(Column::DeliveryId.eq(delivery_id))
            .one(self.db())
            .await
            .ok()?
            .map(|row| row.root_id)
    }

    // -----------------------------------------------------------------------
    // `check_user_feedback`
    // -----------------------------------------------------------------------

    /// What is laid out for the agent on `connection_id`: the delivery and its
    /// text. Once: two calls at the same time don't both get it.
    pub async fn laid_out(&self, connection_id: &str) -> Option<(String, String)> {
        let (delivery_id, text) = {
            let mut state = self.state();
            let offer = state
                .offers
                .values_mut()
                .find(|offer| offer.connection_id == connection_id && !offer.handed_out)?;
            offer.handed_out = true;
            (offer.claimed.delivery_id.clone(), offer.text.clone())
        };
        // Another runtime may have stopped the conversation meanwhile.
        let under_way = svc::is_under_way(self.db(), &delivery_id).await;
        matches!(under_way, Ok(true)).then_some((delivery_id, text))
    }

    /// The call that picked `delivery_id` up passed it on.
    pub async fn picked_up(&self, delivery_id: &str) {
        self.state()
            .offers
            .retain(|_, offer| offer.claimed.delivery_id != delivery_id);
        self.received(delivery_id).await;
    }

    /// The turn it was laid out in is over: back it goes, unless a call had it
    /// in hand.
    pub(super) async fn take_offer_back(&self, conversation_id: i32) {
        let Some(offer) = self.state().offers.remove(&conversation_id) else {
            return;
        };
        let done = match offer.handed_out {
            false => svc::unclaim(self.db(), &offer.claimed).await,
            true => self
                .resolve(conversation_id, &offer.claimed.delivery_id, false)
                .await
                .map(|_| ()),
        };
        if let Err(error) = done {
            log("a message was not taken back", conversation_id, &error);
        }
    }

    /// Every message in a delivery, by delivery: what the interface calls it.
    pub(super) fn by_delivery(rows: Vec<MessageRow>) -> HashMap<String, Vec<MessageRow>> {
        let mut out: HashMap<String, Vec<MessageRow>> = HashMap::new();
        for row in rows {
            if let Some(id) = row.delivery_id.clone() {
                out.entry(id).or_default().push(row);
            }
        }
        out
    }
}
