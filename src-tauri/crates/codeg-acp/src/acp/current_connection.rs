//! Which connection a conversation runs on.
//!
//! It has one at a time, and yet neither its row nor a connection's own word
//! says which. When the user takes it to another agent, the connection it
//! leaves can still have something to say: the end of its last turn, its own
//! end. The one it goes to is open before the row names its agent, which the
//! move's commit writes once that agent has taken the message. So whoever
//! looks for a conversation's connection asks [`ConnectionManager::runs_on`],
//! and whoever writes to a conversation because of what a connection said
//! writes while it holds the answer of [`ConnectionManager::hold_standing`].

use std::sync::PoisonError;

use codeg_protocol::agent::AgentInstanceId;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use tokio::sync::{MutexGuard, RwLock};

use crate::acp::connection::{session_host, AgentConnection};
use crate::acp::delegation::instances::conversation_instance;
use crate::acp::manager::{launch_dir_matches, ConnectionManager};
use crate::acp::selection::SelectionOwners;
use crate::acp::session_state::SessionState;
use crate::acp::types::ConnectionStatus;
use crate::db::entities::conversation::{self, ConversationStatus};
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::db::error::DbError;
use crate::db::service::conversation_service;
use crate::models::agent::AgentType;
use crate::moves;

/// How many given up forks the manager knows ([`ConnectionManager::give_up_fork`]).
const GIVEN_UP_CAP: usize = 64;

/// What a conversation runs on.
#[derive(Debug, Clone)]
pub(crate) struct RunsOn {
    pub row: conversation::Model,
    /// Its live connection.
    pub connection_id: Option<String>,
    /// That connection's agent and source; its row's when there is none.
    pub instance: AgentInstanceId,
}

/// What the session on `conn` runs on. The entry's own word stays with the
/// conversation's row while a move to another account waits for its message.
fn source(conn: &AgentConnection) -> AgentInstanceId {
    match session_host::of(&conn.id) {
        Some(host) => host.launch().instance,
        None => conn.instance().clone(),
    }
}

/// How a connection stands to a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The conversation runs on it, and its row names its agent.
    Current,
    /// The conversation is on its way to it: the row still names the agent it
    /// leaves.
    Next,
    /// The conversation goes on elsewhere.
    Past,
}

impl Standing {
    /// Whether what the connection says of its turns is the conversation's.
    pub fn speaks(self) -> bool {
        self != Self::Past
    }
}

/// What became of a turn ([`ConnectionManager::settle_status`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    Completed,
    /// The connection broke. Without a turn that ran, nothing failed.
    Failed,
    /// The user stopped it, if it still ran.
    Stopped,
}

impl ConnectionManager {
    /// What `conversation_id` runs on; `None` without a row. A connection in
    /// a folder the conversation has left is none of its own.
    pub(crate) async fn runs_on(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
    ) -> Result<Option<RunsOn>, DbError> {
        let row = conversation::Entity::find_by_id(conversation_id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(db)
            .await?;
        let Some((row, kind)) = row.and_then(|row| {
            let kind = AgentType::from_wire(&row.agent_type)?;
            Some((row, kind))
        }) else {
            return Ok(None);
        };
        let own = conversation_instance(kind, row.agent_instance.as_deref());
        let next = moves::last_boundary(db, conversation_id, MoveStatus::Pending)
            .await?
            .map(|waiting| waiting.to_instance);
        let fence = self.relocation_fence(db, conversation_id).await;
        let dir = fence.as_ref().map(|(_, path)| path.as_str());
        let sources: Vec<&AgentInstanceId> = next.iter().chain([&own]).collect();
        let live = self.connection_on(conversation_id, &sources, dir).await;
        let (connection_id, instance) = match live {
            Some((id, instance)) => (Some(id), instance),
            None => (None, own),
        };
        Ok(Some(RunsOn {
            row,
            connection_id,
            instance,
        }))
    }

    /// The live connection of `conversation_id` on the first of `sources` that
    /// has one, launched in `dir` (`None`: any): the one its prompts went to,
    /// else one it was only opened on.
    async fn connection_on(
        &self,
        conversation_id: i32,
        sources: &[&AgentInstanceId],
        dir: Option<&str>,
    ) -> Option<(String, AgentInstanceId)> {
        let connections = self.connections.lock().await;
        let mut found: Option<((usize, bool), (String, AgentInstanceId))> = None;
        for (id, conn) in connections.iter() {
            let Some(order) = sources.iter().position(|source| *source == conn.instance()) else {
                continue;
            };
            let closing =
                session_host::of(id).is_some_and(|host| host.shell().close_cause().is_some());
            let state = conn.state.read().await;
            let ended = matches!(
                state.status,
                ConnectionStatus::Disconnected | ConnectionStatus::Error
            );
            let hosts = state
                .conversation_id
                .or(state.opened_conversation_id)
                .or(state.selection_conversation_id);
            if closing || ended || hosts != Some(conversation_id) {
                continue;
            }
            if dir.is_some_and(|dir| !launch_dir_matches(state.working_dir.as_deref(), dir)) {
                continue;
            }
            let rank = (order, state.conversation_id.is_none());
            if found.as_ref().is_none_or(|(known, _)| rank < *known) {
                found = Some((rank, (id.clone(), source(conn))));
            }
        }
        found.map(|(_, live)| live)
    }

    /// The conversation `conn_id` is bound to, whose row says what became of
    /// its turns, held as [`Self::hold_say`] does; `None` once that goes on
    /// elsewhere. One that can't be read is taken for its own.
    pub(crate) async fn speaks_for(
        &self,
        db: &DatabaseConnection,
        conn_id: &str,
        state: &RwLock<SessionState>,
    ) -> Option<(i32, Option<MutexGuard<'_, SelectionOwners>>)> {
        let (conversation_id, kind) = {
            let state = state.read().await;
            (state.conversation_id?, state.agent_type)
        };
        match self.hold_say(db, conversation_id, conn_id, kind).await {
            Ok((speaks, held)) => speaks.then_some((conversation_id, Some(held))),
            Err(_) => Some((conversation_id, None)),
        }
    }

    /// The agent and source `conn_id` runs on.
    pub(crate) async fn source_of(&self, conn_id: &str) -> Option<AgentInstanceId> {
        self.connections.lock().await.get(conn_id).map(source)
    }

    /// How `conn_id`, a connection of `kind` which may have ended, stands to
    /// `conversation_id`, and what keeps it so for as long as it is held: a
    /// connection takes a conversation over under the same lock
    /// ([`crate::acp::selection`]) before its first message goes out. So what is
    /// written meanwhile on the word of the one before is never written over
    /// that message's turn.
    pub(crate) async fn hold_standing(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
        conn_id: &str,
        kind: AgentType,
    ) -> Result<(Standing, MutexGuard<'_, SelectionOwners>), DbError> {
        let owners = self.selection.lock().await;
        let owner = owners.get(&conversation_id).map(String::as_str);
        let standing = self
            .standing(db, conversation_id, conn_id, kind, owner)
            .await?;
        Ok((standing, owners))
    }

    /// [`Self::hold_standing`] for who only asks whether what `conn_id` says of
    /// its turns is the conversation's ([`Standing::speaks`]).
    pub(crate) async fn hold_say(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
        conn_id: &str,
        kind: AgentType,
    ) -> Result<(bool, MutexGuard<'_, SelectionOwners>), DbError> {
        let owners = self.selection.lock().await;
        let owner = owners.get(&conversation_id).map(String::as_str);
        // It is for the one the conversation was opened on last, whatever the
        // row says: an ordinary turn costs no look at that.
        let speaks = owner == Some(conn_id)
            || self
                .standing(db, conversation_id, conn_id, kind, owner)
                .await?
                .speaks();
        Ok((speaks, owners))
    }

    /// A move that waits has left the agent it goes from, except for a
    /// connection opened there since. Between two sources of one agent the
    /// connection is the same, so there is nothing to tell apart. `owner`: the
    /// connection the conversation was opened on last.
    async fn standing(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
        conn_id: &str,
        kind: AgentType,
        owner: Option<&str>,
    ) -> Result<Standing, DbError> {
        if self.is_superseded(owner, conversation_id, conn_id).await {
            return Ok(Standing::Past);
        }
        let row = conversation::Entity::find_by_id(conversation_id)
            .one(db)
            .await?;
        // Nothing it could be mistaken for.
        let Some(row) = row else {
            return Ok(Standing::Current);
        };
        let goes_to = moves::last_boundary(db, conversation_id, MoveStatus::Pending)
            .await?
            .map(|waiting| waiting.to_instance.kind());
        let named = row.agent_type == kind.as_wire();
        if named && goes_to.is_none_or(|to| to == kind) {
            return Ok(Standing::Current);
        }
        let opened_last = owner == Some(conn_id);
        Ok(if named && opened_last {
            Standing::Current
        } else if !named && (opened_last || goes_to == Some(kind)) {
            Standing::Next
        } else {
            Standing::Past
        })
    }

    /// Whether `conn_id` has ended, and the messages of `conversation_id` go to
    /// `owner`, the connection it was opened on last. That one may be of the
    /// same agent: the conversation went away and came back.
    async fn is_superseded(
        &self,
        owner: Option<&str>,
        conversation_id: i32,
        conn_id: &str,
    ) -> bool {
        let connections = self.connections.lock().await;
        let Some(owner) = owner.and_then(|owner| connections.get(owner)) else {
            return false;
        };
        !connections.contains_key(conn_id)
            && owner.state.read().await.conversation_id == Some(conversation_id)
    }

    /// Settle `conversation_id` for what became of a turn on `conn_id`, a
    /// connection of `kind`. Nothing once the conversation goes on elsewhere.
    #[codeg_macros::boxed_async]
    pub async fn settle_status(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
        conn_id: &str,
        kind: AgentType,
        settled: Settled,
    ) -> Result<(), DbError> {
        let (speaks, _held) = self.hold_say(db, conversation_id, conn_id, kind).await?;
        if !speaks {
            return Ok(());
        }
        match settled {
            Settled::Completed => {
                // Not over a later turn that failed or was stopped.
                let completed = ConversationStatus::Completed;
                for from in [
                    ConversationStatus::InProgress,
                    ConversationStatus::PendingReview,
                ] {
                    conversation_service::update_status_if(
                        db,
                        conversation_id,
                        from,
                        completed.clone(),
                    )
                    .await?;
                }
            }
            Settled::Failed => {
                conversation_service::fail_running_turn(db, conversation_id).await?;
            }
            Settled::Stopped => {
                let running = ConversationStatus::InProgress;
                let stopped = ConversationStatus::Cancelled;
                conversation_service::update_status_if(db, conversation_id, running, stopped)
                    .await?;
            }
        }
        Ok(())
    }

    /// Write `session_id`, which `conn_id` starts, to `conversation_id`, unless
    /// it isn't for whoever hears of it to write: the row holds the session of
    /// the agent it names, and not one a rewind has since put another in the
    /// place of; one that an account move opened afresh is the move's
    /// to write, once it commits, and a fork's that may not be kept, the fork's.
    /// Whether it was written, and the row that keeps the session from before
    /// ([`conversation_service::bind_external_id`]).
    #[codeg_macros::boxed_async]
    pub async fn bind_session(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
        conn_id: &str,
        kind: AgentType,
        session_id: &str,
    ) -> Result<(bool, Option<i32>), DbError> {
        let forking = match self.get_state(conn_id).await {
            Some(state) => state.read().await.fork_writes_session,
            None => self.gave_up_fork(conn_id, session_id),
        };
        // Heard of late: the conversation has gone on in another session.
        let left = session_host::rewound_sessions(conn_id);
        let left = left.iter().any(|session| session == session_id);
        if forking || left || session_host::moves_write(conn_id, session_id) {
            return Ok((false, None));
        }
        let (standing, _held) = self
            .hold_standing(db, conversation_id, conn_id, kind)
            .await?;
        if standing != Standing::Current {
            return Ok((false, None));
        }
        let continues = crate::acp::continued_session_ids(conn_id, kind, session_id);
        let preserved =
            conversation_service::bind_external_id(db, conversation_id, session_id, &continues)
                .await?;
        Ok((true, preserved))
    }

    /// The fork that `conn_id` made in the session `session_id` isn't kept.
    /// Known from before the connection ends: that session's start can be heard
    /// of after it has, and its state with it
    /// ([`SessionState::fork_writes_session`]).
    pub(crate) fn give_up_fork(&self, conn_id: &str, session_id: &str) {
        let given_up = &self.forks_given_up;
        let mut given_up = given_up.lock().unwrap_or_else(PoisonError::into_inner);
        if given_up.len() == GIVEN_UP_CAP {
            given_up.pop_front();
        }
        given_up.push_back((conn_id.to_owned(), session_id.to_owned()));
    }

    fn gave_up_fork(&self, conn_id: &str, session_id: &str) -> bool {
        let given_up = &self.forks_given_up;
        let given_up = given_up.lock().unwrap_or_else(PoisonError::into_inner);
        given_up
            .iter()
            .any(|(on, session)| on == conn_id && session == session_id)
    }
}

/// Conversations that go to another agent, for the tests here and of who asks.
#[cfg(test)]
pub(crate) mod testing {
    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};

    use super::*;
    use crate::db::entities::conversation_instance_move;

    /// The move `seq` of `conversation_id`, with the past handed over.
    pub(crate) async fn add_move(
        db: &DatabaseConnection,
        conversation_id: i32,
        seq: i32,
        [from, to]: [&str; 2],
        status: MoveStatus,
    ) -> conversation_instance_move::Model {
        conversation_instance_move::ActiveModel {
            conversation_id: Set(conversation_id),
            seq: Set(seq),
            from_instance: Set(from.into()),
            to_instance: Set(to.into()),
            method: Set("fresh_with_handoff".into()),
            reason: Set("manual".into()),
            actor: Set("interactive".into()),
            status: Set(status),
            planned_files: Set("[]".into()),
            created_at: Set(chrono::Utc::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("the move")
    }

    /// The conversation's row names `kind` from now on, and `session`.
    pub(crate) async fn set_agent(
        db: &DatabaseConnection,
        conversation_id: i32,
        kind: AgentType,
        session: Option<&str>,
    ) {
        let row = conversation::Entity::find_by_id(conversation_id)
            .one(db)
            .await
            .expect("read")
            .expect("its row");
        let mut row = row.into_active_model();
        row.agent_type = Set(kind.as_wire().into_owned());
        row.external_id = Set(session.map(str::to_owned));
        row.update(db).await.expect("written");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set, TransactionTrait};
    use tokio::time::timeout;

    use super::testing::{add_move, set_agent};
    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::db::AppDatabase;
    use crate::web::event_bridge::EventEmitter;

    const A: AgentType = AgentType::ClaudeCode;
    const B: AgentType = AgentType::Codex;
    const SIDES: [&str; 2] = ["claude_code", "codex"];

    async fn open(manager: &ConnectionManager, id: &str, kind: AgentType, conversation_id: i32) {
        manager
            .insert_test_connection(id, kind, None, EventEmitter::Noop)
            .await;
        manager
            .bind_selection_conversation(id, conversation_id, None)
            .await
            .expect("it is open");
    }

    /// The connection ends as one does: its last word on the selection first.
    async fn end(manager: &ConnectionManager, id: &str) {
        let state = manager.get_state(id).await.expect("it is open");
        manager.selection.finalize(id, &state).await;
        manager.connections.lock().await.remove(id);
    }

    async fn conversation(db: &AppDatabase) -> i32 {
        let folder = seed_folder(db, "/tmp/codeg-current-connection").await;
        seed_conversation(db, folder, A).await
    }

    #[tokio::test]
    async fn a_conversation_runs_on_its_live_connection_else_on_what_its_row_says() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        let runs = || async {
            let runs = manager.runs_on(&db.conn, id).await.expect("read");
            let runs = runs.expect("its row");
            (runs.connection_id, runs.instance.to_string())
        };
        assert_eq!(runs().await, (None, "claude_code".into()));
        open(&manager, "a", A, id).await;
        assert_eq!(runs().await, (Some("a".into()), "claude_code".into()));

        // It goes to another agent: there as soon as that connection is open,
        // though the row names the one before.
        let row = add_move(&db.conn, id, 1, SIDES, MoveStatus::Pending).await;
        assert_eq!(runs().await, (Some("a".into()), "claude_code".into()));
        open(&manager, "b", B, id).await;
        assert_eq!(runs().await, (Some("b".into()), "codex".into()));
        end(&manager, "a").await;

        let mut row = row.into_active_model();
        row.status = Set(MoveStatus::Committed);
        row.update(&db.conn).await.expect("written");
        set_agent(&db.conn, id, B, Some("s-b")).await;
        assert_eq!(runs().await, (Some("b".into()), "codex".into()));
        end(&manager, "b").await;
        assert_eq!(runs().await, (None, "codex".into()));

        assert!(manager.runs_on(&db.conn, 9_999).await.expect("read").is_none());
    }

    /// Another conversation's connection, one of another source and one that
    /// has ended are not its own.
    #[tokio::test]
    async fn only_its_own_live_connection_counts() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let other = conversation(&db).await;
        let manager = ConnectionManager::new();
        open(&manager, "elsewhere", A, other).await;
        let work: AgentInstanceId = "claude_code@work".parse().unwrap();
        manager
            .insert_test_connection_on("work", work, None, EventEmitter::Noop)
            .await;
        open(&manager, "ended", A, id).await;
        for id_of in ["work", "ended"] {
            let state = manager.get_state(id_of).await.expect("it is open");
            let mut state = state.write().await;
            state.conversation_id = Some(id);
            if id_of == "ended" {
                state.status = ConnectionStatus::Disconnected;
            }
        }
        let runs = manager.runs_on(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(runs.connection_id, None);
    }

    #[tokio::test]
    async fn a_connection_that_was_left_no_longer_speaks_for_the_conversation() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        let stands = |conn_id: &'static str, kind| {
            let (manager, db) = (&manager, &db);
            async move {
                let held = manager.hold_standing(&db.conn, id, conn_id, kind).await;
                held.unwrap().0
            }
        };
        open(&manager, "a", A, id).await;
        assert_eq!(stands("a", A).await, Standing::Current);
        assert_eq!(stands("b", B).await, Standing::Past);

        // The move waits: "a" has the conversation until it has ended.
        let row = add_move(&db.conn, id, 1, SIDES, MoveStatus::Pending).await;
        assert_eq!(stands("a", A).await, Standing::Current);
        end(&manager, "a").await;
        assert_eq!(stands("a", A).await, Standing::Past);
        open(&manager, "b", B, id).await;
        assert_eq!(stands("b", B).await, Standing::Next);
        assert_eq!(stands("a", A).await, Standing::Past);

        // "b" broke off, and the conversation is open on its agent again.
        end(&manager, "b").await;
        open(&manager, "a-again", A, id).await;
        assert_eq!(stands("a-again", A).await, Standing::Current);
        assert_eq!(stands("a", A).await, Standing::Past);
        let mut row = row.into_active_model();
        row.status = Set(MoveStatus::RolledBack);
        row.update(&db.conn).await.expect("written");
        assert_eq!(stands("b", B).await, Standing::Past);
        assert_eq!(stands("a-again", A).await, Standing::Current);

        // It went over.
        end(&manager, "a-again").await;
        set_agent(&db.conn, id, B, Some("s-b")).await;
        assert_eq!(stands("a-again", A).await, Standing::Past);
        assert_eq!(stands("b", B).await, Standing::Current);
    }

    /// It went away and came back to a new connection of the same agent: once
    /// that has taken a message, the first one is as much in the past as one of
    /// another agent.
    #[tokio::test]
    async fn a_connection_that_ended_has_no_say_once_another_one_took_over() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        open(&manager, "a", A, id).await;
        end(&manager, "a").await;
        open(&manager, "a-again", A, id).await;
        let settle = |conn_id: &'static str, settled| {
            let (manager, db) = (&manager, &db.conn);
            async move {
                let written = manager.settle_status(db, id, conn_id, A, settled).await;
                written.expect("written");
                let row = conversation::Entity::find_by_id(id).one(db).await;
                let row = row.expect("read").expect("its row");
                (row.status, row.turn_failed)
            }
        };
        // Only opened there: the last turn was the first one's.
        let failed = (ConversationStatus::Cancelled, true);
        assert_eq!(settle("a", Settled::Failed).await, failed);

        let state = manager.get_state("a-again").await.expect("it is open");
        state.write().await.conversation_id = Some(id);
        assert_eq!(settle("a", Settled::Completed).await, failed);
        // Nor does a turn that completed take back that the one after failed.
        assert_eq!(settle("a-again", Settled::Completed).await, failed);
        let review = ConversationStatus::PendingReview;
        conversation_service::update_status(&db.conn, id, review)
            .await
            .expect("written");
        let completed = (ConversationStatus::Completed, false);
        assert_eq!(settle("a-again", Settled::Completed).await, completed);
        // With no turn there is nothing to break, or to stop.
        for ended in [Settled::Failed, Settled::Stopped] {
            assert_eq!(settle("a-again", ended).await, completed);
        }
    }

    /// The database has one connection. Taken, nobody else can ask or write.
    const NO_ANSWER: Duration = Duration::from_millis(50);

    #[tokio::test]
    async fn an_ordinary_turn_costs_no_look_at_the_row() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        open(&manager, "a", A, id).await;
        let taken = db.conn.begin().await.expect("taken");
        let held = timeout(NO_ANSWER, manager.hold_say(&db.conn, id, "a", A)).await;
        let (speaks, _) = held.expect("known without it").expect("known");
        assert!(speaks);
        taken.rollback().await.expect("given back");
    }

    /// Between the look at who has the conversation and the write no other
    /// connection takes it over: the stop would be written over its turn.
    #[tokio::test]
    async fn a_stop_is_written_before_another_connection_can_take_over() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        let _commands = manager
            .insert_test_connection_live("a", A, None, EventEmitter::Noop)
            .await;
        let state = manager.get_state("a").await.expect("it is open");
        manager.selection.take_authority_on_link("a", &state, id).await;
        state.write().await.conversation_id = Some(id);

        let taken = db.conn.begin().await.expect("taken");
        let mut stop = Box::pin(manager.cancel(&db.conn, "a"));
        assert!(timeout(NO_ANSWER, &mut stop).await.is_err(), "it has to write");
        let other = timeout(NO_ANSWER, manager.selection.lock()).await;
        assert!(other.is_err(), "the other one waits");
        taken.rollback().await.expect("given back");
        stop.await.expect("stopped");
        let row = conversation::Entity::find_by_id(id).one(&db.conn).await;
        let status = row.expect("read").expect("its row").status;
        assert_eq!(status, ConversationStatus::Cancelled);
    }

    /// The session a row holds is one of the agent it names.
    #[tokio::test]
    async fn a_session_is_written_only_for_the_agent_the_row_names() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        let binds = |conn_id: &'static str, kind| {
            let (manager, db) = (&manager, &db);
            async move {
                let bound = manager.bind_session(&db.conn, id, conn_id, kind, "s").await;
                bound.expect("asked").0
            }
        };
        open(&manager, "a", A, id).await;
        assert!(binds("a", A).await);

        // The fork writes which session the conversation is in.
        let state = manager.get_state("a").await.expect("it is open");
        state.write().await.fork_writes_session = true;
        assert!(!binds("a", A).await);
        state.write().await.fork_writes_session = false;

        // The move writes the session of the agent it goes to, as it commits.
        add_move(&db.conn, id, 1, SIDES, MoveStatus::Pending).await;
        end(&manager, "a").await;
        open(&manager, "b", B, id).await;
        assert!(!binds("a", A).await);
        assert!(!binds("b", B).await);
        set_agent(&db.conn, id, B, Some("s-b")).await;
        assert!(binds("b", B).await);
    }

    /// A cancel that comes late to the left connection doesn't stop the turn
    /// that runs on the other one.
    #[tokio::test]
    async fn a_cancel_settles_only_the_row_of_the_connections_own_conversation() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        let _commands = manager
            .insert_test_connection_live("a", A, None, EventEmitter::Noop)
            .await;
        let state = manager.get_state("a").await.expect("it is open");
        state.write().await.conversation_id = Some(id);
        let status = || async {
            let row = conversation::Entity::find_by_id(id).one(&db.conn).await;
            row.expect("read").expect("its row").status
        };
        set_agent(&db.conn, id, B, Some("s-b")).await;
        manager.cancel(&db.conn, "a").await.expect("told");
        assert_eq!(status().await, ConversationStatus::InProgress);
        set_agent(&db.conn, id, A, Some("s-a")).await;
        manager.cancel(&db.conn, "a").await.expect("told");
        assert_eq!(status().await, ConversationStatus::Cancelled);
    }

    /// Between two sources of one agent the connection stays.
    #[tokio::test]
    async fn a_move_to_another_source_leaves_the_connection_its_conversation() {
        let db = fresh_in_memory_db().await;
        let id = conversation(&db).await;
        let manager = ConnectionManager::new();
        let sources = ["claude_code", "claude_code@work"];
        add_move(&db.conn, id, 1, sources, MoveStatus::Pending).await;
        let held = manager.hold_standing(&db.conn, id, "a", A).await;
        assert_eq!(held.unwrap().0, Standing::Current);
    }
}
