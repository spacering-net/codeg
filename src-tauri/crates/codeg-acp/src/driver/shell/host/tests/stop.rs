//! Stops: a turn whose end doesn't come, and the background work (module
//! docs, 2); what the log says of them.

use serde_json::json;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

use super::swap::{
    disconnect, held_call, let_go_of_held_call, limited, on_backup, open_turn, release, signed_out,
    status_of, unfinished,
};
use super::*;
use crate::driver::turn::{HeldAs, HeldTurns, Rest};

/// The turn of the prompt `text`, once `driver` has it.
async fn turn_of(h: &Harness, driver: &FakeDriver, text: &str) -> TurnRef {
    let before = prompts(driver).len();
    h.tx.send(prompt(text)).await.unwrap();
    eventually("the prompt goes out", || prompts(driver).len() > before).await;
    prompts(driver).remove(before).turn
}

/// The first driver, which says `verdicts` of a stop, at work on a prompt.
async fn at_work(h: &Harness, verdicts: &[StopVerdict]) -> (Arc<FakeDriver>, TurnRef) {
    let driver = h.factory.driver(0).await;
    driver.set_stop_verdicts(verdicts.iter().copied());
    let turn = turn_of(h, &driver, "work").await;
    (driver, turn)
}

async fn cancel(h: &Harness) {
    h.tx.send(ConnectionCommand::Cancel).await.unwrap();
}

fn task(id: &str, turn: &TurnRef) -> FakeStep {
    let body = json!({
        "type": "background_task",
        "task_id": id,
        "kind": "other",
        "name": "agent",
        "can_stop": true,
    });
    unfinished(id, turn, body)
}

/// Codeg's own notices, with their params.
fn notices(h: &Harness) -> Vec<(NoticeCode, BTreeMap<String, String>)> {
    h.shell.read_transcript(|transcript| {
        transcript
            .items()
            .filter_map(|item| match &item.body {
                ItemBody::Notice {
                    code: Some(code),
                    params,
                    ..
                } => Some((*code, params.clone())),
                _ => None,
            })
            .collect()
    })
}

fn params(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_stop_restarts_before_the_next_prompt() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (first, turn) = at_work(&h, &[StopVerdict::Restart]).await;
        cancel(&h).await;
        h.tx.send(prompt("next")).await.unwrap();
        tokio::time::sleep(CANCEL_GRACE / 2).await;
        assert_eq!(h.factory.created(), 1, "it has its time to end");
        tokio::time::sleep(CANCEL_GRACE / 2).await;

        let second = h.factory.driver(1).await;
        eventually("the next prompt goes out", || prompts(&second).len() == 1).await;
        assert_eq!(prompts(&second)[0].input, vec![block("next")]);
        assert_eq!(prompts(&first).len(), 1, "not to the agent that hangs");
        assert_eq!(first.commands().last(), Some(&FakeCommand::Close));
        assert_eq!(
            resumed(&second),
            Some(("fake-session".to_string(), None)),
            "the same session"
        );
        let told = (NoticeCode::AgentRestarted, params(&[("instance", "codex")]));
        assert_eq!(notices(&h), vec![told]);
        disconnect(&h).await;
        turn
    };
    let (result, turn) = tokio::join!(host, test);
    result.expect("a clean end");
    let events = wire.events();
    assert_eq!(turns_completed(&events)[0], (turn.turn_id, StopReason::Cancelled));
    // Its end says that the next message can be sent.
    let opened = events.iter().rposition(|event| {
        matches!(event, AgentEvent::SessionPatch { patch } if patch.session_id.is_some())
    });
    let ended = events
        .iter()
        .position(|event| matches!(event, AgentEvent::TurnCompleted { .. }));
    assert!(opened.is_some() && opened < ended, "{events:?}");
}

/// The agent answers just as the driver said to restart it: the driver may
/// have set its process aside already, for the close that has to come.
#[tokio::test(start_paused = true)]
async fn a_restart_is_carried_out_though_the_turn_ends_meanwhile() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (first, turn) = at_work(&h, &[StopVerdict::Restart]).await;
        first.end_after_verdict(TurnEnd {
            turn: turn.clone(),
            stop_reason: StopReason::Cancelled,
            failure: None,
        });
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        let second = h.factory.driver(1).await;
        assert_eq!(first.commands().last(), Some(&FakeCommand::Close));
        let next = turn_of(&h, &second, "next").await;
        second.play(vec![ended(&next, StopReason::EndTurn)]).await;
        eventually("the next turn settles", || open_turn(&h).is_none()).await;
        disconnect(&h).await;
        (turn.turn_id, next.turn_id)
    };
    let (result, (stopped, next)) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(h.factory.created(), 2);
    assert_eq!(
        turns_completed(&wire.events()),
        vec![
            (stopped, StopReason::Cancelled),
            (next, StopReason::EndTurn),
        ]
    );
}

/// The connection isn't over before the process is: whoever opens the
/// session next waits for that. In a restart as in an account move.
#[tokio::test(start_paused = true)]
async fn a_disconnect_while_the_process_goes_waits_for_it() {
    for moving in [false, true] {
        let (h, _wire) = harness(every_capability());
        let over = std::cell::Cell::new(false);
        let host = async {
            let result = h.shell.host(h.launch()).await;
            over.set(true);
            result
        };
        let test = async {
            let (first, _) = at_work(&h, &[StopVerdict::Restart]).await;
            let gone = first.hold_close();
            let release = async {
                if moving {
                    let end = SessionEnd::Continued;
                    let released = h.shell.release_session(end, CancelCause::Moved).await;
                    assert!(released.is_err(), "the connection ended");
                }
            };
            let disconnected = async {
                if !moving {
                    cancel(&h).await;
                    tokio::time::sleep(CANCEL_GRACE).await;
                }
                eventually("the process is told to go", || {
                    first.commands().contains(&FakeCommand::Close)
                })
                .await;
                disconnect(&h).await;
                eventually("the disconnect is taken", || {
                    h.shell.close_cause().is_some()
                })
                .await;
                tokio::time::sleep(CANCEL_GRACE).await;
                assert!(!over.get(), "the process still runs, moving: {moving}");
                drop(gone);
            };
            tokio::join!(release, disconnected);
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
        assert_eq!(h.factory.created(), 1);
    }
}

type SteerReply = oneshot::Receiver<Result<SteerOutcome, AcpError>>;

/// Send `text` into the running turn; the answer, and what says that its note
/// was recorded.
async fn steer(h: &Harness, text: &str) -> (SteerReply, oneshot::Sender<String>) {
    let (reply, answered) = oneshot::channel();
    let (recorded, recorded_rx) = oneshot::channel();
    h.tx.send(ConnectionCommand::Steer {
        note_id: "note".to_string(),
        admitted_turns_completed: h.shell.turn_status().completed,
        blocks: vec![block(text)],
        expect_turns_completed: None,
        only_into_turn: false,
        extension_frames: Vec::new(),
        reply,
        recorded: recorded_rx,
    })
    .await
    .unwrap();
    (answered, recorded)
}

/// Nothing that waits in the session is safe while its turn is stopped, so
/// the sender is told to keep it: sent after the stop, or before it and not
/// taken by the agent.
#[tokio::test(start_paused = true)]
async fn a_message_for_a_turn_being_stopped_stays_with_its_sender() {
    for stopped_first in [true, false] {
        let (h, _wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            let (first, _) = at_work(&h, &[StopVerdict::Restart]).await;
            let (answered, _recorded) = if stopped_first {
                cancel(&h).await;
                steer(&h, "also this").await
            } else {
                first.script(FakeCall::Steer, held_call());
                first.push_steer_outcome(DriverSteerOutcome::PromptRequired);
                let sent = steer(&h, "also this").await;
                request_open(&h.shell, "hold").await;
                cancel(&h).await;
                eventually("the stop reaches the driver", || {
                    first.commands().contains(&FakeCommand::Cancel)
                })
                .await;
                let_go_of_held_call(&h).await;
                sent
            };
            let answer = answered.await.expect("answered");
            assert!(matches!(answer, Err(AcpError::NoActiveTurn)), "{answer:?}");
            tokio::time::sleep(CANCEL_GRACE).await;
            let second = h.factory.driver(1).await;
            turn_of(&h, &second, "next").await;
            assert_eq!(prompts(&second).len(), 1, "stopped first: {stopped_first}");
            disconnect(&h).await;
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
    }
}

#[tokio::test]
async fn a_message_taken_for_the_next_turn_outlives_its_session() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        opened(&h.shell).await;
        let (answered, _recorded) = steer(&h, "nudge").await;
        assert!(matches!(answered.await.unwrap(), Ok(SteerOutcome::Submitted)));
        let reconnected = h.shell.reconnect(Reconnect::default()).await;
        reconnected.expect("a hosted connection reconnects");
        let second = h.factory.driver(1).await;
        eventually("it goes out", || prompts(&second).len() == 1).await;
        let sent = prompts(&second).remove(0);
        assert_eq!(sent.input, vec![block("nudge")]);
        assert_eq!(sent.op_id, "note");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test(start_paused = true)]
async fn a_prompt_sent_at_the_deadline_goes_to_the_new_process() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (first, _) = at_work(&h, &[StopVerdict::Restart]).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        h.tx.send(prompt("late")).await.unwrap();
        let second = h.factory.driver(1).await;
        eventually("it goes out", || prompts(&second).len() == 1).await;
        assert_eq!(prompts(&second)[0].input, vec![block("late")]);
        assert_eq!(prompts(&first).len(), 1);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test(start_paused = true)]
async fn an_answered_stop_keeps_the_process_and_its_agents() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[StopVerdict::Settle]).await;
        driver.play(vec![task("agent", &turn)]).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        assert_eq!(driver.verdicts_asked(), 1);
        assert_eq!(status_of(&h, "agent"), ItemStatus::InProgress, "it runs on");
        turn_of(&h, &driver, "next").await;
        assert_eq!(h.factory.created(), 1);
        assert!(!driver.commands().contains(&FakeCommand::Close));
        assert!(notices(&h).is_empty());
        disconnect(&h).await;
        turn
    };
    let (result, turn) = tokio::join!(host, test);
    result.expect("a clean end");
    let completed = turns_completed(&wire.events());
    assert_eq!(completed[0], (turn.turn_id, StopReason::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn a_second_stop_restarts_once() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        at_work(&h, &[StopVerdict::Restart]).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE / 2).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE / 2).await;
        let second = h.factory.driver(1).await;
        let next = turn_of(&h, &second, "next").await;
        // The second stop falls due now, and the next turn is none of its.
        tokio::time::sleep(CANCEL_GRACE).await;
        let open = open_turn(&h).expect("the next turn runs");
        assert_eq!((open.turn, open.cancel_requested), (next, false));
        assert_eq!(h.factory.created(), 2);
        assert_eq!(notices(&h).len(), 1);
        assert_eq!(turns_completed(&wire.events()).len(), 1);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_a_move_does_not_restart() {
    for stop_first in [true, false] {
        let (h, mut wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            let (first, _) = limited(&h).await;
            first.set_stop_verdicts([StopVerdict::Restart]);
            if stop_first {
                cancel(&h).await;
                eventually("the stop reaches the driver", || {
                    first.commands().contains(&FakeCommand::Cancel)
                })
                .await;
            }
            release(&h).await;
            if !stop_first {
                cancel(&h).await;
            }
            eventually("the turn settles", || open_turn(&h).is_none()).await;
            tokio::time::sleep(CANCEL_GRACE * 2).await;
            assert_eq!(first.verdicts_asked(), 0);
            assert_eq!(h.factory.created(), 1, "the move opens the next session");
            h.shell.open_session(on_backup()).await.expect("opened");
            assert_eq!(h.factory.created(), 2);
            assert!(notices(&h).is_empty());
            disconnect(&h).await;
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
        assert_eq!(
            turn_outcomes(&wire.events()),
            vec![(StopReason::Cancelled, None)],
            "stopped before the release: {stop_first}"
        );
    }
}

/// Leaves every held turn to the test.
struct Holder;

impl HeldTurns for Holder {
    fn held(&self, _turn: &TurnRef, _failure: &Failure, _how: HeldAs) {}
}

#[tokio::test(start_paused = true)]
async fn a_stop_of_a_turn_that_rests_asks_the_agent_nothing() {
    for command in [ConnectionCommand::Cancel, ConnectionCommand::StopWork] {
        let (h, mut wire) = harness(every_capability());
        assert!(h.shell.turns.set_held_turns(Arc::new(Holder)));
        let host = h.shell.host(h.launch());
        let test = async {
            let (driver, turn) = at_work(&h, &[StopVerdict::Restart]).await;
            let limit = Failure::new(FailureClass::UsageLimit, "You've hit your usage limit");
            let limited = TurnEnd {
                turn: turn.clone(),
                stop_reason: StopReason::Error,
                failure: Some(limit),
            };
            driver.play(vec![FakeStep::TurnEnded(limited)]).await;
            assert!(h.shell.turns.rest(&turn, Some(Rest::UntilTime)));

            h.tx.send(command).await.unwrap();
            eventually("the turn settles", || open_turn(&h).is_none()).await;
            tokio::time::sleep(CANCEL_GRACE * 2).await;
            let asked = driver.commands();
            let to_stop = |command: &FakeCommand| {
                matches!(command, FakeCommand::Cancel | FakeCommand::CancelAll)
            };
            assert!(!asked.iter().any(to_stop), "{asked:?}");
            assert_eq!(driver.verdicts_asked(), 0);
            // The same process takes the next message.
            turn_of(&h, &driver, "next").await;
            assert_eq!(h.factory.created(), 1);
            disconnect(&h).await;
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
        let ends = turn_outcomes(&wire.events());
        assert_eq!(ends[0], (StopReason::Cancelled, None));
    }
}

/// Each predicted prompt is a request to the model: none for a session no
/// one types into.
#[tokio::test(start_paused = true)]
async fn only_a_session_with_a_composer_wants_the_next_prompt() {
    for typed_into in [true, false] {
        let (h, _wire) = harness(every_capability());
        h.state.write().await.wants_prompt_suggestions = typed_into;
        let host = h.shell.host(h.launch());
        let test = async {
            let driver = h.factory.driver(0).await;
            opened(&h.shell).await;
            let opens = driver.commands().into_iter().find_map(|command| match command {
                FakeCommand::NewSession(open) => Some(open),
                _ => None,
            });
            assert_eq!(opens.expect("a new session").suggest_prompts, typed_into);
            disconnect(&h).await;
        };
        let (result, ()) = tokio::join!(host, test);
        result.expect("a clean end");
    }
}

#[tokio::test(start_paused = true)]
async fn a_one_shot_session_is_not_restarted() {
    let (h, mut wire) = harness(every_capability());
    let mut launch = h.launch();
    launch.one_shot = Some(OneShot {
        system_prompt: "Write a title.".to_string(),
        title: "title".to_string(),
    });
    let host = h.shell.host(launch);
    let test = async {
        let (driver, _) = at_work(&h, &[StopVerdict::Restart]).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        assert_eq!(driver.verdicts_asked(), 0);
        assert_eq!(h.factory.created(), 1);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::Cancelled, None)]);
}

#[tokio::test(start_paused = true)]
async fn background_tasks_close_when_stop_restarts() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, earlier) = at_work(&h, &[StopVerdict::Restart]).await;
        driver
            .play(vec![task("one", &earlier), ended(&earlier, StopReason::EndTurn)])
            .await;
        let turn = turn_of(&h, &driver, "more").await;
        let child = json!({ "type": "delegation", "task_id": "t1" });
        driver
            .play(vec![task("two", &turn), unfinished("child", &turn, child)])
            .await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        assert_eq!(status_of(&h, "one"), ItemStatus::Cancelled);
        assert_eq!(status_of(&h, "two"), ItemStatus::Cancelled);
        assert_eq!(status_of(&h, "child"), ItemStatus::InProgress, "Codeg runs it");
        let told = params(&[("instance", "codex"), ("count", "2")]);
        assert_eq!(notices(&h), vec![(NoticeCode::AgentRestarted, told)]);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// Whatever the session is closed for; what a move stopped itself before is
/// not told again.
#[tokio::test]
async fn background_work_ends_with_its_session_and_is_told_once() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[]).await;
        let stopped = AgentEvent::ItemClose {
            item_id: ItemId::new("stopped"),
            status: ItemStatus::Cancelled,
        };
        driver
            .play(vec![
                task("left", &turn),
                task("stopped", &turn),
                ended(&turn, StopReason::EndTurn),
                FakeStep::Emit(stopped),
            ])
            .await;
        release(&h).await;
        assert_eq!(status_of(&h, "left"), ItemStatus::Cancelled);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    let closed: Vec<ItemId> = wire
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ItemClose { item_id, .. } => Some(item_id),
            _ => None,
        })
        .collect();
    assert_eq!(closed, vec![ItemId::new("stopped"), ItemId::new("left")]);
}

#[tokio::test(start_paused = true)]
async fn a_prompt_sent_during_a_failed_restart_is_kept() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (_, turn) = at_work(&h, &[StopVerdict::Restart]).await;
        h.factory.prepare_next(|driver| {
            driver.script(FakeCall::Initialize, held_call());
            driver.fail_next(FakeCall::ResumeSession, signed_out());
        });
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        h.factory.driver(1).await;
        request_open(&h.shell, "hold").await;
        // What the send gate asks: a message sent now is turned away as in any
        // turn, and stays with its sender.
        let open = open_turn(&h).expect("the turn hasn't ended yet");
        assert_eq!(open.turn, turn);
        let_go_of_held_call(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    let error = result.expect_err("the connection ends");
    assert_eq!(error.code(), Some("agent_auth_required"));
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::Cancelled, None)]);
    assert!(notices(&h).is_empty());

    // Its sender sends it again, which connects again.
    let (again, mut wire) = harness_with(Arc::clone(&h.factory));
    let mut launch = again.launch();
    launch.session = saved("fake-session");
    let host = again.shell.host(launch);
    let test = async {
        let third = h.factory.driver(2).await;
        let turn = turn_of(&again, &third, "late").await;
        assert_eq!(
            resumed(&third).map(|(id, _)| id).as_deref(),
            Some("fake-session")
        );
        assert_eq!(prompts(&third)[0].input, vec![block("late")]);
        third.play(vec![ended(&turn, StopReason::EndTurn)]).await;
        eventually("the turn settles", || open_turn(&again).is_none()).await;
        disconnect(&again).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::EndTurn, None)]);
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_has_to_wait_keeps_the_turn_open_and_says_so_once() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[StopVerdict::Wait]).await;
        cancel(&h).await;
        tokio::time::sleep(STOP_RECHECK / 4).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE + STOP_RECHECK / 2).await;
        let open = open_turn(&h).expect("the turn stays open");
        assert_eq!(open.turn, turn);
        let told = (NoticeCode::StopWaiting, params(&[("instance", "codex")]));
        assert_eq!(notices(&h), vec![told.clone()]);

        let asked = driver.verdicts_asked();
        tokio::time::sleep(STOP_RECHECK * 3).await;
        assert_eq!(driver.verdicts_asked(), asked + 3, "every second, for both stops");
        assert_eq!(notices(&h), vec![told]);

        driver.play(vec![ended(&turn, StopReason::Cancelled)]).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        let asked = driver.verdicts_asked();
        tokio::time::sleep(STOP_RECHECK * 3).await;
        assert_eq!(driver.verdicts_asked(), asked, "it is over");
        assert_eq!(h.factory.created(), 1);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::Cancelled, None)]);
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_turns_out_a_hang_restarts() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        at_work(&h, &[StopVerdict::Wait, StopVerdict::Restart]).await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE + STOP_RECHECK).await;
        let second = h.factory.driver(1).await;
        turn_of(&h, &second, "next").await;
        let codes: Vec<NoticeCode> = notices(&h).into_iter().map(|(code, _)| code).collect();
        assert_eq!(codes, vec![NoticeCode::StopWaiting, NoticeCode::AgentRestarted]);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// The process goes with a stop unanswered: while the stop is waited for or
/// before, and with the prompt's own call still out or not.
#[tokio::test(start_paused = true)]
async fn an_exit_with_a_stop_unanswered_restarts_once() {
    for (due, prompt_out) in [(true, false), (false, false), (false, true)] {
        let (h, mut wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            let first = h.factory.driver(0).await;
            if prompt_out {
                first.script(FakeCall::Prompt, held_call());
                first.push_outcome(DispatchOutcome::Rejected { failure: crash() });
            }
            let (first, turn) = at_work(&h, &[StopVerdict::Wait]).await;
            cancel(&h).await;
            eventually("the stop reaches the driver", || {
                first.commands().contains(&FakeCommand::Cancel)
            })
            .await;
            if due {
                tokio::time::sleep(CANCEL_GRACE).await;
                eventually("it is waited for", || !notices(&h).is_empty()).await;
            }
            // The driver settles its turn on the way out, unless its prompt
            // still waits.
            let mut steps = vec![FakeStep::Exit(crash())];
            if !prompt_out {
                let end = TurnEnd {
                    turn: turn.clone(),
                    stop_reason: StopReason::Error,
                    failure: Some(crash()),
                };
                steps.insert(0, FakeStep::TurnEnded(end));
            }
            first.play(steps).await;
            let second = h.factory.driver(1).await;
            turn_of(&h, &second, "next").await;
            assert!(notices(&h)
                .iter()
                .any(|(code, _)| *code == NoticeCode::AgentRestarted));
            // Nobody stops this turn: its process is not replaced.
            second.exit(crash());
        };
        let (result, ()) = tokio::join!(host, test);
        assert_exited(&h, &result);
        assert_eq!(h.factory.created(), 2);
        assert_eq!(
            turn_outcomes(&wire.events()),
            vec![
                (StopReason::Cancelled, None),
                (StopReason::Error, Some(crash())),
            ],
            "waited for: {due}, prompt out: {prompt_out}"
        );
    }
}

/// A driver whose turn failed as it was stopped, its process sound: the stop
/// settles when it falls due, without asking what to do.
#[tokio::test(start_paused = true)]
async fn a_stopped_turn_the_driver_is_done_with_settles() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[StopVerdict::Wait]).await;
        cancel(&h).await;
        eventually("the stop reaches the driver", || {
            driver.commands().contains(&FakeCommand::Cancel)
        })
        .await;
        let end = TurnEnd {
            turn,
            stop_reason: StopReason::Error,
            failure: Some(crash()),
        };
        driver.play(vec![FakeStep::TurnEnded(end)]).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        assert_eq!(driver.verdicts_asked(), 0);
        assert_eq!(h.factory.created(), 1);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(turn_outcomes(&wire.events()), vec![(StopReason::Cancelled, None)]);
}

#[tokio::test(start_paused = true)]
async fn a_first_message_the_agent_saved_nothing_of_leaves_a_new_session() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        at_work(&h, &[StopVerdict::Restart]).await;
        h.factory.prepare_next(|driver| {
            driver.fail_next(FakeCall::ResumeSession, not_found());
        });
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        let second = h.factory.driver(1).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        assert!(!second.expects_saved());
        let commands = second.commands();
        assert!(
            matches!(
                commands[..],
                [
                    FakeCommand::Initialize,
                    FakeCommand::ResumeSession(_),
                    FakeCommand::NewSession(_)
                ]
            ),
            "asked for first, and nothing is sent again: {commands:?}"
        );
        turn_of(&h, &second, "next").await;
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test(start_paused = true)]
async fn a_session_with_something_in_it_is_never_replaced_by_an_empty_one() {
    // Opened from history, or answered once already.
    for from_history in [true, false] {
        let (h, _wire) = harness(every_capability());
        let mut launch = h.launch();
        if from_history {
            launch.session = saved("native-1");
        }
        let host = h.shell.host(launch);
        let test = async {
            let (first, turn) = at_work(&h, &[StopVerdict::Restart]).await;
            if !from_history {
                first.play(vec![ended(&turn, StopReason::EndTurn)]).await;
                turn_of(&h, &first, "more").await;
            }
            h.factory.prepare_next(|driver| {
                driver.fail_next(FakeCall::ResumeSession, not_found());
            });
            cancel(&h).await;
            tokio::time::sleep(CANCEL_GRACE).await;
            h.factory.driver(1).await
        };
        let (result, second) = tokio::join!(host, test);
        assert_not_found(result, &second);
    }
}

/// The ids of the tasks `driver` was asked to stop.
fn stopped_tasks(driver: &FakeDriver) -> Vec<String> {
    driver
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            FakeCommand::StopTask { task_id } => Some(task_id),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn cancel_spares_background_agents() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[]).await;
        driver.play(vec![task("agent", &turn)]).await;
        cancel(&h).await;
        eventually("the stop reaches the driver", || {
            driver.commands().contains(&FakeCommand::Cancel)
        })
        .await;
        driver.play(vec![ended(&turn, StopReason::Cancelled)]).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        // With no turn to stop either.
        cancel(&h).await;
        turn_of(&h, &driver, "next").await;
        assert!(stopped_tasks(&driver).is_empty());
        assert_eq!(status_of(&h, "agent"), ItemStatus::InProgress);
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn stop_work_stops_each_background_task() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[]).await;
        let over = AgentEvent::ItemClose {
            item_id: ItemId::new("over"),
            status: ItemStatus::Completed,
        };
        let own_turn = json!({
            "type": "background_task",
            "task_id": "own-turn",
            "kind": "turn",
            "name": "turn",
        });
        driver
            .play(vec![
                task("one", &turn),
                task("two", &turn),
                task("over", &turn),
                FakeStep::Emit(over),
                unfinished("own-turn", &turn, own_turn),
            ])
            .await;
        // The first stop is never answered: the loop doesn't wait for it, nor
        // does the second.
        driver.script(FakeCall::StopTask, held_call());
        h.tx.send(ConnectionCommand::StopWork).await.unwrap();
        eventually("both are stopped", || stopped_tasks(&driver).len() == 2).await;
        assert_eq!(stopped_tasks(&driver), ["one", "two"]);
        let commands = driver.commands();
        assert!(commands.contains(&FakeCommand::CancelAll), "and the turn");
        // They close when the agent says so.
        assert_eq!(status_of(&h, "one"), ItemStatus::InProgress);
        assert_eq!(status_of(&h, "two"), ItemStatus::InProgress);
        driver.play(vec![ended(&turn, StopReason::Cancelled)]).await;
        turn_of(&h, &driver, "next").await;
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn stop_work_without_a_turn_still_stops_tasks() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let (driver, turn) = at_work(&h, &[]).await;
        driver
            .play(vec![task("agent", &turn), ended(&turn, StopReason::EndTurn)])
            .await;
        h.tx.send(ConnectionCommand::StopWork).await.unwrap();
        eventually("it is stopped", || stopped_tasks(&driver) == ["agent"]).await;
        let commands = driver.commands();
        assert!(!commands.contains(&FakeCommand::CancelAll), "no turn runs");
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// The fields of each line the host loop logs at INFO.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_string(), format!("{value:?}"));
    }
}

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == "codeg_lib::driver::shell::host" && *metadata.level() == Level::INFO
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = BTreeMap::new();
        event.record(&mut Fields(&mut line));
        lock(&self.0).push(line);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[tokio::test(start_paused = true)]
async fn the_log_tells_how_turns_ended_in_nobodys_words() {
    let log = Log::default();
    let _logging = tracing::subscriber::set_default(log.clone());
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        // One turn fails, one ends as it is stopped, one doesn't.
        let (driver, turn) = at_work(&h, &[StopVerdict::Settle]).await;
        let mut failure = Failure::new(FailureClass::Request, "me@example.com: no such work");
        failure.native_code = Some("bad_request".to_string());
        let failed = TurnEnd {
            turn,
            stop_reason: StopReason::Error,
            failure: Some(failure),
        };
        driver.play(vec![FakeStep::TurnEnded(failed)]).await;
        let turn = turn_of(&h, &driver, "more work").await;
        cancel(&h).await;
        eventually("the stop reaches the driver", || {
            driver.commands().contains(&FakeCommand::Cancel)
        })
        .await;
        driver.play(vec![ended(&turn, StopReason::Cancelled)]).await;
        turn_of(&h, &driver, "the last work").await;
        cancel(&h).await;
        tokio::time::sleep(CANCEL_GRACE).await;
        eventually("the turn settles", || open_turn(&h).is_none()).await;
        disconnect(&h).await;
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");

    let mut lines = lock(&log.0).clone();
    assert!(!format!("{lines:?}").contains("work"), "{lines:?}");
    for line in &mut lines {
        assert!(line.remove("ms").is_some(), "{line:?}");
        line.remove("message");
    }
    let expected = [
        &[("cli", "fake-agent")][..],
        &[
            ("outcome", "Error"),
            ("class", "Request"),
            ("code", "bad_request"),
        ],
        &[("stop_answered", "true")],
        &[("outcome", "Cancelled")],
        &[("stop_answered", "false")],
        &[("outcome", "Cancelled")],
    ];
    let expected = expected.map(|said| {
        let mut line = params(said);
        line.extend(params(&[("instance", "codex"), ("session", "fake-session")]));
        line
    });
    assert_eq!(lines, expected);
}
