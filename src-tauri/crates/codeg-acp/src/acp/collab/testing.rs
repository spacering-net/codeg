//! An engine for tests that need one and none of what it does.

use std::sync::Arc;

use async_trait::async_trait;
use sea_orm::DatabaseConnection;

use super::sessions::{
    LastStep, LeftRunning, Look, Outgoing, Running, SendError, Sessions, Takes,
};
use super::tools::starts_nothing;
use super::turns::EndedTurn;
use super::{Collab, Me, Timing};
use crate::acp::types::AcpEvent;
use crate::db::entities::collab_session as session;

/// Every conversation stands like this, and nothing opens.
pub struct Standing(pub Look);

#[async_trait]
impl Sessions for Standing {
    async fn look(&self, _: i32) -> Look {
        self.0.clone()
    }

    async fn open(&self, _: &session::Model) -> Result<(), String> {
        Err("nothing opens here.".to_owned())
    }

    async fn send(&self, _: &str, _: &Outgoing) -> Result<(), SendError> {
        Err(SendError::NotNow)
    }

    async fn steer(&self, _: &str, _: u64, _: &Outgoing) -> Result<(), SendError> {
        Err(SendError::NotNow)
    }

    async fn has_read(&self, _: i32, _: &str) -> Option<bool> {
        None
    }

    async fn own_record_names(&self, _: i32, _: &str) -> bool {
        false
    }

    async fn in_users_turn(&self, _: i32) -> bool {
        false
    }

    async fn last_reply(&self, _: i32, _: &[String]) -> Option<String> {
        None
    }

    async fn ended_turns(&self, _: i32) -> Vec<EndedTurn> {
        Vec::new()
    }

    async fn takes(&self, _: i32) -> Takes {
        match &self.0 {
            Look::Running(turn) => turn.takes,
            _ => Takes::Nothing,
        }
    }

    async fn reaches_others(&self, _: i32) -> bool {
        true
    }

    async fn left_running(&self, _: i32) -> Option<Box<dyn LeftRunning>> {
        None
    }

    async fn cancel(&self, _: i32, _: bool) {}

    async fn screened(&self, _: &str, message: &Outgoing) -> Result<String, SendError> {
        Ok(message.text.clone())
    }

    async fn close(&self, _: i32) {}

    async fn discard(&self, _: i32) {}

    async fn connection_of(&self, _: i32) -> Option<String> {
        None
    }

    async fn in_a_turn(&self) -> Vec<(i32, Option<chrono::DateTime<chrono::Utc>>)> {
        Vec::new()
    }

    async fn still_at(&self, _: i32, _: chrono::DateTime<chrono::Utc>) -> bool {
        false
    }

    async fn last_step(&self, _: i32) -> Option<LastStep> {
        None
    }

    async fn tell_lists(&self, _: &[i32]) {}

    async fn tell_left(&self, _: i32, _: AcpEvent) {}

    async fn note_moved(&self, _: i32, _: chrono::DateTime<chrono::Utc>) {}

    fn tell_tree(&self, _: i32) {}
}

/// An agent called `name` that `parent_id` started, about to begin on its task: its
/// conversation.
pub async fn start_under(db: &DatabaseConnection, parent_id: i32, name: &str) -> i32 {
    start_in(db, parent_id, name, None).await
}

/// [`start_under`]. `worktree`: in a copy called so, which is still to be made.
pub async fn start_in(
    db: &DatabaseConnection,
    parent_id: i32,
    name: &str,
    worktree: Option<&str>,
) -> i32 {
    use crate::db::service::collab_service::{reserve, NewAgent, Reserved};
    use crate::db::service::conversation_service;

    let parent = conversation_service::get_by_id(db, parent_id).await.expect("the parent");
    let new = NewAgent {
        parent_id,
        task: "look into it",
        options: None,
        folder_id: parent.folder_id,
        agent_type: crate::models::agent::AgentType::Codex,
        instance: None,
        title: Some(name.to_owned()),
        assistant: None,
        worktree,
        depth_limit: 8,
        parallel_limit: 8,
        epoch: 0,
    };
    match reserve(db, new).await.expect("reserve") {
        Reserved::Yes { conversation, .. } => conversation.id,
        refused => panic!("{name} was not started: {refused:?}"),
    }
}

/// Whatever waits for `to` reaches it, as the message of its next turn.
pub async fn hand_over(db: &DatabaseConnection, to: i32) {
    use crate::db::entities::collab_message::Channel;
    use crate::db::service::collab_service::{claim, confirm, inbox, session};

    let own = session(db, to).await.expect("read").expect("in a tree");
    let waiting = inbox(db, to).await.expect("what waits");
    let claimed = claim(db, &waiting, Channel::Turn, own.stop_epoch).await.expect("claim");
    let claimed = claimed.expect("something waits, and may go");
    confirm(db, &claimed.delivery_id).await.expect("confirm");
}

/// The agent `id` is through with its work, `reply` being its report.
pub async fn report(db: &DatabaseConnection, id: i32, reply: &str) {
    use crate::db::service::collab_service::{finish_run, open_run_of, RunEnd};

    let run = open_run_of(db, id).await.expect("read").expect("it works on something");
    let end = RunEnd::Completed(reply.to_owned());
    finish_run(db, &run.id, end).await.expect("finish").expect("it was open");
}

/// Whether the agent `id` works on something.
pub async fn works(db: &DatabaseConnection, id: i32) -> bool {
    let run = crate::db::service::collab_service::open_run_of(db, id).await;
    run.expect("read").is_some()
}

/// An engine over `db` that starts and reaches nobody.
pub fn idle(db: &DatabaseConnection) -> Collab {
    Collab::new(
        db.clone(),
        Arc::new(Standing(Look::Closed)),
        starts_nothing(),
        Me::alone(),
        Timing::default(),
    )
}

/// An engine over `db` whose conversations are all at a turn of the user's on
/// `connection_id`, where the agent picks messages up itself.
pub fn picks_up(db: &DatabaseConnection, connection_id: &str) -> Collab {
    let turn = Running {
        connection_id: connection_id.to_owned(),
        turn: 0,
        delivery_id: None,
        own: false,
        takes: Takes::Pull,
    };
    Collab::new(
        db.clone(),
        Arc::new(Standing(Look::Running(turn))),
        starts_nothing(),
        Me::alone(),
        Timing {
            gather: std::time::Duration::ZERO,
            ..Timing::default()
        },
    )
}
