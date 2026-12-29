//! Swapping the session under a live connection (module docs, 3).

use chrono::Utc;
use codeg_protocol::agent::{AgentInstanceId, InitialOptionOutcome, MoveMethod, MoveReason};

use super::*;
use crate::driver::turn::{OpenTurn, TurnObserver};
use crate::driver::TurnHold;

fn limit() -> Failure {
    Failure::new(FailureClass::UsageLimit, "You've hit your usage limit")
}

pub(super) fn signed_out() -> DriverError {
    DriverError::Failed(Box::new(Failure::new(FailureClass::Auth, "signed out")))
}

/// The first driver, its prompt's turn parked on a usage limit.
pub(super) async fn limited(h: &Harness) -> (Arc<FakeDriver>, TurnRef) {
    let driver = h.factory.driver(0).await;
    opened(&h.shell).await;
    h.tx.send(prompt("work")).await.unwrap();
    eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
    let turn = prompts(&driver).remove(0).turn;
    let hold = TurnHold::UsageLimit { failure: limit() };
    driver
        .play(vec![FakeStep::Hold(turn.clone(), Some(hold))])
        .await;
    (driver, turn)
}

/// Release the session, as a move does.
pub(super) async fn release(h: &Harness) -> ReleasedSession {
    h.shell
        .release_session(SessionEnd::Continued, CancelCause::Moved)
        .await
        .expect("released")
}

fn backup() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::new(AgentType::Codex, "backup").expect("a valid slug"),
        ..launch()
    }
}

/// A session under the backup account, on the segment the connection is on.
pub(super) fn on_backup() -> SessionSwap {
    SessionSwap {
        launch: backup(),
        session: SessionTarget::Resume {
            session_id: "fake-session".to_string(),
            store: None,
        },
        segment: ORIGINAL_SEGMENT.to_string(),
        initial_options: vec![InitialOption {
            id: "model".to_string(),
            value: OptionValue::String("fast".to_string()),
        }],
        boundary: None,
    }
}

/// A new session under the backup account, opened by the move `seq`.
fn afresh_on_backup(seq: i32) -> SessionSwap {
    SessionSwap {
        session: SessionTarget::New,
        segment: format!("s{seq}"),
        boundary: Some(Boundary {
            seq,
            from_instance: launch().instance,
            to_instance: backup().instance,
            method: MoveMethod::FreshWithHandoff,
            reason: MoveReason::Switched,
            because: None,
            window: None,
            model: None,
            anchor_item: None,
            began: Utc::now(),
            at: Utc::now(),
        }),
        ..on_backup()
    }
}

fn attempt_of(turn: &TurnRef, op_id: &str) -> Dispatch {
    Dispatch {
        op_id: op_id.to_string(),
        turn: turn.clone(),
        input: vec![block("continue")],
    }
}

/// Begin `turn`'s next attempt and send it.
async fn carry_on(h: &Harness, turn: &TurnRef) -> TurnRef {
    let next = h
        .shell
        .turns
        .begin_attempt(turn, Some("op-next"))
        .expect("the turn waits to be carried on");
    let outcome = h.shell.dispatch_attempt(attempt_of(&next, "op-next")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    h.shell.turns.record_dispatch("op-next", &next, outcome);
    next
}

pub(super) fn open_turn(h: &Harness) -> Option<OpenTurn> {
    h.shell.turn_status().open
}

/// A script that keeps its call from returning until "hold" is answered.
pub(super) fn held_call() -> Vec<FakeStep> {
    vec![FakeStep::OpenRequest(approval("hold", None))]
}

pub(super) async fn let_go_of_held_call(h: &Harness) {
    let hold = request_open(&h.shell, "hold").await;
    let answered = h.shell.respond(&hold, allow(), AnswerOrigin::User).await;
    answered.expect("a hosted connection answers");
}

pub(super) fn unfinished(id: &str, turn: &TurnRef, body: serde_json::Value) -> FakeStep {
    let mut item = serde_json::json!({
        "id": id,
        "turn_id": turn.turn_id,
        "status": "in_progress",
    });
    let fields = body.as_object().expect("an object").clone();
    item.as_object_mut().expect("an object").extend(fields);
    let item = serde_json::from_value(item).expect("an item");
    FakeStep::Emit(AgentEvent::ItemUpsert { item })
}

pub(super) fn status_of(h: &Harness, id: &str) -> ItemStatus {
    let item = h.shell.transcript_item(&ItemId::new(id));
    item.expect("the item").status
}

pub(super) async fn disconnect(h: &Harness) {
    h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
}

#[tokio::test]
async fn one_turn_goes_on_across_two_sessions_and_completes_once() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let first = h.factory.driver(0).await;
        first.script(FakeCall::Prompt, held_call());
        let (first, turn) = limited(&h).await;
        request_open(&h.shell, "hold").await;
        let reply = serde_json::json!({ "type": "assistant_text", "text": "half" });
        let child = serde_json::json!({ "type": "delegation", "task_id": "t1" });
        first
            .play(vec![
                unfinished("reply", &turn, reply),
                unfinished("child", &turn, child),
            ])
            .await;

        let released = release(&h).await;
        assert_eq!(released.withdrawn_requests, 1);
        assert_eq!(first.commands().last(), Some(&FakeCommand::Close));
        assert_eq!(status_of(&h, "reply"), ItemStatus::Cancelled);
        assert_eq!(status_of(&h, "child"), ItemStatus::InProgress, "it runs on");
        assert_eq!(h.shell.current(), Fence(1), "the next fence comes with a session");
        let open = open_turn(&h).expect("the turn waits");
        assert_eq!(open.deferred.and_then(|end| end.failure), Some(limit()));
        // The way back.
        let previous = released.previous.expect("a session was open");
        assert_eq!(previous.launch, launch());
        assert_eq!(previous.segment, ORIGINAL_SEGMENT);
        let session_id = "fake-session".to_string();
        assert_eq!(
            previous.session,
            SessionTarget::Resume {
                session_id,
                store: None
            }
        );

        // Queued: nothing takes it yet.
        h.tx.send(prompt("next")).await.unwrap();
        let opened = h.shell.open_session(on_backup()).await.expect("opened");
        assert_eq!(opened.fence, Fence(2));
        assert_eq!(h.shell.current(), Fence(2));
        assert_eq!(opened.session_id, "fake-session");
        assert_eq!(opened.initial_options.len(), 1);
        assert_eq!(opened.initial_options[0].id, "model");
        let outcome = opened.initial_options[0].outcome;
        assert_eq!(outcome, InitialOptionOutcome::Confirmed);
        assert_eq!(h.factory.launches(), vec![launch(), backup()]);

        let second = h.factory.driver(1).await;
        let next = carry_on(&h, &turn).await;
        assert_eq!(next.turn_id, turn.turn_id);
        assert_eq!(prompts(&second), vec![attempt_of(&next, "op-next")]);
        // The old driver has no say in it.
        first.play(vec![ended(&next, StopReason::Refusal)]).await;
        second.play(vec![ended(&next, StopReason::EndTurn)]).await;
        eventually("the queued prompt goes out", || prompts(&second).len() == 2).await;
        assert_eq!(prompts(&second)[1].input, vec![block("next")]);
        disconnect(&h).await;
        turn
    };
    let (result, turn) = tokio::join!(host, test);
    result.expect("a clean end");
    let events = wire.events();
    let completed = turns_completed(&events);
    let of_turn: Vec<_> = completed.iter().filter(|(id, _)| *id == turn.turn_id).collect();
    assert_eq!(of_turn, vec![&(turn.turn_id.clone(), StopReason::EndTurn)]);
    let withdrawn = events.iter().find_map(|event| match event {
        AgentEvent::RequestWithdrawn { cause, .. } => Some(*cause),
        _ => None,
    });
    assert_eq!(withdrawn, Some(CancelCause::Moved));
}

#[tokio::test]
async fn a_release_returns_once_the_driver_has_closed() {
    let (h, _wire) = harness(every_capability());
    let on_close = CloseHook::default();
    let host = h.shell.host(hooked_launch(&h, &on_close));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // Its process goes while it closes: no error, it was let go.
        let going = Arc::clone(&driver);
        *lock(&on_close) = Some(Box::new(move || going.exit(crash())));
        release(&h).await;
        assert!(lock(&on_close).is_none(), "it was closed by then");
        assert_eq!(driver.commands().last(), Some(&FakeCommand::Close));
        h.shell.open_session(on_backup()).await.expect("opened");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_cancel_while_released_settles_the_turn_and_the_queue_goes_on() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (_, turn) = limited(&h).await;
        release(&h).await;
        h.tx.send(ConnectionCommand::Cancel).await.unwrap();
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        h.tx.send(prompt("next")).await.unwrap();

        h.shell.open_session(on_backup()).await.expect("opened");
        assert_eq!(h.shell.turns.begin_attempt(&turn, Some("op-next")), None);
        let second = h.factory.driver(1).await;
        eventually("the queued prompt goes out", || prompts(&second).len() == 1).await;
        assert_eq!(prompts(&second)[0].input, vec![block("next")]);
        let next = prompts(&second).remove(0).turn;
        second.play(vec![ended(&next, StopReason::EndTurn)]).await;
        disconnect(&h).await;
        (turn, next)
    };
    let (result, (turn, next)) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(
        turns_completed(&wire.events()),
        vec![
            (turn.turn_id, StopReason::Cancelled),
            (next.turn_id, StopReason::EndTurn),
        ]
    );
}

#[tokio::test]
async fn a_cancel_while_the_next_session_opens_settles_the_turn() {
    for aimed in [false, true] {
        let (h, _wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            limited(&h).await;
            release(&h).await;
            h.factory
                .prepare_next(|driver| driver.script(FakeCall::Initialize, held_call()));
            let stop = async {
                h.factory.driver(1).await;
                request_open(&h.shell, "hold").await;
                // Queued before it: doesn't hold the stop back.
                h.tx.send(prompt("next")).await.unwrap();
                let command = if aimed {
                    ConnectionCommand::CancelTurn {
                        expect_turns_completed: 0,
                    }
                } else {
                    ConnectionCommand::Cancel
                };
                h.tx.send(command).await.unwrap();
                eventually("the turn settles", || open_turn(&h).is_none()).await;
                if aimed {
                    eventually("the stop is noted", || {
                        h.state
                            .try_read()
                            .is_ok_and(|state| state.cancel_applied_for_turn == Some(0))
                    })
                    .await;
                }
                let_go_of_held_call(&h).await;
            };
            let (opened, ()) = tokio::join!(h.shell.open_session(on_backup()), stop);
            opened.expect("it opens all the same");
            let last = h.shell.turn_status().last_terminal.expect("settled");
            assert_eq!(last.outcome.stop_reason, StopReason::Cancelled);
            disconnect(&h).await;
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
    }
}

#[tokio::test]
async fn a_cancel_while_released_passes_a_queued_prompt_unless_aimed_at_it() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (_, turn) = limited(&h).await;
        release(&h).await;
        let stop_after = |expect_turns_completed| ConnectionCommand::CancelTurn {
            expect_turns_completed,
        };
        h.tx.send(prompt("next")).await.unwrap();
        // The queued prompt's, then the open turn's.
        h.tx.send(stop_after(1)).await.unwrap();
        h.tx.send(stop_after(0)).await.unwrap();
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        assert_eq!(h.shell.turn_status().completed, 1);

        h.shell.open_session(on_backup()).await.expect("opened");
        let second = h.factory.driver(1).await;
        // Its own stop waited behind it: it is there before the prompt is
        // written, which then never goes.
        eventually("the queued prompt is stopped", || {
            h.shell.turn_status().completed == 2
        })
        .await;
        let next = h.shell.turn_status().last_terminal.expect("settled").turn;
        disconnect(&h).await;
        (second, turn, next)
    };
    let (result, (second, turn, next)) = tokio::join!(host, test);
    result.expect("a clean end");
    assert!(prompts(&second).is_empty(), "{:?}", second.commands());
    assert_eq!(
        turns_completed(&wire.events()),
        vec![
            (turn.turn_id, StopReason::Cancelled),
            (next.turn_id, StopReason::Cancelled),
        ]
    );
}

#[tokio::test]
async fn a_reload_while_released_is_refused_at_once() {
    let (h, _wire) = harness(every_capability());
    let dir = tempfile::tempdir().expect("a temp dir");
    let file = dir.path().join("session.jsonl");
    std::fs::write(&file, "one").expect("write");
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        opened(&h.shell).await;
        h.shell.note_native_file(&file);
        let previous = release(&h).await.previous.expect("a session was open");
        std::fs::write(&file, "one and two").expect("write");
        history.hold(Some("native-1"), past_turns(&["t0", "outside"]));
        let asked = history.asked().len();
        let refused = tokio::time::timeout(Duration::from_secs(5), h.shell.reload_history());
        let refused = refused.await.expect("answered without a session");
        assert!(matches!(refused, Err(ReloadHistoryError::Ended)), "{refused:?}");

        // Opening doesn't read it either: it is still to be reloaded.
        h.shell.open_session(previous).await.expect("reopened");
        assert_eq!(history.asked().len(), asked, "nothing was read");
        assert_eq!(item_ids(&h.shell), vec!["t0:user", "t0:reply"]);
        assert_eq!(h.shell.check_native_file(), Some(NativeFileCheck::Changed));
        h.shell.reload_history().await.expect("reloaded");
        assert_eq!(item_ids(&h.shell).len(), 4);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_released_driver_whose_process_is_gone_ends_nothing() {
    let (h, mut wire) = harness(every_capability());
    let on_close = CloseHook::default();
    let host = h.shell.host(hooked_launch(&h, &on_close));
    let test = async {
        let (first, turn) = limited(&h).await;
        let going = Arc::clone(&first);
        *lock(&on_close) = Some(Box::new(move || going.exit(crash())));
        release(&h).await;
        // Whoever still watched the released driver would be told.
        let exit = first.exited(Fence(1)).now_or_never();
        assert_eq!(exit, Some(crash()));

        // The loop goes around once more, and still stands.
        let (reply, stopped) = oneshot::channel();
        let task_id = "t1".to_string();
        let stop = ConnectionCommand::StopAsyncTask { task_id, reply };
        h.tx.send(stop).await.unwrap();
        let stopped = tokio::time::timeout(Duration::from_secs(5), stopped);
        let stopped = stopped.await.expect("the loop runs").expect("answered");
        assert!(stopped.is_err(), "its driver is gone");
        assert_eq!(h.shell.close_cause(), None);
        assert_eq!(open_turn(&h).map(|open| open.turn), Some(turn.clone()));

        h.shell.open_session(on_backup()).await.expect("opened");
        let second = h.factory.driver(1).await;
        let next = carry_on(&h, &turn).await;
        second.play(vec![ended(&next, StopReason::EndTurn)]).await;
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::EndTurn, None)]);
}

#[tokio::test]
async fn a_disconnect_while_released_ends_the_connection() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        limited(&h).await;
        release(&h).await;
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(h.shell.close_cause(), Some(CloseCause::Disconnect));
    assert_eq!(h.factory.created(), 1);
    // Nobody carried it on: it ends the way it had.
    assert_eq!(
        turn_outcomes(&wire.events()),
        vec![(StopReason::Error, Some(limit()))]
    );
    assert!(matches!(
        h.shell.open_session(on_backup()).await,
        Err(OpenSessionError::Connection(ReconnectError::Ended))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_connection_nobody_opens_a_session_on_ends_by_itself() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        limited(&h).await;
        release(&h).await;
        Instant::now()
    };
    let (result, released_at) = tokio::join!(host, test);
    assert!(matches!(result, Err(HostError::Abandoned)), "{result:?}");
    assert!(released_at.elapsed() >= RELEASED_GRACE - Duration::from_secs(1));
    assert_eq!(h.shell.close_cause(), Some(CloseCause::Exited));
    assert_eq!(
        turn_outcomes(&wire.events()),
        vec![(StopReason::Error, Some(limit()))]
    );
}

#[tokio::test]
async fn a_session_that_does_not_open_leaves_the_way_back() {
    for exits in [false, true] {
        let (h, mut wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            let (_, turn) = limited(&h).await;
            let previous = release(&h).await.previous.expect("a session was open");
            h.factory.prepare_next(move |driver| {
                if exits {
                    let exit = vec![FakeStep::Exit(crash())];
                    driver.script(FakeCall::Initialize, exit);
                } else {
                    driver.fail_next(FakeCall::NewSession, signed_out());
                }
            });
            let error = h.shell.open_session(afresh_on_backup(3)).await;
            let error = error.expect_err("it doesn't open");
            let expected = if exits {
                matches!(error, OpenSessionError::Host(HostError::Exited(_)))
            } else {
                matches!(
                    error,
                    OpenSessionError::Host(HostError::Driver {
                        op: "open_session",
                        ..
                    })
                )
            };
            assert!(expected, "{error:?}");
            let second = h.factory.driver(1).await;
            assert_eq!(second.commands().last(), Some(&FakeCommand::Close));
            assert_eq!(open_turn(&h).map(|open| open.turn), Some(turn.clone()));
            let boundary = h.shell.transcript_item(&ItemId::new("s3:move:3"));
            assert_eq!(boundary, None, "nothing moved");
            // Its generation is over.
            second.play(vec![FakeStep::AgentTurnStarted]).await;

            // Releasing what is released: the same way back.
            let again = release(&h).await;
            assert_eq!(again.withdrawn_requests, 0);
            let again = again.previous.expect("still known");
            assert_eq!(again.session, previous.session);
            assert_eq!(again.launch, previous.launch);

            let opened = h.shell.open_session(previous).await.expect("reopened");
            assert_eq!(opened.fence, Fence(3));
            let third = h.factory.driver(2).await;
            assert_eq!(h.factory.launches()[2], launch());
            assert_eq!(resumed(&third), Some(("fake-session".to_string(), None)));
            let next = carry_on(&h, &turn).await;
            third.play(vec![ended(&next, StopReason::EndTurn)]).await;
            disconnect(&h).await;
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
        assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::EndTurn, None)]);
    }
}

#[tokio::test]
async fn a_new_segment_shows_its_boundary_until_the_move_is_taken_back() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let first = h.factory.driver(0).await;
        opened(&h.shell).await;
        first.play(vec![FakeStep::Emit(upsert("before"))]).await;
        let previous = release(&h).await.previous.expect("a session was open");
        let swap = afresh_on_backup(3);
        let boundary = swap.boundary.clone().expect("the move's");
        h.factory
            .prepare_next(|driver| driver.set_session_id("backup-session"));
        let opened = h.shell.open_session(swap).await.expect("opened");
        assert_eq!(opened.session_id, "backup-session");
        assert_eq!(item_ids(&h.shell), vec!["before", "s3:move:3"]);
        let item = h.shell.transcript_item(&ItemId::new("s3:move:3"));
        assert_eq!(item, Some(boundary.item("s3")), "as history gives it");
        let second = h.factory.driver(1).await;
        let commands = second.commands();
        let Some(FakeCommand::NewSession(open)) = commands.get(1) else {
            panic!("a new session: {commands:?}");
        };
        assert_eq!(open.segment, "s3");

        // The first message was refused: back to the account before.
        let released = release(&h).await.previous.expect("a session was open");
        assert_eq!(released.segment, "s3", "what was released just now");
        h.shell.open_session(previous).await.expect("reopened");
        assert_eq!(item_ids(&h.shell), vec!["before"]);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn an_attempt_takes_the_prompts_place() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = limited(&h).await;
        assert!(h.shell.turns.take_parked(&turn));
        let next = h.shell.turns.begin_attempt(&turn, Some("op-2"));
        let next = next.expect("the turn is held");
        driver.script(FakeCall::Prompt, held_call());
        let meanwhile = async {
            eventually("the attempt is out", || prompts(&driver).len() == 2).await;
            let (reply, set_done) = oneshot::channel();
            h.tx.send(set("model", "fast", reply)).await.unwrap();
            // A control command after it is handled, the setter is not.
            let (reply, stopped) = oneshot::channel();
            let task_id = "t1".to_string();
            let stop = ConnectionCommand::StopAsyncTask { task_id, reply };
            h.tx.send(stop).await.unwrap();
            stopped.await.unwrap().expect("stopped");
            assert!(options_sent(&driver).is_empty(), "it waits for the attempt");
            let_go_of_held_call(&h).await;
            set_done.await.unwrap().expect("set");
        };
        let attempt = h.shell.dispatch_attempt(attempt_of(&next, "op-2"));
        let (outcome, ()) = tokio::join!(attempt, meanwhile);
        assert_eq!(outcome, DispatchOutcome::Accepted);
        let dispatch = open_turn(&h).and_then(|open| open.dispatch);
        let recorded = dispatch.expect("the attempt's").outcome;
        assert_eq!(recorded, None, "recording it is the caller's");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// What someone who follows a turn heard of its dispatches.
#[derive(Default)]
struct Follower(Mutex<Vec<(String, DispatchOutcome)>>);

impl TurnObserver for Follower {
    fn delivery(&self, op_id: &str, _turn: &TurnRef, outcome: &DispatchOutcome) {
        lock(&self.0).push((op_id.to_string(), outcome.clone()));
    }
}

/// A stop lets the next prompt go, whose turn is over before the stopped
/// attempt's call returns.
#[tokio::test]
async fn who_follows_a_turn_hears_of_an_attempt_that_comes_back_late() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = limited(&h).await;
        assert!(h.shell.turns.take_parked(&turn));
        let next = h.shell.turns.begin_attempt(&turn, Some("op-2"));
        let next = next.expect("the turn is held");
        let follower = Arc::new(Follower::default());
        h.shell.turns.follow(&next, follower.clone());
        driver.script(FakeCall::Prompt, held_call());
        let meanwhile = async {
            eventually("the attempt is out", || prompts(&driver).len() == 2).await;
            request_open(&h.shell, "hold").await;
            h.tx.send(ConnectionCommand::Cancel).await.unwrap();
            eventually("the cancel reaches the driver", || {
                driver.commands().contains(&FakeCommand::Cancel)
            })
            .await;
            driver.play(vec![ended(&next, StopReason::Cancelled)]).await;
            h.tx.send(prompt("next")).await.unwrap();
            eventually("the next prompt goes out", || prompts(&driver).len() == 3).await;
            let after = prompts(&driver).remove(2).turn;
            driver.play(vec![ended(&after, StopReason::EndTurn)]).await;
            eventually("its turn is over", || h.shell.turn_status().completed == 2).await;
            assert!(lock(&follower.0).is_empty(), "nothing came back yet");
            assert_eq!(Arc::strong_count(&follower), 2);
            driver
                .play(vec![FakeStep::Withdraw(
                    RequestId::new("hold"),
                    CancelCause::AgentWithdrew,
                )])
                .await;
        };
        let attempt = h.shell.dispatch_attempt(attempt_of(&next, "op-2"));
        let (outcome, ()) = tokio::join!(attempt, meanwhile);
        assert_eq!(outcome, DispatchOutcome::Accepted);
        let heard = ("op-2".to_string(), DispatchOutcome::Accepted);
        assert_eq!(*lock(&follower.0), [heard]);
        assert_eq!(Arc::strong_count(&follower), 1, "it is let go of");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn an_attempt_stopped_first_writes_nothing() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = limited(&h).await;
        assert!(h.shell.turns.take_parked(&turn));
        let next = h.shell.turns.begin_attempt(&turn, Some("op-2"));
        let next = next.expect("the turn is held");
        assert_eq!(h.shell.turns.request_cancel(None), Some(next.clone()));
        let outcome = h.shell.dispatch_attempt(attempt_of(&next, "op-2")).await;
        assert!(
            matches!(&outcome, DispatchOutcome::Rejected { failure }
                if failure.class == FailureClass::Request),
            "{outcome:?}"
        );
        h.shell.turns.record_dispatch("op-2", &next, outcome);
        assert_eq!(prompts(&driver).len(), 1, "the first attempt's");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::Cancelled, None)]);
}

#[tokio::test]
async fn an_attempt_whose_session_goes_is_unknown_and_one_without_is_rejected() {
    let (h, _wire) = harness(every_capability());
    let turn = TurnRef {
        turn_id: TurnId::new("t"),
        attempt: 1,
    };
    let refused = |outcome: DispatchOutcome| {
        matches!(outcome, DispatchOutcome::Rejected { failure }
            if failure.class == FailureClass::Transport)
    };
    let outcome = h.shell.dispatch_attempt(attempt_of(&turn, "op")).await;
    assert!(refused(outcome), "not hosted");
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = limited(&h).await;
        assert!(h.shell.turns.take_parked(&turn));
        let next = h.shell.turns.begin_attempt(&turn, Some("op-2"));
        let next = next.expect("the turn is held");
        driver.script(FakeCall::Prompt, held_call());
        let meanwhile = async {
            eventually("the attempt is out", || prompts(&driver).len() == 2).await;
            release(&h).await;
        };
        let attempt = h.shell.dispatch_attempt(attempt_of(&next, "op-2"));
        let (outcome, ()) = tokio::join!(attempt, meanwhile);
        assert_eq!(outcome, DispatchOutcome::Unknown);
        let outcome = h.shell.dispatch_attempt(attempt_of(&next, "op-2")).await;
        assert!(refused(outcome), "released");
        disconnect(&h).await;
        next
    };
    let (result, next) = tokio::join!(host, test);
    result.expect("a clean end");
    let outcome = h.shell.dispatch_attempt(attempt_of(&next, "op-2")).await;
    assert!(refused(outcome), "ended");
}

#[tokio::test]
async fn a_session_opens_only_on_a_released_connection() {
    let (h, _wire) = harness(every_capability());
    let not_hosted = h.shell.open_session(on_backup()).await;
    assert!(matches!(
        not_hosted,
        Err(OpenSessionError::Connection(ReconnectError::NotHosted))
    ));
    let host = h.shell.host(h.launch());
    let test = async {
        opened(&h.shell).await;
        let refused = h.shell.open_session(on_backup()).await;
        assert!(matches!(
            refused,
            Err(OpenSessionError::Connection(ReconnectError::NotReleased))
        ));
        assert_eq!(h.shell.current(), Fence(1), "the open one is untouched");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_reconnect_of_a_released_connection_opens_what_was_released() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        limited(&h).await;
        release(&h).await;
        let fence = h.shell.reconnect(Reconnect::default()).await;
        assert_eq!(fence, Ok(Fence(2)));
        let second = h.factory.driver(1).await;
        assert_eq!(resumed(&second), Some(("fake-session".to_string(), None)));
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(
        turn_outcomes(&wire.events()),
        vec![(StopReason::Error, Some(limit()))]
    );
}

/// The jobs a session scheduled end with its process: the one that takes over
/// isn't kept for them.
#[tokio::test]
async fn what_a_released_session_scheduled_holds_nothing_up() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        opened(&h.shell).await;
        let events = &h.shell.published;
        events.waits_until(h.shell.current(), Some(chrono::DateTime::<Utc>::MAX_UTC));
        told(&h).await;
        assert!(h.state.read().await.waits_until.is_some());

        release(&h).await;
        h.shell.open_session(on_backup()).await.expect("opened");
        told(&h).await;
        assert_eq!(h.state.read().await.waits_until, None);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// Everything published so far has reached the connection's state.
async fn told(h: &Harness) {
    let feed = h.shell.published.feed.get().expect("a feed");
    feed.settled().await;
}
