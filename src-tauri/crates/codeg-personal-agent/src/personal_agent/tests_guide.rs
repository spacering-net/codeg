//! Guidance for an assistant's own running work (`super::super::guide`):
//! steered into the running turn, or the turn stopped and the guidance sent
//! as its next one — and refused, saying where the work is now, when the
//! work moved under it.

use super::*;
use crate::acp::session_state::PendingUserMessage;
use crate::personal_agent::dispatch::FollowupAuth;
use crate::personal_agent::guide::PA_GUIDE_HEAD;
use crate::personal_agent::ledger::{self, FollowupDelivery, SendTarget};

/// A session dispatch whose round runs on live connection `conn`: sent as a
/// follow-up (its prompt under its operation's id), confirmed, its turn
/// running. Its id, the connection's channel and state, and the round's
/// operation.
async fn running_round(
    engine: &Arc<PersonalAgentEngine>,
    tmp: &tempfile::TempDir,
    conn: &str,
) -> (i32, tokio::sync::mpsc::Receiver<ConnectionCommand>, State, String) {
    let (id, mut rx, st, _) = live_session_dispatch(engine, tmp, conn, DispatchState::Completed).await;
    owner_turn(engine, &format!("pa-{conn}")).await;
    let out = call(engine, "dispatch_followup", json!({ "dispatch_id": id, "message": "build it" })).await;
    assert!(out.ok, "{}", out.text);
    let round = round_op(engine, id).await.op_id.unwrap();
    let (_, _, message_id, receipt) = take_followup(&mut rx);
    assert_eq!(message_id.as_deref(), Some(round.as_str()));
    receipt.attempted().await.unwrap();
    receipt.received(ReceiptVia::UserMessageEcho).await;
    {
        let mut s = st.write().await;
        s.turn_in_flight = true;
        s.pending_user_message = Some(PendingUserMessage {
            message_id: round.clone(),
            blocks: Vec::new(),
        });
    }
    assert_eq!(dispatch_state(engine, id).await.state, DispatchState::Running);
    (id, rx, st, round)
}

/// The turn count the engine's stop was aimed at.
async fn cancel_aimed_at(rx: &mut tokio::sync::mpsc::Receiver<ConnectionCommand>) -> u64 {
    for _ in 0..300 {
        match rx.try_recv() {
            Ok(ConnectionCommand::CancelTurn { expect_turns_completed }) => return expect_turns_completed,
            Ok(ConnectionCommand::Cancel | ConnectionCommand::StopWork) => panic!("an unaimed stop"),
            Ok(_) => continue,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
        }
    }
    panic!("the running turn was never stopped");
}

/// `dispatch_followup` on its own task, as the brain's call is: it waits for
/// the turn it stops.
fn spawn_followup(
    engine: &Arc<PersonalAgentEngine>,
    id: i32,
    message: &str,
) -> tokio::task::JoinHandle<super::super::tools::ToolOutcome> {
    let engine = engine.clone();
    let message = message.to_string();
    tokio::spawn(async move {
        call(&engine, "dispatch_followup", json!({ "dispatch_id": id, "message": message })).await
    })
}

/// The one follow-up entry turn `batch` made on dispatch `id`.
async fn entry_of(engine: &PersonalAgentEngine, batch: i32, id: i32) -> action_entity::Model {
    let key = ledger::followup_key(id, None);
    let mut entries = svc::ledger_entries(&engine.db.conn, &[batch], &key).await.unwrap();
    assert_eq!(entries.len(), 1);
    entries.pop().unwrap()
}

fn target_of(entry: &action_entity::Model) -> SendTarget {
    ledger::parse::<SendTarget>(entry.target.as_deref()).unwrap()
}

/// The reason for the feature: the owner corrects work while it runs, on an
/// agent that cannot take input mid-turn. The turn is stopped — only that
/// turn — and the correction goes out as the next turn of the same session;
/// the stopped turn writes no result, and the round goes on under the
/// guidance.
#[tokio::test]
async fn running_work_is_stopped_and_guided_as_its_next_turn() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, round) = running_round(&engine, &tmp, "g-1").await;
    let turns = dispatch_state(&engine, id).await.turns;
    let (_, batch) = owner_turn(&engine, "pa-g-1b").await;

    let guiding = spawn_followup(&engine, id, "use the v2 API instead");
    let n = cancel_aimed_at(&mut rx).await;
    assert_eq!(n, st.read().await.turns_completed, "aimed at the round's own turn");
    // The connection takes the stop: the turn ends cancelled.
    st.write().await.cancel_applied_for_turn = Some(n);
    emit(&engine, &st, "g-1", turn_complete("cancelled"), true).await;

    let out = guiding.await.unwrap();
    assert!(out.ok, "{}", out.text);
    assert!(out.text.contains("next turn"), "{}", out.text);
    let (text, suffix, message_id, receipt) = take_followup(&mut rx);
    assert!(text.starts_with(PA_GUIDE_HEAD), "{text}");
    assert!(text.contains("use the v2 API instead"), "{text}");
    let entry = entry_of(&engine, batch, id).await;
    let guide_op = entry.op_id.clone().unwrap();
    assert!(suffix.contains(&guide_op), "the operation frame rides along");
    assert_eq!(message_id.as_deref(), Some(guide_op.as_str()));
    assert_eq!(target_of(&entry).delivery, Some(FollowupDelivery::Guide));

    let d = dispatch_state(&engine, id).await;
    assert_eq!(d.state, DispatchState::Running);
    assert_eq!(d.round_op_id.as_deref(), Some(guide_op.as_str()));
    assert_ne!(guide_op, round);
    assert_eq!(d.turns, turns, "the stopped turn wrote no result");
    assert_eq!(d.result_excerpt, None);
    assert_eq!(d.source_batch_id, Some(batch), "its turn's to stop now");
    let card = svc::latest_followup_row(&engine.db.conn, id).await.unwrap().unwrap();
    assert_eq!(data_of(&card)["guide"], "new_turn");

    // Sent and confirmed as any round; it ends as any round.
    receipt.attempted().await.unwrap();
    receipt.received(ReceiptVia::UserMessageEcho).await;
    assert_eq!(op(&engine, &guide_op).await.state, ActionState::Committed);
    start_prompt(&st, None).await;
    emit(&engine, &st, "g-1", turn_complete("end_turn"), true).await;
    let d = dispatch_state(&engine, id).await;
    assert_eq!(d.state, DispatchState::Completed);
    assert_eq!(d.turns, turns + 1);
}

/// An agent that takes input into its running turn gets the guidance there:
/// nothing is stopped, and it counts as delivered the moment it is taken.
#[tokio::test]
async fn running_work_takes_guidance_into_its_turn_when_its_agent_can() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, _) = running_round(&engine, &tmp, "g-2").await;
    {
        let mut s = st.write().await;
        s.native_steering = Some(crate::acp::feedback::NativeSteering::SessionSteering);
        s.agent_info = Some(("claude-agent-acp".into(), "0.101.0".into()));
    }
    let n = st.read().await.turns_completed;
    let (_, batch) = owner_turn(&engine, "pa-g-2b").await;
    let taken = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Some(ConnectionCommand::Steer {
                    blocks,
                    expect_turns_completed,
                    reply,
                    ..
                }) => {
                    let _ = reply.send(Ok(SteerOutcome::Injected));
                    return (blocks, expect_turns_completed, rx);
                }
                Some(ConnectionCommand::CancelTurn { .. }) => panic!("not stopped"),
                Some(_) => continue,
                None => panic!("the connection went away"),
            }
        }
    });
    let out = call(&engine, "dispatch_followup", json!({ "dispatch_id": id, "message": "skip the slow suite" })).await;
    assert!(out.ok, "{}", out.text);
    assert!(out.text.contains("steered in"), "{}", out.text);
    let (blocks, expect, mut rx) = taken.await.unwrap();
    assert_eq!(expect, Some(n), "aimed at the round's own turn");
    assert!(blocks.iter().any(|b| matches!(
        b,
        crate::acp::types::PromptInputBlock::Text { text } if text == "skip the slow suite"
    )));
    assert!(no_prompt(&mut rx), "no new turn");
    let entry = entry_of(&engine, batch, id).await;
    assert_eq!(entry.state, ActionState::Committed);
    assert!(entry.observed.unwrap().contains("steer"));
    let card = svc::latest_followup_row(&engine.db.conn, id).await.unwrap().unwrap();
    assert_eq!(data_of(&card)["guide"], "steered");
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);
}

/// The turn ends on its own before the stop is taken: the guidance did not
/// go out, and the answer says the round ended and what a follow-up does
/// now — the round's result written first, so the same call made again
/// starts a new round with it.
#[tokio::test]
async fn guidance_meeting_its_rounds_end_says_so_and_goes_as_a_new_round_when_sent_again() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, _) = running_round(&engine, &tmp, "g-3").await;
    let (_, batch) = owner_turn(&engine, "pa-g-3b").await;
    let guiding = spawn_followup(&engine, id, "rename it to Foo");
    cancel_aimed_at(&mut rx).await;
    // Never taken: the turn was over first.
    emit(&engine, &st, "g-3", turn_complete("end_turn"), true).await;

    let out = guiding.await.unwrap();
    assert!(!out.ok, "{}", out.text);
    assert!(out.text.contains("had just ended"), "{}", out.text);
    assert!(out.text.contains("call dispatch_followup again"), "{}", out.text);
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Completed);
    let entry = entry_of(&engine, batch, id).await;
    assert_eq!(entry.state, ActionState::NotExecuted);
    assert!(target_of(&entry).moved);
    assert!(no_prompt(&mut rx));

    let again = call(&engine, "dispatch_followup", json!({ "dispatch_id": id, "message": "rename it to Foo" })).await;
    assert!(again.ok, "{}", again.text);
    let (text, _, _, _) = take_followup(&mut rx);
    assert!(text.contains("rename it to Foo") && !text.starts_with(PA_GUIDE_HEAD), "{text}");
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);
}

/// A guidance whose stop the agent does not take in time is taken back,
/// unsent; when the stopped turn ends after all, the round ends as a turn
/// that ended — not as the work stopped — and nothing goes out.
#[tokio::test]
async fn a_guidance_taken_back_leaves_the_round_ending_as_a_turn() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, _) = running_round(&engine, &tmp, "g-4").await;
    let (_, batch) = owner_turn(&engine, "pa-g-4b").await;
    let guiding = spawn_followup(&engine, id, "stop using the cache");
    let n = cancel_aimed_at(&mut rx).await;
    let out = guiding.await.unwrap();
    assert!(!out.ok, "{}", out.text);
    assert!(out.text.contains("did not stop its turn in time"), "{}", out.text);
    assert_eq!(entry_of(&engine, batch, id).await.state, ActionState::NotExecuted);

    st.write().await.cancel_applied_for_turn = Some(n);
    emit(&engine, &st, "g-4", turn_complete("cancelled"), true).await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Completed);
    assert!(no_prompt(&mut rx));
}

/// codeg's own steps (an automatic retry, a plan's feedback) never stop a
/// turn running: they are refused as the conversation being busy.
#[tokio::test]
async fn codegs_own_steps_never_guide_running_work() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, _st, _) = running_round(&engine, &tmp, "g-5").await;
    let err = engine
        .followup_call(id, "retry".into(), None, FollowupAuth::Op { op_id: ledger::fresh_op_id() })
        .await
        .unwrap_err();
    assert!(err.contains("busy"), "{err}");
    for _ in 0..20 {
        assert!(
            !matches!(rx.try_recv(), Ok(ConnectionCommand::CancelTurn { .. })),
            "nothing is stopped"
        );
    }
}

/// The owner's turn on the session — not the round's — is never stopped:
/// the guidance is refused as the session went on to another turn.
#[tokio::test]
async fn a_turn_the_owner_started_is_never_stopped_for_guidance() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, _) = running_round(&engine, &tmp, "g-6").await;
    st.write().await.pending_user_message = Some(PendingUserMessage {
        message_id: "optimistic-owner".into(),
        blocks: Vec::new(),
    });
    owner_turn(&engine, "pa-g-6b").await;
    let out = call(&engine, "dispatch_followup", json!({ "dispatch_id": id, "message": "and docs" })).await;
    assert!(!out.ok, "{}", out.text);
    loop {
        match rx.try_recv() {
            Ok(ConnectionCommand::CancelTurn { .. } | ConnectionCommand::Cancel) => panic!("stopped"),
            Ok(_) => continue,
            Err(_) => break,
        }
    }
}
