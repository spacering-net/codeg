//! Guidance for an assistant's own running work (`super::super::guide`):
//! steered into the running turn, or the turn stopped and the guidance sent
//! as its next one — and refused, saying where the work is now, when the
//! work moved under it.

use super::*;
use crate::acp::collab::testing::{hand_over, idle, report, start_under, works};
use crate::acp::session_state::PendingUserMessage;
use crate::personal_agent::dispatch::FollowupAuth;
use crate::personal_agent::guide::PA_GUIDE_HEAD;
use crate::personal_agent::ledger::{self, FollowupDelivery, SendTarget};

/// A session dispatch whose round runs on live connection `conn`: sent as a
/// follow-up (its prompt under its operation's id), confirmed, its turn
/// running. Its id, the connection's channel and state, and the round's
/// operation.
pub(super) async fn running_round(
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
pub(super) async fn cancel_aimed_at(
    rx: &mut tokio::sync::mpsc::Receiver<ConnectionCommand>,
) -> u64 {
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
pub(super) fn spawn_followup(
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

/// A background shell's row in the connection's async-task table, as
/// claude-agent-acp publishes it.
fn background_shell(state: &str, spawned: bool) -> AcpEvent {
    let delta: crate::acp::types::AsyncTaskDelta = serde_json::from_value(json!({
        "task_id": "b1",
        "spawned": spawned,
        "name": "shell b1",
        "task_type": "shell",
        "description": "run the test suite",
        "state": state,
    }))
    .unwrap();
    AcpEvent::AsyncTask { delta }
}

/// Dispatch `id` once it left `Running`, waiting up to a few seconds.
async fn settled(engine: &PersonalAgentEngine, id: i32) -> crate::db::entities::personal_agent_dispatch::Model {
    for _ in 0..250 {
        let d = dispatch_state(engine, id).await;
        if d.state != DispatchState::Running {
            return d;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("dispatch d{id} never settled");
}

/// The work's turn ends on "I'll report when the tests finish" with its
/// background shell still running: the round is held — the work still in its
/// assistant's hand — and settles once that shell is done, on the answer the
/// agent gave after reading its result, not on that sentence.
#[tokio::test]
async fn a_round_whose_agent_still_works_settles_once_its_background_work_is_done() {
    let (engine, tmp) = configured().await;
    let (id, _rx, st, _round) = running_round(&engine, &tmp, "g-held").await;
    let turns = dispatch_state(&engine, id).await.turns;
    emit(&engine, &st, "g-held", background_shell("running", true), false).await;
    st.write().await.last_assistant_text = Some("Started the tests; I'll report when they finish.".into());
    emit(&engine, &st, "g-held", turn_complete("end_turn"), true).await;

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let d = dispatch_state(&engine, id).await;
    assert_eq!(d.state, DispatchState::Running, "held while the shell runs");
    assert_eq!(d.turns, turns);
    assert_eq!(d.result_excerpt, None);

    // The shell finishes; the agent reads its result in a turn of its own.
    emit(&engine, &st, "g-held", background_shell("completed", false), false).await;
    st.write().await.last_background_reply =
        Some((chrono::Utc::now(), "All 214 tests pass.".into()));
    let d = settled(&engine, id).await;
    assert_eq!(d.state, DispatchState::Completed);
    assert_eq!(d.turns, turns + 1);
    assert_eq!(d.result_excerpt.as_deref(), Some("All 214 tests pass."));
}

/// Guidance for a held round: no turn runs to stop, so it goes out as the
/// next turn at once — and the hold it ended settles nothing afterwards.
#[tokio::test]
async fn guidance_for_a_held_round_goes_out_as_its_next_turn() {
    let (engine, tmp) = configured().await;
    let (id, mut rx, st, round) = running_round(&engine, &tmp, "g-held2").await;
    emit(&engine, &st, "g-held2", background_shell("running", true), false).await;
    emit(&engine, &st, "g-held2", turn_complete("end_turn"), true).await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);

    owner_turn(&engine, "pa-g-held2b").await;
    let out = spawn_followup(&engine, id, "run the linter too").await.unwrap();
    assert!(out.ok, "{}", out.text);
    let (text, _, message_id, _) = take_followup(&mut rx);
    assert!(text.starts_with(PA_GUIDE_HEAD), "{text}");
    assert!(text.contains("run the linter too"), "{text}");
    let d = dispatch_state(&engine, id).await;
    assert_eq!(d.state, DispatchState::Running);
    assert_ne!(d.round_op_id.as_deref(), Some(round.as_str()));
    assert_eq!(d.round_op_id, message_id);

    // The shell the held round waited on finishes: the guidance's round,
    // whose turn has not ended, is not settled by the hold it ended.
    emit(&engine, &st, "g-held2", background_shell("completed", false), false).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);
}

/// What the agent asks while its round is held — a permission its own
/// result-reading turn needs — is the round's: the work waits on input, as
/// it would mid-turn, instead of the request being left alone.
#[tokio::test]
async fn a_request_raised_while_the_round_is_held_is_the_rounds() {
    let (engine, tmp) = configured().await;
    let (id, _rx, st, _round) = running_round(&engine, &tmp, "g-held3").await;
    emit(&engine, &st, "g-held3", background_shell("running", true), false).await;
    emit(&engine, &st, "g-held3", turn_complete("end_turn"), true).await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);

    emit(&engine, &st, "g-held3", permission("p-held"), true).await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::WaitingInput);
}

/// [`running_round`], whose work started an agent `ui`: also its conversation.
async fn round_with_an_agent(
    engine: &Arc<PersonalAgentEngine>,
    tmp: &tempfile::TempDir,
    conn: &str,
) -> (i32, tokio::sync::mpsc::Receiver<ConnectionCommand>, State, i32) {
    let (id, rx, st, _) = running_round(engine, tmp, conn).await;
    let db = &engine.db.conn;
    let conversation = dispatch_state(engine, id).await.conversation_id.expect("its conversation");
    engine.manager.install_collab(idle(db));
    let agent = start_under(db, conversation, "ui").await;
    st.write().await.conversation_id = Some(conversation);
    emit(engine, &st, conn, agents_at_work(&["ui"]), false).await;
    (id, rx, st, agent)
}

fn agents_at_work(names: &[&str]) -> AcpEvent {
    let agents = names.iter().map(|name| crate::acp::types::AgentAtWork {
        conversation_id: 99,
        title: (*name).to_owned(),
    });
    AcpEvent::AgentsAtWork {
        agents: agents.collect(),
        mail: false,
        asks: false,
    }
}

/// The work of a round isn't done before that of the agents it started, and
/// its result is what was said once their reports were taken in: in turns
/// nobody asked for.
#[tokio::test]
async fn a_round_waits_for_the_agents_it_started() {
    let (engine, tmp) = configured().await;
    let (id, _rx, st, agent) = round_with_an_agent(&engine, &tmp, "g-ag1").await;
    let db = &engine.db.conn;
    st.write().await.last_assistant_text = Some("I wait for ui.".into());
    emit(&engine, &st, "g-ag1", turn_complete("end_turn"), true).await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let d = dispatch_state(&engine, id).await;
    assert_eq!(d.state, DispatchState::Running);

    hand_over(db, agent).await;
    report(db, agent, "Done.").await;
    hand_over(db, d.conversation_id.unwrap()).await;
    {
        let mut s = st.write().await;
        s.turn_in_flight = true;
        s.apply_event(&agents_at_work(&[]));
        s.apply_event(&text("All of it is in."));
    }
    emit(&engine, &st, "g-ag1", turn_complete("end_turn"), true).await;
    let d = settled(&engine, id).await;
    assert_eq!(d.state, DispatchState::Completed);
    assert_eq!(d.result_excerpt.as_deref(), Some("All of it is in."));
}

/// Nobody heard the turn end: the look at what runs holds the round all the
/// same, and doesn't end the agents under it.
#[tokio::test]
async fn a_round_whose_turns_end_was_missed_waits_for_its_agents() {
    use crate::db::entities::personal_agent_dispatch as dispatch;
    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};

    let (engine, tmp) = configured().await;
    let (id, _rx, st, agent) = round_with_an_agent(&engine, &tmp, "g-ag3").await;
    let db = &engine.db.conn;
    emit(&engine, &st, "g-ag3", turn_complete("end_turn"), false).await;
    let mut row: dispatch::ActiveModel = dispatch_state(&engine, id).await.into_active_model();
    row.updated_at = Set(chrono::Utc::now() - chrono::Duration::seconds(60));
    row.update(db).await.unwrap();
    engine.reconcile_dispatches().await;
    engine.reconcile_dispatches().await;
    let d = dispatch_state(&engine, id).await;
    assert_eq!(d.state, DispatchState::Running);
    assert!(works(db, agent).await);

    hand_over(db, agent).await;
    report(db, agent, "Done.").await;
    hand_over(db, d.conversation_id.unwrap()).await;
    emit(&engine, &st, "g-ag3", agents_at_work(&[]), false).await;
    assert_eq!(settled(&engine, id).await.state, DispatchState::Completed);
}

/// The owner stops the work's conversation while the round waits.
#[tokio::test]
async fn a_round_stopped_while_it_waits_is_canceled() {
    let (engine, tmp) = configured().await;
    let (id, _rx, st, agent) = round_with_an_agent(&engine, &tmp, "g-ag4").await;
    emit(&engine, &st, "g-ag4", turn_complete("end_turn"), true).await;
    engine.manager.user_cancels(&engine.db.conn, "g-ag4").await.unwrap();
    assert_eq!(settled(&engine, id).await.state, DispatchState::Canceled);
    assert!(!works(&engine.db.conn, agent).await);
}

/// The connection of a round that waits is gone, and nobody said so.
#[tokio::test]
async fn a_round_cut_off_under_its_agents_failed() {
    let (engine, tmp) = configured().await;
    let (id, _rx, st, agent) = round_with_an_agent(&engine, &tmp, "g-ag5").await;
    emit(&engine, &st, "g-ag5", turn_complete("end_turn"), true).await;
    // Long enough for the wait to have looked.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    engine.manager.connections.lock().await.remove("g-ag5");
    let d = settled(&engine, id).await;
    assert_eq!(d.state, DispatchState::Failed);
    assert_eq!(d.error.as_deref(), Some(crate::acp::turn_end_hold::CUT_OFF));
    assert!(!works(&engine.db.conn, agent).await);
}

/// A restart ends the round and its agents. What it asked the owner stays open.
#[tokio::test]
async fn a_round_a_restart_interrupts_keeps_its_question() {
    use crate::db::service::pending_question_service as kept;

    let (engine, tmp) = configured().await;
    let (id, _rx, _st, agent) = round_with_an_agent(&engine, &tmp, "g-ag6").await;
    let db = &engine.db.conn;
    let conversation = dispatch_state(&engine, id).await.conversation_id.unwrap();
    kept::ask(db, "cq-1", conversation, "[]".into(), None).await.unwrap();
    engine.boot_dispatches().await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Interrupted);
    assert!(!works(db, agent).await);
    assert_eq!(kept::open_in(db, conversation).await.unwrap().len(), 1);
}

/// However the round ends: its later turn failed, its connection went.
#[tokio::test]
async fn a_round_that_is_over_ends_its_agents() {
    for lost in [false, true] {
        let (engine, tmp) = configured().await;
        let (id, _rx, st, agent) = round_with_an_agent(&engine, &tmp, "g-ag2").await;
        emit(&engine, &st, "g-ag2", turn_complete("end_turn"), true).await;
        assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);
        let end = match lost {
            true => AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            },
            false => turn_complete("refusal"),
        };
        emit(&engine, &st, "g-ag2", end, true).await;
        assert_eq!(settled(&engine, id).await.state, DispatchState::Failed);
        assert!(!works(&engine.db.conn, agent).await);
    }
}

/// The turn the agent runs on its own to read its result ends otherwise than
/// normally: the held round settles as that turn ended, not as done.
#[tokio::test]
async fn a_held_round_whose_own_turn_failed_does_not_settle_as_done() {
    let (engine, tmp) = configured().await;
    let (id, _rx, st, _round) = running_round(&engine, &tmp, "g-held4").await;
    emit(&engine, &st, "g-held4", background_shell("running", true), false).await;
    emit(&engine, &st, "g-held4", turn_complete("end_turn"), true).await;
    assert_eq!(dispatch_state(&engine, id).await.state, DispatchState::Running);

    let mut own = turn_complete("max_tokens");
    if let AcpEvent::TurnComplete { origin, .. } = &mut own {
        *origin = crate::acp::types::TurnCompletionOrigin::AgentInitiated;
    }
    emit(&engine, &st, "g-held4", own, true).await;
    let d = settled(&engine, id).await;
    assert_eq!(d.state, DispatchState::Failed);
    assert!(d.error.as_deref().unwrap_or("").contains("max_tokens"), "{:?}", d.error);
}
