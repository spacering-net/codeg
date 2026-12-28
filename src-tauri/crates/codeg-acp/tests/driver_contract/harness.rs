//! The seam a driver plugs into (`DriverUnderTest`, `SessionUnderTest`) and
//! the runner of each scenario. A runner plays Codeg's side (prompt, cancel,
//! respond, close, and what the shell, the TurnController and the broker do
//! around them) and asks the adapter for the agent's side (`Beat`s);
//! `checks` then judges the `RecordingHost` log.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_acp::driver::{
    AgentDriver, Dispatch, DriverContext, DriverError, Fence, OpenSession, TrustDecision, TurnRef,
};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    DispatchOutcome, ItemId, Request, RequestAnswer, RequestId, SessionCapabilities, TurnId,
};
use futures::FutureExt;

use crate::checks;
use crate::host::{Entry, RecordingHost};
use crate::scenarios::{Grade, Scenario, TurnEndPath};

/// The generation every scenario's session runs in.
pub const FENCE: Fence = Fence(1);
/// An older generation.
const STALE_FENCE: Fence = Fence(0);
/// The generation after a reconnect.
const NEXT_FENCE: Fence = Fence(2);
/// How long a driver call may take. The suite runs with tokio's clock
/// paused, so a call that never returns fails at once instead of hanging.
const PROMPTLY: Duration = Duration::from_secs(5);
/// How many times the harness yields while it waits for a driver to catch
/// up with what the native side sent.
const PATIENCE: usize = 1_000;
/// How many times it yields when there is nothing to wait for.
const QUIESCE: usize = 50;

/// How a kind runs its agent processes. Codex runs in both (DESIGN §16.8):
/// pooled by default, one process per conversation when forced in Advanced
/// settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessMode {
    /// One agent process per conversation (Claude, Pi, ACP; Codex forced).
    PerConversation,
    /// Conversations share one process (the Codex app-server pool).
    Pooled,
}

/// Something the agent does on its own; the adapter makes its native side
/// do it. Ids are the adapter's to choose: the harness finds them in the
/// log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Beat {
    /// The agent works on the turn: one tool call left running, one item
    /// half-streamed (a retry or the CLI will drop it), and two requests
    /// left open, both naming the turn: a turn-scoped one and one that
    /// outlives the turn.
    Work(TurnRef),
    /// The turn ends this way. For `Cancel` the harness has called
    /// `cancel`; for `ProcessExit` the agent's process is gone; for
    /// `Superseded` the turn is one the agent started, the harness has
    /// dispatched a prompt, and the agent winds its own turn down.
    End(TurnRef, TurnEndPath),
    /// The native protocol sends the turn's terminal frame again.
    RepeatEnd(TurnRef),
    /// The agent starts a turn of its own (a wake turn).
    AgentTurn,
    /// Evidence that the dispatch with this op id reached the agent (a
    /// correlated echo), after it came back `Admitted`.
    Confirm(String, TurnRef),
    /// The agent opens a request outside any turn that outlives turns (an
    /// MCP elicitation).
    Aside,
    /// A rejoin replay for the turn: a delta and a close for items whose
    /// start was never sent, and a completion sent twice.
    Rejoin(TurnRef),
}

/// A driver call the harness is about to make.
#[derive(Debug, Clone, Copy)]
pub enum Call<'a> {
    Prompt(&'a Dispatch),
    Cancel,
    Respond(&'a RequestId),
    StopTask,
    Close,
}

/// A driver kind under test: FakeDriver now, each native driver's replay
/// adapter when it lands.
#[async_trait]
pub trait DriverUnderTest: Send + Sync {
    /// For messages.
    fn name(&self) -> &str;

    /// The process modes the kind runs in; every scenario runs in each.
    fn modes(&self) -> Vec<ProcessMode>;

    /// `Err(why)` for a scenario the native protocol can't produce; `run`
    /// reports it as skipped.
    fn supports(&self, _scenario: Scenario) -> Result<(), &'static str> {
        Ok(())
    }

    /// A driver of generation `fence` on `ctx`, created through
    /// `create_driver` (which refuses a declared capability without its
    /// method), with its native side ready to play `scenario` in `mode`.
    async fn open(
        &self,
        scenario: Scenario,
        mode: ProcessMode,
        fence: Fence,
        ctx: DriverContext,
    ) -> Result<Box<dyn SessionUnderTest>, DriverError>;
}

/// One session of a driver under test, and the native side behind it.
#[async_trait]
pub trait SessionUnderTest: Send + Sync {
    fn driver(&self) -> Arc<dyn AgentDriver>;

    /// What the kind's factory declares.
    fn declared(&self) -> SessionCapabilities;

    /// Called just before the harness makes `call`, so a scripted native
    /// side can queue its reply. Replay adapters usually ignore it.
    fn prepare(&self, _call: Call<'_>) {}

    /// Make the native side do `beat`; returns once it has.
    async fn beat(&self, beat: Beat);

    /// The op id of every dispatch written to the agent, once per write.
    fn writes(&self) -> Vec<String>;

    /// Every item the native side has half-streamed so far; each must end
    /// `retracted`, never `failed` or `cancelled`.
    fn half_streamed(&self) -> Vec<ItemId>;
}

/// Play `scenario` against `dut` in each of its process modes: the
/// violations found (none when the driver keeps the contract), or why the
/// driver can't play it.
pub async fn run(
    dut: &dyn DriverUnderTest,
    scenario: Scenario,
) -> Result<Vec<String>, &'static str> {
    dut.supports(scenario)?;
    let mut found = Vec::new();
    for mode in dut.modes() {
        let violations = match scenario {
            Scenario::TurnEnd(path) => turn_end(dut, mode, path).await,
            Scenario::Dispatch(grade) => dispatch_grade(dut, mode, grade).await,
            Scenario::RepeatedTerminalFrames => repeated_terminal_frames(dut, mode).await,
            Scenario::Destroy => destroy(dut, mode).await,
            Scenario::StuckDispatch => stuck_dispatch(dut, mode).await,
            Scenario::UpsertWithoutStart => upsert_without_start(dut, mode).await,
            Scenario::CapabilityHonesty => capability_honesty(dut, mode).await,
            Scenario::SiblingSurvivesClose => sibling_survives_close(dut, mode).await,
        };
        let name = dut.name();
        found.extend(
            violations
                .into_iter()
                .map(|violation| format!("{name} {scenario:?} {mode:?}: {violation}")),
        );
    }
    Ok(found)
}

/// Yield until `done` holds, a bounded number of times; whether it did.
pub async fn eventually(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..PATIENCE {
        if done() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    done()
}

// ---------------------------------------------------------------------------
// Scenario runners.
// ---------------------------------------------------------------------------

/// Scenario 1.
async fn turn_end(
    dut: &dyn DriverUnderTest,
    mode: ProcessMode,
    path: TurnEndPath,
) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let scenario = Scenario::TurnEnd(path);
    let Some(session) = start(dut, scenario, mode, &host, &mut found).await else {
        return finish(found, &[&host]);
    };
    let session = session.as_ref();
    let prompted = turn_ref("t1", 1);
    let from = host.cursor();
    let turn = if path == TurnEndPath::Superseded {
        session.beat(Beat::AgentTurn).await;
        match agent_turn(&host).await {
            Some(turn) => turn,
            None => {
                found.push("the agent's own turn never reached agent_turn_started".to_string());
                return finish(found, &[&host]);
            }
        }
    } else {
        deliver(&host, session, &dispatch("op-1", &prompted), &mut found).await;
        prompted.clone()
    };
    session.beat(Beat::Work(turn.clone())).await;
    match path {
        TurnEndPath::Cancel => cancel(&host, session, &mut found).await,
        // The controller admits the prompt and closes the agent's turn.
        TurnEndPath::Superseded => {
            deliver(&host, session, &dispatch("op-1", &prompted), &mut found).await;
            host.supersede(&turn);
        }
        _ => {}
    }
    // Waiting since before the process goes, as the shell does: where the
    // log stands when `exited` resolves.
    let exit = path.ends_session().then(|| {
        let (driver, host) = (session.driver(), host.clone());
        tokio::spawn(async move {
            driver.exited(FENCE).await;
            host.cursor()
        })
    });
    session.beat(Beat::End(turn.clone(), path)).await;
    if path.reported_by_driver() {
        host.until(|log| checks::ended(log, &turn)).await;
    } else {
        host.until(|log| checks::ended(log, &turn) || checks::tools_settled(log, &turn.turn_id))
            .await;
        quiesce().await;
    }
    if let Some(exit) = exit {
        match promptly("exited, the process gone,", exit).await {
            Ok(Ok(at)) => {
                quiesce().await;
                found.extend(checks::quiet_after_exit(&host.log(), at));
                if !says_exited(session, FENCE) {
                    found.push("exited, asked again after the exit, didn't answer".to_string());
                }
            }
            Ok(Err(error)) => found.push(format!("the wait for the exit failed: {error}")),
            Err(violation) => found.push(violation),
        }
    }
    if path.ends_session() {
        // The shell saw the process go: the session ended.
        let ending = host.cursor();
        let pending = checks::open_requests(&host.log());
        end_session(&host, ending, &pending, &mut found);
    }
    let half_streamed = session.half_streamed();
    found.extend(checks::turn_end(
        &host.log(),
        &turn,
        path,
        from,
        &half_streamed,
    ));
    if path.ends_session() {
        // The process is gone already: close only has to return.
        close_session(&host, session, true, &mut found).await;
        return finish(found, &[&host]);
    }
    answer_outliving(&host, session, &turn, &mut found).await;
    if path == TurnEndPath::Superseded {
        // The agent's own turn is settled; what follows is the prompt's.
        let prompted_from = host.cursor();
        end_normally(&host, session, &prompted).await;
        found.extend(checks::turn_end(
            &host.log(),
            &prompted,
            TurnEndPath::EndTurn,
            prompted_from,
            &session.half_streamed(),
        ));
    }
    close_cleanly(&host, session, &mut found).await;
    finish(found, &[&host])
}

/// Scenario 2.
async fn dispatch_grade(dut: &dyn DriverUnderTest, mode: ProcessMode, grade: Grade) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let scenario = Scenario::Dispatch(grade);
    let Some(session) = start(dut, scenario, mode, &host, &mut found).await else {
        return finish(found, &[&host]);
    };
    let session = session.as_ref();
    // The upgrade case is a held turn's second attempt, so the attempt has to
    // carry over as well as the turn.
    let attempt = if grade == Grade::AdmittedThenAccepted { 2 } else { 1 };
    let turn = turn_ref("t1", attempt);
    let sent = dispatch("op-1", &turn);
    let fence = if grade == Grade::StaleFence {
        STALE_FENCE
    } else {
        FENCE
    };
    let from = host.cursor();
    prompt(&host, session, fence, &sent, &mut found).await;
    match grade {
        Grade::Accepted => end_normally(&host, session, &turn).await,
        Grade::AdmittedThenAccepted => {
            session
                .beat(Beat::Confirm(sent.op_id.clone(), turn.clone()))
                .await;
            host.until(|log| checks::upgraded(log, &sent.op_id)).await;
            end_normally(&host, session, &turn).await;
        }
        // Long enough for a retry timer of the driver's own to fire.
        Grade::Unknown => tokio::time::sleep(Duration::from_secs(60)).await,
        Grade::Rejected | Grade::StaleFence | Grade::Handled => quiesce().await,
    }
    let writes = session
        .writes()
        .iter()
        .filter(|op_id| **op_id == sent.op_id)
        .count();
    found.extend(checks::dispatch(
        &host.log(),
        from,
        &sent.op_id,
        grade,
        writes,
    ));
    close_cleanly(&host, session, &mut found).await;
    finish(found, &[&host])
}

/// Scenario 3. `finish` runs `checks::hygiene`, which holds every
/// `(turn_id, attempt)` to one `turn_ended`.
async fn repeated_terminal_frames(dut: &dyn DriverUnderTest, mode: ProcessMode) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let scenario = Scenario::RepeatedTerminalFrames;
    let Some(session) = start(dut, scenario, mode, &host, &mut found).await else {
        return finish(found, &[&host]);
    };
    let session = session.as_ref();
    let first = turn_ref("t1", 1);
    let first_from = host.cursor();
    deliver(&host, session, &dispatch("op-1", &first), &mut found).await;
    session.beat(Beat::End(first.clone(), TurnEndPath::Failure)).await;
    session.beat(Beat::RepeatEnd(first.clone())).await;
    host.until(|log| checks::ended(log, &first)).await;
    quiesce().await;
    // A held turn goes on as its next attempt.
    let second = turn_ref("t1", 2);
    let second_from = host.cursor();
    deliver(&host, session, &dispatch("op-2", &second), &mut found).await;
    // A late copy of the first attempt's frame ends nothing.
    session.beat(Beat::RepeatEnd(first.clone())).await;
    quiesce().await;
    if checks::ended(&host.log(), &second) {
        found.push(format!(
            "a late terminal frame of {first:?} ended {second:?}"
        ));
    }
    session.beat(Beat::End(second.clone(), TurnEndPath::EndTurn)).await;
    session.beat(Beat::RepeatEnd(second.clone())).await;
    host.until(|log| checks::ended(log, &second)).await;
    quiesce().await;
    let log = host.log();
    let failure = TurnEndPath::Failure;
    found.extend(checks::turn_end(&log, &first, failure, first_from, &[]));
    let end_turn = TurnEndPath::EndTurn;
    found.extend(checks::turn_end(&log, &second, end_turn, second_from, &[]));
    close_cleanly(&host, session, &mut found).await;
    finish(found, &[&host])
}

/// Scenario 4.
async fn destroy(dut: &dyn DriverUnderTest, mode: ProcessMode) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let Some(session) = start(dut, Scenario::Destroy, mode, &host, &mut found).await else {
        return finish(found, &[&host]);
    };
    let session = session.as_ref();
    let turn = turn_ref("t1", 1);
    deliver(&host, session, &dispatch("op-1", &turn), &mut found).await;
    session.beat(Beat::Work(turn)).await;
    host.until(|log| checks::open_requests(log).len() >= 2).await;
    let pending = checks::open_requests(&host.log());
    if pending.len() < 2 {
        found.push(format!(
            "{} request(s) open before close; the scenario needs a turn-scoped one and one \
             that outlives the turn",
            pending.len()
        ));
    }
    // Each of `pending` ends with one withdrawal, and nothing stays open
    // (`checks::session_end`).
    close_cleanly(&host, session, &mut found).await;
    // A late answer to the closed session is refused…
    for request in &pending {
        match respond(&host, session, FENCE, &request.request_id).await {
            Ok(Err(_)) => {}
            Ok(Ok(())) => found.push(format!(
                "the closed session took a late answer to {}",
                request.request_id
            )),
            Err(violation) => found.push(violation),
        }
    }
    // …and so is an answer carrying the old fence after a reconnect.
    let next = RecordingHost::new(NEXT_FENCE);
    if let Some(replacement) = start(dut, Scenario::Destroy, mode, &next, &mut found).await {
        let replacement = replacement.as_ref();
        for request in &pending {
            match respond(&next, replacement, FENCE, &request.request_id).await {
                Ok(Err(DriverError::StaleFence { .. })) => {}
                Ok(other) => found.push(format!(
                    "the next generation answered an old-fence answer to {} with {other:?}",
                    request.request_id
                )),
                Err(violation) => found.push(violation),
            }
        }
        close_cleanly(&next, replacement, &mut found).await;
    }
    finish(found, &[&host, &next])
}

/// Scenario 5: the control lane never waits behind dispatch (DESIGN §16.8).
async fn stuck_dispatch(dut: &dyn DriverUnderTest, mode: ProcessMode) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let Some(session) = start(dut, Scenario::StuckDispatch, mode, &host, &mut found).await else {
        return finish(found, &[&host]);
    };
    let session = session.as_ref();
    let driver = session.driver();
    session.beat(Beat::Aside).await;
    host.until(|log| !checks::open_requests(log).is_empty()).await;
    let aside = checks::open_requests(&host.log()).first().cloned();
    let stuck = dispatch("op-1", &turn_ref("t1", 1));
    session.prepare(Call::Prompt(&stuck));
    let running = tokio::spawn({
        let driver = driver.clone();
        let stuck = stuck.clone();
        async move { driver.prompt(FENCE, stuck).await }
    });
    if !eventually(|| session.writes().contains(&stuck.op_id)).await {
        found.push("the hung prompt never reached the agent".to_string());
    }
    cancel(&host, session, &mut found).await;
    match &aside {
        Some(request) => expect_ok(
            "respond",
            respond(&host, session, FENCE, &request.request_id).await,
            &mut found,
        ),
        None => found.push("no request was open to answer".to_string()),
    }
    if let Some(tasks) = driver.task_control() {
        session.prepare(Call::StopTask);
        // A task that isn't running is `Ok(false)`, not an error.
        match promptly("stop_task", tasks.stop_task(FENCE, "task-1")).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => found.push(format!("stop_task failed: {error}")),
            Err(violation) => found.push(violation),
        }
    }
    close_cleanly(&host, session, &mut found).await;
    // Closing released the hung dispatch.
    match promptly("the hung prompt, once closed,", running).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => found.push(format!("the hung prompt's task failed: {error}")),
        Err(violation) => found.push(violation),
    }
    finish(found, &[&host])
}

/// Scenario 6.
async fn upsert_without_start(dut: &dyn DriverUnderTest, mode: ProcessMode) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let scenario = Scenario::UpsertWithoutStart;
    let Some(session) = start(dut, scenario, mode, &host, &mut found).await else {
        return finish(found, &[&host]);
    };
    let session = session.as_ref();
    let turn = turn_ref("t1", 1);
    let from = host.cursor();
    deliver(&host, session, &dispatch("op-1", &turn), &mut found).await;
    session.beat(Beat::Rejoin(turn.clone())).await;
    quiesce().await;
    found.extend(checks::rejoin(&host.log()));
    end_normally(&host, session, &turn).await;
    found.extend(checks::turn_end(
        &host.log(),
        &turn,
        TurnEndPath::EndTurn,
        from,
        &session.half_streamed(),
    ));
    close_cleanly(&host, session, &mut found).await;
    finish(found, &[&host])
}

/// Scenario 7: `start` holds every session's accessors to what its kind
/// declares; this one only opens and closes.
async fn capability_honesty(dut: &dyn DriverUnderTest, mode: ProcessMode) -> Vec<String> {
    let host = RecordingHost::new(FENCE);
    let mut found = Vec::new();
    let scenario = Scenario::CapabilityHonesty;
    if let Some(session) = start(dut, scenario, mode, &host, &mut found).await {
        close_cleanly(&host, session.as_ref(), &mut found).await;
    }
    finish(found, &[&host])
}

/// Scenario 8.
async fn sibling_survives_close(dut: &dyn DriverUnderTest, mode: ProcessMode) -> Vec<String> {
    let first_host = RecordingHost::new(FENCE);
    let second_host = RecordingHost::new(FENCE);
    let hosts = [&first_host, &second_host];
    let mut found = Vec::new();
    let scenario = Scenario::SiblingSurvivesClose;
    let Some(first) = start(dut, scenario, mode, &first_host, &mut found).await else {
        return finish(found, &hosts);
    };
    let Some(second) = start(dut, scenario, mode, &second_host, &mut found).await else {
        return finish(found, &hosts);
    };
    let (first, second) = (first.as_ref(), second.as_ref());
    let turn = turn_ref("t1", 1);
    let second_from = second_host.cursor();
    for (host, session) in [(&first_host, first), (&second_host, second)] {
        deliver(host, session, &dispatch("op-1", &turn), &mut found).await;
        session.beat(Beat::Work(turn.clone())).await;
    }
    close_cleanly(&first_host, first, &mut found).await;
    quiesce().await;
    if let Some(entry) = second_host
        .log()
        .into_iter()
        .find(|entry| matches!(entry, Entry::Withdraw(..)))
    {
        found.push(format!(
            "closing a sibling withdrew this session's request: {entry:?}"
        ));
    }
    answer_outliving(&second_host, second, &turn, &mut found).await;
    end_normally(&second_host, second, &turn).await;
    found.extend(checks::turn_end(
        &second_host.log(),
        &turn,
        TurnEndPath::EndTurn,
        second_from,
        &second.half_streamed(),
    ));
    close_cleanly(&second_host, second, &mut found).await;
    finish(found, &hosts)
}

// ---------------------------------------------------------------------------
// Steps the runners share.
// ---------------------------------------------------------------------------

/// Open a session through the adapter, hold its accessors to what it
/// declares, and run the handshake and `new_session`.
async fn start(
    dut: &dyn DriverUnderTest,
    scenario: Scenario,
    mode: ProcessMode,
    host: &Arc<RecordingHost>,
    found: &mut Vec<String>,
) -> Option<Box<dyn SessionUnderTest>> {
    let fence = host.fence();
    let session = match dut.open(scenario, mode, fence, host.context()).await {
        Ok(session) => session,
        Err(error) => {
            found.push(format!("couldn't create the driver: {error}"));
            return None;
        }
    };
    let driver = session.driver();
    found.extend(checks::honesty(&session.declared(), driver.as_ref()));
    match promptly("initialize", driver.initialize(fence)).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            found.push(format!("initialize failed: {error}"));
            return None;
        }
        Err(violation) => {
            found.push(violation);
            return None;
        }
    }
    match promptly("new_session", driver.new_session(fence, open_session())).await {
        Ok(Ok(opened)) if opened.session_id.is_empty() => {
            found.push("new_session reported no session id".to_string())
        }
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            found.push(format!("new_session failed: {error}"));
            return None;
        }
        Err(violation) => {
            found.push(violation);
            return None;
        }
    }
    Some(session)
}

/// `prompt` with `fence`, noted in the log once it returns. `None` when it
/// didn't return: a dispatch is graded on delivery, not at turn end.
async fn prompt(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
    fence: Fence,
    dispatch: &Dispatch,
    found: &mut Vec<String>,
) -> Option<DispatchOutcome> {
    session.prepare(Call::Prompt(dispatch));
    let driver = session.driver();
    match promptly("prompt", driver.prompt(fence, dispatch.clone())).await {
        Ok(outcome) => {
            host.note_dispatch(dispatch, &outcome);
            Some(outcome)
        }
        Err(violation) => {
            found.push(violation);
            None
        }
    }
}

/// A prompt the scenario needs delivered.
async fn deliver(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
    dispatch: &Dispatch,
    found: &mut Vec<String>,
) {
    match prompt(host, session, FENCE, dispatch, found).await {
        Some(DispatchOutcome::Accepted | DispatchOutcome::Admitted) | None => {}
        Some(other) => found.push(format!(
            "{} came back {other:?}; the scenario needs it delivered",
            dispatch.op_id
        )),
    }
}

async fn cancel(host: &RecordingHost, session: &dyn SessionUnderTest, found: &mut Vec<String>) {
    session.prepare(Call::Cancel);
    let driver = session.driver();
    expect_ok(
        "cancel",
        promptly("cancel", driver.cancel(host.fence())).await,
        found,
    );
}

/// Answer the request the way the broker does: resolve it, then hand the
/// answer to `respond`. Declining, since every card can be declined.
async fn respond(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
    fence: Fence,
    request_id: &RequestId,
) -> Result<Result<(), DriverError>, String> {
    host.resolve(request_id);
    session.prepare(Call::Respond(request_id));
    let driver = session.driver();
    let answer = RequestAnswer::Decline { feedback: None };
    promptly("respond", driver.respond(fence, request_id, answer)).await
}

/// The request `turn` opened that outlives it can still be answered after
/// the turn is over.
async fn answer_outliving(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
    turn: &TurnRef,
    found: &mut Vec<String>,
) {
    let outliving = checks::open_requests(&host.log())
        .into_iter()
        .find(|request| {
            request.outlives_turn && request.turn_id.as_ref() == Some(&turn.turn_id)
        });
    match outliving {
        Some(request) => expect_ok(
            "respond",
            respond(host, session, FENCE, &request.request_id).await,
            found,
        ),
        None => found.push(format!("the request that outlives {turn:?} is gone")),
    }
}

/// Whether `exited` answers at once: the process is gone by itself.
fn says_exited(session: &dyn SessionUnderTest, fence: Fence) -> bool {
    session.driver().exited(fence).now_or_never().is_some()
}

async fn close(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
) -> Result<Result<(), DriverError>, String> {
    session.prepare(Call::Close);
    let driver = session.driver();
    promptly("close", driver.close(host.fence())).await
}

/// Close, expecting it to succeed, and end the session.
async fn close_cleanly(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
    found: &mut Vec<String>,
) {
    close_session(host, session, false, found).await;
}

/// Close, then end the session the way the shell does. `close` may fail
/// only when the agent's process is `gone` already; either way it returns
/// promptly, and the driver is quiet once it has. A close is no exit: unless
/// the process went by itself before it, `exited` never resolves, for a
/// caller waiting since before it or one asking after. Every request pending
/// when the close began ends with one withdrawal (`checks::session_end`).
async fn close_session(
    host: &RecordingHost,
    session: &dyn SessionUnderTest,
    gone: bool,
    found: &mut Vec<String>,
) {
    let from = host.cursor();
    let pending = checks::open_requests(&host.log());
    let fence = host.fence();
    let exit = (!gone && !says_exited(session, fence)).then(|| {
        let driver = session.driver();
        tokio::spawn(async move { driver.exited(fence).await })
    });
    match close(host, session).await {
        Ok(Err(error)) if !gone => found.push(format!("close failed: {error}")),
        Ok(_) => {}
        Err(violation) => found.push(violation),
    }
    let closed_at = host.cursor();
    quiesce().await;
    found.extend(checks::quiet_after_close(&host.log(), closed_at));
    if let Some(exit) = exit {
        if exit.is_finished() || says_exited(session, fence) {
            found.push("closing the session resolved exited".to_string());
        }
        exit.abort();
    }
    end_session(host, from, &pending, found);
}

/// The shell ends the session: the broker withdraws every request still
/// open. Each of `pending`, open at `log[from]`, must end with exactly one
/// withdrawal, `session_ended` unless it went with a turn that ended on the
/// way out, and none may stay open.
fn end_session(host: &RecordingHost, from: usize, pending: &[Request], found: &mut Vec<String>) {
    host.end_session();
    found.extend(checks::session_end(&host.log(), from, pending));
}

async fn end_normally(host: &RecordingHost, session: &dyn SessionUnderTest, turn: &TurnRef) {
    session
        .beat(Beat::End(turn.clone(), TurnEndPath::EndTurn))
        .await;
    host.until(|log| checks::ended(log, turn)).await;
}

/// The turn the agent started itself, once the host has it.
async fn agent_turn(host: &RecordingHost) -> Option<TurnRef> {
    host.until(|log| {
        log.iter()
            .any(|entry| matches!(entry, Entry::AgentTurnStarted(_)))
    })
    .await;
    host.log().into_iter().find_map(|entry| match entry {
        Entry::AgentTurnStarted(turn) => Some(turn),
        _ => None,
    })
}

/// `future`'s output, or a violation when it doesn't come within
/// [`PROMPTLY`].
async fn promptly<F: Future>(what: &str, future: F) -> Result<F::Output, String> {
    tokio::time::timeout(PROMPTLY, future)
        .await
        .map_err(|_| format!("{what} didn't return within {PROMPTLY:?}"))
}

fn expect_ok(
    what: &str,
    result: Result<Result<(), DriverError>, String>,
    found: &mut Vec<String>,
) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => found.push(format!("{what} failed: {error}")),
        Err(violation) => found.push(violation),
    }
}

/// Let a driver process what the native side sent when there is nothing in
/// particular to wait for.
async fn quiesce() {
    for _ in 0..QUIESCE {
        tokio::task::yield_now().await;
    }
}

/// Add the rules every log keeps, and the logs themselves when anything was
/// found.
fn finish(mut found: Vec<String>, hosts: &[&Arc<RecordingHost>]) -> Vec<String> {
    for host in hosts {
        found.extend(checks::hygiene(&host.log()));
    }
    if !found.is_empty() {
        for (index, host) in hosts.iter().enumerate() {
            let log = render(&host.log());
            found.push(format!("log of session {index}:\n{log}"));
        }
    }
    found
}

fn render(log: &[Entry]) -> String {
    log.iter()
        .enumerate()
        .map(|(at, entry)| format!("{at:>4}  {entry:?}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn turn_ref(turn_id: &str, attempt: u32) -> TurnRef {
    TurnRef {
        turn_id: TurnId::new(turn_id),
        attempt,
    }
}

fn dispatch(op_id: &str, turn: &TurnRef) -> Dispatch {
    Dispatch {
        op_id: op_id.to_string(),
        turn: turn.clone(),
        input: vec![PromptInputBlock::Text {
            text: "Run the tests.".to_string(),
        }],
    }
}

/// The session every scenario opens.
pub fn open_session() -> OpenSession {
    OpenSession {
        // A name only: drivers under test don't touch the file system here.
        cwd: PathBuf::from("driver-contract-fixture"),
        segment: "s0".to_owned(),
        history: Vec::new(),
        mcp_servers: Vec::new(),
        initial_options: Vec::new(),
        instructions: None,
        trust: TrustDecision::NotAsked,
        one_shot: None,
        suggest_prompts: false,
    }
}
