//! What is known of a client's message whose answer got lost
//! ([`crate::acp::send_requests`]): with the agent it is at, and on its way to
//! another one.

use super::another_agent::{
    asks_at, is_trusted, next_asks_first, now_at, pick, prepare_arrival, talking, MESSAGE,
};
use super::*;
use crate::acp::error::AcpError;
use crate::acp::feedback::{FeedbackItem, FeedbackSubmitOutcome};
use crate::acp::send_requests::{ClientPrompt, PromptDelivery, SendAnswer};
use crate::acp::types::PromptSendOutcome;
use crate::commands::conversation_source::agent_switch_settle_core;
use crate::db::service::sent_prompt_service;

/// [`MESSAGE`] in the conversation `id`, sent on `connection`. `None`: wherever
/// that is.
pub(super) fn message(
    rig: &Rig,
    id: i32,
    message_id: &str,
    connection: Option<&Live>,
) -> ClientPrompt {
    ClientPrompt {
        connection_id: connection.map(|live| live.connection_id.clone()),
        blocks: text(MESSAGE),
        folder_id: Some(rig.folder),
        conversation_id: Some(id),
        client_message_id: Some(message_id.to_owned()),
        rewind: None,
        prompt_handle: None,
        continues_cut_off: None,
    }
}

pub(super) async fn send(
    rig: &Rig,
    message: ClientPrompt,
) -> Result<PromptSendOutcome, AcpError> {
    rig.manager.send_for_client(&rig.db, message).await
}

pub(super) async fn known(rig: &Rig, message_id: &str) -> PromptDelivery {
    let ids = vec![message_id.to_owned()];
    rig.manager.prompts_sent(&rig.db, ids).await.unwrap()[message_id]
}

/// Whether the agent is on record as having the message; `None`: that one isn't
/// on record.
async fn is_on_record(rig: &Rig, message_id: &str) -> Option<bool> {
    let sent = sent_prompt_service::get(&rig.db.conn, message_id).await;
    sent.unwrap().map(|sent| sent.confirmed_at.is_some())
}

pub(super) async fn comes_to(rig: &Rig, message_id: &str, on_record: Option<bool>) {
    let comes = async {
        while is_on_record(rig, message_id).await != on_record {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let comes = tokio::time::timeout(Duration::from_secs(10), comes).await;
    comes.unwrap_or_else(|_| panic!("{message_id} doesn't come to {on_record:?}"));
}

#[tokio::test]
async fn a_message_that_takes_the_conversation_elsewhere_arrives_once() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    next_asks_first(&rig);
    let first = || message(&rig, id, "m-1", Some(&live));
    let asked = rig.manager.ask_to_send(&rig.db, first()).await;
    assert_eq!(asked.unwrap(), SendAnswer::Sending { sending: true });
    asks_at(&rig, id, &live, &codex).await;
    assert_eq!(known(&rig, "m-1").await, PromptDelivery::Sending);

    // Sent again meanwhile, on the connection it left.
    let trusted = async { is_trusted(&*rig.factory.driver(1).await).await };
    let (again, ()) = tokio::join!(send(&rig, first()), trusted);
    let admitted = PromptSendOutcome::admitted(Some(id));
    assert_eq!(again.unwrap(), admitted);
    let next = rig.factory.driver(2).await;
    let got = prompted(&next).await;
    assert_eq!(got.input, text(MESSAGE));
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
    assert_eq!(known(&rig, "m-1").await, PromptDelivery::Sent);
    assert_eq!(send(&rig, first()).await.unwrap(), admitted);
    assert_eq!(prompts(&next).len(), 1);

    // The next one hears that the conversation left, and goes after it.
    succeed(&next, got.turn).await;
    now_at(&rig, id).await.settled(1).await;
    let late = send(&rig, message(&rig, id, "m-2", Some(&live))).await;
    let Err(AcpError::ConnectionReplaced { conversation_id }) = late else {
        panic!("{late:?}");
    };
    assert_eq!(conversation_id, id);
    assert_eq!(known(&rig, "m-2").await, PromptDelivery::NotSent);
    let after = send(&rig, message(&rig, id, "m-2", None)).await;
    assert_eq!(after.unwrap(), admitted);
    eventually("it goes out", || prompts(&next).len() == 2).await;
}

/// Until the user says where the conversation goes on.
#[tokio::test]
async fn nobody_knows_of_a_message_whose_switch_is_not_settled() {
    for (goes_on, then) in [
        (true, PromptDelivery::Sent),
        (false, PromptDelivery::NotSent),
    ] {
        let rig = Rig::new().await;
        let codex = rig.another(AgentType::Codex).await;
        let (live, id) = talking(&rig).await;
        pick(&rig, id, &codex).await.unwrap();
        prepare_arrival(&rig, |driver| driver.push_outcome(DispatchOutcome::Unknown));
        let sent = send(&rig, message(&rig, id, "m-1", Some(&live))).await;
        assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));

        assert_eq!(known(&rig, "m-1").await, PromptDelivery::Unknown);
        let again = send(&rig, message(&rig, id, "m-1", None)).await;
        assert!(matches!(again, Err(AcpError::DeliveryUnknown)), "{again:?}");
        agent_switch_settle_core(&rig.manager, &rig.db, id, goes_on)
            .await
            .unwrap();
        assert_eq!(known(&rig, "m-1").await, then);
    }
}

#[tokio::test]
async fn what_the_agent_makes_of_a_message_is_on_record() {
    let rejected = |class| DispatchOutcome::Rejected {
        failure: Failure::new(class, "not now"),
    };
    for (outcome, on_record) in [
        (rejected(FailureClass::Request), None),
        // It wasn't written.
        (rejected(FailureClass::Transport), None),
        (DispatchOutcome::Accepted, Some(true)),
        (DispatchOutcome::Handled, Some(true)),
        (DispatchOutcome::Unknown, Some(false)),
    ] {
        let rig = Rig::new().await;
        let (live, id) = rig.open(SESSION).await;
        let driver = rig.factory.driver(0).await;
        driver.push_outcome(outcome);
        let sent = send(&rig, message(&rig, id, "m-1", Some(&live))).await;
        assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
        prompted(&driver).await;
        calm().await;
        comes_to(&rig, "m-1", on_record).await;
    }
}

/// The agent refused it, and the rules leave it at that.
#[tokio::test]
async fn a_message_nothing_goes_on_with_was_not_sent() {
    let rig = Rig::new().await;
    rig.policy(SourcePolicy {
        when_out: WhenOut::Stop,
        ..SourcePolicy::default()
    })
    .await;
    let (live, id) = rig.open(SESSION).await;
    rig.watch(&live);
    let failure = rig.limit(&rig.here());
    let driver = rig.factory.driver(0).await;
    driver.push_outcome(DispatchOutcome::Rejected { failure });
    let sent = send(&rig, message(&rig, id, "m-1", Some(&live))).await;
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    live.settled(1).await;
    comes_to(&rig, "m-1", None).await;
    assert_eq!(known(&rig, "m-1").await, PromptDelivery::NotSent);
}

#[tokio::test]
async fn a_message_the_next_source_takes_is_confirmed() {
    let rig = Rig::new().await;
    rig.switches_by_itself().await;
    let (live, id) = rig.open(SESSION).await;
    rig.watch(&live);
    let failure = rig.limit(&rig.here());
    let driver = rig.factory.driver(0).await;
    driver.push_outcome(DispatchOutcome::Rejected { failure });
    let sent = send(&rig, message(&rig, id, "m-1", Some(&live))).await;
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    let next = rig.factory.driver(1).await;
    assert_eq!(prompted(&next).await.input, text(MESSAGE));
    comes_to(&rig, "m-1", Some(true)).await;
}

/// Whoever asks again has its images.
#[tokio::test]
async fn a_note_sent_again_is_answered_without_its_images() {
    let rig = Rig::new().await;
    let (live, _) = rig.open(SESSION).await;
    let driver = rig.factory.driver(0).await;
    rig.prompt(&live, MESSAGE).await;
    prompted(&driver).await;
    let image = PromptInputBlock::Image {
        data: "aGk=".to_owned(),
        mime_type: "image/png".to_owned(),
        uri: None,
    };
    let note = || {
        rig.manager.submit_feedback_for_client(
            &live.connection_id,
            "like this".to_owned(),
            Some(vec![image.clone()]),
            Some("n-1".to_owned()),
        )
    };
    let first = note().await.unwrap();
    let FeedbackSubmitOutcome::Submitted { item } = first else {
        panic!("{first:?}");
    };
    assert!(item.blocks.is_some());
    let item = FeedbackItem {
        blocks: None,
        ..item
    };
    let again = note().await.unwrap();
    assert_eq!(again, FeedbackSubmitOutcome::Submitted { item });
    let steered = |command: &FakeCommand| matches!(command, FakeCommand::Steer(_));
    assert_eq!(driver.commands().into_iter().filter(steered).count(), 1);
}
