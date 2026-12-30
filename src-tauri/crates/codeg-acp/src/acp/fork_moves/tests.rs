//! Forks of conversations that moved, over Claude sessions in temporary
//! accounts.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use codeg_protocol::agent::AgentInstanceId;
use sea_orm::{ActiveModelTrait, IntoActiveModel, PaginatorTrait, Set};
use serde_json::{json, Value};

use super::*;
use crate::acp::lifecycle::handle_event;
use crate::acp::manager::test_support::{insert_live_connection, manager_with_fake_fork};
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{AcpEvent, EventEnvelope, ForkResultInfo};
use crate::commands::history_transcript::conversation_history_transcript_core;
use crate::db::entities::conversation_search_doc;
use crate::db::service::{conversation_search_service as search, conversation_service};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;

const A: &str = "claude_code";
const B: &str = "claude_code@b";
const C: &str = "claude_code@c";

/// The last item of the session `x` before the conversation left it.
const LEFT_AT: &str = "s0:claude:x:a:xa2:0";

struct Rig {
    accounts: tempfile::TempDir,
    db: AppDatabase,
    /// The conversation that is forked.
    id: i32,
}

/// The move into another session: its place, its accounts, its sessions, and
/// where the segments it is between end and begin.
struct Moved<'a> {
    seq: i32,
    method: &'a str,
    accounts: [&'a str; 2],
    sessions: [&'a str; 2],
    from_end: Option<&'a str>,
    to_start: Option<&'a str>,
}

impl Rig {
    async fn new() -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/nonexistent/fork-moves").await;
        let id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        Self {
            accounts: tempfile::tempdir().expect("tempdir"),
            db,
            id,
        }
    }

    /// `A:x → B:y`, where it is now.
    async fn handed_over() -> Self {
        let rig = Self::new().await;
        rig.write(A, "x", "x", 2);
        rig.write(B, "y", "y", 1);
        let there = Moved {
            seq: 1,
            method: "fresh_with_handoff",
            accounts: [A, B],
            sessions: ["x", "y"],
            from_end: Some(LEFT_AT),
            to_start: None,
        };
        rig.moved(rig.id, there).await;
        rig
    }

    /// `A:x → B:y → A:x`, with one more turn since.
    async fn came_back() -> Self {
        let rig = Self::handed_over().await;
        rig.write(A, "x", "x", 3);
        let back = Moved {
            seq: 2,
            method: "resume_with_handoff",
            accounts: [B, A],
            sessions: ["y", "x"],
            from_end: Some("s1:claude:y:a:ya1:0"),
            to_start: Some(LEFT_AT),
        };
        rig.moved(rig.id, back).await;
        rig
    }

    fn home(&self, account: &str) -> PathBuf {
        self.accounts.path().join(account)
    }

    /// The transcript of `session` in `account`: `turns` turns, whose records
    /// have the ids they got in the session `of`.
    fn write(&self, account: &str, session: &str, of: &str, turns: usize) {
        let project = self.home(account).join("projects").join("-nonexistent");
        std::fs::create_dir_all(&project).expect("project dir");
        let lines: Vec<String> = (1..=turns)
            .flat_map(|n| records(session, of, n))
            .map(|record| record.to_string() + "\n")
            .collect();
        let file = project.join(format!("{session}.jsonl"));
        std::fs::write(file, lines.concat()).expect("write transcript");
    }

    /// `conversation_id` made the move `m`, and is where it took it.
    async fn moved(&self, conversation_id: i32, m: Moved<'_>) {
        let store = |account: &str| {
            let home = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), self.home(account))]);
            SegmentStore::from_home(AgentType::ClaudeCode, &home, &BTreeMap::new(), &[])
                .expect("a store")
                .to_json()
        };
        let [from, to] = m.accounts;
        conversation_instance_move::ActiveModel {
            conversation_id: Set(conversation_id),
            seq: Set(m.seq),
            from_instance: Set(from.to_owned()),
            to_instance: Set(to.to_owned()),
            from_external_id: Set(Some(m.sessions[0].to_owned())),
            to_external_id: Set(Some(m.sessions[1].to_owned())),
            from_store: Set(Some(store(from))),
            to_store: Set(Some(store(to))),
            method: Set(m.method.to_owned()),
            reason: Set("manual".to_owned()),
            actor: Set("interactive".to_owned()),
            status: Set(MoveStatus::Committed),
            from_end: Set(m.from_end.map(str::to_owned)),
            to_start: Set(m.to_start.map(str::to_owned)),
            created_at: Set(Utc::now()),
            committed_at: Set(Some(Utc::now())),
            ..Default::default()
        }
        .insert(&self.db.conn)
        .await
        .expect("the move");
        let mut row = self.row(conversation_id).await.into_active_model();
        let instance: AgentInstanceId = to.parse().expect("an instance");
        row.agent_instance = Set((!instance.is_default()).then(|| to.to_owned()));
        row.external_id = Set(Some(m.sessions[1].to_owned()));
        row.update(&self.db.conn).await.expect("where it is");
    }

    async fn row(&self, conversation_id: i32) -> conversation::Model {
        conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await
            .expect("read")
            .expect("its row")
    }

    async fn moves(&self, conversation_id: i32) -> Vec<MoveRow> {
        committed(&self.db.conn, conversation_id)
            .await
            .expect("its moves")
    }

    /// The items the search has of `conversation_id`.
    async fn found(&self, conversation_id: i32) -> Vec<String> {
        let rows = conversation_search_doc::Entity::find()
            .filter(conversation_search_doc::Column::ConversationId.eq(conversation_id))
            .all(&self.db.conn)
            .await
            .expect("its text");
        rows.into_iter().map(|row| row.item_id).collect()
    }

    /// The agent forks the session `from` to `to`.
    async fn fork(
        &self,
        from: &str,
        to: &str,
    ) -> (Arc<ConnectionManager>, Result<ForkResultInfo, AcpError>) {
        let (manager, forking) = manager_with_fake_fork("c", self.id, to, from).await;
        let forked = manager.fork_session(&self.db, "c", None, None, None).await;
        forking.await.expect("asked");
        (manager, forked)
    }

    /// The words `conversation_id` shows, and a bar where it moved.
    async fn shows(&self, conversation_id: i32) -> String {
        let data_dir = self.accounts.path().join("data");
        let shown = conversation_history_transcript_core(&self.db, &data_dir, conversation_id)
            .await
            .expect("its history");
        let words = shown.items.iter().map(|item| match &item.body {
            ItemBody::SegmentBoundary { .. } => "|".to_owned(),
            _ => said(item).1,
        });
        words.collect::<Vec<_>>().join(" ")
    }
}

/// Turn `n` of `session`, with the ids it got in the session `of`.
fn records(session: &str, of: &str, n: usize) -> [Value; 2] {
    let at = |second: usize| format!("2026-12-21T10:{n:02}:{second:02}.000Z");
    [
        json!({"type": "user", "uuid": format!("{of}u{n}"), "sessionId": session,
               "timestamp": at(0),
               "message": {"role": "user", "content": format!("{of}{n}?")}}),
        json!({"type": "assistant", "uuid": format!("{of}a{n}"), "sessionId": session,
               "timestamp": at(1),
               "message": {"id": format!("msg_{of}{n}"), "role": "assistant",
                           "model": "claude-opus-5-5",
                           "content": [{"type": "text", "text": format!("{of}{n}!")}]}}),
    ]
}

/// Each move's session and beginning.
fn sessions(moves: &[MoveRow]) -> Vec<(i32, Option<&str>, Option<&str>)> {
    moves
        .iter()
        .map(|row| (row.seq, row.to_external_id.as_deref(), row.to_start.as_deref()))
        .collect()
}

#[tokio::test]
async fn a_fork_between_two_accounts_shows_the_older_part_on_both_sides() {
    let rig = Rig::handed_over().await;
    rig.write(B, "y2", "y", 1);
    let (_, forked) = rig.fork("y", "y2").await;
    let sibling = forked.expect("forked").sibling_conversation_id;

    for id in [rig.id, sibling] {
        assert_eq!(rig.shows(id).await, "x1? x1! x2? x2! | y1? y1!");
    }
    assert_eq!(sessions(&rig.moves(rig.id).await), [(1, Some("y2"), None)]);
    assert_eq!(sessions(&rig.moves(sibling).await), [(1, Some("y"), None)]);

    // The next move leaves each in its own session.
    rig.write(B, "y2", "y", 2);
    rig.write(C, "z", "z", 1);
    let on = Moved {
        seq: 2,
        method: "fresh_with_handoff",
        accounts: [B, C],
        sessions: ["y2", "z"],
        from_end: None,
        to_start: None,
    };
    rig.moved(rig.id, on).await;
    assert_eq!(
        rig.shows(rig.id).await,
        "x1? x1! x2? x2! | y1? y1! y2? y2! | z1? z1!"
    );
    assert_eq!(rig.shows(sibling).await, "x1? x1! x2? x2! | y1? y1!");
}

/// The row that got the old session before the fork wrote its own: the
/// session's start was told first.
#[tokio::test]
async fn a_sibling_that_is_there_already_gets_the_moves_too() {
    let rig = Rig::handed_over().await;
    rig.write(B, "y2", "y", 1);
    let conn = &rig.db.conn;
    let ticket = search::begin_read(conn, rig.id).await.expect("begun");
    let said = search::Said {
        messages: vec![search::NewMessage {
            item_id: "s1:claude:y:a:ya1:0".to_owned(),
            from_user: false,
            body: "y1!".to_owned(),
            at: Utc::now(),
            turn_at: Utc::now(),
        }],
        ..Default::default()
    };
    let stored = search::store(conn, &ticket.expect("searched"), &said).await;
    assert_eq!(stored.expect("stored"), search::Stored::Kept);
    let kept = conversation_service::bind_external_id(&rig.db.conn, rig.id, "y2", &[])
        .await
        .expect("bound")
        .expect("a row of its own for the old session");
    assert!(rig.moves(kept).await.is_empty());
    let found = |id| rig.found(id);
    assert_eq!(found(kept).await, ["s0:claude:y:a:ya1:0"]);

    let (_, forked) = rig.fork("y", "y2").await;
    assert_eq!(forked.expect("forked").sibling_conversation_id, kept);
    assert_eq!(rig.shows(kept).await, "x1? x1! x2? x2! | y1? y1!");
    assert_eq!(found(kept).await, ["s1:claude:y:a:ya1:0"]);
    assert!(found(rig.id).await.is_empty());
    assert_eq!(sessions(&rig.moves(rig.id).await), [(1, Some("y2"), None)]);
}

#[tokio::test]
async fn a_fork_after_coming_back_begins_at_the_same_place_in_the_new_session() {
    let rig = Rig::came_back().await;
    rig.write(A, "x2", "x", 3);
    let (manager, forked) = rig.fork("x", "x2").await;
    let sibling = forked.expect("forked").sibling_conversation_id;

    assert_eq!(rig.row(rig.id).await.external_id.as_deref(), Some("x2"));
    assert_eq!(
        sessions(&rig.moves(rig.id).await),
        [(1, Some("y"), None), (2, Some("x2"), Some("s0:claude:x2:a:xa2:0"))]
    );
    assert_eq!(rig.row(sibling).await.external_id.as_deref(), Some("x"));
    assert_eq!(
        sessions(&rig.moves(sibling).await),
        [(1, Some("y"), None), (2, Some("x"), Some(LEFT_AT))]
    );
    // From here on the session is anyone's to tell.
    let state = manager.get_state("c").await.expect("still connected");
    assert!(!state.read().await.fork_writes_session);
}

/// As Pi rewinds: into a new session, which has what is left under its own ids.
#[tokio::test]
async fn a_rewind_into_a_new_session_after_coming_back_shows_every_turn_once() {
    let rig = Rig::came_back().await;
    let before = "x1? x1! x2? x2! | y1? y1! | x3? x3!";
    assert_eq!(rig.shows(rig.id).await, before);
    let came_back = CameBack::of(&rig.db.conn, rig.id).await.expect("found");
    let came_back = came_back.expect("it came back");

    rig.write(A, "x2", "x", 3);
    conversation_service::bind_external_id(&rig.db.conn, rig.id, "x2", &["x".to_owned()])
        .await
        .expect("bound");
    let gone_on = came_back.goes_on_in(&rig.db.conn, "x2").await;
    gone_on.expect("the place is there");
    assert_eq!(rig.shows(rig.id).await, before);
    let starts: Vec<_> = rig.moves(rig.id).await.into_iter().map(|row| row.to_start).collect();
    assert_eq!(starts, [None, Some("s0:claude:x2:a:xa2:0".to_owned())]);
}

#[tokio::test]
async fn both_branches_show_every_turn_once_after_going_on_elsewhere() {
    let rig = Rig::came_back().await;
    rig.write(A, "x2", "x", 3);
    let (_, forked) = rig.fork("x", "x2").await;
    let sibling = forked.expect("forked").sibling_conversation_id;

    for (id, session, next) in [(rig.id, "x2", "v"), (sibling, "x", "w")] {
        rig.write(C, next, next, 1);
        let end = format!("s2:claude:{session}:a:xa3:0");
        let on = Moved {
            seq: 3,
            method: "fresh_with_handoff",
            accounts: [A, C],
            sessions: [session, next],
            from_end: Some(&end),
            to_start: None,
        };
        rig.moved(id, on).await;
        assert_eq!(
            rig.shows(id).await,
            format!("x1? x1! x2? x2! | y1? y1! | x3? x3! | {next}1? {next}1!")
        );
    }
}

/// The agent forked, but not the session the conversation shows.
#[tokio::test]
async fn a_fork_without_the_place_is_given_up_before_anything_is_written() {
    // Another session altogether, and one that is too short.
    for (of, turns) in [("other", 3), ("x", 1)] {
        let rig = Rig::came_back().await;
        rig.write(A, "x2", of, turns);
        let before = (rig.row(rig.id).await, rig.moves(rig.id).await);
        let (manager, forked) = rig.fork("x", "x2").await;

        let refused = forked.expect_err("given up").to_string();
        assert!(refused.contains("can't be forked"), "{refused}");
        assert_eq!((rig.row(rig.id).await, rig.moves(rig.id).await), before);
        let rows = conversation::Entity::find().count(&rig.db.conn).await;
        assert_eq!(rows.expect("counted"), 1, "no sibling");
        // Its connection is in a session that isn't the conversation's.
        assert!(manager.get_state("c").await.is_none());
        // Whoever hears of that session's start only now doesn't write it.
        let hears = |session: &'static str| {
            let kind = AgentType::ClaudeCode;
            manager.bind_session(&rig.db.conn, rig.id, "c", kind, session)
        };
        assert_eq!(hears("x2").await.expect("asked"), (false, None));
        assert_eq!(rig.row(rig.id).await, before.0);
        assert_eq!(hears("x").await.expect("asked"), (true, None));
    }
}

#[tokio::test]
async fn a_place_that_is_not_known_is_told_before_the_agent_forks() {
    let rig = Rig::came_back().await;
    rig.write(A, "x", "x", 1);
    let manager = ConnectionManager::new();
    let mut asked = insert_live_connection(&manager, "c", AgentType::ClaudeCode, None).await;
    let state = manager.get_state("c").await.expect("connected");
    state.write().await.conversation_id = Some(rig.id);

    let refused = manager.fork_session(&rig.db, "c", None, None, None).await;
    assert!(refused.is_err());
    assert!(asked.try_recv().is_err(), "the agent was asked to fork");
    assert!(manager.get_state("c").await.is_some(), "and goes on where it was");
}

#[tokio::test]
async fn the_session_of_a_fork_that_may_be_given_up_is_the_forks_to_write() {
    let rig = Rig::came_back().await;
    let (manager, forking) = manager_with_fake_fork("c", rig.id, "x2", "x").await;
    let started = EventEnvelope {
        seq: 1,
        connection_id: "c".to_owned(),
        payload: AcpEvent::SessionStarted {
            session_id: "x2".to_owned(),
        },
    };
    let state = manager.get_state("c").await.expect("connected");
    for (forks, session) in [(true, "x"), (false, "x2")] {
        state.write().await.fork_writes_session = forks;
        handle_event(&rig.db.conn, &manager, &started, None, None)
            .await
            .expect("handled");
        assert_eq!(rig.row(rig.id).await.external_id.as_deref(), Some(session));
    }
    forking.abort();
}
