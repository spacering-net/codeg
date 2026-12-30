//! What is looked at before a message goes out (`sources::before`).

use codeg_protocol::agent::OnceBack;
use serde_json::{json, Value};

use super::*;
use crate::acp::error::AcpError;
use crate::driver::shell::testing::trust_card;
use crate::sources::before::{before_message, before_open, Finds};

const OTHER_SESSION: &str = "5d0f4c1e-0000-4000-8000-0000000000b2";

async fn send(rig: &Rig, live: &Live, message: &str) -> Result<(), AcpError> {
    let source = PromptSource::user();
    let sent = rig.manager.send_prompt(&live.connection_id, text(message), source);
    sent.await.map(drop)
}

/// What a client is told of a message that isn't sent: the code and what comes
/// with it.
async fn refused(rig: &Rig, live: &Live) -> (Value, Value) {
    match send(rig, live, "go on").await {
        Err(AcpError::NoSource(refused)) => {
            let refused = *refused;
            let params = refused.params.map(|params| *params);
            (json!(refused.code), params.unwrap_or_default())
        }
        sent => panic!("{sent:?}"),
    }
}

/// `on` can't be used, for `because`.
fn gone(on: &AgentInstanceId, because: &str) -> (Value, Value) {
    let params = json!({ "instance": on, "because": because });
    (json!("source_gone"), params)
}

/// The next message is to go to `to`, on the small model.
async fn pick_next(rig: &Rig, id: i32, to: &AgentInstanceId) -> NextSource {
    let next = NextSource::new(to.clone(), Some(SMALL.to_owned()));
    conversation_source_service::set_next(&rig.db.conn, id, Some(&next))
        .await
        .unwrap();
    next
}

/// The last message `driver` got is `message`. Lets its turn end well.
async fn goes_out(live: &Live, driver: &FakeDriver, message: &str, turns: u64) {
    let got = || prompts(driver).last().map(|sent| sent.input.clone());
    eventually(message, || got() == Some(text(message))).await;
    let turn = prompts(driver).pop().expect("a prompt").turn;
    succeed(driver, turn).await;
    live.settled(turns).await;
}

/// An automatic switch took the conversation away from `from`.
async fn had_left(rig: &Rig, id: i32, from: &AgentInstanceId) {
    let reason = PickReason::Switched {
        from: from.clone(),
        because: OutReason::UsageLimit,
    };
    conversation_source_service::set_reason(&rig.db.conn, id, Some(&reason))
        .await
        .unwrap();
}

async fn goes_back(rig: &Rig) {
    rig.policy(SourcePolicy {
        once_back: OnceBack::GoBack,
        ..SourcePolicy::default()
    })
    .await;
}

/// "Don't switch this conversation automatically."
async fn stays(rig: &Rig, id: i32) {
    let mut row = rig.row(id).await.into_active_model();
    row.instance_pinned = Set(true);
    row.update(&rig.db.conn).await.unwrap();
}

// ── The source in use is gone ───────────────────────────────────────────

#[tokio::test]
async fn nothing_is_sent_once_its_source_is_gone() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let (live, id) = rig.open_for(&there, SESSION).await;
    let conn = &rig.db.conn;

    folder_service::set_source_limits(conn, rig.folder, rig.kind, &[spare])
        .await
        .unwrap();
    assert_eq!(refused(&rig, &live).await, gone(&there, "not_in_this_folder"));
    folder_service::set_source_limits(conn, rig.folder, rig.kind, &[])
        .await
        .unwrap();
    assert_eq!(before_open(&rig.manager, id, "main").await, Ok(None));
    sources::turn_off(&rig.db, &there).await;
    assert_eq!(refused(&rig, &live).await, gone(&there, "turned_off"));
    sources::remove(&rig.db, &there).await;
    assert_eq!(refused(&rig, &live).await, gone(&there, "removed"));
    // It couldn't be opened again: a page that is loaded anew joins it.
    let joined = before_open(&rig.manager, id, "main").await;
    assert_eq!(joined, Ok(Some(live.connection_id.clone())));

    // And it isn't put on the one that is left.
    assert!(prompts(&*rig.factory.driver(0).await).is_empty());
    assert_eq!(rig.factory.created(), 1);
    assert!(rig.moved(id).await.is_empty());
    let row = rig.row(id).await;
    assert_eq!(source_of(&row), Ok(there));
}

#[tokio::test]
async fn a_conversation_whose_source_is_gone_opens_on_the_one_picked() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let id = rig.saved(&there, SESSION).await;
    sources::turn_off(&rig.db, &there).await;
    let refused = before_open(&rig.manager, id, "main").await.map_err(AcpError::from);
    let Err(AcpError::NoSource(refused)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(json!(refused.code), json!("source_gone"));

    pick_next(&rig, id, &spare).await;
    assert_eq!(before_open(&rig.manager, id, "main").await, Ok(None));
    assert_eq!(source_of(&rig.row(id).await), Ok(spare));
    assert_eq!(rig.moves.next(id).await, None);
}

// ── One is picked for the next message ──────────────────────────────────

#[tokio::test]
async fn a_message_goes_to_the_source_picked_for_it() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    pick_next(&rig, id, &rig.there()).await;
    rig.prompt(&live, "go on").await;

    let next = rig.factory.driver(1).await;
    assert_eq!(prompted(&next).await.input, text("go on"));
    let (session, options) = resumed(&next).expect("resumed");
    assert_eq!(session, SESSION);
    assert!(options.contains(&("model".to_owned(), value(SMALL))));
    assert!(prompts(&*rig.factory.driver(0).await).is_empty());
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);
    assert_eq!(rig.reason(id).await, Some(PickReason::ByHand));
    assert_eq!(rig.moves.next(id).await, None, "it was for one message");
}

#[tokio::test]
async fn a_source_picked_that_is_gone_meanwhile_stays_picked() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let next = pick_next(&rig, id, &rig.there()).await;
    sources::turn_off(&rig.db, &rig.there()).await;
    assert_eq!(refused(&rig, &live).await, gone(&rig.there(), "turned_off"));
    sources::remove(&rig.db, &rig.there()).await;
    assert_eq!(refused(&rig, &live).await, gone(&rig.there(), "removed"));
    assert_eq!(rig.moves.next(id).await, Some(next));
    rig.agrees(&live, id, &rig.here(), SESSION).await;

    // Taken back, it goes on where it is.
    conversation_source_service::set_next(&rig.db.conn, id, None)
        .await
        .unwrap();
    rig.prompt(&live, "go on").await;
    let first = rig.factory.driver(0).await;
    assert_eq!(prompted(&first).await.input, text("go on"));
    assert_eq!(rig.factory.created(), 1);
}

#[tokio::test]
async fn a_message_whose_switch_fails_is_not_sent_elsewhere() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let next = pick_next(&rig, id, &rig.there()).await;
    rig.next_source_fails();
    let (code, params) = refused(&rig, &live).await;
    assert_eq!(code, json!("source_not_switched"));
    assert_eq!(params["to"], json!(rig.there()));
    let why = params["message"].as_str().expect("why");
    assert!(why.contains("it didn't start"), "{why}");
    let back = rig.factory.driver(3).await;
    assert!(prompts(&back).is_empty());
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moves.next(id).await, Some(next));

    // The next one tries again.
    rig.prompt(&live, "go on").await;
    let next = rig.factory.driver(4).await;
    assert_eq!(prompted(&next).await.input, text("go on"));
    rig.agrees(&live, id, &rig.there(), SESSION).await;
}

#[tokio::test]
async fn a_running_turn_is_left_alone() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&first).await.turn;
    let next = pick_next(&rig, id, &rig.there()).await;
    let sent = send(&rig, &live, "and the tests").await;
    assert!(matches!(sent, Err(AcpError::TurnInProgress)), "{sent:?}");
    assert_eq!(rig.factory.created(), 1);
    assert_eq!(rig.moves.next(id).await, Some(next));
    // The send is told, for when the turn is over before it goes out.
    let found = before_message(&rig.manager, &live.connection_id, Some(id), None).await;
    assert_eq!(found, Ok(Finds::Turn));

    succeed(&first, turn).await;
    live.settled(1).await;
    rig.prompt(&live, "and the tests").await;
    let next = rig.factory.driver(1).await;
    assert_eq!(prompted(&next).await.input, text("and the tests"));
}

#[tokio::test]
async fn two_clients_that_send_at_once_switch_it_once() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    pick_next(&rig, id, &rig.there()).await;
    let (one, two) = tokio::join!(send(&rig, &live, "one"), send(&rig, &live, "two"));
    assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
    let late = one.and(two);
    assert!(matches!(late, Err(AcpError::TurnInProgress)), "{late:?}");
    prompted(&*rig.factory.driver(1).await).await;
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert_eq!(rig.factory.created(), 2);
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
}

/// Work that goes on after a stop is no new message.
#[tokio::test]
async fn going_on_is_not_looked_at() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let next = pick_next(&rig, id, &rig.there()).await;
    let source = PromptSource::user().going_on();
    rig.manager
        .send_prompt(&live.connection_id, text("go on"), source)
        .await
        .expect("admitted");
    prompted(&*rig.factory.driver(0).await).await;
    assert_eq!(rig.factory.created(), 1);
    assert_eq!(rig.moves.next(id).await, Some(next));
}

// ── Back to the source a switch had left ────────────────────────────────

#[tokio::test]
async fn it_goes_back_once_the_source_it_left_is_there_again() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    goes_back(&rig).await;
    let (live, id) = rig.open_for(&there, SESSION).await;
    had_left(&rig, id, &spare).await;
    sources::take_down(&rig.db, &rig.data_dir(), &spare).await;
    rig.prompt(&live, "one").await;
    let first = rig.factory.driver(0).await;
    goes_out(&live, &first, "one", 1).await;

    sources::bring_back(&rig.db, &rig.data_dir(), &spare).await;
    rig.prompt(&live, "two").await;
    let back = rig.factory.driver(1).await;
    goes_out(&live, &back, "two", 2).await;
    rig.agrees(&live, id, &spare, SESSION).await;
    assert_eq!(
        live.dividers(),
        [(there.clone(), spare, MoveReason::WentBack)]
    );
    assert_eq!(rig.reason(id).await, Some(PickReason::WentBack { from: there }));
}

#[tokio::test]
async fn a_conversation_that_stays_does_not_go_back() {
    let rig = Rig::new().await;
    let spare = rig.add("spare").await;
    goes_back(&rig).await;
    let (live, id) = rig.open_for(&rig.there(), SESSION).await;
    had_left(&rig, id, &spare).await;
    stays(&rig, id).await;
    rig.prompt(&live, "go on").await;
    prompted(&*rig.factory.driver(0).await).await;
    assert_eq!(rig.factory.created(), 1);
}

/// Going back there is the user's to do then.
#[tokio::test]
async fn it_does_not_go_back_to_a_source_that_is_not_used_automatically() {
    let rig = Rig::new().await;
    let spare = rig.add("spare").await;
    goes_back(&rig).await;
    let (live, id) = rig.open_for(&rig.there(), SESSION).await;
    had_left(&rig, id, &spare).await;
    rig.by_hand_only(&spare).await;
    rig.prompt(&live, "go on").await;
    goes_out(&live, &*rig.factory.driver(0).await, "go on", 1).await;
    assert_eq!(rig.factory.created(), 1);
    assert!(live.told_stays().is_empty());
}

#[tokio::test]
async fn one_that_cannot_go_back_goes_on_and_says_so_once() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    goes_back(&rig).await;
    let (live, id) = rig.open_for(&there, SESSION).await;
    had_left(&rig, id, &spare).await;
    rig.next_source_fails();
    rig.prompt(&live, "one").await;
    let on = rig.factory.driver(3).await;
    goes_out(&live, &on, "one", 1).await;
    rig.prompt(&live, "two").await;
    goes_out(&live, &on, "two", 2).await;
    rig.agrees(&live, id, &there, SESSION).await;
    assert_eq!(rig.factory.created(), 4, "it isn't tried at every message");
    assert_eq!(live.told_stays(), [spare.to_string()]);
}

// ── The source leads somewhere else ─────────────────────────────────────

fn route(base_url: Option<&str>, key: Option<&str>, account: Option<&str>) -> LastRoute {
    LastRoute {
        provider: None,
        base_url: base_url.map(str::to_owned),
        account: account.map(str::to_owned),
        credential: key.map(str::to_owned),
    }
}

const RELAY: Option<&str> = Some("https://relay.example.com");
const ANOTHER: Option<&str> = Some("https://another.example.com");

#[tokio::test]
async fn it_goes_on_with_what_its_own_settings_are_now() {
    let rig = Rig::new().await;
    let here = rig.here();
    rig.accounts.leads_to(&here, route(RELAY, Some("one"), None));
    let (live, id) = rig.open(SESSION).await;
    // What they are now, and which session the message goes to.
    let steps = [
        ("nothing changed", route(RELAY, Some("one"), None), 0),
        ("another address", route(ANOTHER, Some("one"), None), 1),
        ("another key", route(ANOTHER, Some("two"), None), 2),
        ("a login", route(None, None, Some("me@example.com")), 3),
        ("another login", route(None, None, Some("you@example.com")), 4),
        ("one nobody can name", route(None, None, None), 4),
    ];
    for (turns, (message, leads, index)) in (1u64..).zip(steps) {
        rig.accounts.leads_to(&here, leads);
        rig.prompt(&live, message).await;
        let driver = rig.factory.driver(index).await;
        goes_out(&live, &driver, message, turns).await;
        assert_eq!(rig.factory.created(), index + 1, "{message}");
        assert_eq!(resumed(&driver).expect("resumed").0, SESSION);
    }
    rig.agrees(&live, id, &here, SESSION).await;
    let changed = (here.clone(), here, MoveReason::SourceChanged);
    assert_eq!(live.dividers(), vec![changed; 4]);
}

/// Another key for the same address is the user's change of that source: the
/// session is opened again with it, and nothing is said.
#[tokio::test]
async fn another_source_takes_a_new_key_quietly_and_a_new_address_is_told() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    let (live, id) = rig.open_for(&there, SESSION).await;
    rig.prompt(&live, "one").await;
    goes_out(&live, &*rig.factory.driver(0).await, "one", 1).await;

    rig.accounts.leads_to(&there, route(RELAY, Some("two"), None));
    for (turns, message) in [(2, "two"), (3, "three")] {
        rig.prompt(&live, message).await;
        let driver = rig.factory.driver(1).await;
        goes_out(&live, &driver, message, turns).await;
        assert_eq!(resumed(&driver).expect("resumed").0, SESSION);
        assert_eq!(rig.factory.created(), 2, "it is opened again once");
    }
    assert!(live.dividers().is_empty());

    rig.accounts.leads_to(&there, route(ANOTHER, Some("two"), None));
    rig.prompt(&live, "four").await;
    goes_out(&live, &*rig.factory.driver(2).await, "four", 4).await;
    rig.agrees(&live, id, &there, SESSION).await;
    let changed = (there.clone(), there, MoveReason::SourceChanged);
    assert_eq!(live.dividers(), [changed]);
}

/// The key was changed before the page's session had a message.
#[tokio::test]
async fn a_session_opened_with_the_key_before_is_opened_again() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    let (live, _) = rig.open_for(&there, SESSION).await;
    rig.accounts.leads_to(&there, route(RELAY, Some("two"), None));
    rig.prompt(&live, "one").await;
    goes_out(&live, &*rig.factory.driver(1).await, "one", 1).await;
    assert_eq!(rig.factory.created(), 2);
    assert!(live.dividers().is_empty());
}

/// What a login's token is now isn't told apart from what it was.
#[tokio::test]
async fn a_renewed_login_opens_nothing_again() {
    let rig = Rig::new().await;
    let there = rig.there();
    let me = || route(None, None, Some("me@example.com"));
    rig.accounts.leads_to(&there, me());
    let (live, _) = rig.open_for(&there, SESSION).await;
    for (turns, message) in [(1, "one"), (2, "two")] {
        rig.accounts.leads_to(&there, me());
        rig.prompt(&live, message).await;
        goes_out(&live, &*rig.factory.driver(0).await, message, turns).await;
    }
    assert_eq!(rig.factory.created(), 1);
}

/// A connection that asks something before it opens can't be opened again: a
/// message waits only for one that goes where the source is now.
#[tokio::test]
async fn a_message_does_not_wait_to_go_where_its_source_was() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    let id = rig.saved(&there, SESSION).await;
    let asks = vec![FakeStep::OpenRequest(trust_card("trust-1"))];
    rig.factory
        .prepare_next(move |driver| driver.script(FakeCall::Initialize, asks));
    let live = rig.start(&there, Some(SESSION), Some(id)).await;
    eventually("it asks", || live.host.asks_first()).await;
    let looked = || before_message(&rig.manager, &live.connection_id, Some(id), None);
    looked().await.expect("it goes out");

    rig.accounts.leads_to(&there, route(ANOTHER, Some("one"), None));
    let (code, params) = refused(&rig, &live).await;
    assert_eq!(code, json!("source_not_switched"));
    assert_eq!(params["to"], json!(there));

    // The last turn went elsewhere, but what is starting doesn't.
    let last = route(ANOTHER, Some("one"), None);
    conversation_source_service::set_last_route(&rig.db.conn, id, Some(&last))
        .await
        .unwrap();
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    looked().await.expect("it goes out");
}

/// The address may change between a session's opening and its first message.
#[tokio::test]
async fn a_draft_is_opened_again_on_what_its_source_is_now() {
    for picked in [None, Some(PickReason::Only), Some(PickReason::ByHand)] {
        let rig = Rig::new().await;
        let there = rig.there();
        rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
        let live = rig.connect(&there, None, None).await;
        if let Some(picked) = picked {
            rig.manager.note_picked(&live.connection_id, picked);
        }
        rig.accounts.leads_to(&there, route(ANOTHER, Some("one"), None));
        rig.prompt(&live, "hello").await;
        goes_out(&live, &*rig.factory.driver(1).await, "hello", 1).await;
        assert!(prompts(&*rig.factory.driver(0).await).is_empty());
        assert_eq!(live.host.launch().instance, there);
    }
}

/// What can't be opened leaves the message where it was: there it is looked at
/// like any other.
#[tokio::test]
async fn a_message_that_stays_after_all_goes_to_what_its_source_is_now() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    // Each time the other one is tried first, then what was open is opened again.
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    let live = rig.connect(&there, None, None).await;
    rig.manager.note_picked(&live.connection_id, PickReason::Only);
    rig.by_hand_only(&there).await;
    rig.accounts.leads_to(&there, route(ANOTHER, Some("one"), None));
    rig.factory
        .prepare_next(|driver| fails(driver, FakeCall::NewSession));
    rig.prompt(&live, "hello").await;
    goes_out(&live, &*rig.factory.driver(3).await, "hello", 1).await;
    assert!(prompts(&*rig.factory.driver(2).await).is_empty());
    assert_eq!(live.host.launch().instance, there);

    goes_back(&rig).await;
    let (live, id) = rig.open_for(&there, SESSION).await;
    rig.prompt(&live, "one").await;
    goes_out(&live, &*rig.factory.driver(4).await, "one", 1).await;
    had_left(&rig, id, &spare).await;
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    rig.next_source_fails();
    rig.prompt(&live, "two").await;
    goes_out(&live, &*rig.factory.driver(8).await, "two", 2).await;
    assert!(prompts(&*rig.factory.driver(7).await).is_empty());
    rig.agrees(&live, id, &there, SESSION).await;
    assert_eq!(live.told_stays(), [spare.to_string()]);
}

#[tokio::test]
async fn a_new_session_that_waits_is_opened_again_on_what_its_source_is_now() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.accounts.leads_to(&there, route(RELAY, Some("one"), None));
    let (live, id) = waiting(&rig).await;
    rig.accounts.leads_to(&there, route(ANOTHER, Some("one"), None));
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH_AGAIN));
    rig.prompt(&live, "and the tests").await;
    let next = rig.factory.driver(2).await;
    assert!(told_so_far(&prompted(&next).await).contains("User: fix the build"));
    live.settled_move().await;
    assert!(prompts(&*rig.factory.driver(1).await).is_empty());
    rig.agrees(&live, id, &there, FRESH_AGAIN).await;
    let moved = [MoveStatus::RolledBack, MoveStatus::Committed];
    assert_eq!(rig.moved(id).await, moved);
    assert_eq!(live.dividers(), [(rig.here(), there, MoveReason::Manual)]);
}

/// Codex opens a session only on the provider it ran on. Where nothing says
/// what a conversation's last turn ran on, its files do.
#[tokio::test]
async fn a_codex_session_of_another_provider_is_not_gone_on_with() {
    let rig = Rig::of(AgentType::Codex).await;
    let here = rig.here();
    rig.accounts
        .change(&here, |launch| launch.args = on_provider("relay"));
    rig.accounts.leads_to(&here, route(RELAY, Some("one"), None));
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", None, "fix the build")]).await;
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    rig.prompt(&live, "go on").await;

    let next = rig.factory.driver(1).await;
    is_behind_handoff(&prompted(&next).await, "go on");
    assert_eq!(opened_afresh(&next).as_deref(), Some("s1"));
    live.settled_move().await;
    assert!(prompts(&first).is_empty());
    rig.agrees(&live, id, &here, FRESH).await;
    assert_eq!(live.dividers(), [(here.clone(), here, MoveReason::SourceChanged)]);
}

/// What a compaction left is only read back by the login it was written for: the
/// session isn't opened on another one, whoever opens the conversation.
#[tokio::test]
async fn a_compacted_codex_session_is_not_opened_on_another_login() {
    let rig = Rig::of(AgentType::Codex).await;
    let here = rig.here();
    rig.save_in("home", SESSION, Some("fix the build"));
    let id = rig.saved(&here, SESSION).await;
    let login = |account: &str| route(None, None, Some(account));
    let last = login("me@example.com");
    conversation_source_service::set_last_route(&rig.db.conn, id, Some(&last))
        .await
        .unwrap();
    rig.accounts.leads_to(&here, login("you@example.com"));
    assert!(rig.moves.leads_elsewhere(id, &here).await);
    assert!(!rig.moves.wrote_elsewhere(id, &here).await, "nothing was compacted");

    let file = session_file(rig.kind, &rig.dir("home"), SESSION);
    let compacted = json!({"type": "compacted", "payload": {"message": ""}});
    let session = std::fs::read_to_string(&file).unwrap();
    write(&file, &format!("{session}{compacted}\n"));
    assert!(rig.moves.wrote_elsewhere(id, &here).await);
}

// ── The source is known to be used up ───────────────────────────────────

#[tokio::test]
async fn a_source_known_to_be_down_is_left_before_the_message() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    rig.switches_by_itself().await;
    let (live, id) = rig.open_for(&there, SESSION).await;
    sources::take_down(&rig.db, &rig.data_dir(), &there).await;
    rig.prompt(&live, "go on").await;
    let next = rig.factory.driver(1).await;
    assert_eq!(prompted(&next).await.input, text("go on"));
    assert!(prompts(&*rig.factory.driver(0).await).is_empty());
    rig.agrees(&live, id, &spare, SESSION).await;
    assert_eq!(
        live.dividers(),
        [(there.clone(), spare, MoveReason::Switched)]
    );
    let because = OutReason::ServiceDown;
    let switched = PickReason::Switched { from: there, because };
    assert_eq!(rig.reason(id).await, Some(switched));
}

/// Work that is fixed to a source stays there, whatever is known of it.
#[tokio::test]
async fn a_conversation_that_is_fixed_to_a_source_does_not_leave_it() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.add("spare").await;
    rig.switches_by_itself().await;
    let (live, id) = rig.open_for(&there, SESSION).await;
    let fixed = Some(&PickReason::Fixed);
    conversation_source_service::set_reason(&rig.db.conn, id, fixed)
        .await
        .unwrap();
    sources::take_down(&rig.db, &rig.data_dir(), &there).await;
    rig.prompt(&live, "go on").await;
    goes_out(&live, &*rig.factory.driver(0).await, "go on", 1).await;
    assert_eq!(rig.factory.created(), 1);
}

/// What is known may be wrong: it never keeps a message back.
#[tokio::test]
async fn a_message_goes_to_a_source_that_is_down_when_nothing_else_is_to_be_done() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let (live, id) = rig.open_for(&there, SESSION).await;
    sources::take_down(&rig.db, &rig.data_dir(), &there).await;
    let first = rig.factory.driver(0).await;
    // The rules ask.
    rig.prompt(&live, "one").await;
    goes_out(&live, &first, "one", 1).await;
    // They switch, but not this one.
    rig.switches_by_itself().await;
    stays(&rig, id).await;
    rig.prompt(&live, "two").await;
    goes_out(&live, &first, "two", 2).await;
    assert_eq!(rig.factory.created(), 1);

    // They switch, and the other doesn't open.
    let (live, id) = rig.open_for(&there, OTHER_SESSION).await;
    rig.next_source_fails();
    rig.prompt(&live, "three").await;
    goes_out(&live, &*rig.factory.driver(4).await, "three", 1).await;
    rig.agrees(&live, id, &there, OTHER_SESSION).await;
    // Nor is there another.
    sources::take_down(&rig.db, &rig.data_dir(), &spare).await;
    rig.prompt(&live, "four").await;
    goes_out(&live, &*rig.factory.driver(4).await, "four", 2).await;
    assert_eq!(rig.factory.created(), 5);
}

// ── A conversation begins ───────────────────────────────────────────────

#[tokio::test]
async fn a_source_is_picked_once_more_before_the_first_message() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let live = rig.connect(&there, None, None).await;
    rig.manager.note_picked(&live.connection_id, PickReason::Only);
    sources::turn_off(&rig.db, &there).await;
    rig.prompt(&live, "hello").await;
    let next = rig.factory.driver(1).await;
    assert_eq!(prompted(&next).await.input, text("hello"));
    assert_eq!(live.host.launch().instance, spare);
    assert!(live.dividers().is_empty());
}

#[tokio::test]
async fn a_new_conversation_says_what_there_is_to_choose() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let live = rig.connect(&there, None, None).await;
    rig.manager.note_picked(&live.connection_id, PickReason::Only);
    sources::turn_off(&rig.db, &there).await;
    rig.by_hand_only(&spare).await;
    let asks = (json!("source_ask"), json!({ "candidates": [spare] }));
    assert_eq!(refused(&rig, &live).await, asks);

    sources::remove(&rig.db, &spare).await;
    let (code, params) = refused(&rig, &live).await;
    assert_eq!(code, json!("no_source"));
    assert!(!params["why"].is_null(), "{params}");
    assert_eq!(rig.factory.created(), 1);
}

#[tokio::test]
async fn one_the_user_picked_for_a_new_conversation_stays() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.add("spare").await;
    let live = rig.connect(&there, None, None).await;
    rig.manager.note_picked(&live.connection_id, PickReason::ByHand);
    sources::take_down(&rig.db, &rig.data_dir(), &there).await;
    rig.prompt(&live, "hello").await;
    goes_out(&live, &*rig.factory.driver(0).await, "hello", 1).await;

    let live = rig.connect(&there, None, None).await;
    rig.manager.note_picked(&live.connection_id, PickReason::ByHand);
    sources::turn_off(&rig.db, &there).await;
    assert_eq!(refused(&rig, &live).await, gone(&there, "turned_off"));
    assert_eq!(rig.factory.created(), 2);
}

// ── Once the message went out ───────────────────────────────────────────

#[tokio::test]
async fn where_a_message_went_and_that_a_conversation_started_is_remembered() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let conn = &rig.db.conn;
    let noted = |on: AgentInstanceId| async move {
        let row = agent_instance_service::get_row(conn, &on).await.unwrap();
        let row = row.expect("its row");
        (row.last_started_at.is_some(), row.last_chosen_at.is_some())
    };
    let went = route(RELAY, Some("one"), None);
    rig.accounts.leads_to(&there, went.clone());
    let (live, id) = rig.open_for(&there, SESSION).await;
    rig.manager.note_picked(&live.connection_id, PickReason::ByHand);
    assert_eq!(noted(there.clone()).await, (false, false));
    rig.prompt(&live, "go on").await;
    let row = conversation_source_service::get(conn, id).await.unwrap();
    let last = conversation_source_service::last_route_of(&row.expect("its row"));
    assert_eq!(last, Some(went));
    assert_eq!(noted(there).await, (true, true));

    // Nobody picked for work that nobody watches.
    let (live, _) = rig.open_for(&spare, OTHER_SESSION).await;
    rig.prompt(&live, "go on").await;
    assert_eq!(noted(spare).await, (true, false));
}
