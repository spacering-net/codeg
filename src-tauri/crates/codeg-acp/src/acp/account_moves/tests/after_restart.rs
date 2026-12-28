//! Conversations that go on by themselves after a restart
//! (`sources::after_restart`): once, where they are, or not at all.

use std::time::Instant;

use chrono::DateTime;
use futures::FutureExt;
use serde_json::{json, Value};

use super::another_agent::MESSAGE;
use super::*;
use crate::acp::send_requests::ClientPrompt;
use crate::acp::types::PromptSendOutcome;
use crate::commands::after_restart::{set_continue_after_restart_core, ThisRun, LAST_KEY};
use crate::db::entities::conversation::ConversationStatus;
use crate::db::service::{app_metadata_service, sent_prompt_service};
use crate::models::conversation::BackgroundWork;
use crate::sources::after_restart::{begin, start_with};
use crate::sources::stops;
use crate::web::event_bridge::{WebEventBroadcaster, CONVERSATION_CHANGED_EVENT};

fn minutes_ago(minutes: i64) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::minutes(minutes)
}

/// The switch in the settings.
async fn turn(rig: &Rig, on: bool) {
    set_continue_after_restart_core(&rig.db.conn, on)
        .await
        .unwrap();
}

/// Sources whose conversations go on by themselves after a restart.
async fn turned_on() -> Rig {
    let rig = Rig::new().await;
    turn(&rig, true).await;
    rig
}

/// Codeg starts once more, with nothing open yet.
fn anew(rig: Rig, emitter: EventEmitter) -> Rig {
    let manager = ConnectionManager::new();
    let seam: Arc<dyn Accounts> = rig.accounts.clone();
    let moves =
        AccountMoves::new(manager.clone_ref(), &rig.db.conn, rig.data_dir(), emitter, seam);
    Rig {
        manager,
        moves,
        ..rig
    }
}

async fn change(rig: &Rig, id: i32, change: impl FnOnce(&mut conversation::ActiveModel)) {
    let mut row = rig.row(id).await.into_active_model();
    change(&mut row);
    row.update(&rig.db.conn).await.unwrap();
}

/// The end of Codeg cut the conversation off a moment ago: in its turn, or in
/// what ran behind it.
async fn cut_off(rig: &Rig, id: i32, lost: &[BackgroundWork]) {
    let status = match lost {
        [] => ConversationStatus::Cancelled,
        _ => ConversationStatus::PendingReview,
    };
    change(rig, id, |row| {
        row.status = Set(status);
        row.cut_off_at = Set(Some(minutes_ago(5)));
        row.background_work = Set(BackgroundWork::to_json(lost));
    })
    .await;
}

/// A message in the session, as the agent keeps it, that was written `seconds`
/// after the mark which [`cut_off`] makes.
fn written(uuid: &str, seconds: i64) -> String {
    let line = json!({
        "type": "user",
        "uuid": uuid,
        "sessionId": SESSION,
        "timestamp": minutes_ago(5) + chrono::Duration::seconds(seconds),
        "cwd": "/work/demo",
        "version": "2.1.0",
        "message": {"role": "user", "content": "go on"}
    });
    format!("{line}\n")
}

/// Codeg ran until a moment ago, and quit or crashed.
async fn has_run(rig: &Rig, since: DateTime<Utc>, quit: bool) {
    let run = ThisRun::begin(&rig.db.conn, since).await.unwrap();
    if quit {
        run.quits().await.unwrap();
    }
}

/// Codeg starts, alone with the database.
async fn starts(rig: &Rig, stops: Option<Arc<Stops>>) {
    begin(&rig.manager, &rig.db.conn, Some(Utc::now())).await;
    start_with(&rig.manager, stops).await;
}

/// The conversation's row, once `check` is true of it.
async fn row_once(
    rig: &Rig,
    id: i32,
    what: &str,
    check: impl Fn(&conversation::Model) -> bool,
) -> conversation::Model {
    for _ in 0..1000 {
        let row = rig.row(id).await;
        if check(&row) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting until {what}");
}

/// Until the run is about to go on with the conversation.
async fn is_taken(rig: &Rig, id: i32) {
    row_once(rig, id, "its mark is off", |row| row.cut_off_at.is_none()).await;
}

/// Until a run that was about to go on with a conversation has left it.
async fn is_left(rig: &Rig) {
    for _ in 0..1000 {
        let last = app_metadata_service::get_value(&rig.db.conn, LAST_KEY).await;
        let last: Value = serde_json::from_str(&last.unwrap().unwrap()).unwrap();
        if last["continued"] == json!({}) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting until the conversation is left");
}

fn sub_agent() -> BackgroundWork {
    BackgroundWork::new(BackgroundTaskKind::Agent, "look at the tests")
}

fn command() -> BackgroundWork {
    BackgroundWork::new(BackgroundTaskKind::Shell, "pnpm dev")
}

/// What has the agent go on after its turn was cut off.
fn finish_your_turn() -> Vec<PromptInputBlock> {
    text(&stops::after_restart(true, &[]))
}

// ── Going on ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_turn_that_was_cut_off_goes_on_once() {
    for quit in [true, false] {
        let rig = turned_on().await;
        if !quit {
            // The turn is marked with when it began, and has its message later.
            let file = session_file(rig.kind, &rig.dir("home"), SESSION);
            write(&file, &written("u1", 20));
        }
        let (live, id) = rig.open(SESSION).await;
        cut_off(&rig, id, &[]).await;
        let at = rig.row(id).await.cut_off_at.unwrap();
        has_run(&rig, minutes_ago(60), quit).await;
        starts(&rig, None).await;

        let driver = rig.factory.driver(0).await;
        let sent = prompted(&driver).await;
        assert_eq!(sent.input, finish_your_turn());
        let row = rig.row(id).await;
        assert_eq!((row.status, row.cut_off_at), (ConversationStatus::InProgress, None));
        let message = format!("after-restart-{id}-{}", at.timestamp_millis());
        let on_record = sent_prompt_service::get(&rig.db.conn, &message).await;
        assert_eq!(on_record.unwrap().map(|sent| sent.conversation_id), Some(id));
        succeed(&driver, sent.turn).await;
        live.settled(1).await;
        calm().await;
        assert_eq!(prompts(&driver).len(), 1);
        assert_eq!(rig.factory.created(), 1);
    }
}

#[tokio::test]
async fn work_that_was_lost_behind_a_turn_is_named() {
    let rig = turned_on().await;
    let (_live, id) = rig.open(SESSION).await;
    let lost = [sub_agent(), command()];
    cut_off(&rig, id, &lost).await;
    has_run(&rig, minutes_ago(60), true).await;
    starts(&rig, None).await;

    let sent = prompted(&*rig.factory.driver(0).await).await;
    assert_eq!(sent.input, text(&stops::after_restart(false, &lost)));
    assert_eq!(rig.row(id).await.background_work, None);
}

/// It might be what Codeg crashes on, each time it starts.
#[tokio::test]
async fn only_after_a_quit_it_goes_on_with_one_it_went_on_with_before() {
    for quit in [true, false] {
        let rig = turned_on().await;
        let (_live, id) = rig.open(SESSION).await;
        cut_off(&rig, id, &[]).await;
        has_run(&rig, minutes_ago(60), true).await;
        starts(&rig, None).await;
        prompted(&*rig.factory.driver(0).await).await;

        let conn = &rig.db.conn;
        if quit {
            rig.manager.this_run().unwrap().quits().await.unwrap();
            let marked = conversation_service::mark_cut_off(conn, id, Utc::now()).await;
            assert!(marked.unwrap());
        }
        let repaired = conversation_service::cancel_left_running(conn, Utc::now()).await;
        assert_eq!(repaired.unwrap(), [id]);
        let rig = anew(rig, EventEmitter::Noop);
        rig.connect(&rig.here(), Some(SESSION), Some(id)).await;
        starts(&rig, None).await;

        let driver = rig.factory.driver(1).await;
        if quit {
            assert_eq!(prompted(&driver).await.input, finish_your_turn());
        } else {
            calm().await;
            assert!(rig.row(id).await.cut_off_at.is_some());
            assert!(prompts(&driver).is_empty());
        }
    }
}

/// Whatever goes on with a source does so one after the other.
#[tokio::test]
async fn it_goes_on_behind_what_stopped_with_its_source() {
    const BEFORE_IT: usize = 200;
    for turned_off in [false, true] {
        let rig = turned_on().await;
        let (_live, id) = rig.open(SESSION).await;
        cut_off(&rig, id, &[]).await;
        has_run(&rig, minutes_ago(60), true).await;
        let db = || AppDatabase {
            conn: rig.db.conn.clone(),
        };
        let (data_dir, emitter) = (rig.data_dir(), EventEmitter::Noop);
        let runtime =
            LiveStops::new(rig.manager.clone_ref(), db(), data_dir.clone(), emitter.clone());
        let stops = Stops::new(db(), data_dir, emitter, Arc::new(runtime));
        let began = Instant::now();
        for _ in 0..BEFORE_IT {
            let _ = stops.take_turn_on(&rig.here()).now_or_never();
        }
        // 5 ms each.
        let its_turn = Duration::from_secs(1);
        starts(&rig, Some(stops)).await;

        let driver = rig.factory.driver(0).await;
        if turned_off {
            turn(&rig, false).await;
            tokio::time::sleep(its_turn).await;
            calm().await;
            assert!(rig.row(id).await.cut_off_at.is_some());
            assert!(prompts(&driver).is_empty());
        } else {
            prompted(&driver).await;
            assert!(began.elapsed() >= its_turn, "{:?}", began.elapsed());
        }
    }
}

// ── Left to the user ────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
enum Against {
    Nothing,
    TurnedOff,
    LongAgo,
    AnEarlierRun,
    OnlyACommand,
    NoSession,
    Done,
    AnotherAgentPicked,
    AnotherSourcePicked,
    OnItsWayElsewhere,
    SourceOff,
    OpensNoSessionAgain,
    NotAlone,
    NoRunBefore,
}

/// A move of the conversation that nobody has heard the end of.
async fn is_on_its_way(rig: &Rig, id: i32) {
    let sent = conversation_instance_move::ActiveModel {
        conversation_id: Set(id),
        seq: Set(1),
        from_instance: Set(rig.there().to_string()),
        to_instance: Set("codex".to_owned()),
        method: Set("fresh_with_handoff".to_owned()),
        reason: Set("manual".to_owned()),
        actor: Set("interactive".to_owned()),
        status: Set(MoveStatus::Pending),
        planned_files: Set("[]".to_owned()),
        created_at: Set(Utc::now()),
        ..Default::default()
    };
    sent.insert(&rig.db.conn).await.unwrap();
}

#[tokio::test]
async fn whatever_speaks_against_it_leaves_the_offer() {
    for against in [
        Against::Nothing,
        Against::TurnedOff,
        Against::LongAgo,
        Against::AnEarlierRun,
        Against::OnlyACommand,
        Against::NoSession,
        Against::Done,
        Against::AnotherAgentPicked,
        Against::AnotherSourcePicked,
        Against::OnItsWayElsewhere,
        Against::SourceOff,
        Against::OpensNoSessionAgain,
        Against::NotAlone,
        Against::NoRunBefore,
    ] {
        let rig = turned_on().await;
        let there = rig.there();
        let (_live, id) = rig.open_for(&there, SESSION).await;
        cut_off(&rig, id, &[]).await;
        let conn = &rig.db.conn;
        let picks = |next: AgentInstanceId| async move {
            let next = NextSource::new(next, None);
            conversation_source_service::set_next(conn, id, Some(&next))
                .await
                .unwrap();
        };
        let mut began = minutes_ago(60);
        match against {
            Against::Nothing | Against::NotAlone | Against::NoRunBefore => {}
            Against::TurnedOff => turn(&rig, false).await,
            Against::LongAgo => {
                began = minutes_ago(72 * 60);
                let at = minutes_ago(25 * 60);
                change(&rig, id, |row| row.cut_off_at = Set(Some(at))).await;
            }
            Against::AnEarlierRun => began = minutes_ago(1),
            Against::OnlyACommand => cut_off(&rig, id, &[command()]).await,
            Against::NoSession => change(&rig, id, |row| row.external_id = Set(None)).await,
            Against::Done => {
                change(&rig, id, |row| row.status = Set(ConversationStatus::Completed)).await;
            }
            Against::AnotherAgentPicked => picks(rig.another(AgentType::Codex).await).await,
            Against::AnotherSourcePicked => picks(rig.here()).await,
            Against::OnItsWayElsewhere => is_on_its_way(&rig, id).await,
            Against::SourceOff => sources::turn_off(&rig.db, &there).await,
            Against::OpensNoSessionAgain => {
                let cline = sources::own(&rig.db, AgentType::Cline).await;
                change(&rig, id, |row| {
                    row.agent_type = Set(cline.kind().as_wire().into_owned());
                    row.agent_instance = Set(None);
                })
                .await;
            }
        }
        // As in a database that was restored.
        if against != Against::NoRunBefore {
            has_run(&rig, began, true).await;
        }
        let alone_since = (against != Against::NotAlone).then(Utc::now);
        begin(&rig.manager, conn, alone_since).await;
        start_with(&rig.manager, None).await;

        let driver = rig.factory.driver(0).await;
        if against == Against::Nothing {
            assert_eq!(prompted(&driver).await.input, finish_your_turn());
            continue;
        }
        calm().await;
        let row = rig.row(id).await;
        assert!(row.cut_off_at.is_some(), "{against:?}");
        assert!(prompts(&driver).is_empty(), "{against:?}");
    }
}

/// The mark is off while the conversation is looked at, and back once something
/// is found that speaks against going on.
#[tokio::test]
async fn one_that_cannot_go_on_offers_to_again() {
    for (written_in, quit) in [(true, true), (true, false), (false, true)] {
        let told = Arc::new(WebEventBroadcaster::new());
        let mut events = told.subscribe();
        let rig = anew(turned_on().await, EventEmitter::test_web_only(told));
        let id = if written_in {
            // The user went on with it in a terminal, soon after a crash even.
            let own = if quit { String::new() } else { written("u1", 20) };
            let file = session_file(rig.kind, &rig.dir("home"), SESSION);
            write(&file, &(own + &written("u2", 40)));
            rig.open(SESSION).await.1
        } else {
            folder_service::soft_delete_folder(&rig.db.conn, rig.folder)
                .await
                .unwrap();
            rig.saved(&rig.here(), SESSION).await
        };
        let lost = if quit { vec![sub_agent()] } else { vec![] };
        cut_off(&rig, id, &lost).await;
        let before = rig.row(id).await;
        has_run(&rig, minutes_ago(60), quit).await;
        starts(&rig, None).await;

        let mut offers = Vec::new();
        while offers.len() < 2 {
            let event = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
            let event = event.expect("clients are told").unwrap();
            if event.channel == CONVERSATION_CHANGED_EVENT {
                offers.push(event.payload["summary"]["cut_off_at"].is_string());
            }
        }
        assert_eq!(offers, [false, true], "{written_in} {quit}");
        is_left(&rig).await;
        let row = rig.row(id).await;
        assert_eq!(row.cut_off_at, before.cut_off_at);
        assert_eq!(row.background_work, before.background_work);
        if written_in {
            assert!(prompts(&*rig.factory.driver(0).await).is_empty());
        }
    }
}

// ── Somebody else goes on ───────────────────────────────────────────────

/// Its session open again, an agent may begin by itself with what it hears it
/// lost. That deals with lost work, not with a turn that was cut off.
#[tokio::test]
async fn what_the_agent_begins_by_itself_is_waited_for() {
    for lost in [vec![], vec![sub_agent()]] {
        let rig = turned_on().await;
        let (live, id) = rig.open(SESSION).await;
        cut_off(&rig, id, &lost).await;
        let driver = rig.factory.driver(0).await;
        driver.play(vec![FakeStep::AgentTurnStarted]).await;
        let own = live.host.shell().turn_status().open.expect("it runs").turn;
        has_run(&rig, minutes_ago(60), true).await;
        starts(&rig, None).await;
        is_taken(&rig, id).await;
        calm().await;
        assert!(prompts(&driver).is_empty());

        succeed(&driver, own).await;
        if lost.is_empty() {
            assert_eq!(prompted(&driver).await.input, finish_your_turn());
        } else {
            is_left(&rig).await;
            let row = rig.row(id).await;
            assert_eq!((row.cut_off_at, row.background_work), (None, None));
            assert!(prompts(&driver).is_empty());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Meanwhile {
    TurnedOff,
    AnotherSourcePicked,
    WentOnElsewhere,
}

/// It is looked at again right before the message goes out.
#[tokio::test]
async fn what_changes_while_the_agent_is_waited_for_counts() {
    for meanwhile in [
        Meanwhile::TurnedOff,
        Meanwhile::AnotherSourcePicked,
        Meanwhile::WentOnElsewhere,
    ] {
        let rig = turned_on().await;
        let (live, id) = rig.open(SESSION).await;
        cut_off(&rig, id, &[]).await;
        let driver = rig.factory.driver(0).await;
        driver.play(vec![FakeStep::AgentTurnStarted]).await;
        let own = live.host.shell().turn_status().open.expect("it runs").turn;
        has_run(&rig, minutes_ago(60), true).await;
        starts(&rig, None).await;
        is_taken(&rig, id).await;
        // It is waited for by now.
        calm().await;

        match meanwhile {
            Meanwhile::TurnedOff => turn(&rig, false).await,
            Meanwhile::AnotherSourcePicked => {
                let next = NextSource::new(rig.there(), None);
                conversation_source_service::set_next(&rig.db.conn, id, Some(&next))
                    .await
                    .unwrap();
            }
            Meanwhile::WentOnElsewhere => driver.goes_on_elsewhere(),
        }
        succeed(&driver, own).await;
        is_left(&rig).await;
        let offers = rig.row(id).await.cut_off_at.is_some();
        assert_eq!(offers, meanwhile != Meanwhile::WentOnElsewhere, "{meanwhile:?}");
        assert!(prompts(&driver).is_empty(), "{meanwhile:?}");
    }
}

#[tokio::test]
async fn a_session_its_agent_went_on_with_elsewhere_is_only_shown() {
    let rig = turned_on().await;
    let (_live, id) = rig.open(SESSION).await;
    cut_off(&rig, id, &[]).await;
    let driver = rig.factory.driver(0).await;
    driver.goes_on_elsewhere();
    has_run(&rig, minutes_ago(60), false).await;
    starts(&rig, None).await;

    let is_seen = |row: &conversation::Model| row.status == ConversationStatus::PendingReview;
    row_once(&rig, id, "it isn't cancelled any more", is_seen).await;
    is_left(&rig).await;
    assert_eq!(rig.row(id).await.cut_off_at, None);
    assert!(prompts(&driver).is_empty());
}

/// Whichever is first, one message goes out: a click on "Continue", or one the
/// user wrote.
#[tokio::test]
async fn a_message_at_the_same_time_is_the_only_one() {
    for continues_cut_off in [Some(true), None] {
        let rig = turned_on().await;
        let (live, id) = rig.open(SESSION).await;
        cut_off(&rig, id, &[]).await;
        has_run(&rig, minutes_ago(60), true).await;
        starts(&rig, None).await;
        is_taken(&rig, id).await;
        let theirs = ClientPrompt {
            connection_id: Some(live.connection_id.clone()),
            blocks: text(MESSAGE),
            folder_id: Some(rig.folder),
            conversation_id: Some(id),
            client_message_id: Some("theirs".to_owned()),
            rewind: None,
            prompt_handle: None,
            continues_cut_off,
        };
        let theirs = rig.manager.send_for_client(&rig.db, theirs).await;

        let driver = rig.factory.driver(0).await;
        let sent = prompted(&driver).await;
        let went_out = matches!(theirs, Ok(PromptSendOutcome::Admitted { .. }));
        let expected = match went_out {
            true => text(MESSAGE),
            false => finish_your_turn(),
        };
        assert_eq!(sent.input, expected, "{theirs:?}");
        succeed(&driver, sent.turn).await;
        live.settled(1).await;
        if went_out {
            is_left(&rig).await;
        }
        calm().await;
        assert_eq!(prompts(&driver).len(), 1);
        assert_eq!(rig.row(id).await.cut_off_at, None);
    }
}
