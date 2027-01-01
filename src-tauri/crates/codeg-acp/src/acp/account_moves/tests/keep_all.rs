//! The whole conversation goes along to a source that keeps its sessions in another
//! folder.

use codeg_protocol::agent::{ConversationSource, SwitchOption, SwitchStart, SwitchWhen};

use super::*;
use crate::app_error::AppCommandError;
use crate::commands::conversation_source::{
    conversation_source_get_core, source_switch_core, source_switch_options_core,
};
use crate::sources::before::{self, Finds, SourceError};

fn all_of_it(id: i32, to: &AgentInstanceId) -> SwitchRequest {
    SwitchRequest {
        keep_all: true,
        ..SwitchRequest::new(id, to.clone(), PickReason::ByHand)
    }
}

/// The session's file in `work`'s folder.
fn file_there(rig: &Rig) -> PathBuf {
    session_file(rig.kind, &rig.dir("home-work"), SESSION)
}

fn is_the_same(rig: &Rig) -> bool {
    let here = session_file(rig.kind, &rig.dir("home"), SESSION);
    std::fs::read(here).unwrap() == std::fs::read(file_there(rig)).unwrap()
}

/// Where it was said that only the latest went along.
fn told_not_whole(live: &Live) -> Vec<String> {
    live.items()
        .into_iter()
        .filter_map(|item| match item.body {
            ItemBody::Notice {
                code: Some(NoticeCode::NotKeptWhole),
                params,
                ..
            } => params.get("to").cloned(),
            _ => None,
        })
        .collect()
}

async fn menu(rig: &Rig, id: i32) -> Vec<SwitchOption> {
    source_switch_options_core(&rig.manager, &rig.db, id)
        .await
        .expect("the menu")
}

async fn change(
    rig: &Rig,
    id: i32,
    when: SwitchWhen,
    keep_all: bool,
) -> Result<ConversationSource, AppCommandError> {
    let (manager, db, to) = (&rig.manager, &rig.db, rig.there());
    let (emitter, start) = (EventEmitter::Noop, SwitchStart::default());
    source_switch_core(manager, db, &emitter, id, to, None, when, false, keep_all, start).await
}

#[tokio::test]
async fn it_goes_on_in_the_same_session_and_comes_back_in_it() {
    let rig = Rig::new().await;
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    let switched = rig.try_switch(all_of_it(id, &rig.there())).await;
    assert_eq!(switched.expect("it switches").carried, Carried::Native);
    assert!(is_the_same(&rig));
    let next = rig.factory.driver(1).await;
    assert_eq!(resumed(&next).expect("resumed").0, SESSION);
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);
    // It knows all of it: nothing goes ahead of the message.
    rig.prompt(&live, "and the tests").await;
    let sent = prompted(&next).await;
    assert_eq!(sent.input, text("and the tests"));
    succeed(&next, sent.turn).await;
    live.settled(1).await;

    // Back the same way, with nobody asking for it.
    assert_eq!(rig.switch(id, &rig.here()).await.carried, Carried::Native);
    assert!(is_the_same(&rig));
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed; 2]);
    assert!(told_not_whole(&live).is_empty());
}

/// Whether the copy opens is known before the conversation is on it, also when
/// nobody has it open.
#[tokio::test]
async fn a_copy_is_opened_when_nobody_has_the_conversation_open() {
    let rig = Rig::new().await;
    rig.set_apart(SESSION);
    let id = rig.saved(&rig.here(), SESSION).await;
    let switched = rig.try_switch(all_of_it(id, &rig.there())).await;
    assert_eq!(switched.expect("it switches").carried, Carried::Native);
    let (connection, host) = rig.moves.hosting(id).await.expect("it is open");
    let live = Live {
        connection_id: connection.id,
        host,
    };
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    // The connection's own first session, and then the conversation's.
    let copy = rig.factory.driver(1).await;
    assert_eq!(resumed(&copy).expect("resumed").0, SESSION);
}

#[tokio::test]
async fn a_copy_that_does_not_open_says_that_the_latest_went_along() {
    let rig = Rig::new().await;
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", None, "fix the build")]).await;
    rig.factory
        .prepare_next(|driver| fails(driver, FakeCall::ResumeSession));
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    let switched = rig.try_switch(all_of_it(id, &rig.there())).await;
    assert_eq!(switched.expect("it switches").carried, Carried::Recent);
    assert_eq!(told_not_whole(&live), [rig.there().to_string()]);
    rig.prompt(&live, "and the tests").await;
    let next = rig.factory.driver(2).await;
    is_behind_handoff(&prompted(&next).await, "and the tests");
    live.settled_move().await;
    rig.agrees(&live, id, &rig.there(), FRESH).await;
}

/// While nothing was said there yet, the source the conversation waits on is in
/// the menu for this alone.
#[tokio::test]
async fn it_can_still_be_asked_for_while_the_conversation_waits_there() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    let menu = menu(&rig, id).await;
    let there = menu.iter().find(|option| option.instance == rig.there());
    let there = there.expect("the one it waits on");
    assert_eq!((there.carried, there.can_keep_all), (Some(Carried::Recent), true));

    // As it is, it stays.
    change(&rig, id, SwitchWhen::Now, false).await.expect("it stays");
    assert!(live.host.is_moving());
    let source = change(&rig, id, SwitchWhen::Now, true).await.expect("it goes along");
    assert_eq!((source.instance, source.next), (rig.there(), None));
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert!(is_the_same(&rig));
    let expected = [MoveStatus::RolledBack, MoveStatus::Committed];
    assert_eq!(rig.moved(id).await, expected);
}

/// The same source picked for the next message, to have all of it there: shown, and
/// taken back like any other pick.
#[tokio::test]
async fn a_pick_of_the_one_it_waits_on_can_be_taken_back() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    let later = SwitchWhen::NextMessage;
    let picked = change(&rig, id, later, true).await.expect("picked");
    let next = picked.next.expect("it is shown");
    assert_eq!((next.instance, next.keep_all), (rig.there(), true));

    let taken_back = change(&rig, id, later, false).await.expect("taken back");
    assert_eq!((taken_back.instance, taken_back.next), (rig.there(), None));
    assert!(live.host.is_moving(), "it waits there as before");
    let stands = rig.moves.next(id).await.expect("for its next message");
    assert_eq!((stands.instance, stands.keep_all), (rig.there(), false));
    assert!(!file_there(&rig).exists());

    change(&rig, id, later, true).await.expect("picked again");
    let message = before_message(&rig, &live, id);
    message.await.expect("it goes there");
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert!(is_the_same(&rig));
}

/// What is done before a message goes out.
async fn before_message(rig: &Rig, live: &Live, id: i32) -> Result<Finds, SourceError> {
    let (manager, at) = (&rig.manager, &live.connection_id);
    before::before_message(manager, at, Some(id), Some(rig.folder)).await
}

/// Picked while the agent works: the next message takes all of it there.
#[tokio::test]
async fn the_next_message_takes_all_of_it_along() {
    let rig = Rig::new().await;
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    let picked = change(&rig, id, SwitchWhen::NextMessage, true).await;
    let next = picked.expect("picked").next.expect("for the next message");
    assert_eq!((next.instance, next.keep_all), (rig.there(), true));
    assert!(!file_there(&rig).exists(), "not before");
    // It can be thought over: the same source, and only the latest.
    let picked = change(&rig, id, SwitchWhen::NextMessage, false).await;
    assert!(!picked.unwrap().next.unwrap().keep_all);
    change(&rig, id, SwitchWhen::NextMessage, true).await.unwrap();

    before_message(&rig, &live, id).await.expect("it goes there");
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert!(is_the_same(&rig));
    assert_eq!(rig.moves.next(id).await, None);
    let source = conversation_source_get_core(&rig.manager, &rig.db, id).await;
    assert_eq!(source.unwrap().instance, rig.there());
}
