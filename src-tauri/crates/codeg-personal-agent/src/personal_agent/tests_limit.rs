//! An assistant whose turn waits for a usage limit to reset, on a connection
//! a fake agent runs: what the owner writes meanwhile.

use codeg_acp::driver::fake::{FakeCommand, FakeStep};
use codeg_acp::driver::shell::on_fake::HostedOnFake;
use codeg_acp::driver::{TurnHold, TurnRef};
use codeg_protocol::agent::{Failure, FailureClass, StopReason};

use super::*;
use crate::acp::feedback::NativeSteering;

/// A live connection of the assistant on `seg`, run by a fake agent that
/// takes input into its running turn.
async fn hosted_connection(engine: &PersonalAgentEngine, seg: i32, conn: &str) -> HostedOnFake {
    let (commands, state) = live_connection(engine, seg, conn).await;
    let hosted = HostedOnFake::start(commands, Arc::clone(&state), EventEmitter::Noop).await;
    hosted.register();
    // Not before the state has what its opening told.
    hosted.told().await;
    state.write().await.native_steering = Some(NativeSteering::SessionSteering);
    hosted
}

/// The turn in flight reaches a usage limit, and waits for it to reset.
async fn reaches_limit(hosted: &HostedOnFake) -> TurnRef {
    let turn = hosted.turn().await;
    let failure = Failure::new(FailureClass::UsageLimit, "You've hit your limit");
    hosted
        .driver
        .play(vec![FakeStep::Hold(turn.clone(), Some(TurnHold::UsageLimit { failure }))])
        .await;
    hosted.told().await;
    turn
}

/// Hand the engine what its connection told after `seen`, and move `seen`.
async fn hear(engine: &Arc<PersonalAgentEngine>, hosted: &HostedOnFake, seen: &mut u64) {
    for env in hosted.told().await {
        if env.seq > *seen {
            *seen = env.seq;
            engine.on_event(&env).await;
        }
    }
}

/// A turn that waits takes nothing in: the owner's message stays in the
/// queue, goes out as the next delivery once the turn is over, and gets a
/// reply of its own.
#[tokio::test]
async fn a_message_sent_while_the_turn_waits_for_a_limit_goes_next_and_is_answered() {
    let (engine, _tmp) = configured().await;
    let seg = open_segment(&engine).await;
    let hosted = hosted_connection(&engine, seg, "limit-next").await;
    let mut seen = 0;
    let first = engine.send_owner_message("first".into(), Vec::new(), None).await.unwrap();
    engine.pump().await;
    let turn = reaches_limit(&hosted).await;

    let second = engine.send_owner_message("second".into(), Vec::new(), None).await.unwrap();
    assert_eq!(second.status, Some(OwnerStatus::Queued), "the waiting turn does not have it");
    assert!(!engine.preempting_for_test().await, "nor is it stopped");

    // The limit reset: the turn goes on to its end.
    hosted.driver.play(vec![FakeStep::Hold(turn, None)]).await;
    hosted.finish_turn("The first answer.", StopReason::EndTurn, None).await;
    hear(&engine, &hosted, &mut seen).await;
    engine.pump().await;
    hosted.finish_turn("The second answer.", StopReason::EndTurn, None).await;
    hear(&engine, &hosted, &mut seen).await;

    for (row, answer) in [(first.id, "The first answer."), (second.id, "The second answer.")] {
        let row = svc::get_row(&engine.db.conn, row).await.unwrap().unwrap();
        assert_eq!(row.status, Some(OwnerStatus::Answered), "{answer}");
        let reply = reply_of(&engine, row.batch_id.unwrap()).await;
        assert_eq!(reply.body, answer);
    }
    let steered = |c: &FakeCommand| matches!(c, FakeCommand::Steer(_));
    assert!(!hosted.driver.commands().iter().any(steered));
}

/// Guidance for work whose turn waits is not put into that turn either: the
/// turn is stopped and the guidance is the next one.
#[tokio::test]
async fn guidance_for_work_that_waits_for_a_limit_goes_as_its_next_turn() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, _) = guide_tests::running_round(&engine, &tmp, "limit-guide").await;
    st.write().await.native_steering = Some(NativeSteering::SessionSteering);
    // How its connection's turn is doing, as its host tells it.
    let host = crate::acp::manager::ConnectionManager::new();
    let commands = host
        .insert_test_connection_live("limit-guide", AgentType::ClaudeCode, None, EventEmitter::Noop)
        .await;
    let hosted = HostedOnFake::start(
        commands,
        host.get_state("limit-guide").await.unwrap(),
        EventEmitter::Noop,
    )
    .await;
    hosted.register();
    let blocks = vec![crate::acp::types::PromptInputBlock::Text { text: "build it".into() }];
    host.send_prompt("limit-guide", blocks, crate::acp::prompt_admission::PromptSource::user())
        .await
        .unwrap();
    reaches_limit(&hosted).await;

    owner_turn(&engine, "limit-guide-owner").await;
    let guiding = guide_tests::spawn_followup(&engine, id, "use the v2 API instead");
    let n = guide_tests::cancel_aimed_at(&mut rx).await;
    st.write().await.cancel_applied_for_turn = Some(n);
    emit(&engine, &st, "limit-guide", turn_complete("cancelled"), true).await;
    let out = guiding.await.unwrap();
    assert!(out.ok, "{}", out.text);
    assert!(out.text.contains("next turn"), "{}", out.text);
    let (text, ..) = take_followup(&mut rx);
    assert!(text.contains("use the v2 API instead"), "{text}");
}
