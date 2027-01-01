use std::path::PathBuf;

use codeg_protocol::acp::question::QuestionOption;
use codeg_protocol::agent::{QuestionReply, RequestAnswer, RespondOutcome};
use tokio::task::JoinHandle;

use super::*;
use crate::acp::collab::live::{install, LiveSessions};
use crate::acp::collab::sessions::{Look, Sessions};
use crate::acp::collab::tools::starts_nothing;
use crate::acp::question::QuestionAnswerItem;
use crate::commands::transcript::conversation_request_respond_core;
use crate::db::service::collab_service::MessageRow;
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

struct Rig {
    db: AppDatabase,
    manager: ConnectionManager,
    conversation_id: i32,
}

fn over(db: &AppDatabase) -> ConnectionManager {
    let manager = ConnectionManager::new();
    manager.install_selection_db(db.conn.clone());
    let db = AppDatabase {
        conn: db.conn.clone(),
    };
    install(
        &manager,
        db,
        PathBuf::new(),
        EventEmitter::Noop,
        starts_nothing(),
    );
    manager
}

fn which(id: &str) -> Vec<QuestionSpec> {
    let option = |label: &str| QuestionOption {
        label: label.to_owned(),
        description: String::new(),
    };
    vec![QuestionSpec {
        id: id.to_owned(),
        question: format!("Which {id}?"),
        header: "Pick".to_owned(),
        multi_select: false,
        options: vec![option("A"), option("B")],
        is_secret: false,
        allow_other: true,
    }]
}

fn pick(id: &str, label: &str) -> QuestionAnswer {
    QuestionAnswer {
        answers: vec![QuestionAnswerItem {
            question_id: id.to_owned(),
            labels: vec![label.to_owned()],
        }],
        declined: false,
    }
}

fn skip() -> QuestionAnswer {
    QuestionAnswer {
        answers: Vec::new(),
        declined: true,
    }
}

impl Rig {
    async fn new() -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/asks").await;
        let conversation_id = seed_conversation(&db, folder, AgentType::Grok).await;
        let rig = Self {
            manager: over(&db),
            db,
            conversation_id,
        };
        rig.connect("c1").await;
        rig
    }

    fn conn(&self) -> &DatabaseConnection {
        &self.db.conn
    }

    /// A connection of the conversation, as a client opens one.
    async fn connect(&self, id: &str) {
        self.manager
            .insert_test_connection(id, AgentType::Grok, None, EventEmitter::Noop)
            .await;
        let state = self.manager.get_state(id).await.unwrap();
        state.write().await.conversation_id = Some(self.conversation_id);
        self.manager
            .show_questions(self.conn(), self.conversation_id)
            .await;
    }

    async fn drop_connection(&self, id: &str) {
        self.manager.connections.lock().await.remove(id);
    }

    /// The question the connection shows.
    async fn shows(&self, connection: &str) -> Option<String> {
        let state = self.manager.get_state(connection).await.unwrap();
        let state = state.read().await;
        Some(state.pending_question.as_ref()?.question_id.clone())
    }

    /// The agent's call: what it gets, and the question once it is kept.
    async fn ask(
        &self,
        id: &str,
        within: Option<Duration>,
        gone: &CancellationToken,
    ) -> (JoinHandle<AskAnswer>, String) {
        let before = kept::open_in(self.conn(), self.conversation_id)
            .await
            .unwrap();
        let manager = self.manager.clone_ref();
        let (questions, gone) = (which(id), gone.clone());
        let call =
            tokio::spawn(
                async move { manager.ask_user("c1", questions, None, within, gone).await },
            );
        for _ in 0..1000 {
            let open = kept::open_in(self.conn(), self.conversation_id)
                .await
                .unwrap();
            let new = open
                .iter()
                .find(|row| before.iter().all(|old| old.id != row.id));
            if let Some(row) = new {
                if self.shows("c1").await.as_deref() == Some(row.id.as_str()) {
                    return (call, row.id.clone());
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the question never showed");
    }

    /// One whose call is gone.
    async fn detached(&self, id: &str) -> String {
        let gone = CancellationToken::new();
        let (call, asked) = self.ask(id, None, &gone).await;
        gone.cancel();
        assert_eq!(call.await.unwrap(), AskAnswer::Waiting);
        assert_eq!(self.state_of(&asked).await, QuestionState::Detached);
        asked
    }

    async fn answer(&self, id: &str, answer: QuestionAnswer) -> AnswerOutcome {
        let origin = AnswerOrigin::User;
        self.manager.answer_kept(id, &answer, origin).await.unwrap()
    }

    async fn state_of(&self, id: &str) -> QuestionState {
        kept::get(self.conn(), id).await.unwrap().unwrap().state
    }

    async fn message(&self, id: &str) -> Option<MessageRow> {
        collab_service::answer_to(self.conn(), id).await.unwrap()
    }
}

fn picked(answer: AskAnswer) -> (Vec<String>, String) {
    let AskAnswer::Answered {
        outcome,
        delivery_id: Some(delivery_id),
    } = answer
    else {
        panic!("the call gets no answer: {answer:?}");
    };
    let outcome: QuestionOutcome = serde_json::from_value(outcome).unwrap();
    (outcome.answers[0].selected.clone(), delivery_id)
}

#[tokio::test]
async fn an_answer_is_the_result_of_the_call_that_waits() {
    let rig = Rig::new().await;
    let (call, asked) = rig.ask("one", None, &CancellationToken::new()).await;
    assert!(matches!(
        rig.answer(&asked, pick("one", "B")).await,
        AnswerOutcome::Answered(_)
    ));
    let (selected, delivery_id) = picked(call.await.unwrap());
    assert_eq!(selected, ["B"]);
    assert_eq!(rig.shows("c1").await, None);
    // The first one counts, and a later one hears of it.
    let AnswerOutcome::AlreadyAnswered(first) = rig.answer(&asked, pick("one", "A")).await else {
        panic!("it was answered before");
    };
    assert_eq!(first.origin, Some(AnswerOrigin::User));
    assert_eq!(first.answer.unwrap()["answers"][0]["selected"][0], "B");

    let message = rig.message(&asked).await.unwrap();
    assert_eq!(message.state, MessageState::Sending);
    assert_eq!(message.delivery_id.as_deref(), Some(delivery_id.as_str()));
    let collab = rig.manager.collab().unwrap();
    collab.answer_passed_on(&delivery_id).await;
    let message = rig.message(&asked).await.unwrap();
    assert_eq!(message.state, MessageState::Delivered);
}

/// The companion says that nobody took the result.
#[tokio::test]
async fn an_answer_the_call_did_not_pass_on_goes_as_a_message() {
    let rig = Rig::new().await;
    let (call, asked) = rig.ask("one", None, &CancellationToken::new()).await;
    rig.answer(&asked, pick("one", "B")).await;
    let (_, delivery_id) = picked(call.await.unwrap());
    rig.manager
        .collab()
        .unwrap()
        .answer_lost(&delivery_id)
        .await;
    let message = rig.message(&asked).await.unwrap();
    assert_eq!(message.state, MessageState::Pending);
    assert!(message.again, "it says that it may have come before");
}

#[tokio::test]
async fn a_call_that_may_wait_no_longer_leaves_the_question() {
    let rig = Rig::new().await;
    let within = Some(Duration::from_millis(300));
    let (call, asked) = rig.ask("one", within, &CancellationToken::new()).await;
    assert_eq!(call.await.unwrap(), AskAnswer::Waiting);
    assert_eq!(rig.state_of(&asked).await, QuestionState::Detached);

    // It stays when the turn ends, and when the user writes something else.
    let state = rig.manager.get_state("c1").await.unwrap();
    for event in [
        AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "s".to_owned(),
            stop_reason: "end_turn".to_owned(),
            agent_type: "grok".to_owned(),
        },
        AcpEvent::UserMessage {
            message_id: "m1".to_owned(),
            blocks: Vec::new(),
            origin: None,
        },
    ] {
        state.write().await.apply_event(&event);
        assert_eq!(rig.shows("c1").await.as_deref(), Some(asked.as_str()));
    }

    rig.answer(&asked, pick("one", "A")).await;
    assert_eq!(rig.shows("c1").await, None);
    let message = rig.message(&asked).await.unwrap();
    assert_eq!(message.state, MessageState::Pending);
    assert!(message.body.contains("Question: Which one?\nAnswer: A"));
}

/// Whichever is first, the agent gets the answer one way: with the call, or as
/// a message.
#[tokio::test]
async fn an_answer_as_the_call_runs_out_goes_one_way() {
    let rig = Rig::new().await;
    for round in 0..20 {
        let gone = CancellationToken::new();
        let (call, asked) = rig.ask("one", None, &gone).await;
        let (_, answered) = tokio::join!(
            async {
                tokio::task::yield_now().await;
                gone.cancel();
            },
            async {
                tokio::time::sleep(Duration::from_micros(round * 200)).await;
                rig.answer(&asked, pick("one", "A")).await
            }
        );
        assert!(matches!(answered, AnswerOutcome::Answered(_)));
        // Nobody reads what a call that is gone returns.
        assert_eq!(call.await.unwrap(), AskAnswer::Waiting, "round {round}");
        assert_eq!(rig.state_of(&asked).await, QuestionState::Answered);
        let message = rig.message(&asked).await.expect("the answer is on its way");
        assert_ne!(message.channel, Some(Channel::ToolResult), "round {round}");
    }
}

#[tokio::test]
async fn a_question_shows_again_on_the_next_connection_and_runtime() {
    let rig = Rig::new().await;
    let asked = rig.detached("one").await;
    rig.drop_connection("c1").await;
    rig.connect("c2").await;
    assert_eq!(rig.shows("c2").await.as_deref(), Some(asked.as_str()));

    // A call still waited when Codeg went.
    let waiting = kept::new_id();
    let questions = serde_json::json!(which("two")).to_string();
    kept::ask(rig.conn(), &waiting, rig.conversation_id, questions, None)
        .await
        .unwrap();
    let next = Rig {
        db: AppDatabase {
            conn: rig.db.conn.clone(),
        },
        manager: over(&rig.db),
        conversation_id: rig.conversation_id,
    };
    next.manager.collab().unwrap().go_on_after_start().await;
    assert_eq!(next.state_of(&waiting).await, QuestionState::Detached);
    next.connect("c3").await;
    assert_eq!(next.shows("c3").await.as_deref(), Some(waiting.as_str()));
    next.answer(&waiting, pick("two", "B")).await;
    // The one before it is still there.
    assert_eq!(next.shows("c3").await.as_deref(), Some(asked.as_str()));
    let message = next.message(&waiting).await.unwrap();
    assert_eq!(message.state, MessageState::Pending);
}

#[tokio::test]
async fn a_question_is_answered_without_a_connection() {
    let rig = Rig::new().await;
    let asked = rig.detached("one").await;
    rig.drop_connection("c1").await;
    let respond = |answer| {
        let id = RequestId::new(asked.as_str());
        conversation_request_respond_core(&rig.manager, "", id, answer)
    };
    let misfit = RequestAnswer::Accept;
    assert!(respond(misfit).await.is_err());
    let answer = RequestAnswer::Answers {
        answers: vec![QuestionReply {
            question_id: "one".to_owned(),
            labels: vec!["B".to_owned()],
        }],
    };
    assert_eq!(
        respond(answer.clone()).await.unwrap(),
        RespondOutcome::Applied
    );
    assert_eq!(
        respond(answer).await.unwrap(),
        RespondOutcome::AlreadyResolved
    );
    let message = rig.message(&asked).await.unwrap();
    assert_eq!(message.state, MessageState::Pending);
    assert_eq!(message.to_id, rig.conversation_id);
}

#[tokio::test]
async fn a_skipped_question_is_told_to_the_call_alone() {
    let rig = Rig::new().await;
    let (call, asked) = rig.ask("one", None, &CancellationToken::new()).await;
    rig.answer(&asked, skip()).await;
    let AskAnswer::Answered {
        outcome,
        delivery_id: None,
    } = call.await.unwrap()
    else {
        panic!("the call hears of it");
    };
    assert_eq!(outcome["declined"], true);
    assert!(rig.message(&asked).await.is_none());

    let asked = rig.detached("two").await;
    rig.answer(&asked, skip()).await;
    assert_eq!(rig.state_of(&asked).await, QuestionState::Closed);
    assert_eq!(rig.shows("c1").await, None);
    assert!(rig.message(&asked).await.is_none());
    assert!(matches!(
        rig.answer(&asked, pick("two", "A")).await,
        AnswerOutcome::AlreadyAnswered(_)
    ));
}

#[tokio::test]
async fn a_stop_closes_the_questions_of_its_conversation() {
    let rig = Rig::new().await;
    let earlier = rig.detached("one").await;
    let (call, asked) = rig.ask("two", None, &CancellationToken::new()).await;
    let collab = rig.manager.collab().unwrap();
    assert!(!collab.is_through(rig.conversation_id).await);
    collab.user_stops(rig.conversation_id).await;
    assert!(matches!(
        call.await.unwrap(),
        AskAnswer::Answered {
            delivery_id: None,
            ..
        }
    ));
    for id in [&earlier, &asked] {
        assert_eq!(rig.state_of(id).await, QuestionState::Closed);
        assert_eq!(
            rig.answer(id, pick("one", "A")).await,
            AnswerOutcome::Withdrawn
        );
        assert!(rig.message(id).await.is_none());
    }
    assert_eq!(rig.shows("c1").await, None);
    assert!(collab.is_through(rig.conversation_id).await);

    // So does deleting it, and the end of its work.
    let asked = rig.detached("three").await;
    collab.deleting(rig.conversation_id).await;
    assert_eq!(rig.state_of(&asked).await, QuestionState::Closed);
    let asked = rig.detached("four").await;
    collab.work_is_over(rig.conversation_id).await;
    assert_eq!(rig.state_of(&asked).await, QuestionState::Closed);
}

/// A message waits for a call that has the agent, not for a card alone.
#[tokio::test]
async fn a_question_no_call_waits_for_holds_nothing_up() {
    let rig = Rig::new().await;
    let sessions = LiveSessions::new(
        rig.manager.clone_ref(),
        AppDatabase {
            conn: rig.db.conn.clone(),
        },
        PathBuf::new(),
        EventEmitter::Noop,
    );
    let gone = CancellationToken::new();
    let (call, asked) = rig.ask("one", None, &gone).await;
    assert_eq!(sessions.look(rig.conversation_id).await, Look::Held);
    // The user writes into the turn: the call returns, and the agent reads it.
    let collab = rig.manager.collab().unwrap();
    collab.calls_gone(rig.conversation_id, Utc::now()).await;
    assert_eq!(call.await.unwrap(), AskAnswer::Waiting);
    assert_eq!(
        sessions.look(rig.conversation_id).await,
        Look::Idle {
            connection_id: "c1".to_owned()
        }
    );
    assert_eq!(rig.shows("c1").await, Some(asked));
}

/// A run nobody watches has no conversation to keep a question in.
#[tokio::test]
async fn a_connection_of_no_conversation_asks_nobody() {
    let rig = Rig::new().await;
    rig.manager
        .insert_test_connection("once", AgentType::Grok, None, EventEmitter::Noop)
        .await;
    let asked = rig
        .manager
        .ask_user("once", which("one"), None, None, CancellationToken::new())
        .await;
    assert_eq!(asked, not_asked());
}

#[test]
fn a_secret_is_not_read_back() {
    let mut questions = which("one");
    questions[0].is_secret = true;
    let outcome = build_outcome(&questions, &pick("one", "sk-live"));
    let resolution = AnswerResolution {
        answer: Some(serde_json::json!(outcome)),
        origin: Some(AnswerOrigin::User),
        at: Utc::now(),
    };
    let shown = told(&questions, resolution).answer.unwrap();
    assert_eq!(shown["answers"][0]["selected"][0], REDACTED_SECRET);
}
