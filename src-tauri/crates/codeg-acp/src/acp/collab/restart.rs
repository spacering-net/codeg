//! Taking over a tree nobody runs any more: at the start of a runtime, and
//! when the user goes on in one whose runtime died meanwhile.
//!
//! What was only waiting still waits. What was on its way may have arrived
//! (`pump`'s rules for not knowing). A turn that ran is over, whatever it was
//! at: its run fails, with what the agent's own record shows of its last words.
//! One that waits for a limit to reset is `sources::stops`' to go on with.

use std::collections::HashSet;

use sea_orm::EntityTrait;

use super::{log, Collab};
use crate::db::entities::collab_message::MessageState;
use crate::db::entities::collab_run::RunState;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::collab_service::{self as svc, RunEnd};
use crate::db::service::{conversation_stop_service, pending_question_service};

impl Collab {
    /// For the start of this runtime: go on with every tree that has work left
    /// and that no other runtime runs.
    pub async fn go_on_after_start(&self) {
        for root_id in self.with_something_left().await {
            self.go_on_with(root_id).await;
        }
    }

    /// The roots of all trees something is left in.
    async fn with_something_left(&self) -> HashSet<i32> {
        let roots = async {
            let mut roots: HashSet<i32> = HashSet::new();
            roots.extend(svc::open_runs(self.db()).await?.iter().map(|run| run.root_id));
            roots.extend(svc::with_mail(self.db()).await?.iter().map(|m| m.root_id));
            for question in pending_question_service::all_open(self.db()).await? {
                roots.insert(svc::root_of(self.db(), question.conversation_id).await?);
            }
            Ok::<_, DbError>(roots)
        };
        roots.await.unwrap_or_else(|error| {
            log("the trees left behind were not read", 0, &error);
            HashSet::new()
        })
    }

    /// The work of `conversation_id` ended with the runtime it was in (a run of
    /// a task, an automation, an assistant): so does what the agents under it
    /// were at. What the user hasn't answered stays.
    #[codeg_macros::boxed_async]
    pub async fn cut_off(&self, conversation_id: i32) {
        match svc::cut_off(self.db(), conversation_id).await {
            Ok(stopped) if stopped.conversations.is_empty() => {}
            Ok(stopped) => {
                for id in &stopped.never_started {
                    self.sessions().discard(*id).await;
                }
                self.changed(conversation_id).await;
                self.sessions().tell_lists(&stopped.conversations).await;
            }
            Err(error) => {
                log("what the conversation started was not stopped", conversation_id, &error);
            }
        }
    }

    /// For the start of this runtime, before anything goes on: a run of
    /// `codeg-cli` ended with the runtime it was in, and nobody waits for what
    /// its agents still do. Not in a tree another runtime runs.
    #[codeg_macros::boxed_async]
    pub async fn end_cli_runs(&self) {
        for root_id in self.with_something_left().await {
            let of_a_run = async {
                let row = conversation::Entity::find_by_id(root_id).one(self.db()).await?;
                if row.and_then(|row| row.source).as_deref() != Some(conversation::SOURCE_CLI) {
                    return Ok(false);
                }
                let me = &self.inner.me;
                let owner = svc::owner_of(self.db(), root_id).await?;
                Ok::<_, DbError>(owner.is_none_or(|id| id != me.id && !(me.is_alive)(&id)))
            };
            match of_a_run.await {
                Ok(true) => self.cut_off(root_id).await,
                Ok(false) => {}
                Err(error) => log("whose tree it is was not read", root_id, &error),
            }
        }
    }

    /// The user looks at the tree `conversation_id` is in: go on with it, if
    /// something is left in it and nobody does.
    #[codeg_macros::boxed_async]
    pub async fn opened(&self, conversation_id: i32) {
        let Ok(root_id) = svc::root_of(self.db(), conversation_id).await else {
            return;
        };
        if self.state().trees.contains(&root_id) {
            return;
        }
        match svc::left(self.db(), root_id).await {
            Ok(left) if left.is_empty() => {}
            Ok(_) => self.go_on_with(root_id).await,
            Err(error) => log("what is left in the tree is not known", root_id, &error),
        }
    }

    async fn go_on_with(&self, root_id: i32) {
        if !self.runs_or_takes(root_id, true).await {
            return;
        }
        self.wake_all(root_id).await;
        self.refresh(root_id).await;
    }

    pub(super) async fn take_over(&self, root_id: i32) {
        if let Err(error) = self.settle_left_behind(root_id).await {
            log("what the last runtime left was not settled", root_id, &error);
        }
        self.changed(root_id).await;
        self.wake_all(root_id).await;
    }

    async fn settle_left_behind(&self, root_id: i32) -> Result<(), DbError> {
        let members = svc::members(self.db(), root_id).await?;
        let mut ids: Vec<i32> = members.iter().map(|row| row.conversation_id).collect();
        if ids.is_empty() {
            ids.push(root_id);
        }
        pending_question_service::detach_all_of(self.db(), ids).await?;

        let on_the_way = svc::open_messages_in(self.db(), root_id)
            .await?
            .into_iter()
            .filter(|row| row.state == MessageState::Sending)
            .collect();
        for (delivery_id, rows) in Self::by_delivery(on_the_way) {
            let to = rows[0].to_id;
            let run = svc::open_run_of(self.db(), to).await?;
            let by_run = run.is_some_and(|run| run.state == RunState::Running);
            self.resolve(to, &delivery_id, by_run).await?;
        }

        let runs = svc::runs_in(self.db(), root_id).await?;
        for run in &runs {
            if run.state != RunState::Running {
                continue;
            }
            let id = run.conversation_id;
            // It goes on by itself, at its time.
            if conversation_stop_service::get(self.db(), id).await?.is_some() {
                continue;
            }
            let deliveries = svc::deliveries_of(self.db(), run).await?;
            let reply = self.sessions().last_reply(id, &deliveries).await;
            let error = "Codeg was closed while it worked on this, so it may not be done. A \
                         message sets it going again."
                .to_owned();
            self.end_run(run, RunEnd::Failed { error, reply }).await?;
        }
        for row in &members {
            self.settle_if_through(row.conversation_id).await;
        }
        Ok(())
    }
}
