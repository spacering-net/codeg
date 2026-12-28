//! What a connection may still write on a conversation that goes to another
//! agent, and what the one it goes to may write already.

use codeg_protocol::agent::{AgentInstanceId, BackgroundTaskKind};
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};

use super::*;
use crate::acp::current_connection::testing::{add_move, set_agent};
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::{BackgroundWork, DbConversationSummary};

const A: AgentType = AgentType::ClaudeCode;
const B: AgentType = AgentType::Codex;

struct Stage {
    db: AppDatabase,
    manager: ConnectionManager,
    conversation: i32,
}

impl Stage {
    /// A conversation with a turn running and work behind it, on `row`'s
    /// session `s-row`.
    async fn new(row: AgentType) -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/codeg-left-connection").await;
        let conversation = seed_conversation(&db, folder, A).await;
        set_agent(&db.conn, conversation, row, Some("s-row")).await;
        let work = [BackgroundWork::new(BackgroundTaskKind::Shell, "pnpm dev")];
        conversation_service::set_background_work(&db.conn, conversation, &work)
            .await
            .expect("written");
        Self {
            db,
            manager: ConnectionManager::new(),
            conversation,
        }
    }

    /// The conversation is on its way from A to B.
    async fn sets_out(&self) {
        let sides = ["claude_code", "codex"];
        let (db, id) = (&self.db.conn, self.conversation);
        add_move(db, id, 1, sides, MoveStatus::Pending).await;
    }

    /// The conversation's prompts go to `conn_id`, a connection of `kind`,
    /// from now on.
    async fn goes_on_at(&self, conn_id: &str, kind: AgentType) -> ConnHandle {
        let (manager, id) = (&self.manager, self.conversation);
        manager
            .insert_test_connection(conn_id, kind, None, EventEmitter::Noop)
            .await;
        let handle = manager.get_state_and_emitter(conn_id).await;
        let (state, emitter) = handle.expect("it is open");
        manager
            .selection
            .take_authority_on_link(conn_id, &state, id)
            .await;
        state.write().await.conversation_id = Some(id);
        (state, emitter)
    }

    /// `events` come to the worker of a connection of `kind` whose prompts
    /// went to the conversation.
    async fn hear(&self, kind: AgentType, events: Vec<AcpEvent>) {
        self.manager
            .insert_test_connection("c1", kind, None, EventEmitter::Noop)
            .await;
        let state = self.manager.get_state("c1").await.expect("it is open");
        state.write().await.conversation_id = Some(self.conversation);
        let (tell, told) = mpsc::channel(events.len());
        for (seq, payload) in (1u64..).zip(events) {
            tell.send(Arc::new(from_c1(seq, payload)))
                .await
                .expect("queued");
        }
        drop(tell);
        let manager = self.manager.clone_ref();
        connection_worker_loop("c1".into(), self.db.conn.clone(), manager, None, told).await;
    }

    async fn row(&self) -> DbConversationSummary {
        conversation_service::get_by_id(&self.db.conn, self.conversation)
            .await
            .expect("its row")
    }

    /// The row's session, status, and how much runs behind it.
    async fn told(&self) -> (Option<String>, String, usize) {
        let row = self.row().await;
        (row.external_id, row.status, row.background_work.len())
    }
}

/// `c1` says it.
fn from_c1(seq: u64, payload: AcpEvent) -> EventEnvelope {
    EventEnvelope {
        seq,
        connection_id: "c1".into(),
        payload,
    }
}

fn as_before() -> (Option<String>, String, usize) {
    (Some("s-row".into()), "in_progress".into(), 1)
}

fn turn_ends(stop_reason: &str) -> AcpEvent {
    AcpEvent::TurnComplete {
        origin: Default::default(),
        agents_at_work: false,
        failure: None,
        session_id: "s-late".into(),
        stop_reason: stop_reason.into(),
        agent_type: "claude_code".into(),
    }
}

fn started() -> AcpEvent {
    AcpEvent::SessionStarted {
        session_id: "s-late".into(),
    }
}

fn disconnected() -> AcpEvent {
    AcpEvent::StatusChanged {
        status: ConnectionStatus::Disconnected,
    }
}

#[tokio::test]
async fn what_the_left_connection_says_late_leaves_the_row_alone() {
    let stage = Stage::new(B).await;
    let title = AcpEvent::NativeSessionTitle {
        title: "Late".into(),
    };
    let rolled_over = AcpEvent::TranscriptRolledOver {
        transcript_id: "s-late".into(),
    };
    let late = vec![
        started(),
        turn_ends("end_turn"),
        title,
        rolled_over,
        turn_ends("refusal"),
        disconnected(),
    ];
    stage.hear(A, late).await;
    assert_eq!(stage.told().await, as_before());
    assert_ne!(stage.row().await.title.as_deref(), Some("Late"));
}

/// The same from the connection the conversation runs on.
#[tokio::test]
async fn the_connection_it_runs_on_writes_what_it_says() {
    let stage = Stage::new(A).await;
    stage.hear(A, vec![started(), turn_ends("end_turn")]).await;
    let written = (Some("s-late".into()), "pending_review".into(), 0);
    assert_eq!(stage.told().await, written);
    stage.hear(A, vec![disconnected()]).await;
    assert_eq!(stage.told().await, written);
}

/// Its turns are the conversation's from the first message on, its session
/// only once the move has committed.
#[tokio::test]
async fn the_connection_it_goes_to_writes_its_turns_but_not_its_session() {
    let stage = Stage::new(A).await;
    stage.sets_out().await;
    stage.hear(B, vec![started(), turn_ends("end_turn")]).await;
    let written = (Some("s-row".into()), "pending_review".into(), 0);
    assert_eq!(stage.told().await, written);
}

/// The one before has ended by then, whatever its row still says.
#[tokio::test]
async fn while_the_move_waits_the_one_before_has_no_say() {
    let stage = Stage::new(A).await;
    stage.sets_out().await;
    stage.hear(A, vec![turn_ends("end_turn"), disconnected()]).await;
    assert_eq!(stage.told().await, as_before());
}

/// The turn that runs, and what runs behind the conversation, are the other's.
#[tokio::test]
async fn a_replaced_connection_leaves_the_row_alone() {
    let stage = Stage::new(B).await;
    let replaced = AcpEvent::ConnectionReplaced {
        by_connection_id: "c2".into(),
        instance: AgentInstanceId::default_for(B),
    };
    stage.hear(A, vec![replaced, disconnected()]).await;
    assert_eq!(stage.told().await, as_before());
}

/// A write is tried again when the row was locked. The conversation may have
/// gone to another agent in between.
#[tokio::test]
async fn a_try_after_the_other_one_began_writes_nothing() {
    let stage = Stage::new(A).await;
    let left = stage.goes_on_at("c1", A).await;
    stage.manager.connections.lock().await.remove("c1");
    stage.goes_on_at("c2", B).await;
    let sides = ["claude_code", "codex"];
    let (db, id) = (&stage.db.conn, stage.conversation);
    let row = add_move(db, id, 1, sides, MoveStatus::Pending).await;
    let end = from_c1(1, turn_ends("end_turn"));
    let again = || handle_event(db, &stage.manager, &end, None, Some(&left));
    again().await.expect("nothing to write");
    assert_eq!(stage.told().await, as_before());

    set_agent(db, id, B, Some("s-row")).await;
    let mut row = row.into_active_model();
    row.status = Set(MoveStatus::Committed);
    row.update(db).await.expect("written");
    again().await.expect("nothing to write");
    assert_eq!(stage.told().await, as_before());
}

/// The conversation went away and came back to a new connection of the same
/// agent. The first one's end belongs to a turn from before.
#[tokio::test]
async fn an_end_told_after_the_conversation_came_back_leaves_the_new_turn_alone() {
    let stage = Stage::new(A).await;
    let left = stage.goes_on_at("c1", A).await;
    stage.manager.connections.lock().await.remove("c1");
    let (db, manager) = (&stage.db.conn, &stage.manager);
    let mut cache = HashMap::from([(
        "c1".to_owned(),
        CachedConn {
            conversation_id: stage.conversation,
            state: left.0.clone(),
            emitter: left.1.clone(),
        },
    )]);
    stage.goes_on_at("c2", A).await;
    let end = from_c1(1, turn_ends("end_turn"));
    handle_event(db, manager, &end, None, Some(&left))
        .await
        .expect("nothing to write");
    settle_ended_turn(db, manager, &mut cache, "c1", true).await;
    assert_eq!(stage.told().await, as_before());

    // With no other connection there, the row says what became of its turn.
    manager.connections.lock().await.remove("c2");
    settle_ended_turn(db, manager, &mut cache, "c1", true).await;
    let row = stage.row().await;
    assert_eq!((row.status.as_str(), row.turn_failed), ("cancelled", true));
}
