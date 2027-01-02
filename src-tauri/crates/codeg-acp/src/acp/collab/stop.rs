//! Stopping.
//!
//! A stop is written first, in one step, for all it takes in: from then on
//! nothing begins under it. Only then are the turns called off. It goes by the
//! database, not by connections: what started an agent may be closed itself.

use std::collections::HashSet;

use super::{log, Collab};
use crate::db::error::DbError;
use crate::db::service::collab_service::{self as svc, Stopped, StoppedBy};
use crate::db::service::pending_question_service;

impl Collab {
    /// All there is to stop of a conversation that is in no tree.
    async fn close_questions(&self, conversation_id: i32) -> Result<(), DbError> {
        let closed = pending_question_service::close_all_in(self.db(), conversation_id).await?;
        if !closed.is_empty() {
            self.changed(conversation_id).await;
        }
        Ok(())
    }

    /// The user stops what `conversation_id` is at. An agent's work ends with
    /// all it started, and whoever waits for it is told; the agents of a
    /// conversation of the user's go on, and what they report waits until the
    /// user writes again.
    #[codeg_macros::boxed_async]
    pub async fn user_stops(&self, conversation_id: i32) {
        let done = async {
            let Some(own) = svc::session(self.db(), conversation_id).await? else {
                svc::stop_alone(self.db(), conversation_id).await?;
                self.changed(conversation_id).await;
                return Ok(());
            };
            if own.parent_id.is_none() {
                svc::pause_root(self.db(), conversation_id).await?;
                self.state().begun.remove(&conversation_id);
                pending_question_service::close_all_in(self.db(), conversation_id).await?;
                self.changed(own.root_id).await;
                return Ok(());
            }
            self.stop(conversation_id, StoppedBy::User, false).await?;
            Ok::<_, DbError>(())
        };
        if let Err(error) = done.await {
            log("the stop was not kept", conversation_id, &error);
        }
    }

    /// Stop what `conversation_id` works on and all under it, and tell who has
    /// to know.
    pub(super) async fn stop(
        &self,
        conversation_id: i32,
        by: StoppedBy,
        deleting: bool,
    ) -> Result<Stopped, DbError> {
        // A turn the user began with an agent is theirs, not work its parent
        // gave it.
        let users_turn = by == StoppedBy::Parent
            && self.sessions().in_users_turn(conversation_id).await;
        // What the agent certainly hasn't got: writing it is refused from the
        // moment the stop is kept.
        let unwritten: HashSet<i32> = {
            let state = self.state();
            let flights = state.flights.iter().filter(|(_, flight)| !flight.attempted);
            flights.map(|(id, _)| *id).collect()
        };
        let stopped = svc::stop(self.db(), conversation_id, by, deleting, &unwritten).await?;
        if stopped.conversations.is_empty() {
            return Ok(stopped);
        }
        let root_id = svc::root_of(self.db(), conversation_id).await?;
        let mut asked_in = HashSet::new();
        for id in &stopped.conversations {
            // What its run waited for to end: seen to right here.
            let run = svc::last_run_of(self.db(), *id).await?;
            {
                let mut state = self.state();
                if let Some(run) = run {
                    state.held.remove(&run.id);
                    asked_in.extend(run.asked_in);
                }
                state.begun.remove(id);
                state.flights.remove(id);
                state.offers.remove(id);
            }
            // The one named may be the root, whose turn isn't its agents'.
            if *id == root_id {
                continue;
            }
            if stopped.never_started.contains(id) {
                self.sessions().discard(*id).await;
            } else if *id == conversation_id && !deleting {
                if !users_turn {
                    self.sessions().cancel(*id, stopped.had_work).await;
                }
            } else {
                self.sessions().close(*id).await;
            }
        }
        self.changed(root_id).await;
        self.sessions().tell_lists(&stopped.conversations).await;
        for id in &stopped.told {
            self.wake(*id);
        }
        if let Ok(Some(own)) = svc::session(self.db(), conversation_id).await {
            if let Some(parent) = own.parent_id {
                self.settle_if_through(parent).await;
            }
        }
        for run_id in asked_in {
            self.settle_asker(&run_id).await;
        }
        Ok(stopped)
    }

    /// `conversation_id` is about to be deleted by the user: what it works on
    /// ends, with all under it. Before its row goes.
    pub async fn deleting(&self, conversation_id: i32) {
        let done = async {
            let Some(own) = svc::session(self.db(), conversation_id).await? else {
                return self.close_questions(conversation_id).await;
            };
            let by = match own.parent_id {
                // This was seen to before.
                Some(_) if own.deleting => return Ok(()),
                Some(_) => StoppedBy::User,
                None => StoppedBy::Settled,
            };
            self.stop(conversation_id, by, true).await?;
            Ok::<_, DbError>(())
        };
        if let Err(error) = done.await {
            log("what the deleted conversation started was not stopped", conversation_id, &error);
        }
    }

    /// The work of `conversation_id` is over (its result was handed in, it was
    /// called off, its connection was closed for good): all it started ends
    /// with it, and nobody is told. Of an agent it is the user's doing, which
    /// whoever waits for its report hears of.
    #[codeg_macros::boxed_async]
    pub async fn work_is_over(&self, conversation_id: i32) {
        let done = async {
            let Some(own) = svc::session(self.db(), conversation_id).await? else {
                // One it is just starting would come after the end of it.
                if self.state().starting.contains_key(&conversation_id) {
                    return svc::stop_alone(self.db(), conversation_id).await;
                }
                return self.close_questions(conversation_id).await;
            };
            let by = match own.parent_id {
                Some(_) => StoppedBy::User,
                None => StoppedBy::Settled,
            };
            self.stop(conversation_id, by, false).await?;
            Ok::<_, DbError>(())
        };
        if let Err(error) = done.await {
            log("what the conversation started was not stopped", conversation_id, &error);
        }
    }
}
