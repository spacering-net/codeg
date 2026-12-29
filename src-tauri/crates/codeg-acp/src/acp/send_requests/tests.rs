//! Clients that lose the answer and ask again, on a connection whose commands
//! the test reads instead of an agent.

use codeg_protocol::agent::{Failure, FailureClass};
use sea_orm::{EntityTrait, Set};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::acp::connection::ConnectionCommand;
use crate::acp::types::{PromptDisplayCopy, PromptReroute};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::driver::fake::FakeHost;
use crate::driver::turn::{AttemptOut, HeldAs, HeldTurns, Rest, SessionEnd};
use crate::driver::Fence;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

const CONNECTION: &str = "conn-1";

/// A conversation that is open on [`CONNECTION`].
struct Chat {
    manager: ConnectionManager,
    db: AppDatabase,
    folder: i32,
    id: i32,
    commands: mpsc::Receiver<ConnectionCommand>,
}

async fn connect(manager: &ConnectionManager) -> mpsc::Receiver<ConnectionCommand> {
    manager
        .insert_test_connection_live(
            CONNECTION,
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await
}

impl Chat {
    async fn new() -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/demo").await;
        let id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let manager = ConnectionManager::new();
        let commands = connect(&manager).await;
        Self {
            manager,
            db,
            folder,
            id,
            commands,
        }
    }

    /// Whether a turn runs on the connection.
    async fn set_busy(&self, busy: bool) {
        let state = self.manager.get_state(CONNECTION).await.unwrap();
        state.write().await.turn_in_flight = busy;
    }

    fn message(&self, id: &str) -> ClientPrompt {
        ClientPrompt {
            connection_id: Some(CONNECTION.to_owned()),
            blocks: vec![PromptInputBlock::Text {
                text: "fix the build".to_owned(),
            }],
            folder_id: Some(self.folder),
            conversation_id: Some(self.id),
            client_message_id: Some(id.to_owned()),
            rewind: None,
            prompt_handle: None,
            continues_cut_off: None,
        }
    }

    async fn send(&self, id: &str) -> Sent {
        let message = self.message(id);
        self.manager.send_for_client(&self.db, message).await
    }

    async fn ask(&self, id: &str) -> SendAnswer {
        let asked = self.manager.ask_to_send(&self.db, self.message(id)).await;
        asked.unwrap()
    }

    /// What a client hears in the end, that asks until then.
    async fn answer(&self, id: &str) -> SendAnswer {
        loop {
            let answer = self.ask(id).await;
            if !matches!(answer, SendAnswer::Sending { .. }) {
                return answer;
            }
        }
    }

    fn admitted(&self) -> PromptSendOutcome {
        PromptSendOutcome::admitted(Some(self.id))
    }

    async fn known(&self, id: &str) -> PromptDelivery {
        let ids = vec![id.to_owned()];
        self.manager.prompts_sent(&self.db, ids).await.unwrap()[id]
    }

    /// Whether the agent is on record as having the message `id`; `None`: that
    /// one isn't on record.
    async fn on_record(&self, id: &str) -> Option<bool> {
        let sent = sent_prompt_service::get(&self.db.conn, id).await.unwrap();
        sent.map(|sent| sent.confirmed_at.is_some())
    }

    async fn comes_to(&self, id: &str, on_record: Option<bool>) {
        let comes = async {
            while self.on_record(id).await != on_record {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let comes = tokio::time::timeout(Duration::from_secs(10), comes).await;
        comes.unwrap_or_else(|_| panic!("{id} doesn't come to {on_record:?}"));
    }

    /// The next message the connection got, by its receipt.
    fn got(&mut self) -> Option<PromptReceipt> {
        match self.commands.try_recv() {
            Ok(ConnectionCommand::Prompt { receipt, .. }) => receipt,
            _ => panic!("it got no message"),
        }
    }

    /// [`Self::got`], which goes to the agent.
    async fn goes_out(&mut self) -> PromptReceipt {
        let receipt = self.got().expect("it is a client's");
        receipt.attempted().await.unwrap();
        receipt
    }

    /// How many more messages the connection got.
    fn more(&mut self) -> usize {
        let commands = std::iter::from_fn(|| self.commands.try_recv().ok());
        commands
            .filter(|command| matches!(command, ConnectionCommand::Prompt { .. }))
            .count()
    }

    async fn note(&self, id: Option<&str>) -> FeedbackSubmitOutcome {
        let (text, id) = ("mind the lint".to_owned(), id.map(str::to_owned));
        let noted = self
            .manager
            .submit_feedback_for_client(CONNECTION, text, None, id)
            .await;
        noted.unwrap()
    }
}

/// Long enough for whatever would still happen.
async fn calm() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

// ── Asked again ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_message_sent_twice_goes_out_once() {
    let mut chat = Chat::new().await;
    let (one, other) = tokio::join!(chat.send("m-1"), chat.send("m-1"));
    assert_eq!(one.unwrap(), chat.admitted());
    assert_eq!(other.unwrap(), chat.admitted());
    // Also once its turn is over, whoever asks.
    chat.set_busy(false).await;
    assert_eq!(chat.send("m-1").await.unwrap(), chat.admitted());
    assert_eq!(chat.answer("m-1").await, SendAnswer::Done(chat.admitted()));
    assert_eq!(chat.known("m-1").await, PromptDelivery::Sent);
    assert_eq!(chat.more(), 1);
}

/// The client is told before it gives up on the answer, or it is gone by then.
#[tokio::test]
async fn a_message_that_takes_long_goes_on_without_its_client() {
    let mut chat = Chat::new().await;
    let state = chat.manager.get_state(CONNECTION).await.unwrap();
    let held = state.write().await;
    for _ in 0..2 {
        let answer = chat.ask("m-1").await;
        assert_eq!(answer, SendAnswer::Sending { sending: true });
    }
    assert_eq!(chat.known("m-1").await, PromptDelivery::Sending);
    assert_eq!(chat.more(), 0);
    drop(held);
    assert_eq!(chat.answer("m-1").await, SendAnswer::Done(chat.admitted()));
    assert_eq!(chat.known("m-1").await, PromptDelivery::Sent);
    assert_eq!(chat.more(), 1);
}

#[tokio::test]
async fn of_two_messages_at_once_one_goes_out() {
    let mut chat = Chat::new().await;
    let (one, other) = tokio::join!(chat.send("m-1"), chat.send("m-2"));
    let (went, stays, sent, refused) = match one {
        Ok(sent) => ("m-1", "m-2", sent, other),
        refused => ("m-2", "m-1", other.unwrap(), refused),
    };
    assert_eq!(sent, chat.admitted());
    assert!(
        matches!(refused, Err(AcpError::TurnInProgress)),
        "{refused:?}"
    );
    assert_eq!(chat.known(went).await, PromptDelivery::Sent);
    assert_eq!(chat.known(stays).await, PromptDelivery::NotSent);
    assert_eq!(chat.more(), 1);
}

#[tokio::test]
async fn a_message_that_did_not_go_out_may_be_sent_again_under_its_id() {
    let mut chat = Chat::new().await;
    // A turn runs.
    chat.set_busy(true).await;
    let busy = chat.send("m-1").await;
    assert!(matches!(busy, Err(AcpError::TurnInProgress)), "{busy:?}");
    assert_eq!(chat.known("m-1").await, PromptDelivery::NotSent);
    chat.set_busy(false).await;

    // There is nothing to continue.
    let goes_on = ClientPrompt {
        continues_cut_off: Some(true),
        ..chat.message("m-1")
    };
    let sent = chat.manager.send_for_client(&chat.db, goes_on).await;
    assert_eq!(sent.unwrap(), PromptSendOutcome::AlreadyContinued);
    assert_eq!(chat.known("m-1").await, PromptDelivery::NotSent);

    // The connection ends as it goes out.
    chat.commands.close();
    let gone = chat.send("m-1").await;
    assert!(matches!(gone, Err(AcpError::ProcessExited)), "{gone:?}");
    assert_eq!(chat.known("m-1").await, PromptDelivery::NotSent);

    chat.commands = connect(&chat.manager).await;
    assert_eq!(chat.send("m-1").await.unwrap(), chat.admitted());
    assert_eq!(chat.known("m-1").await, PromptDelivery::Sent);
    assert_eq!(chat.more(), 1);
}

#[tokio::test]
async fn a_message_without_an_id_is_sent_but_not_asked_about() {
    let mut chat = Chat::new().await;
    for id in [None, Some(""), Some("  "), Some("turn-7")] {
        let message = ClientPrompt {
            client_message_id: id.map(str::to_owned),
            ..chat.message("m-1")
        };
        let asked = chat.manager.ask_to_send(&chat.db, message.clone()).await;
        let needs = "ACP protocol error: a message that is asked about needs an id of its own";
        assert_eq!(asked.unwrap_err().to_string(), needs, "{id:?}");
        assert_eq!(chat.more(), 0);
        let sent = chat.manager.send_for_client(&chat.db, message).await;
        assert_eq!(sent.unwrap(), chat.admitted());
        assert!(chat.got().is_none());
        chat.set_busy(false).await;
    }
}

/// Its folder is the conversation's own.
#[tokio::test]
async fn a_message_finds_the_connection_of_its_conversation() {
    let mut chat = Chat::new().await;
    chat.send("m-1").await.unwrap();
    chat.set_busy(false).await;
    let alone = || ClientPrompt {
        connection_id: None,
        folder_id: None,
        ..chat.message("m-2")
    };
    for _ in 0..2 {
        let sent = chat.manager.send_for_client(&chat.db, alone()).await;
        assert_eq!(sent.unwrap(), chat.admitted());
    }
    assert_eq!(chat.known("m-2").await, PromptDelivery::Sent);
    assert_eq!(chat.more(), 2);
}

// ── On record ───────────────────────────────────────────────────────────

/// Nothing but the record is left: no connection, and no history to cut.
#[tokio::test]
async fn after_a_restart_the_record_says_what_went_out() {
    let mut chat = Chat::new().await;
    chat.send("had").await.unwrap();
    let had = chat.goes_out().await;
    had.received(ReceiptVia::PromptResponse).await;
    chat.comes_to("had", Some(true)).await;
    chat.set_busy(false).await;
    chat.send("unheard").await.unwrap();
    let _unheard = chat.goes_out().await;

    chat.manager = ConnectionManager::new();
    for (id, known) in [
        ("had", PromptDelivery::Sent),
        ("unheard", PromptDelivery::Unknown),
        ("never", PromptDelivery::NotSent),
    ] {
        assert_eq!(chat.known(id).await, known, "{id}");
    }
    let edited = ClientPrompt {
        rewind: Some(RewindTarget {
            item_id: "u1".to_owned(),
            text: "fix the bulid".to_owned(),
            restore_files: false,
        }),
        ..chat.message("had")
    };
    let edited = chat.manager.send_for_client(&chat.db, edited).await;
    assert_eq!(edited.unwrap(), chat.admitted());
    assert_eq!(chat.answer("had").await, SendAnswer::Done(chat.admitted()));

    let unheard = chat.send("unheard").await;
    assert!(
        matches!(unheard, Err(AcpError::DeliveryUnknown)),
        "{unheard:?}"
    );
    let unknown = SendAnswer::Unknown { unknown: true };
    assert_eq!(chat.answer("unheard").await, unknown);
    let never = chat.send("never").await;
    assert!(
        matches!(never, Err(AcpError::ConnectionNotFound(_))),
        "{never:?}"
    );
}

#[tokio::test]
async fn a_message_the_agent_certainly_does_not_have_is_forgotten() {
    for (written, refused, on_record) in [
        (false, false, None),
        (true, true, None),
        (true, false, Some(false)),
    ] {
        let mut chat = Chat::new().await;
        chat.send("m-1").await.unwrap();
        assert_eq!(chat.on_record("m-1").await, Some(false));
        let receipt = chat.got().expect("it is a client's");
        if written {
            receipt.attempted().await.unwrap();
        }
        if refused {
            receipt.received(ReceiptVia::PromptRejected).await;
        }
        drop(receipt);
        calm().await;
        chat.comes_to("m-1", on_record).await;

        chat.set_busy(false).await;
        assert_eq!(chat.send("m-1").await.unwrap(), chat.admitted());
        assert_eq!(chat.more(), usize::from(on_record.is_none()));
    }
}

#[tokio::test]
async fn only_what_a_client_sends_is_put_on_record() {
    let mut chat = Chat::new().await;
    let ClientPrompt { blocks, .. } = chat.message("m-1");
    let sent = chat
        .manager
        .send_prompt_linked_with_message_id(
            &chat.db,
            CONNECTION,
            blocks,
            Some(chat.folder),
            Some(chat.id),
            None,
            Some("m-1".to_owned()),
            PromptSource::internal(),
        )
        .await;
    assert_eq!(sent.unwrap(), chat.admitted());
    assert!(chat.got().is_none());
    assert_eq!(chat.on_record("m-1").await, None);
}

struct Unread;

#[async_trait::async_trait]
impl PromptReceiptSink for Unread {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn received(&self, _op_id: &str, _via: ReceiptVia) {}
}

#[tokio::test]
async fn an_assistants_message_keeps_its_receipt_whatever_a_client_sends() {
    let mut chat = Chat::new().await;
    // A client's of the same name is on its way.
    let sends = &chat.manager.send_requests.sends;
    let _runs = sends.ask("pa-card-12", std::future::pending::<Came<Sent>>);
    assert_eq!(chat.known("pa-card-12").await, PromptDelivery::Sending);
    let ClientPrompt { blocks, .. } = chat.message("pa-card-12");
    let receipt = PromptReceipt {
        op_id: "pa-op".to_owned(),
        sink: Arc::new(Unread),
    };
    let sent = chat
        .manager
        .send_prompt_with_receipt(
            &chat.db,
            CONNECTION,
            blocks,
            Some(chat.folder),
            Some(chat.id),
            Some("pa-card-12".to_owned()),
            Vec::new(),
            receipt,
            PromptSource::assistant(),
        )
        .await;
    assert_eq!(sent.unwrap(), chat.admitted());
    assert_eq!(chat.got().expect("its own").op_id, "pa-op");
    assert_eq!(chat.on_record("pa-card-12").await, None);
}

#[tokio::test]
async fn a_message_nobody_asks_about_any_more_goes_off_the_record() {
    let chat = Chat::new().await;
    for (id, days) in [("old", 32), ("recent", 30)] {
        let row = sent_prompt::ActiveModel {
            client_message_id: Set(id.to_owned()),
            conversation_id: Set(chat.id),
            sent_at: Set(Utc::now() - chrono::Duration::days(days)),
            confirmed_at: Set(None),
        };
        sent_prompt::Entity::insert(row)
            .exec_without_returning(&chat.db.conn)
            .await
            .unwrap();
    }
    chat.send("m-1").await.unwrap();
    assert_eq!(chat.on_record("old").await, None);
    assert_eq!(chat.on_record("recent").await, Some(false));
    assert_eq!(chat.on_record("m-1").await, Some(false));
}

/// Leaves every held turn to the test.
struct Holder;

impl HeldTurns for Holder {
    fn held(&self, _turn: &TurnRef, _failure: &Failure, _how: HeldAs) {}
}

const ID: &str = "m-1";

fn on_the_limit() -> DispatchOutcome {
    DispatchOutcome::Rejected {
        failure: Failure::new(FailureClass::UsageLimit, "the limit is reached"),
    }
}

/// What happens to a message that went to its agent.
#[derive(Debug, Clone)]
enum Then {
    /// What came of the attempt.
    Came(DispatchOutcome),
    /// The attempt is refused, and its turn held.
    Fails,
    PutOff,
    /// The agent's own answer to the message.
    Refused,
    /// The held turn goes on, with a dispatch of this name.
    GoesOn(&'static str),
    /// Someone is asked where it goes on.
    Rests,
    /// Nothing goes on with it.
    LetGo,
    Stopped,
    /// A turn of another message begins, and is over.
    Another,
    /// The connection ends.
    Closed,
}

/// What stays on record of a message all of `then` happened to; `None`: nothing.
/// A client that asks is told accordingly.
async fn stays_on_record(then: &[Then]) -> Option<bool> {
    let chat = Chat::new().await;
    let turns = Arc::new(TurnController::new(FakeHost::new(Fence(1)), Fence(1)));
    assert!(turns.set_held_turns(Arc::new(Holder)));
    let conn = &chat.db.conn;
    let sent_at = sent_prompt_service::note_sent(conn, ID, chat.id).await;
    let (tell, heard) = watch::channel(Heard::default());
    let hears = Hears {
        heard: tell,
        turns: Arc::downgrade(&turns),
    };
    let receipt = PromptReceipt {
        op_id: ID.to_owned(),
        sink: Arc::new(hears),
    };
    let on_record = OnRecord {
        conn: conn.clone(),
        id: ID.to_owned(),
        sent_at: sent_at.unwrap().expect("the first"),
        heard,
    };
    let settled = tokio::spawn(on_record.settle());

    let mut op_id = ID;
    let mut turn = turns.begin_prompt(op_id).expect("its turn");
    receipt.attempted().await.unwrap();
    let mut out: Option<AttemptOut<'_>> = None;
    for then in then.iter().cloned() {
        match then {
            Then::Came(_) | Then::Fails => {
                let outcome = match then {
                    Then::Came(outcome) => outcome,
                    _ => on_the_limit(),
                };
                if let Some(out) = out.take() {
                    out.came_to(outcome.clone());
                }
                turns.record_dispatch(op_id, &turn, outcome);
            }
            Then::PutOff => receipt.put_off(),
            Then::Refused => receipt.received(ReceiptVia::PromptRejected).await,
            Then::GoesOn(next) => {
                op_id = next;
                turn = turns.continue_held(&turn, Some(op_id)).expect("held");
                out = Some(turns.attempt_out(op_id, &turn));
            }
            Then::Rests => assert!(turns.rest(&turn, Some(Rest::ForAnswer))),
            Then::LetGo => assert!(turns.release_deferred(&turn)),
            Then::Stopped => {
                assert!(turns.request_cancel(None).is_some());
                turns.settle_cancelled(&turn);
            }
            Then::Another => {
                let other = turns.begin_prompt("other").expect("idle");
                assert!(turns.settle_cancelled(&other));
            }
            Then::Closed => turns.session_ended(SessionEnd::Closed { failure: None }),
        }
    }
    drop(receipt);
    let settled = tokio::time::timeout(Duration::from_secs(10), settled).await;
    settled.expect("its turn is over").unwrap().unwrap();
    let on_record = chat.on_record(ID).await;
    let known = match on_record {
        Some(_) => PromptDelivery::Sent,
        None => PromptDelivery::NotSent,
    };
    assert_eq!(chat.known(ID).await, known);
    on_record
}

#[tokio::test]
async fn what_became_of_a_message_is_on_record() {
    use DispatchOutcome::{Accepted, Handled, Unknown};
    use Then::{Another, Came, Closed, Fails, GoesOn, LetGo, PutOff, Refused, Rests, Stopped};

    for (then, on_record) in [
        // The agent said no to it before it did anything, and nothing went on
        // with it.
        (vec![Fails, LetGo], None),
        (vec![Fails, Refused, Rests, LetGo], None),
        (vec![Fails, Rests, Stopped], None),
        (vec![Refused, Closed], None),
        // Tried again it got there: by itself, or in other words.
        (vec![Fails, GoesOn(ID), Came(Accepted)], Some(true)),
        (vec![Fails, Rests, GoesOn("op-2"), Came(Handled)], Some(true)),
        // Or was refused there too.
        (vec![Fails, GoesOn("op-2"), Fails, LetGo], None),
        // Stopped meanwhile, it says so late.
        (vec![Fails, GoesOn("op-2"), Stopped, Another, Came(Accepted)], Some(true)),
        (vec![Fails, GoesOn("op-2"), Stopped, Another, Fails], None),
        // Nobody knows.
        (vec![Fails, GoesOn(ID), Came(Unknown), Closed], Some(false)),
        (vec![Came(Unknown), Closed], Some(false)),
        (vec![Closed], Some(false)),
        // Whoever was asked may still have it sent.
        (vec![Fails, Rests, Closed], Some(false)),
        // What it did before it failed is done, if that was about this message.
        (vec![Came(Accepted), Refused], Some(true)),
        (vec![PutOff, Came(Accepted), Refused, Closed], Some(false)),
        (vec![PutOff, Refused, Closed], None),
        // It went away before it said anything of it.
        (vec![Came(Accepted), Closed], Some(false)),
    ] {
        assert_eq!(stays_on_record(&then).await, on_record, "{then:?}");
    }
}

// ── Notes into a turn that runs ─────────────────────────────────────────

#[tokio::test]
async fn a_note_sent_again_goes_into_no_other_turn() {
    let chat = Chat::new().await;
    let state = chat.manager.get_state(CONNECTION).await.unwrap();
    state.write().await.feedback_tool_available = true;
    chat.set_busy(true).await;
    let (one, other) = tokio::join!(chat.note(Some("n-1")), chat.note(Some("n-1")));
    assert!(
        matches!(one, FeedbackSubmitOutcome::Submitted { .. }),
        "{one:?}"
    );
    assert_eq!(one, other);
    assert_eq!(state.read().await.feedback.len(), 1);

    // Written after the turn's end: that is what is told, also in the next one.
    state.write().await.feedback.clear();
    chat.set_busy(false).await;
    let late = chat.note(Some("n-2")).await;
    assert!(
        matches!(late, FeedbackSubmitOutcome::Rerouted(_)),
        "{late:?}"
    );
    chat.set_busy(true).await;
    assert_eq!(chat.note(Some("n-2")).await, late);
    assert_eq!(chat.note(Some("n-1")).await, one);
    assert!(state.read().await.feedback.is_empty());

    // Without an id each is a note of its own.
    assert_ne!(chat.note(None).await, chat.note(None).await);
    assert_eq!(state.read().await.feedback.len(), 2);
}

/// The prompt it goes with is still on its way: no turn is open yet.
#[tokio::test]
async fn a_note_sent_again_hours_later_does_not_go_in_twice() {
    async fn hours(hours: u64) {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(60 * 60 * hours)).await;
        tokio::time::resume();
    }

    let chat = Chat::new().await;
    let state = chat.manager.get_state(CONNECTION).await.unwrap();
    state.write().await.feedback_tool_available = true;
    chat.set_busy(true).await;
    let noted = chat.note(Some("n-1")).await;
    assert!(
        matches!(noted, FeedbackSubmitOutcome::Submitted { .. }),
        "{noted:?}"
    );
    hours(20).await;
    assert_eq!(chat.note(Some("n-1")).await, noted);
    assert_eq!(state.read().await.feedback.len(), 1);
    hours(5).await;
    assert_ne!(chat.note(Some("n-1")).await, noted, "nobody asks so late");
}

#[test]
fn the_images_of_a_note_are_not_kept() {
    let text = || UserMessageBlock::Text {
        text: "like this".to_owned(),
    };
    let shown = |blocks| PromptDisplayCopy {
        text: "like this".to_owned(),
        blocks,
    };
    let rerouted = |blocks| {
        Ok(FeedbackSubmitOutcome::Rerouted(PromptReroute {
            handle: None,
            display: shown(blocks),
        }))
    };
    let image = UserMessageBlock::Image {
        data: "aGk=".to_owned(),
        mime_type: "image/png".to_owned(),
    };
    let kept = without_images(&rerouted(vec![text(), image]));
    assert_eq!(kept.unwrap(), rerouted(vec![text()]).unwrap());
}

// ── As clients read it ──────────────────────────────────────────────────

#[test]
fn clients_read_these_words() {
    for (answer, words) in [
        (
            SendAnswer::Done(PromptSendOutcome::admitted(Some(7))),
            json!({ "kind": "admitted", "conversationId": 7 }),
        ),
        (SendAnswer::Sending { sending: true }, json!({ "sending": true })),
        (SendAnswer::Unknown { unknown: true }, json!({ "unknown": true })),
    ] {
        assert_eq!(serde_json::to_value(answer).unwrap(), words);
    }
    let known = [
        PromptDelivery::Sent,
        PromptDelivery::Sending,
        PromptDelivery::NotSent,
        PromptDelivery::Unknown,
    ];
    let words = json!(["sent", "sending", "notSent", "unknown"]);
    assert_eq!(serde_json::to_value(known).unwrap(), words);
}
