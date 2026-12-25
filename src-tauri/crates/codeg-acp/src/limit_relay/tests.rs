//! The relay end to end on fake connections: what a user, or whoever waits on
//! the turn, gets to see (DESIGN §11).

use std::collections::HashSet;
use std::sync::Arc;

use codeg_protocol::agent::{
    AgentInstanceId, Failure, FailureClass, MoveActor, MoveError, MovePlan, MoveReason, NoticeCode,
    RefuseReason, RelayState, StopReason,
};
use sea_orm::Set;

use super::policy::{AccountState, ModelInUse};
use super::testing::{
    calm, default_instance, instance, model_choice, text, until, FakeLive, Moving, Play, Stage,
    HANDOFF, MODEL, RESET,
};
use super::{LaunchCheck, LimitRelay, Preflight, CONTINUATION_MESSAGE, LATCHED_USAGE_LIMIT};
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::driver::TurnRef;
use crate::limit_relay::RelayRuntime;
use crate::moves::MoveOpts;
use crate::usage_limits::evidence::CONFIRM_TIMEOUT;
use crate::usage_limits::Exhaustion;
use crate::web::event_bridge::EventEmitter;

fn attempt(turn: &TurnRef, attempt: u32) -> TurnRef {
    TurnRef {
        turn_id: turn.turn_id.clone(),
        attempt,
    }
}

/// The turn ended as it would have without a relay: once, with `failure`, on
/// the account it was on.
async fn assert_failed_in_place(stage: &Stage, live: &FakeLive, failure: &Failure) {
    live.settled(1).await;
    calm().await;
    assert_eq!(live.completed(), [(1, Some(failure.clone()))]);
    assert_eq!(live.sent().len(), 1, "nothing else was sent");
    assert_eq!(stage.stored_on(live).await, default_instance());
}

fn reasons(live: &FakeLive) -> Vec<String> {
    live.notices(NoticeCode::AccountNotSwitched)
        .into_iter()
        .map(|params| params["reason"].clone())
        .collect()
}

#[tokio::test]
async fn a_usage_limit_moves_the_conversation_within_the_same_turn() {
    let stage = Stage::new(&["work"]).await;
    stage.script(|script| {
        script.withdrawn_requests = 2;
        script.stopped_tasks = vec!["dev server".to_owned(), "watcher".to_owned()];
    });
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    until(|| live.relay_states().last() == Some(&None)).await;

    // One turn, which took longer.
    assert_eq!(live.completed(), [(2, None)]);
    let last = live.turns.status().last_terminal.unwrap();
    assert_eq!(last.turn, attempt(&turn, 2));
    assert_eq!(last.outcome.stop_reason, StopReason::EndTurn);

    // The history holds the message: it isn't sent again.
    let sent = live.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].0, instance("work"));
    assert_eq!(sent[1].1.turn, attempt(&turn, 2));
    assert_eq!(sent[1].1.input, text(CONTINUATION_MESSAGE));
    assert_ne!(sent[1].1.op_id, sent[0].1.op_id);

    let moves = stage.moves();
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].conversation_id, live.conversation_id);
    assert_eq!(moves[0].to, instance("work"));
    assert_eq!(moves[0].model.as_deref(), Some("opus"));
    assert_eq!(moves[0].opts.reason, MoveReason::UsageLimitAuto);
    assert_eq!(moves[0].opts.actor, MoveActor::Interactive);
    assert_eq!(moves[0].opts.expected_turn, Some(turn));
    assert_eq!(stage.stored_on(&live).await, instance("work"));

    assert_eq!(
        live.relay_states(),
        [Some(RelayState::Moving), Some(RelayState::Done), None]
    );
    let switched = live.notices(NoticeCode::AccountSwitched);
    assert_eq!(switched.len(), 1);
    assert_eq!(switched[0]["from"], default_instance().to_string());
    assert_eq!(switched[0]["to"], instance("work").to_string());
    assert_eq!(switched[0]["window"], "five_hour");
    assert_eq!(switched[0]["resets_at"], RESET.to_rfc3339());
    assert_eq!(switched[0]["model"], MODEL);
    assert_eq!(
        live.notices(NoticeCode::RequestsWithdrawn)[0]["count"],
        "2"
    );
    assert_eq!(
        live.notices(NoticeCode::BackgroundWorkStopped)[0]["tasks"],
        "dev server\nwatcher"
    );
    assert!(stage.accounts().is_exhausted(&default_instance()));
}

#[tokio::test]
async fn with_the_setting_off_only_the_latch_remembers() {
    let stage = Stage::new(&["work"]).await;
    stage.switch_automatically(false).await;
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;

    let failure = stage.accounts().limit(&default_instance());
    assert_failed_in_place(&stage, &live, &failure).await;
    assert!(stage.moves().is_empty());
    assert!(reasons(&live).is_empty());
    assert!(live.relay_states().is_empty());
    assert!(stage.accounts().is_exhausted(&default_instance()));
}

#[tokio::test]
async fn twenty_conversations_failing_at_once_each_move_once() {
    let stage = Stage::new(&["work"]).await;
    let mut lives = Vec::new();
    for _ in 0..20 {
        let live = stage.open().await;
        live.plays(&default_instance(), [Play::Limit]);
        lives.push(live);
    }
    futures::future::join_all(lives.iter().map(|live| stage.send(live, "go on"))).await;
    for live in &lives {
        live.settled(1).await;
        assert_eq!(live.completed(), [(2, None)]);
        assert_eq!(live.sent().len(), 2);
        assert_eq!(stage.stored_on(live).await, instance("work"));
    }
    let moved: HashSet<i32> = stage
        .moves()
        .iter()
        .map(|moved| moved.conversation_id)
        .collect();
    assert_eq!(moved.len(), 20);
    assert_eq!(stage.moves().len(), 20);
}

#[tokio::test]
async fn unattended_runs_relay_exactly_once() {
    // A work task, an assistant's run and a delegated child.
    let stage = Stage::new(&["work"]).await;
    let mut lives = Vec::new();
    for _ in 0..3 {
        let live = stage.open_as(true).await;
        live.plays(&default_instance(), [Play::Limit]);
        lives.push(live);
    }
    futures::future::join_all(lives.iter().map(|live| stage.send(live, "go on"))).await;
    for live in &lives {
        live.settled(1).await;
    }
    calm().await;
    for live in &lives {
        // What waits on the turn hears of one end, a good one.
        assert_eq!(live.completed(), [(2, None)]);
    }
    let moves = stage.moves();
    assert_eq!(moves.len(), 3);
    assert!(moves
        .iter()
        .all(|moved| moved.opts.actor == MoveActor::Unattended));
}

#[tokio::test]
async fn confirmations_of_two_accounts_are_not_mixed_up() {
    let stage = Stage::new(&["work", "spare"]).await;
    let throttled = Failure::new(FailureClass::RateLimited, "429");
    let (first, second) = (stage.open().await, stage.open().await);
    stage
        .change_row(&second, |row| {
            row.agent_instance = Set(Some(instance("work").to_string()));
        })
        .await;
    // Both fail at the same moment; only the default account is out.
    let default = stage.accounts().view(&default_instance()).binding;
    let work = stage.accounts().view(&instance("work")).binding;
    stage.script(|script| {
        script.confirmations.insert(
            default.clone(),
            Exhaustion::Exhausted {
                until: Some(*RESET),
            },
        );
        script
            .confirmations
            .insert(work.clone(), Exhaustion::Available);
    });
    for live in [&first, &second] {
        live.plays(&default_instance(), [Play::Fail(throttled.clone())]);
    }
    tokio::join!(stage.send(&first, "one"), stage.send(&second, "two"));
    first.settled(1).await;
    second.settled(1).await;

    assert_eq!(first.completed(), [(2, None)]);
    // Throttling after all: it goes out as it was, with nothing to explain.
    assert_eq!(second.completed(), [(1, Some(throttled))]);
    assert!(reasons(&second).is_empty());
    assert_eq!(stage.moves().len(), 1);
    assert_eq!(stage.moves()[0].conversation_id, first.conversation_id);
    // The confirmed limit is on the account it was confirmed for.
    assert!(stage.accounts().is_exhausted(&default_instance()));
    assert!(!stage.accounts().is_exhausted(&instance("work")));
    let mut confirmed = Vec::new();
    stage.script(|script| confirmed = script.confirmed.clone());
    assert_eq!(confirmed.len(), 2);
    assert!(confirmed.contains(&default) && confirmed.contains(&work));
}

#[tokio::test]
async fn a_confirmation_that_never_comes_is_not_waited_for() {
    let stage = Stage::new(&["work"]).await;
    stage.script(|script| script.confirmation_hangs = true);
    let throttled = Failure::new(FailureClass::RateLimited, "429");
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Fail(throttled.clone())]);
    stage.send(&live, "fix it").await;
    until(|| {
        let mut asked = 0;
        stage.script(|script| asked = script.confirmed.len());
        asked == 1
    })
    .await;

    tokio::time::pause();
    tokio::time::advance(CONFIRM_TIMEOUT / 2).await;
    tokio::task::yield_now().await;
    assert!(live.completed().is_empty());
    tokio::time::advance(CONFIRM_TIMEOUT).await;
    tokio::time::resume();
    live.settled(1).await;
    assert_eq!(live.completed(), [(1, Some(throttled))]);
    assert!(stage.moves().is_empty());
}

#[tokio::test]
async fn a_model_that_cannot_be_matched_is_never_changed() {
    let unresolved = ModelInUse {
        model_id: None,
        context_window: Some(200_000),
    };
    let resolved = ModelInUse {
        model_id: Some(MODEL.to_owned()),
        context_window: Some(200_000),
    };
    for (model, offered) in [
        // An alias nobody resolved, on either side.
        (unresolved, model_choice(Some(MODEL))),
        (resolved.clone(), model_choice(None)),
        // Another snapshot of the same model.
        (resolved, model_choice(Some("claude-opus-5-5-20260901"))),
    ] {
        let stage = Stage::new(&["work"]).await;
        let named = model.model_id.clone();
        stage.script(|script| script.model = model);
        stage.accounts().offer(&instance("work"), vec![offered]);
        let live = stage.open().await;
        live.plays(&default_instance(), [Play::Limit]);
        stage.send(&live, "fix it").await;

        let failure = stage.accounts().limit(&default_instance());
        assert_failed_in_place(&stage, &live, &failure).await;
        assert!(stage.moves().is_empty());
        assert_eq!(reasons(&live), ["no_model"]);
        let told = live.notices(NoticeCode::AccountNotSwitched);
        assert_eq!(told[0].get("model"), named.as_ref());
    }
}

#[tokio::test]
async fn an_account_that_is_out_too_passes_the_turn_on() {
    let stage = Stage::new(&["work", "spare"]).await;
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    live.plays(&instance("work"), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;

    assert_eq!(live.completed(), [(3, None)]);
    let to: Vec<AgentInstanceId> = stage.moves().into_iter().map(|moved| moved.to).collect();
    assert_eq!(to, [instance("work"), instance("spare")]);
    assert_eq!(
        stage.moves()[1].opts.expected_turn,
        Some(attempt(&turn, 2))
    );

    // A success ends the episode, but not the limits: nowhere is left.
    live.plays(&instance("spare"), [Play::Limit]);
    stage.send(&live, "and this").await;
    live.settled(2).await;
    calm().await;
    assert_eq!(stage.moves().len(), 2);
    assert_eq!(reasons(&live), ["all_exhausted"]);
    assert_eq!(
        live.notices(NoticeCode::AccountNotSwitched)[0]["earliest_reset"],
        RESET.to_rfc3339()
    );
}

#[tokio::test]
async fn a_conversation_the_user_keeps_in_place_stays() {
    for (pinned, reason) in [(true, "pinned"), (false, "archived")] {
        let stage = Stage::new(&["work"]).await;
        let live = stage.open().await;
        stage
            .change_row(&live, |row| {
                if pinned {
                    row.instance_pinned = Set(true);
                } else {
                    row.deleted_at = Set(Some(chrono::Utc::now()));
                }
            })
            .await;
        live.plays(&default_instance(), [Play::Limit]);
        stage.send(&live, "fix it").await;
        let failure = stage.accounts().limit(&default_instance());
        assert_failed_in_place(&stage, &live, &failure).await;
        assert!(stage.moves().is_empty());
        assert_eq!(reasons(&live), [reason]);
    }
}

#[tokio::test]
async fn a_move_that_fails_lets_the_original_failure_out_once() {
    let broken = MoveError::Failed {
        message: "disk full".to_owned(),
    };
    for moving in [
        Moving::Refused(MoveError::Stale),
        Moving::FailsToOpen(broken.clone()),
        Moving::Refused(broken),
    ] {
        let stage = Stage::new(&["work"]).await;
        stage.script(|script| script.moving = moving.clone());
        let live = stage.open().await;
        live.plays(&default_instance(), [Play::Limit]);
        stage.send(&live, "fix it").await;

        let failure = stage.accounts().limit(&default_instance());
        assert_failed_in_place(&stage, &live, &failure).await;
        assert_eq!(stage.moves().len(), 1, "{moving:?}");
        assert_eq!(reasons(&live), ["move_failed"]);
        assert_eq!(
            live.relay_states(),
            [Some(RelayState::Moving), Some(RelayState::Failed), None]
        );
        // The conversation goes on where it was.
        stage.send(&live, "again").await;
        live.settled(2).await;
        assert_eq!(live.completed()[1], (1, None));
    }
}

#[tokio::test]
async fn an_account_that_does_not_open_passes_the_turn_on() {
    let stage = Stage::new(&["work", "spare"]).await;
    let broken = MoveError::Failed {
        message: "disk full".to_owned(),
    };
    stage.script(|script| {
        script
            .moving_to
            .insert(instance("work"), Moving::FailsToOpen(broken));
    });
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    until(|| live.relay_states().last() == Some(&None)).await;

    assert_eq!(live.completed(), [(2, None)]);
    let moves = stage.moves();
    let to: Vec<_> = moves.iter().map(|moved| moved.to.clone()).collect();
    assert_eq!(to, [instance("work"), instance("spare")]);
    // Nothing went to the first one: it is the same attempt.
    assert!(moves
        .iter()
        .all(|moved| moved.opts.expected_turn.as_ref() == Some(&turn)));
    assert_eq!(live.sent().len(), 2);
    assert_eq!(stage.stored_on(&live).await, instance("spare"));
    // Only what came of it is told.
    assert!(reasons(&live).is_empty());
    let switched = live.notices(NoticeCode::AccountSwitched);
    assert_eq!(switched.len(), 1);
    assert_eq!(switched[0]["to"], instance("spare").to_string());
}

#[tokio::test]
async fn when_no_account_opens_the_last_reason_is_told_once() {
    // Every one, or as many as an episode may try.
    for (backups, tries) in [
        (&["a", "b"][..], 2),
        (&["a", "b", "c", "d"][..], super::policy::MAX_HOPS as usize),
    ] {
        let stage = Stage::new(backups).await;
        for slug in backups {
            let error = MoveError::Failed {
                message: format!("{slug} is broken"),
            };
            stage.script(|script| {
                script
                    .moving_to
                    .insert(instance(slug), Moving::FailsToOpen(error));
            });
        }
        let live = stage.open().await;
        live.plays(&default_instance(), [Play::Limit]);
        stage.send(&live, "fix it").await;
        let failure = stage.accounts().limit(&default_instance());
        assert_failed_in_place(&stage, &live, &failure).await;
        assert_eq!(stage.moves().len(), tries);
        assert_eq!(reasons(&live), ["move_failed"]);
        let told = live.notices(NoticeCode::AccountNotSwitched)[0]["error"].clone();
        let last = format!("{} is broken", backups[tries - 1]);
        assert!(told.contains(&last), "{told}");
        assert!(live.notices(NoticeCode::AccountSwitched).is_empty());
    }
}

#[tokio::test]
async fn a_search_ends_with_the_turn_or_the_offer() {
    // The conversation isn't what it was: no other account changes that.
    let stage = Stage::new(&["work", "spare"]).await;
    stage.script(|script| script.moving = Moving::Refused(MoveError::Stale));
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    let failure = stage.accounts().limit(&default_instance());
    assert_failed_in_place(&stage, &live, &failure).await;
    assert_eq!(stage.moves().len(), 1);

    // Stopped while the first account is tried.
    let stage = Stage::new(&["work", "spare"]).await;
    stage.script(|script| {
        script.moving = Moving::FailsToOpen(MoveError::Failed {
            message: "disk full".to_owned(),
        });
    });
    stage.hold_moves();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    until(|| stage.moves().len() == 1).await;
    live.turns.request_cancel(None);
    stage.let_a_move_go();
    until(|| live.relay_states().last() == Some(&None)).await;
    calm().await;
    assert_eq!(live.completed(), [(1, None)]);
    assert_eq!(stage.moves().len(), 1);
    assert!(reasons(&live).is_empty());
}

#[tokio::test]
async fn a_plan_the_engine_refuses_never_starts() {
    let stage = Stage::new(&["work"]).await;
    stage.script(|script| {
        script.plan = MovePlan::Refuse {
            reason: RefuseReason::CodegTranscript,
        };
    });
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    let failure = stage.accounts().limit(&default_instance());
    assert_failed_in_place(&stage, &live, &failure).await;
    assert!(stage.moves().is_empty());
    assert_eq!(reasons(&live), ["move_failed"]);
    assert!(live.relay_states().is_empty());
}

#[tokio::test]
async fn a_relay_that_breaks_still_ends_the_turn() {
    let stage = Stage::new(&["work"]).await;
    stage.script(|script| script.moving = Moving::Panics);
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    let failure = stage.accounts().limit(&default_instance());
    assert_failed_in_place(&stage, &live, &failure).await;
}

#[tokio::test]
async fn a_turn_stopped_while_its_conversation_moves_is_not_carried_on() {
    let stage = Stage::new(&["work"]).await;
    stage.hold_moves();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    until(|| stage.moves().len() == 1).await;
    // The turn just takes longer meanwhile.
    assert!(live.completed().is_empty());
    assert!(live.turns.status().waiting_on_limit());

    assert_eq!(live.turns.request_cancel(None), Some(turn));
    live.settled(1).await;
    stage.let_a_move_go();
    until(|| live.relay_states().last() == Some(&None)).await;
    calm().await;
    assert_eq!(live.completed(), [(1, None)]);
    let last = live.turns.status().last_terminal.unwrap();
    assert_eq!(last.outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(live.sent().len(), 1);
}

#[tokio::test]
async fn a_process_that_exits_during_the_relay_ends_the_turn_once() {
    let stage = Stage::new(&["work"]).await;
    stage.hold_moves();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    until(|| stage.moves().len() == 1).await;
    live.exit();
    live.settled(1).await;
    stage.let_a_move_go();
    calm().await;

    // The limit is why it ended, and nobody who heard so sees it come back.
    let failure = stage.accounts().limit(&default_instance());
    assert_eq!(live.completed(), [(1, Some(failure))]);
    assert_eq!(live.sent().len(), 1);
    assert_eq!(live.turns.current(), None);
}

#[tokio::test]
async fn after_a_restart_nothing_of_a_relay_is_left() {
    let stage = Stage::new(&["work"]).await;
    stage.hold_moves();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    until(|| stage.moves().len() == 1).await;
    assert_eq!(
        stage.relay.model_for(live.conversation_id).as_deref(),
        Some("opus")
    );

    // The next process: the database, no connection, no memory.
    stage.disconnect(&live);
    let relay = LimitRelay::new(
        stage.db.conn.clone(),
        EventEmitter::Noop,
        Arc::clone(&stage.runtime) as Arc<dyn super::RelayRuntime>,
    );
    assert_eq!(relay.model_for(live.conversation_id), None);
    assert_eq!(relay.send_handoff(live.conversation_id, HANDOFF).await, None);
    assert_eq!(
        relay
            .continue_failed_turn(live.conversation_id, &instance("work"), &turn)
            .await,
        Err(MoveError::Stale)
    );
    assert_eq!(stage.stored_on(&live).await, default_instance());
}

#[tokio::test]
async fn a_fresh_session_gets_the_handoff_and_the_turn() {
    let stage = Stage::new(&["work"]).await;
    stage.moves_start_fresh();
    // The agent took the message and never answered it.
    stage.script(|script| script.output = false);
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;

    assert_eq!(live.completed(), [(2, None)]);
    let sent = live.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].0, instance("work"));
    assert_eq!(sent[1].1.turn, attempt(&turn, 2));
    assert_eq!(sent[1].1.input, [text(HANDOFF), text("fix it")].concat());
    // What the engine looks for in the new session's store.
    assert_eq!(
        stage.moves()[0].opts.first_message.as_deref(),
        Some("fix it")
    );
    assert_eq!(stage.stored_on(&live).await, instance("work"));
}

#[tokio::test]
async fn a_fresh_session_that_refuses_its_first_message_changes_nothing() {
    let stage = Stage::new(&["work"]).await;
    stage.moves_start_fresh();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let refused = Failure::new(FailureClass::Auth, "signed out");
    live.plays(&instance("work"), [Play::Reject(refused)]);
    stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;

    // The turn ends for the reason it had, not for the other account's.
    let failure = stage.accounts().limit(&default_instance());
    assert_eq!(live.completed(), [(2, Some(failure))]);
    assert_eq!(reasons(&live), ["move_failed"]);
    assert_eq!(stage.stored_on(&live).await, default_instance());
}

#[tokio::test]
async fn a_first_message_refused_goes_to_the_next_account_one_unanswered_does_not() {
    let stage = Stage::new(&["work", "spare"]).await;
    stage.moves_start_fresh();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    // It is out as well, and says so at once.
    let limit = stage.accounts().limit(&instance("work"));
    live.plays(&instance("work"), [Play::Reject(limit)]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;
    assert_eq!(live.completed(), [(3, None)]);
    let sent = live.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].0, instance("spare"));
    assert_eq!(sent[2].1.turn, attempt(&turn, 3));
    assert_eq!(sent[2].1.input, sent[1].1.input);
    assert!(stage.accounts().is_exhausted(&instance("work")));

    let stage = Stage::new(&["work", "spare"]).await;
    stage.moves_start_fresh();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    live.plays(&instance("work"), [Play::Silent]);
    stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;
    // It may be at work on it: nobody else gets the message.
    let failure = stage.accounts().limit(&default_instance());
    assert_eq!(live.completed(), [(2, Some(failure))]);
    assert_eq!(stage.moves().len(), 1);
    assert_eq!(reasons(&live), ["unconfirmed"]);
}

#[tokio::test]
async fn a_history_the_account_cannot_read_becomes_a_fresh_session_there() {
    let stage = Stage::new(&["work"]).await;
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let unreadable = Failure {
        history_incompatible: true,
        ..Failure::new(FailureClass::Request, "invalid_encrypted_content")
    };
    live.plays(&instance("work"), [Play::Fail(unreadable)]);
    stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;

    assert_eq!(live.completed(), [(3, None)]);
    let sent = live.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].0, instance("work"));
    assert_eq!(
        sent[2].1.input,
        [text(HANDOFF), text(CONTINUATION_MESSAGE)].concat()
    );
    assert_eq!(stage.moves().len(), 2);
}

#[tokio::test]
async fn what_may_have_got_lost_is_never_sent_for_an_unattended_run() {
    let stage = Stage::new(&["work"]).await;
    stage.script(|script| {
        script.recorded = None;
        script.output = false;
    });
    let live = stage.open_as(true).await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    let failure = stage.accounts().limit(&default_instance());
    assert_failed_in_place(&stage, &live, &failure).await;
    assert!(stage.moves().is_empty());
    assert_eq!(reasons(&live), ["unconfirmed"]);
}

#[tokio::test]
async fn an_unconfirmed_message_leaves_the_next_step_to_the_user() {
    let stage = Stage::new(&["work"]).await;
    stage.script(|script| {
        script.recorded = Some(false);
        script.output = false;
    });
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;

    // Moved, but nothing was sent on the user's behalf.
    let failure = stage.accounts().limit(&default_instance());
    assert_eq!(live.completed(), [(1, Some(failure))]);
    assert_eq!(live.sent().len(), 1);
    assert_eq!(stage.stored_on(&live).await, instance("work"));
    // The turn may still be continued: it is the last one, and the move came
    // before its end.
    assert_eq!(
        live.turns.status().last_terminal.map(|last| last.turn),
        Some(turn)
    );
}

#[tokio::test]
async fn a_rejected_message_goes_again_as_the_same_one() {
    let stage = Stage::new(&["work"]).await;
    let live = stage.open().await;
    let failure = stage.accounts().limit(&default_instance());
    live.plays(&default_instance(), [Play::Reject(failure)]);
    stage.send(&live, "fix it").await;
    live.settled(1).await;
    assert_eq!(live.completed(), [(2, None)]);
    let sent = live.sent();
    assert_eq!(sent[1].1.input, text("fix it"));
    assert_eq!(sent[1].1.op_id, sent[0].1.op_id);
}

#[tokio::test]
async fn a_parked_turn_moves_or_goes_on_waiting() {
    let stage = Stage::new(&["work"]).await;
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Park]);
    stage.send(&live, "fix it").await;
    live.settled(1).await;
    assert_eq!(live.completed(), [(2, None)]);

    let stage = Stage::new(&[]).await;
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Park]);
    let turn = stage.send(&live, "fix it").await;
    until(|| reasons(&live) == ["no_backup"]).await;
    calm().await;
    assert!(live.completed().is_empty());
    assert_eq!(live.turns.current(), Some(turn));
    assert!(live.turns.status().waiting_on_limit());
}

// ── By hand ─────────────────────────────────────────────────────────────

/// A turn that failed on the default account's limit, with switching off.
async fn failed_turn(stage: &Stage) -> (Arc<FakeLive>, TurnRef) {
    stage.switch_automatically(false).await;
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    let turn = stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;
    (live, turn)
}

#[tokio::test]
async fn the_user_continues_a_failed_turn_once() {
    let stage = Stage::new(&["work"]).await;
    let (live, turn) = failed_turn(&stage).await;
    let id = live.conversation_id;
    let work = instance("work");
    let outcome = stage.relay.continue_failed_turn(id, &work, &turn).await;
    assert!(!outcome.unwrap().pending);
    live.settled(2).await;

    let failure = stage.accounts().limit(&default_instance());
    assert_eq!(live.completed(), [(1, Some(failure)), (2, None)]);
    let sent = live.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].1.turn, attempt(&turn, 2));
    // Never as a new message: the history holds it.
    assert_eq!(sent[1].1.input, text(CONTINUATION_MESSAGE));
    let moves = stage.moves();
    assert_eq!(moves[0].opts.reason, MoveReason::UsageLimitManual);
    assert_eq!(moves[0].opts.actor, MoveActor::Interactive);
    until(|| live.relay_states().last() == Some(&None)).await;

    // The card is used up.
    for stale in [turn.clone(), attempt(&turn, 2)] {
        let again = stage.relay.continue_failed_turn(id, &work, &stale).await;
        assert!(again.is_err(), "{again:?}");
    }
    assert_eq!(stage.moves().len(), 1);
}

#[tokio::test]
async fn two_clicks_continue_the_turn_once() {
    let stage = Stage::new(&["work", "spare"]).await;
    let (live, turn) = failed_turn(&stage).await;
    live.plays(&instance("work"), [Play::Work]);
    live.plays(&instance("spare"), [Play::Work]);
    let (work, spare) = (instance("work"), instance("spare"));
    let id = live.conversation_id;
    let (one, two) = tokio::join!(
        stage.relay.continue_failed_turn(id, &work, &turn),
        stage.relay.continue_failed_turn(id, &spare, &turn),
    );
    assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
    assert_eq!(one.and(two), Err(MoveError::Stale));
    assert_eq!(stage.moves().len(), 1);
    assert_eq!(live.sent().len(), 2);
}

#[tokio::test]
async fn a_stale_card_is_refused() {
    let stage = Stage::new(&["work"]).await;
    let (live, turn) = failed_turn(&stage).await;
    let id = live.conversation_id;
    let work = instance("work");
    // Another attempt of the turn.
    assert_eq!(
        stage
            .relay
            .continue_failed_turn(id, &work, &attempt(&turn, 2))
            .await,
        Err(MoveError::Stale)
    );
    // The conversation moved since.
    stage
        .runtime
        .add_move_row(id, &default_instance(), &work, MoveStatus::Committed)
        .await;
    assert_eq!(
        stage.relay.continue_failed_turn(id, &work, &turn).await,
        Err(MoveError::Stale)
    );

    // Another turn ran since.
    let (live, turn) = failed_turn(&stage).await;
    let id = live.conversation_id;
    let later = stage.send(&live, "never mind").await;
    live.settled(2).await;
    assert_eq!(
        stage.relay.continue_failed_turn(id, &work, &turn).await,
        Err(MoveError::Stale)
    );
    // And that one didn't fail.
    assert_eq!(
        stage.relay.continue_failed_turn(id, &work, &later).await,
        Err(MoveError::Refused {
            reason: RefuseReason::Other
        })
    );
    assert!(stage.moves().is_empty());
}

#[tokio::test]
async fn a_continuation_that_cannot_move_leaves_the_failure_as_it_was() {
    let stage = Stage::new(&["work"]).await;
    let (live, turn) = failed_turn(&stage).await;
    let id = live.conversation_id;
    let error = MoveError::Failed {
        message: "disk full".to_owned(),
    };
    stage.script(|script| script.moving = Moving::FailsToOpen(error.clone()));
    let work = instance("work");
    assert_eq!(
        stage.relay.continue_failed_turn(id, &work, &turn).await,
        Err(error)
    );
    assert_eq!(live.completed().len(), 1);
    assert_eq!(
        live.relay_states(),
        [Some(RelayState::Moving), Some(RelayState::Failed), None]
    );

    // The card still works once it can.
    stage.script(|script| script.moving = Moving::Works);
    assert!(stage
        .relay
        .continue_failed_turn(id, &work, &turn)
        .await
        .is_ok());
    live.settled(2).await;
}

#[tokio::test]
async fn a_history_the_users_choice_cannot_read_is_explained() {
    let stage = Stage::new(&["work"]).await;
    let (live, turn) = failed_turn(&stage).await;
    let unreadable = Failure {
        history_incompatible: true,
        ..Failure::new(FailureClass::Request, "invalid_encrypted_content")
    };
    live.plays(&instance("work"), [Play::Fail(unreadable.clone())]);
    stage
        .relay
        .continue_failed_turn(live.conversation_id, &instance("work"), &turn)
        .await
        .unwrap();
    live.settled(2).await;
    calm().await;

    // It ends for what happened there, and nothing starts over unasked.
    assert_eq!(live.completed()[1], (2, Some(unreadable)));
    assert_eq!(stage.moves().len(), 1);
    assert_eq!(live.sent().len(), 2);
    let told = live.notices(NoticeCode::HistoryUnreadable);
    assert_eq!(told.len(), 1, "told once, though the turn settled on it too");
    assert_eq!(told[0]["instance"], instance("work").to_string());
    assert!(!told[0].contains_key("fresh_ready"));
    // What "start a new session here" is asked for.
    assert_eq!(told[0]["turn_id"], turn.turn_id.to_string());
    assert_eq!(told[0]["attempt"], "2");
    assert!(reasons(&live).is_empty());
}

#[tokio::test]
async fn the_first_turn_after_a_menu_move_is_looked_at_as_well() {
    let stage = Stage::new(&["work"]).await;
    let live = stage.open().await;
    let unreadable = Failure {
        history_incompatible: true,
        ..Failure::new(FailureClass::Request, "invalid_encrypted_content")
    };
    // Nothing moved: the failure is only what it is.
    live.plays(&default_instance(), [Play::Fail(unreadable.clone())]);
    stage.send(&live, "fix it").await;
    live.settled(1).await;
    calm().await;
    assert!(live.notices(NoticeCode::HistoryUnreadable).is_empty());

    stage
        .runtime
        .continue_under(
            live.conversation_id,
            &instance("work"),
            MoveOpts::manual(true),
        )
        .await
        .unwrap();
    live.plays(&instance("work"), [Play::Fail(unreadable.clone())]);
    stage.send(&live, "fix it").await;
    live.settled(2).await;
    until(|| live.notices(NoticeCode::HistoryUnreadable).len() == 1).await;
    calm().await;
    let told = live.notices(NoticeCode::HistoryUnreadable);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["instance"], instance("work").to_string());
    assert_eq!(live.completed()[1], (1, Some(unreadable)));
    assert_eq!(live.sent().len(), 2, "nothing goes out unasked");
}

// ── After a turn ────────────────────────────────────────────────────────

/// A turn that went on on `work` and succeeded, its cleanup still held.
async fn settled_and_held(stage: &Stage) -> Arc<FakeLive> {
    stage.hold_moves();
    let live = stage.open().await;
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "fix it").await;
    until(|| stage.moves().len() == 1).await;
    stage.hold_lookups();
    stage.let_a_move_go();
    live.settled(1).await;
    until(|| stage.held_lookups() == 1).await;
    live
}

#[tokio::test]
async fn a_late_cleanup_leaves_a_later_turns_relay_alone() {
    let stage = Stage::new(&["work", "spare"]).await;
    let live = settled_and_held(&stage).await;
    let held = stage.stop_holding_lookups();
    live.plays(&instance("work"), [Play::Limit]);
    live.plays(&instance("spare"), [Play::Work]);
    stage.send(&live, "and this").await;
    until(|| stage.moves().len() == 2).await;
    stage.let_a_move_go();
    until(|| live.sent().len() == 4).await;
    let shown = live.relay_states();
    assert_eq!(shown.last(), Some(&Some(RelayState::Done)));

    drop(held);
    calm().await;
    assert_eq!(live.relay_states(), shown);
}

#[tokio::test]
async fn an_episode_ends_with_its_turn_when_the_connection_is_gone_too() {
    let stage = Stage::new(&["work"]).await;
    let live = settled_and_held(&stage).await;
    stage.disconnect(&live);
    drop(stage.stop_holding_lookups());
    calm().await;

    // The conversation is back on the first account, on a new connection:
    // `work` can take it again.
    stage
        .change_row(&live, |row| row.agent_instance = Set(None))
        .await;
    let live = stage.connect(live.conversation_id, false);
    live.plays(&default_instance(), [Play::Limit]);
    stage.send(&live, "and this").await;
    until(|| stage.moves().len() == 2).await;
    stage.let_a_move_go();
    live.settled(1).await;
    assert_eq!(live.completed(), [(2, None)]);
    assert_eq!(stage.stored_on(&live).await, instance("work"));
}

// ── Before a launch ─────────────────────────────────────────────────────

fn launch(unattended: bool) -> LaunchCheck {
    LaunchCheck {
        conversation_id: None,
        instance: default_instance(),
        model: ModelInUse {
            model_id: Some(MODEL.to_owned()),
            context_window: Some(200_000),
        },
        provider: None,
        unattended,
    }
}

#[tokio::test]
async fn an_unattended_launch_on_an_exhausted_account_fails_at_once() {
    let stage = Stage::new(&["work"]).await;
    stage.switch_automatically(false).await;
    assert_eq!(
        stage.relay.preflight(&launch(true)).await,
        Preflight::Launch
    );
    stage.accounts().exhaust(&default_instance());

    let Preflight::Refuse(failure) = stage.relay.preflight(&launch(true)).await else {
        panic!("it was launched");
    };
    assert_eq!(failure.class, FailureClass::UsageLimit);
    assert_eq!(failure.native_code.as_deref(), Some(LATCHED_USAGE_LIMIT));
    assert_eq!(failure.reset_at, Some(*RESET));
    // It is no new hit, which would keep the latch closed.
    assert_eq!(failure.limit, None);
    // A person sees for themselves.
    assert_eq!(
        stage.relay.preflight(&launch(false)).await,
        Preflight::Launch
    );
}

#[tokio::test]
async fn a_launch_goes_to_an_account_with_room_when_switching_is_on() {
    let stage = Stage::new(&["work"]).await;
    stage.accounts().exhaust(&default_instance());
    let goes_to_work = |answer: Preflight| {
        let Preflight::LaunchOn {
            instance: to,
            model,
            failure,
        } = answer
        else {
            panic!("it stays: {answer:?}");
        };
        assert_eq!((to, model.as_str()), (instance("work"), "opus"));
        assert_eq!(failure.reset_at, Some(*RESET));
    };
    for unattended in [true, false] {
        goes_to_work(stage.relay.preflight(&launch(unattended)).await);
    }

    // A conversation that stays where it is does so here too.
    let live = stage.open().await;
    let of_conversation = LaunchCheck {
        conversation_id: Some(live.conversation_id),
        ..launch(true)
    };
    goes_to_work(stage.relay.preflight(&of_conversation).await);
    stage
        .change_row(&live, |row| row.instance_pinned = Set(true))
        .await;
    assert!(matches!(
        stage.relay.preflight(&of_conversation).await,
        Preflight::Refuse(_)
    ));

    // Nor does one go to an account that needs signing in.
    stage.accounts().change(&instance("work"), |account| {
        account.state = AccountState::NeedsSignIn;
    });
    assert!(matches!(
        stage.relay.preflight(&launch(true)).await,
        Preflight::Refuse(_)
    ));
}

#[tokio::test]
async fn a_conversation_goes_to_the_other_account_before_its_prompt() {
    let stage = Stage::new(&["work"]).await;
    let live = stage.open().await;
    stage.accounts().exhaust(&default_instance());
    let check = LaunchCheck {
        conversation_id: Some(live.conversation_id),
        ..launch(false)
    };
    let Preflight::LaunchOn {
        instance: to,
        model,
        failure,
    } = stage.relay.preflight(&check).await
    else {
        panic!("another account can take it");
    };
    let ahead = || {
        stage
            .relay
            .move_ahead(live.conversation_id, &check, &to, model.clone(), failure.clone())
    };
    let outcome = ahead().await.unwrap();
    assert!(!outcome.pending);
    let moved = stage.moves().remove(0);
    assert_eq!(moved.opts.reason, MoveReason::UsageLimitAuto);
    assert_eq!(moved.opts.first_message, None);
    assert_eq!(moved.model.as_deref(), Some("opus"));
    assert_eq!(stage.relay.model_for(live.conversation_id), None, "over");
    assert_eq!(live.notices(NoticeCode::AccountSwitched).len(), 1);
    assert_eq!(stage.stored_on(&live).await, instance("work"));
    // The offer is used up.
    assert_eq!(ahead().await, Err(MoveError::Stale));

    stage.send(&live, "fix it").await;
    live.settled(1).await;
    assert_eq!(live.sent()[0].0, instance("work"));
}
