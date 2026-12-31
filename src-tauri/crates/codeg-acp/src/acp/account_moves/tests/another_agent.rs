//! A conversation that goes to another agent: with the user's next message,
//! once nothing stands in the way, and back where it was when it doesn't
//! arrive.

use std::sync::atomic::AtomicBool;

use codeg_protocol::agent::{
    AgentSwitchOptions, AgentSwitchSettled, CancelCause, CannotSwitch, ConversationSource,
    RemoteControl, RequestId, RequestPayload, SessionPatch, SwitchStart, SwitchWhen,
};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::commands::refused;
use super::*;
use crate::acp::error::AcpError;
use crate::acp::prompt_admission::PromptAdmission;
use crate::acp::rewind::RewindTarget;
use crate::agents::catalog::PermissionLevel;
use crate::acp::types::{EventEnvelope, PromptSendOutcome};
use crate::app_error::AppCommandError;
use crate::commands::conversation_source::{
    agent_switch_options_core, agent_switch_settle_core, conversation_source_get_core,
    source_switch_core,
};
use crate::commands::transcript::conversation_transcript_snapshot_core;
use crate::db::entities::conversation::{ConversationKind, ConversationStatus};
use crate::driver::shell::testing::{approval, trust_card};
use crate::sources::another_agent::{send as take_to, Draft};
use crate::sources::before::before_open;

const OTHER_SESSION: &str = "5d0f4c1e-0000-4000-8000-0000000000b2";
/// What a FakeDriver calls a session it opens afresh.
const THEIRS: &str = "fake-session";
pub(super) const MESSAGE: &str = "and the tests";
const COMMAND: &str = "/status";
/// Claude Code's mode that asks nothing.
const FULL: &str = "bypassPermissions";

/// A conversation with something said in it, open on its agent's own settings.
pub(super) async fn talking(rig: &Rig) -> (Live, i32) {
    rig.save_in("home", SESSION, Some("fix the build"));
    let (live, id) = rig.open(SESSION).await;
    has_history(rig, &live, &*rig.factory.driver(0).await).await;
    (live, id)
}

/// What was said in the conversation is there, as a connection of the app has it
/// once its session is open.
async fn has_history(rig: &Rig, live: &Live, driver: &FakeDriver) {
    // Nobody else writes into a file of Codex's: that one isn't watched.
    if rig.kind != AgentType::Codex {
        is_watched(live).await;
    }
    driver.play(vec![said("u1", None, "fix the build")]).await;
    eventually("it is shown", || !live.messages().is_empty()).await;
}

/// The start of an agent whose modes nobody knows, which is agreed to.
fn in_any_mode() -> SwitchStart {
    SwitchStart {
        unlisted_ok: true,
        ..SwitchStart::default()
    }
}

/// Have the next message go to `to`. `stops`: what still runs may end for it.
async fn pick_with(
    rig: &Rig,
    id: i32,
    to: &AgentInstanceId,
    stops: bool,
    start: SwitchStart,
) -> Result<ConversationSource, AppCommandError> {
    let (emitter, now) = (EventEmitter::Noop, SwitchWhen::Now);
    let (manager, db, to) = (&rig.manager, &rig.db, to.clone());
    source_switch_core(manager, db, &emitter, id, to, None, now, stops, false, start)
        .await
}

pub(super) async fn pick(
    rig: &Rig,
    id: i32,
    to: &AgentInstanceId,
) -> Result<ConversationSource, AppCommandError> {
    pick_with(rig, id, to, false, in_any_mode()).await
}

/// What is picked for the conversation's next message.
pub(super) async fn picked(rig: &Rig, id: i32) -> Option<AgentInstanceId> {
    rig.moves.next(id).await.map(|next| next.instance)
}

async fn send(
    rig: &Rig,
    connection_id: &str,
    message: &str,
) -> Result<PromptSendOutcome, AcpError> {
    rig.manager
        .send_prompt(connection_id, text(message), PromptSource::user())
        .await
}

/// [`send`], by a client of its own.
pub(super) fn sending(
    rig: &Rig,
    live: &Live,
) -> JoinHandle<Result<PromptSendOutcome, AcpError>> {
    let (manager, connection_id) = (rig.manager.clone_ref(), live.connection_id.clone());
    tokio::spawn(async move {
        manager
            .send_prompt(&connection_id, text(MESSAGE), PromptSource::user())
            .await
    })
}

/// The code of a message's refusal, and what comes with it.
pub(super) fn said_no(sent: Result<PromptSendOutcome, AcpError>) -> (Value, Value) {
    match sent {
        Err(AcpError::NoSource(refused)) => {
            let refused = *refused;
            let params = refused.params.map(|params| *params);
            (json!(refused.code), params.unwrap_or_default())
        }
        sent => panic!("{sent:?}"),
    }
}

/// Where the conversation is open, once its session is.
pub(super) async fn now_at(rig: &Rig, id: i32) -> Live {
    let (live, host) = rig.moves.hosting(id).await.expect("it is open somewhere");
    eventually("the session is open", || host.is_open()).await;
    Live {
        connection_id: live.id,
        host,
    }
}

/// The connection the conversation of `left` goes to `on` on, once it asks
/// something before its session opens.
pub(super) async fn asks_at(rig: &Rig, id: i32, left: &Live, on: &AgentInstanceId) -> Live {
    eventually("its connection is replaced", || {
        rig.manager.replaced(&left.connection_id) == Some(id)
    })
    .await;
    let (live, host) = rig.moves.hosting(id).await.expect("it is on its way");
    assert_eq!(host.launch().instance, *on);
    eventually("it asks", || host.asks_first()).await;
    Live {
        connection_id: live.id,
        host,
    }
}

/// The next connection asks whether the folder is trusted before it opens
/// anything.
pub(super) fn next_asks_first(rig: &Rig) {
    let asks = vec![FakeStep::OpenRequest(trust_card("trust-1"))];
    rig.factory
        .prepare_next(move |driver| driver.script(FakeCall::Initialize, asks));
}

/// The question of the connection `driver` runs is settled.
pub(super) async fn is_trusted(driver: &FakeDriver) {
    let answered = FakeStep::Withdraw(RequestId::new("trust-1"), CancelCause::AgentWithdrew);
    driver.play(vec![answered]).await;
}

/// Script the session that another agent gets the message in: the second one of
/// its connection.
pub(super) fn prepare_arrival(rig: &Rig, prepare: impl FnOnce(&FakeDriver) + Send + 'static) {
    let factory = Arc::clone(&rig.factory);
    rig.factory
        .prepare_next(move |_| factory.prepare_next(prepare));
}

/// The mode an agent is in.
fn in_mode(mode: &str) -> ConfigOption {
    ConfigOption {
        id: "mode".to_owned(),
        name: "Mode".to_owned(),
        category: OptionCategory::Mode,
        kind: OptionKind::Select {
            value: Some(mode.to_owned()),
            choices: Vec::new(),
        },
        ..model_config()
    }
}

/// The conversation was left in full access, which the user had picked.
async fn left_in_full_access(rig: &Rig, id: i32) {
    let left = crate::models::ConversationSelection {
        mode_id: Some(FULL.to_owned()),
        picked_mode: Some(FULL.to_owned()),
        ..Default::default()
    };
    conversation_service::set_selector_state(&rig.db.conn, id, &left)
        .await
        .unwrap();
}

fn is_closed(driver: &FakeDriver) -> bool {
    driver.commands().contains(&FakeCommand::Close)
}

/// What the clients of a connection hear.
struct Heard(broadcast::Receiver<Arc<EventEnvelope>>);

impl Heard {
    async fn of(rig: &Rig, live: &Live) -> Self {
        let live = rig.manager.live_connection(&live.connection_id).await.unwrap();
        let stream = live.state.read().await.in_process_stream();
        Self(stream.subscribe())
    }

    /// All of it, once nothing more comes.
    async fn all(&mut self) -> Vec<AcpEvent> {
        calm().await;
        let mut heard = Vec::new();
        while let Ok(envelope) = self.0.try_recv() {
            heard.push(envelope.payload.clone());
        }
        heard
    }
}

// ── The switch ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_message_goes_to_the_agent_picked_for_it() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    let first = rig.factory.driver(0).await;
    pick(&rig, id, &codex).await.unwrap();

    // Nothing of another agent starts before this one has stopped.
    let stopped = Arc::new(AtomicBool::new(false));
    let (before, seen) = (Arc::clone(&first), Arc::clone(&stopped));
    rig.factory
        .prepare_next(move |_| seen.store(is_closed(&before), Ordering::SeqCst));
    let mut heard = Heard::of(&rig, &live).await;
    let sent = send(&rig, &live.connection_id, MESSAGE).await;
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    assert!(stopped.load(Ordering::SeqCst));

    let there = now_at(&rig, id).await;
    let next = rig.factory.driver(2).await;
    let got = prompted(&next).await;
    is_behind_handoff(&got, MESSAGE);
    assert_eq!(opened_afresh(&next).as_deref(), Some("s1"));
    rig.agrees(&there, id, &codex, THEIRS).await;
    assert_eq!(there.dividers(), [(rig.here(), codex.clone(), MoveReason::Manual)]);
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
    assert_eq!(rig.reason(id).await, Some(PickReason::ByHand));
    assert_eq!(picked(&rig, id).await, None);
    let hosting = rig.manager.connection_of(id).await.unwrap();
    assert_eq!(hosting.owner_window_label, "main");

    // The last its clients hear of the old connection is where it went.
    let told = heard.all().await;
    let Some(AcpEvent::ConnectionReplaced {
        by_connection_id,
        instance,
    }) = told.last()
    else {
        panic!("{told:?}");
    };
    assert_eq!((by_connection_id, instance), (&there.connection_id, &codex));
    let late = send(&rig, &live.connection_id, "thanks").await;
    let Err(AcpError::ConnectionReplaced { conversation_id }) = late else {
        panic!("{late:?}");
    };
    assert_eq!(conversation_id, id);

    // And from here on it is a conversation like any other.
    succeed(&next, got.turn).await;
    there.settled(1).await;
    send(&rig, &there.connection_id, "thanks").await.unwrap();
    eventually("the next prompt goes out", || prompts(&next).len() == 2).await;
    assert_eq!(prompts(&next)[1].input, text("thanks"));
    assert_eq!(rig.factory.created(), 3);
}

/// The clients follow the conversation to its new connection at once, and show
/// what that one has.
#[tokio::test]
async fn what_was_said_stays_in_view_while_the_other_agent_starts() {
    let rig = Rig::new().await;
    rig.manager
        .install_history(rig.db.conn.clone(), rig.data_dir());
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    next_asks_first(&rig);
    let sending = sending(&rig, &live);

    let there = asks_at(&rig, id, &live, &codex).await;
    let connection_id = there.connection_id.as_str();
    let shown = conversation_transcript_snapshot_core(&rig.manager, connection_id, None)
        .await
        .unwrap();
    let first = "fix the build".to_owned();
    assert!(messages_in(shown.items).contains(&first));

    is_trusted(&*rig.factory.driver(1).await).await;
    sending.await.unwrap().unwrap();
    let there = now_at(&rig, id).await;
    assert!(there.messages().contains(&first));
}

#[tokio::test]
async fn an_agent_that_does_not_start_brings_the_conversation_and_the_message_back() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    rig.factory.prepare_next(|driver| {
        let failure = Failure::new(FailureClass::Transport, "it didn't start");
        driver.fail_next(FakeCall::NewSession, DriverError::failed(failure));
    });

    let (code, params) = said_no(send(&rig, &live.connection_id, MESSAGE).await);
    assert_eq!(code, json!("source_not_switched"));
    assert_eq!(params["to"], json!(codex));
    let why = params["message"].as_str().expect("why");
    assert!(why.contains("it didn't start"), "{why}");
    let back = now_at(&rig, id).await;
    rig.agrees(&back, id, &rig.here(), SESSION).await;
    let again = rig.factory.driver(2).await;
    assert_eq!(resumed(&again).expect("resumed").0, SESSION);
    assert!(prompts(&again).is_empty(), "nothing is sent twice unasked");
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);

    // It stays picked, and the next try finds everything as the first one did.
    assert_eq!(picked(&rig, id).await, Some(codex.clone()));
    has_history(&rig, &back, &again).await;
    send(&rig, &back.connection_id, MESSAGE).await.unwrap();
    let there = now_at(&rig, id).await;
    rig.agrees(&there, id, &codex, THEIRS).await;
    is_behind_handoff(&prompted(&*rig.factory.driver(4).await).await, MESSAGE);
}

#[tokio::test]
async fn a_message_the_other_agent_refuses_comes_back() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    let conn = &rig.db.conn;
    conversation_service::update_status(conn, id, ConversationStatus::Completed)
        .await
        .unwrap();
    pick(&rig, id, &codex).await.unwrap();
    prepare_arrival(&rig, |driver| {
        driver.push_outcome(DispatchOutcome::Rejected {
            failure: Failure::new(FailureClass::Request, "not now"),
        });
    });

    let (code, params) = said_no(send(&rig, &live.connection_id, MESSAGE).await);
    assert_eq!(code, json!("source_not_switched"));
    let why = params["message"].as_str().expect("why");
    assert!(why.contains("not now"), "{why}");
    let back = now_at(&rig, id).await;
    rig.agrees(&back, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert_eq!(rig.row(id).await.status, ConversationStatus::Completed);
    assert_eq!(picked(&rig, id).await, Some(codex));
}

/// The user agreed to no other mode than one that asks as much as before.
#[tokio::test]
async fn a_mode_nobody_agreed_to_is_said_before_the_message_goes_out() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick_with(&rig, id, &codex, false, SwitchStart::default())
        .await
        .unwrap();

    // It doesn't say which mode it is in.
    let (code, params) = said_no(send(&rig, &live.connection_id, MESSAGE).await);
    assert_eq!(code, json!("source_not_switched"));
    assert_eq!(params["to"], json!(codex));
    assert_eq!(params["why"], json!("mode"));
    assert_eq!(params["mode"], Value::Null);
    let back = now_at(&rig, id).await;
    rig.agrees(&back, id, &rig.here(), SESSION).await;
    for driver in 1..rig.factory.created() {
        assert!(prompts(&*rig.factory.driver(driver).await).is_empty());
    }

    // Picked again with the user's word on it.
    pick(&rig, id, &codex).await.unwrap();
    send(&rig, &back.connection_id, MESSAGE).await.unwrap();
    rig.agrees(&now_at(&rig, id).await, id, &codex, THEIRS).await;
}

/// The other conversations of the agent it leaves have nothing to do with it.
#[tokio::test]
async fn another_conversation_of_the_same_agent_goes_on() {
    let rig = Rig::of(AgentType::Codex).await;
    let claude = rig.another(AgentType::ClaudeCode).await;
    let (live, id) = talking(&rig).await;
    let (other, _) = rig.open(OTHER_SESSION).await;
    rig.prompt(&other, "read the docs").await;
    let beside = rig.factory.driver(1).await;
    let turn = prompted(&beside).await.turn;

    pick(&rig, id, &claude).await.unwrap();
    send(&rig, &live.connection_id, MESSAGE).await.unwrap();
    let got = prompted(&*rig.factory.driver(3).await).await;
    // It is told the conversation so far ahead of the message.
    is_behind_handoff(&got, MESSAGE);
    rig.agrees(&now_at(&rig, id).await, id, &claude, THEIRS).await;

    assert!(!is_closed(&beside));
    succeed(&beside, turn).await;
    other.settled(1).await;
}

/// Its agent can't be started any more: there is no connection to send on.
#[tokio::test]
async fn a_conversation_whose_agent_is_gone_goes_on_with_another() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let line = json!({
        "type": "user",
        "uuid": "u1",
        "sessionId": SESSION,
        "timestamp": "2026-12-20T09:00:00.000Z",
        "cwd": "/work/demo",
        "version": "2.1.0",
        "message": {"role": "user", "content": "fix the build"}
    });
    let file = session_file(rig.kind, &rig.dir("home"), SESSION);
    write(&file, &format!("{line}\n"));
    let id = rig.saved(&rig.here(), SESSION).await;
    sources::own(&rig.db, rig.kind).await;
    sources::remove(&rig.db, &rig.here()).await;
    let send = || async {
        let on = rig.manager.sends_on(None, Some(id)).await?;
        rig.manager
            .send_prompt_linked_with_message_id(
                &rig.db,
                &on,
                text(MESSAGE),
                Some(rig.folder),
                Some(id),
                None,
                Some("message-1".to_owned()),
                PromptSource::user(),
            )
            .await
    };
    let nowhere = send().await;
    assert!(matches!(nowhere, Err(AcpError::ConnectionNotFound(_))), "{nowhere:?}");

    pick(&rig, id, &codex).await.unwrap();
    assert_eq!(send().await.unwrap(), PromptSendOutcome::admitted(Some(id)));
    rig.agrees(&now_at(&rig, id).await, id, &codex, THEIRS).await;
    let next = rig.factory.driver(1).await;
    is_behind_handoff(&prompted(&next).await, MESSAGE);
}

// ── While it is on its way ──────────────────────────────────────────────

#[tokio::test]
async fn a_pick_taken_back_on_the_way_leaves_the_message_with_the_agent_it_was_with() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    next_asks_first(&rig);
    let sending = sending(&rig, &live);
    let there = asks_at(&rig, id, &live, &codex).await;

    // Whoever opens it now sees the question.
    let joined = before_open(&rig.manager, id, "main").await;
    assert_eq!(joined, Ok(Some(there.connection_id.clone())));
    // Nobody else's message goes out before.
    let second = send(&rig, &there.connection_id, "me too").await;
    assert!(matches!(second, Err(AcpError::TurnInProgress)), "{second:?}");

    pick(&rig, id, &rig.here()).await.unwrap();
    assert_eq!(picked(&rig, id).await, None);
    is_trusted(&*rig.factory.driver(1).await).await;
    let sent = sending.await.unwrap();
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    let back = now_at(&rig, id).await;
    rig.agrees(&back, id, &rig.here(), SESSION).await;
    assert_eq!(prompted(&*rig.factory.driver(3).await).await.input, text(MESSAGE));
    assert!(prompts(&*rig.factory.driver(2).await).is_empty());
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
}

/// It says where the message goes, as nothing was picked when it was given.
#[tokio::test]
async fn an_answer_to_a_stop_leaves_a_newer_pick_alone() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let gemini = rig.another(AgentType::Gemini).await;
    let (live, id) = talking(&rig).await;
    let lock = crate::moves::decision_lock(id);
    let deciding = lock.lock().await;
    let to = NextSource {
        start: in_any_mode(),
        ..NextSource::new(codex, None)
    };
    let (manager, draft) = (
        rig.manager.clone_ref(),
        Draft::new(text(MESSAGE), PromptSource::user()),
    );
    // Nothing was picked when it was given.
    let to = Some((to, None));
    let answered = tokio::spawn(async move { take_to(&manager, id, draft, to, None).await });
    calm().await;
    pick(&rig, id, &gemini).await.unwrap();
    drop(deciding);

    let (code, _) = said_no(answered.await.unwrap());
    assert_eq!(code, json!("source_not_switched"));
    assert_eq!(picked(&rig, id).await, Some(gemini));
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert!(rig.moved(id).await.is_empty());
    assert!(!is_closed(&*rig.factory.driver(0).await));
}

#[tokio::test]
async fn a_client_that_goes_away_in_the_middle_leaves_nothing_half_done() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    next_asks_first(&rig);
    let sending = sending(&rig, &live);
    let there = asks_at(&rig, id, &live, &codex).await;
    sending.abort();
    assert!(sending.await.is_err());

    is_trusted(&*rig.factory.driver(1).await).await;
    let got = prompted(&*rig.factory.driver(2).await).await;
    is_behind_handoff(&got, MESSAGE);
    eventually("it has arrived", || !there.host.arrives()).await;
    rig.agrees(&there, id, &codex, THEIRS).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
}

#[tokio::test]
async fn of_two_messages_at_once_one_takes_the_conversation_there() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    let on = live.connection_id.as_str();
    let (one, other) = tokio::join!(send(&rig, on, MESSAGE), send(&rig, on, MESSAGE));
    let (sent, late) = match one {
        Ok(_) => (one, other),
        Err(_) => (other, one),
    };
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    let waits = matches!(
        late,
        Err(AcpError::TurnInProgress | AcpError::ConnectionReplaced { .. })
    );
    assert!(waits, "{late:?}");
    rig.agrees(&now_at(&rig, id).await, id, &codex, THEIRS).await;
    prompted(&*rig.factory.driver(2).await).await;
    assert_eq!(rig.factory.created(), 3);
}

/// Its history is cut by then, so it can't be refused any more.
#[tokio::test]
async fn an_edited_message_that_is_on_its_way_goes_out_before_the_switch() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = rig.open(SESSION).await;
    is_watched(&live).await;
    let first = rig.factory.driver(0).await;
    rig.prompt(&live, "fix the build").await;
    let turn = prompted(&first).await.turn;
    first
        .play(vec![said("u1", Some(&turn.turn_id), "fix the build")])
        .await;
    succeed(&first, turn).await;
    live.settled(1).await;

    // The agent takes its time to cut its session.
    let cuts = vec![FakeStep::OpenRequest(approval("cut", None))];
    first.script(FakeCall::Rewind, cuts);
    let (manager, folder) = (rig.manager.clone_ref(), rig.folder);
    let conn = rig.db.conn.clone();
    let connection_id = live.connection_id.clone();
    let editing = tokio::spawn(async move {
        let target = RewindTarget {
            item_id: "u1".to_owned(),
            text: "fix the build".to_owned(),
            restore_files: false,
        };
        let (db, on) = (AppDatabase { conn }, connection_id.as_str());
        let (folder, id) = (Some(folder), Some(id));
        manager
            .send_prompt_linked_rewinding(&db, on, text("fix the lint"), folder, id, None, target)
            .await
    });
    eventually("it is at it", || {
        hosted::of(&live.connection_id).is_some_and(|hosted| hosted.waits_on_answer())
    })
    .await;
    pick_with(&rig, id, &codex, true, in_any_mode()).await.unwrap();
    let sending = sending(&rig, &live);
    eventually("the switch has begun", || rig.moves.is_changing(id)).await;
    let is_cut = FakeStep::Withdraw(RequestId::new("cut"), CancelCause::AgentWithdrew);
    first.play(vec![is_cut]).await;

    let edited = editing.await.unwrap();
    assert_eq!(edited.unwrap(), PromptSendOutcome::admitted(Some(id)));
    eventually("it goes out", || prompts(&first).len() == 2).await;
    assert_eq!(prompts(&first)[1].input, text("fix the lint"));
    // The other message waits for the end of that turn.
    let waits = sending.await.unwrap();
    assert!(matches!(waits, Err(AcpError::TurnInProgress)), "{waits:?}");
    assert!(!is_closed(&first));
    assert_eq!(source_of(&rig.row(id).await), Ok(rig.here()));
    assert_eq!(picked(&rig, id).await, Some(codex));
}

// ── Nobody knows whether it arrived ─────────────────────────────────────

#[tokio::test]
async fn where_a_message_that_may_have_arrived_leaves_the_conversation_is_the_users_to_say() {
    for goes_on in [true, false] {
        let rig = Rig::new().await;
        let codex = rig.another(AgentType::Codex).await;
        let (live, id) = talking(&rig).await;
        pick(&rig, id, &codex).await.unwrap();
        prepare_arrival(&rig, |driver| driver.push_outcome(DispatchOutcome::Unknown));
        let sent = send(&rig, &live.connection_id, MESSAGE).await;
        assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
        let there = now_at(&rig, id).await;
        assert_eq!(there.host.launch().instance, codex);
        let shown = conversation_source_get_core(&rig.manager, &rig.db, id).await;
        assert_eq!(shown.unwrap().unsettled, Some(codex.clone()));

        // Nothing goes on before that, and nothing else is picked.
        let asks = json!("unsettled");
        let (code, params) = said_no(send(&rig, &there.connection_id, "well?").await);
        assert_eq!((code, &params["why"]), (json!("source_not_switched"), &asks));
        for to in [&codex, &rig.here(), &rig.there()] {
            let (code, params) = refused(pick(&rig, id, to).await);
            assert_eq!((code, &params["why"]), (json!("source_not_switched"), &asks));
        }

        let settled = agent_switch_settle_core(&rig.manager, &rig.db, id, goes_on).await;
        let AgentSwitchSettled {
            source: settled,
            message,
        } = settled.unwrap();
        // It is the user's again, for the one who took it back.
        let own_words = message.map(|message| message.text);
        assert_eq!(own_words.as_deref(), (!goes_on).then_some(MESSAGE));
        let (on, session) = if goes_on {
            (codex, THEIRS)
        } else {
            (rig.here(), SESSION)
        };
        assert_eq!(settled.unsettled, None);
        assert_eq!(settled.instance, on);
        assert_eq!(settled.next, None);
        let now = now_at(&rig, id).await;
        rig.agrees(&now, id, &on, session).await;
        // The first answer is the one that counts.
        for goes_on in [true, false] {
            let again = agent_switch_settle_core(&rig.manager, &rig.db, id, goes_on).await;
            let again = again.unwrap();
            assert_eq!((again.source.instance, again.message), (on.clone(), None));
        }
        if goes_on {
            assert_eq!(now.connection_id, there.connection_id);
        } else {
            let first = rig.factory.driver(3).await;
            assert!(prompts(&first).is_empty(), "nothing is sent twice unasked");
        }
    }
}

/// What an extension made of the message was for the agent it went to.
#[tokio::test]
async fn a_message_an_extension_changed_comes_back_as_it_was_written() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (_live, id) = talking(&rig).await;
    prepare_arrival(&rig, |driver| driver.push_outcome(DispatchOutcome::Unknown));
    let changed = "and the tests of PROJ-1";
    let mut admission = PromptAdmission::unchanged(&text(MESSAGE));
    admission.visible = text(changed);
    let draft = Draft {
        message_id: Some("message-1".to_owned()),
        admission: Some(admission),
        ..Draft::new(text(MESSAGE), PromptSource::user())
    };
    let (told, written) = draft.told();
    let request = SwitchRequest {
        first_message: Some(told),
        first_message_id: draft.message_id.clone(),
        first_written: written,
        start: in_any_mode(),
        ..SwitchRequest::new(id, codex, PickReason::ByHand)
    };
    let handed = Handed {
        pick: None,
        draft: Some(draft),
        sent: None,
        works: None,
        stop: None,
        word: None,
    };
    rig.moves.hand(id, handed);
    let switched = switch::switch(&rig.manager, request).await;
    assert!(
        matches!(switched, Err(SwitchError::Failed { sent: true, .. })),
        "{switched:?}"
    );
    rig.moves.take_handed(id);
    let pending = conversation_source_service::pending_move(&rig.db.conn, id).await;
    let row = pending.unwrap().expect("nobody knows whether it arrived");
    assert_eq!(row.first_message.as_deref(), Some(changed));

    let settled = agent_switch_settle_core(&rig.manager, &rig.db, id, false).await;
    let message = settled.unwrap().message.expect("it is the user's again");
    assert_eq!((message.id.as_str(), message.text.as_str()), ("message-1", MESSAGE));
}

/// Codeg was started again before the user said so: the conversation is open where
/// its row says, or nowhere.
#[tokio::test]
async fn a_message_settled_after_a_restart_leaves_the_conversation_open_where_it_goes_on() {
    for (is_open, goes_on) in [(true, true), (true, false), (false, true), (false, false)] {
        let rig = Rig::new().await;
        let codex = rig.another(AgentType::Codex).await;
        let (live, id) = talking(&rig).await;
        pick(&rig, id, &codex).await.unwrap();
        prepare_arrival(&rig, |driver| driver.push_outcome(DispatchOutcome::Unknown));
        send(&rig, &live.connection_id, MESSAGE).await.unwrap();
        let there = now_at(&rig, id).await;
        rig.manager.disconnect(&there.connection_id).await.unwrap();
        there.host.ended().await;
        let again = match is_open {
            true => Some(rig.connect(&rig.here(), Some(SESSION), Some(id)).await),
            false => None,
        };

        let settled = agent_switch_settle_core(&rig.manager, &rig.db, id, goes_on).await;
        let (on, session) = if goes_on {
            (codex, THEIRS)
        } else {
            (rig.here(), SESSION)
        };
        assert_eq!(settled.unwrap().source.instance, on);
        let now = now_at(&rig, id).await;
        rig.agrees(&now, id, &on, session).await;
        if let Some(again) = again {
            // Its clients are told where it went.
            let replaced = rig.manager.replaced(&again.connection_id);
            assert_eq!(replaced, goes_on.then_some(id));
            assert_eq!(again.connection_id == now.connection_id, !goes_on);
        }
    }
}

/// A command settles nothing, and may have run all the same: whoever sent it isn't
/// asked to send it again, also when there is nobody left to tell why.
#[tokio::test]
async fn a_command_that_may_have_run_is_not_given_back() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    pick(&rig, id, &codex).await.unwrap();
    let (accounts, here) = (Arc::clone(&rig.accounts), rig.here());
    prepare_arrival(&rig, move |driver| {
        driver.push_outcome(DispatchOutcome::Unknown);
        lock(&accounts.lost).insert(here);
    });
    let sent = send(&rig, &live.connection_id, COMMAND).await;
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    assert!(rig.moves.hosting(id).await.is_none());
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert_eq!(source_of(&rig.row(id).await), Ok(rig.here()));
}

// ── A command first ─────────────────────────────────────────────────────

/// A conversation that waits at `there` for its next message: all that went there
/// is a command, which is over.
async fn waiting_at(rig: &Rig, there: &AgentInstanceId) -> (Live, i32) {
    let (live, id) = talking(rig).await;
    pick(rig, id, there).await.unwrap();
    send(rig, &live.connection_id, COMMAND).await.unwrap();
    let now = now_at(rig, id).await;
    let next = rig.factory.driver(2).await;
    let got = prompted(&next).await;
    assert_eq!(got.input, text(COMMAND));
    succeed(&next, got.turn).await;
    now.settled(1).await;
    assert_eq!(source_of(&rig.row(id).await), Ok(rig.here()));
    assert_eq!(rig.moved(id).await, [MoveStatus::Pending]);
    (now, id)
}

/// Whatever was picked since, that is for the user's next message.
#[tokio::test]
async fn a_message_nobody_wrote_goes_on_where_the_conversation_waits() {
    for goes_back in [true, false] {
        let rig = Rig::new().await;
        let codex = rig.another(AgentType::Codex).await;
        let newer = match goes_back {
            true => rig.here(),
            false => rig.another(AgentType::Gemini).await,
        };
        let (there, id) = waiting_at(&rig, &codex).await;
        let shown = pick(&rig, id, &newer).await.unwrap();
        assert_eq!(shown.instance, codex);
        assert_eq!(shown.next.map(|next| next.instance), Some(newer.clone()));

        let source = PromptSource::internal();
        let sent = rig
            .manager
            .send_prompt(&there.connection_id, text("the build is through"), source)
            .await;
        assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
        let next = rig.factory.driver(2).await;
        is_behind_handoff(&prompts(&next)[1], "the build is through");
        rig.agrees(&there, id, &codex, THEIRS).await;
        assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
        assert_eq!(picked(&rig, id).await, Some(newer));
    }
}

#[tokio::test]
async fn a_conversation_that_waits_at_another_agent_goes_back_with_a_message() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (there, id) = waiting_at(&rig, &codex).await;
    pick(&rig, id, &rig.here()).await.unwrap();
    // Nothing changes before.
    assert_eq!(now_at(&rig, id).await.connection_id, there.connection_id);

    let sent = send(&rig, &there.connection_id, MESSAGE).await;
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)));
    rig.agrees(&now_at(&rig, id).await, id, &rig.here(), SESSION).await;
    assert_eq!(prompted(&*rig.factory.driver(3).await).await.input, text(MESSAGE));
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert_eq!(picked(&rig, id).await, None);
}

/// The way back is asked about like the way there, while nothing has ended yet.
#[tokio::test]
async fn going_back_ends_nothing_unasked() {
    for runs in ["a subagent", "a question"] {
        let rig = Rig::new().await;
        let codex = rig.another(AgentType::Codex).await;
        let (there, id) = waiting_at(&rig, &codex).await;
        left_in_full_access(&rig, id).await;
        let here = rig.here();
        let asks = SwitchStart {
            mode: Some("default".to_owned()),
            ..SwitchStart::default()
        };
        // Before any of it began.
        pick_with(&rig, id, &here, false, asks.clone()).await.unwrap();
        let theirs = rig.factory.driver(2).await;
        let name = match runs {
            "a subagent" => delegates(&rig, &there).await,
            _ => asks_beside(&there, Arc::clone(&theirs)).await,
        };
        let busy = (json!("source_busy"), json!({ "tasks": [name] }));
        let sent = send(&rig, &there.connection_id, MESSAGE).await;
        assert_eq!(said_no(sent), busy, "{runs}");
        let again = pick_with(&rig, id, &codex, false, in_any_mode()).await;
        assert_eq!(again.unwrap().instance, codex, "{runs}: it is there still");
        let again = pick_with(&rig, id, &here, false, asks.clone()).await;
        assert_eq!(refused(again), busy, "{runs}");
        assert!(!is_closed(&theirs), "{runs}");
        let hosted = hosted::of(&there.connection_id);
        let is_asked = hosted.is_some_and(|hosted| hosted.waits_on_answer());
        assert_eq!(is_asked, runs == "a question");
        assert_eq!(rig.moved(id).await, [MoveStatus::Pending], "{runs}");

        // Agreed to, it goes on in what was picked for that.
        pick_with(&rig, id, &here, true, asks).await.unwrap();
        let next = rig.factory.created();
        rig.factory
            .prepare_next(|driver| driver.set_options(vec![model_config(), in_mode("default")]));
        let sent = send(&rig, &there.connection_id, MESSAGE).await;
        assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(id)), "{runs}");
        rig.agrees(&now_at(&rig, id).await, id, &here, SESSION).await;
        let back = rig.factory.driver(next).await;
        assert_eq!(prompted(&back).await.input, text(MESSAGE));
        let (_, options) = resumed(&back).expect("resumed");
        assert!(options.contains(&("mode".to_owned(), value("default"))), "{options:?}");
        assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack], "{runs}");
        assert_eq!(picked(&rig, id).await, None, "{runs}");
    }
}

/// It was left in a mode that asks less than the agent it waits at.
#[tokio::test]
async fn a_conversation_goes_back_to_full_access_only_when_that_is_agreed_to() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (there, id) = waiting_at(&rig, &codex).await;
    left_in_full_access(&rig, id).await;
    pick_with(&rig, id, &rig.here(), false, SwitchStart::default())
        .await
        .unwrap();
    let (code, params) = said_no(send(&rig, &there.connection_id, MESSAGE).await);
    assert_eq!(code, json!("source_not_switched"));
    assert_eq!((&params["why"], &params["mode"]), (&json!("mode"), &json!(FULL)));
    assert!(!is_closed(&*rig.factory.driver(2).await));
    assert_eq!(rig.moved(id).await, [MoveStatus::Pending]);

    pick(&rig, id, &rig.here()).await.unwrap();
    send(&rig, &there.connection_id, MESSAGE).await.unwrap();
    rig.agrees(&now_at(&rig, id).await, id, &rig.here(), SESSION).await;
}

// ── A pick that waits ───────────────────────────────────────────────────

#[tokio::test]
async fn a_pick_of_another_agent_waits_for_the_users_message() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    // Also while a turn runs.
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&first).await.turn;
    let shown = pick(&rig, id, &codex).await.unwrap();
    assert_eq!(shown.instance, rig.here());
    let next = shown.next.expect("it is picked");
    assert_eq!((next.instance, next.start), (codex.clone(), in_any_mode()));
    succeed(&first, turn).await;
    live.settled(1).await;

    // Neither who opens it nor a message nobody wrote takes it there.
    assert_eq!(before_open(&rig.manager, id, "main").await, Ok(None));
    let source = PromptSource::internal();
    let sent = rig
        .manager
        .send_prompt(&live.connection_id, text("the build is through"), source)
        .await;
    sent.unwrap();
    eventually("it goes out", || prompts(&first).len() == 2).await;
    let turn = prompts(&first)[1].turn.clone();
    succeed(&first, turn).await;
    live.settled(2).await;
    assert_eq!(picked(&rig, id).await, Some(codex));

    // The agent it is with takes it back.
    let shown = pick(&rig, id, &rig.here()).await.unwrap();
    assert_eq!((shown.instance, shown.next), (rig.here(), None));
    send(&rig, &live.connection_id, "go on").await.unwrap();
    eventually("it goes out", || prompts(&first).len() == 3).await;
    assert_eq!(rig.factory.created(), 1);
    assert!(rig.moved(id).await.is_empty());
}

/// Its source can't be used any more. Opening it is no word on where it goes.
#[tokio::test]
async fn opening_a_conversation_never_takes_it_to_another_agent() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let there = rig.there();
    let id = rig.saved(&there, SESSION).await;
    pick(&rig, id, &codex).await.unwrap();
    assert_eq!(before_open(&rig.manager, id, "main").await, Ok(None));
    sources::turn_off(&rig.db, &there).await;
    let refused = before_open(&rig.manager, id, "main").await;
    let Err(AcpError::NoSource(refused)) = refused.map_err(AcpError::from) else {
        panic!("it opens");
    };
    assert_eq!(json!(refused.code), json!("source_gone"));
    assert_eq!(source_of(&rig.row(id).await), Ok(there));
    assert_eq!(picked(&rig, id).await, Some(codex));
    assert_eq!(rig.factory.created(), 0);
}

/// Neither its own background work, nor a subagent Codeg runs for it, nor a
/// phone that has the session, nor a question that outlives its turn.
#[tokio::test]
async fn nothing_ends_with_the_agent_unasked() {
    for runs in ["background work", "a subagent", "remote control", "a question"] {
        let rig = Rig::new().await;
        let codex = rig.another(AgentType::Codex).await;
        let (live, id) = rig.open(SESSION).await;
        // Before any of it began.
        pick(&rig, id, &codex).await.unwrap();
        let first = rig.factory.driver(0).await;
        let name = match runs {
            "background work" => works_beside(&rig, &live).await,
            "a subagent" => delegates(&rig, &live).await,
            "remote control" => is_handed_over(&rig, &live).await,
            _ => asks_beside(&live, first.clone()).await,
        };
        let busy = (json!("source_busy"), json!({ "tasks": [name] }));
        let sent = send(&rig, &live.connection_id, MESSAGE).await;
        assert_eq!(said_no(sent), busy, "{runs}");
        pick(&rig, id, &rig.here()).await.unwrap();
        assert_eq!(refused(pick(&rig, id, &codex).await), busy, "{runs}");
        assert_eq!(picked(&rig, id).await, None, "{runs}");

        // Agreed to: that is for the message too.
        pick_with(&rig, id, &codex, true, in_any_mode())
            .await
            .unwrap();
        let next = rig.moves.next(id).await.expect("it is picked");
        assert_eq!(json!({ "tasks": next.stops_work }), busy.1, "{runs}");
        assert!(!is_closed(&first), "{runs}");
        assert!(prompts(&first).is_empty(), "{runs}");
        assert!(rig.moved(id).await.is_empty(), "{runs}");
    }
}

/// Whoever agreed that the dev server ends said nothing of what began since.
#[tokio::test]
async fn work_that_began_after_the_pick_is_asked_about_again() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = talking(&rig).await;
    let server = works_beside(&rig, &live).await;
    pick_with(&rig, id, &codex, true, in_any_mode()).await.unwrap();
    let subagent = delegates(&rig, &live).await;

    let sent = send(&rig, &live.connection_id, MESSAGE).await;
    let busy = (json!("source_busy"), json!({ "tasks": [server, subagent] }));
    assert_eq!(said_no(sent), busy);
    assert!(!is_closed(&*rig.factory.driver(0).await));
    assert!(rig.moved(id).await.is_empty());

    // Both are named by now.
    pick_with(&rig, id, &codex, true, in_any_mode()).await.unwrap();
    send(&rig, &live.connection_id, MESSAGE).await.unwrap();
    rig.agrees(&now_at(&rig, id).await, id, &codex, THEIRS).await;
}

/// A subagent works for the conversation. Returns its name.
async fn delegates(rig: &Rig, live: &Live) -> String {
    let title = "Read the docs";
    let id = rig.saved(&rig.here(), OTHER_SESSION).await;
    let mut row = rig.row(id).await.into_active_model();
    row.title = Set(Some(title.to_owned()));
    row.update(&rig.db.conn).await.unwrap();
    let child = rig.connect(&rig.here(), Some(OTHER_SESSION), Some(id)).await;
    let parent = rig.manager.live_connection(&live.connection_id).await.unwrap();
    let mut state = parent.state.write().await;
    state.delegated_children.insert(child.connection_id);
    title.to_owned()
}

/// The user has the session on a phone. Returns what that is called.
async fn is_handed_over(rig: &Rig, live: &Live) -> String {
    let remote_control = RemoteControl {
        session_url: None,
        at_startup: false,
    };
    let patch = Box::new(SessionPatch {
        remote_control: Some(Some(remote_control)),
        ..SessionPatch::default()
    });
    let first = rig.factory.driver(0).await;
    first
        .play(vec![FakeStep::Emit(AgentEvent::SessionPatch { patch })])
        .await;
    eventually("it is seen", || {
        hosted::of(&live.connection_id).is_some_and(|hosted| hosted.remote_controlled())
    })
    .await;
    "Remote Control".to_owned()
}

/// The agent `driver` runs waits for an answer that has nothing to do with a turn.
/// Returns what it asks.
async fn asks_beside(live: &Live, driver: Arc<FakeDriver>) -> String {
    let request = Request {
        outlives_turn: true,
        ..approval("plan-1", None)
    };
    let RequestPayload::Approval { title, .. } = &request.payload else {
        panic!("{request:?}");
    };
    let title = title.clone();
    // It plays on once somebody has answered.
    tokio::spawn(async move { driver.play(vec![FakeStep::OpenRequest(request)]).await });
    eventually("it is seen", || {
        hosted::of(&live.connection_id).is_some_and(|hosted| hosted.waits_on_answer())
    })
    .await;
    title
}

#[tokio::test]
async fn an_agent_that_cannot_take_it_is_refused_before_anything_ends() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = rig.open(SESSION).await;
    pick(&rig, id, &codex).await.unwrap();

    // Its CLI isn't there any more, or its source is turned off.
    lock(&rig.accounts.blocked).insert(codex.clone());
    let (code, params) = said_no(send(&rig, &live.connection_id, MESSAGE).await);
    assert_eq!((code, &params["to"]), (json!("source_not_switched"), &json!(codex)));
    sources::turn_off(&rig.db, &codex).await;
    let gone = json!({ "instance": codex, "because": "turned_off" });
    let sent = send(&rig, &live.connection_id, MESSAGE).await;
    assert_eq!(said_no(sent), (json!("source_gone"), gone));
    pick(&rig, id, &rig.here()).await.unwrap();
    let (code, _) = refused(pick(&rig, id, &codex).await);
    assert_eq!(code, json!("source_not_switched"));

    assert_eq!(rig.factory.created(), 1);
    assert!(!is_closed(&*rig.factory.driver(0).await));
    rig.agrees(&live, id, &rig.here(), SESSION).await;
}

/// It goes with its parent.
#[tokio::test]
async fn the_conversation_of_a_subagent_keeps_its_agent() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let (live, id) = rig.open(SESSION).await;
    pick(&rig, id, &codex).await.unwrap();
    let mut row = rig.row(id).await.into_active_model();
    row.kind = Set(ConversationKind::Delegate);
    row.update(&rig.db.conn).await.unwrap();

    let options = agent_switch_options_core(&rig.manager, id).await.unwrap();
    let refused_for = AgentSwitchOptions {
        refused: Some(CannotSwitch::SubAgent),
        agents: Vec::new(),
    };
    assert_eq!(options, refused_for);
    // One that was picked before isn't used either.
    let (code, _) = said_no(send(&rig, &live.connection_id, MESSAGE).await);
    assert_eq!(code, json!("source_not_switched"));
    let (code, _) = refused(pick(&rig, id, &codex).await);
    assert_eq!(code, json!("invalid_input"));
    assert_eq!(rig.factory.created(), 1);
}

// ── What is shown ───────────────────────────────────────────────────────

#[tokio::test]
async fn the_rail_has_every_other_agent_that_is_on() {
    let rig = Rig::new().await;
    let codex = rig.another(AgentType::Codex).await;
    let gemini = rig.another(AgentType::Gemini).await;
    let conn = &rig.db.conn;
    agent_setting_service::update_preferences(conn, gemini.kind(), false, None)
        .await
        .unwrap();
    let (_live, id) = talking(&rig).await;
    let options = agent_switch_options_core(&rig.manager, id).await.unwrap();
    assert_eq!(options.refused, None);
    let [option] = options.agents.as_slice() else {
        panic!("{:?}", options.agents);
    };
    assert_eq!((option.agent, &option.instance), (AgentType::Codex, &Some(codex.clone())));
    // It is asked about when no mode is known to do no more than this one's.
    assert_eq!(option.asks_mode, option.start.mode.is_none());
    assert_eq!(rig.factory.created(), 1, "nothing is started for it");

    // Of the agent it is with there is nothing in it: that has its own menu.
    let shown = pick(&rig, id, &codex).await.unwrap();
    assert_eq!(shown.instance, rig.here());
    let again = agent_switch_options_core(&rig.manager, id).await.unwrap();
    assert_eq!(again, options);
}

/// What is full access as far as the agent's own settings go may still ask: they
/// can say something else beside it. What the user picked in Codeg counts, also
/// once the conversation was closed.
#[tokio::test]
async fn full_access_that_nobody_picked_in_codeg_counts_as_asking() {
    use PermissionLevel::{Ask, Full};
    let codex = catalog::record(AgentType::Codex).expect("it is one of ours");
    for (is_picked, level) in [(false, Ask), (true, Full)] {
        let rig = Rig::new().await;
        rig.another(AgentType::Codex).await;
        let (live, id) = talking(&rig).await;
        let patch = Box::new(SessionPatch {
            options: Some(vec![model_config(), in_mode(FULL)]),
            ..SessionPatch::default()
        });
        let first = rig.factory.driver(0).await;
        first
            .play(vec![FakeStep::Emit(AgentEvent::SessionPatch { patch })])
            .await;
        eventually("its mode is seen", || {
            let hosted = hosted::of(&live.connection_id);
            hosted.is_some_and(|hosted| hosted.selection().mode_id.is_some())
        })
        .await;
        if is_picked {
            rig.manager
                .set_mode(&live.connection_id, FULL.to_owned())
                .await
                .unwrap();
        }

        let closed = rig.saved(&rig.here(), OTHER_SESSION).await;
        let saved = crate::models::ConversationSelection {
            mode_id: Some(FULL.to_owned()),
            picked_mode: is_picked.then(|| FULL.to_owned()),
            ..Default::default()
        };
        conversation_service::set_selector_state(&rig.db.conn, closed, &saved)
            .await
            .unwrap();
        for id in [id, closed] {
            let options = agent_switch_options_core(&rig.manager, id).await.unwrap();
            let mode = options.agents[0].start.mode.as_deref();
            assert_eq!(mode, codex.mode_within(level), "picked: {is_picked}");
        }
    }
}

/// A mode that asks for something counts as what it is, also in a closed
/// conversation where only the agent's own settings came to it.
#[tokio::test]
async fn a_mode_that_nobody_picked_counts_once_the_conversation_is_closed() {
    let rig = Rig::new().await;
    rig.another(AgentType::Codex).await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let saved = crate::models::ConversationSelection {
        unchosen: BTreeMap::from([("mode".to_owned(), "auto".to_owned())]),
        ..Default::default()
    };
    conversation_service::set_selector_state(&rig.db.conn, id, &saved)
        .await
        .unwrap();
    let options = agent_switch_options_core(&rig.manager, id).await.unwrap();
    assert_eq!(options.agents[0].start.mode.as_deref(), Some("auto"));
}

#[tokio::test]
async fn the_rail_says_how_much_of_the_conversation_goes_along() {
    let rig = Rig::new().await;
    rig.another(AgentType::Codex).await;
    let (_live, id) = talking(&rig).await;
    let options = agent_switch_options_core(&rig.manager, id).await.unwrap();
    let carried: Vec<_> = options.agents.iter().map(|option| option.carried).collect();
    assert_eq!(carried, [Some(Carried::Recent)]);
}
