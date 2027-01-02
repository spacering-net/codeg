//! Holding a turn-driven run open while its agent still works after the turn.
//!
//! The engines that drive an agent turn by turn — work tasks and automations —
//! settle a run when its prompt's `TurnComplete` arrives, and settling ends the
//! connection. That used to be unconditional, and ending the connection ends
//! the agent CLI with everything it still had going: an agent that started its
//! test gate as a background shell (or a `Monitor` waiting on it) and ended its
//! turn with "I'll report when it finishes" had the gate killed a few
//! milliseconds later, and the run settled on that "still running" sentence.
//!
//! Claude Code does not need a prompt to carry on: when a background task
//! finishes it writes a `<task-notification>` and starts a turn of its own to
//! read the result. claude-agent-acp (0.97.0+) publishes that turn as an AIR
//! async task of type `turn` (`autonomous-turn-<uuid>`) for as long as it runs,
//! next to the rows of the background shells and monitors themselves, so the
//! connection's async-task table is a complete "still working" signal for
//! everything but background sub-agents, which it never carries and the
//! transcript watcher alone counts — and
//! [`SessionState::has_active_background_work`] already reads it (together
//! with the transcript watcher's count) for the idle sweeps. The turn itself
//! never reaches the wire as a prompt's turn; its answer arrives only as the
//! watcher's `BackgroundActivity` turns (see
//! [`SessionState::last_background_reply`]).
//!
//! So an engine asks [`should_hold`] at its turn's end, and when the answer is
//! yes it leaves the connection up and awaits [`wait_until_settled`]: the run
//! settles once nothing is running and nothing has moved for [`HOLD_QUIET`],
//! when nothing has moved for the whole cap ([`HoldTiming::from_env`]) — a
//! task's output moves it, and so does any step of any agent it started
//! (`acp::collab`), so a long run that keeps writing is waited for —
//! when the caller stops the
//! wait, or when the connection goes away by itself.

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

use crate::acp::connection::{hosted, session_host};
use crate::acp::manager::{ConnectionBusy, ConnectionManager};
use crate::acp::session_state::{background_keepalive_max_age, SessionState};
use crate::acp::types::{
    async_task_state_is_terminal, BackgroundOutstandingTask, BackgroundTaskKind, ConnectionStatus,
};
use crate::models::agent::AgentType;

/// How often a held connection is looked at.
pub const HOLD_POLL: Duration = Duration::from_secs(2);

/// How long a held connection must stay idle — nothing running, no activity
/// reported — before the run settles. Covers the gap between a background
/// task's terminal frame and the announcement of the turn the agent starts to
/// read its result: claude-agent-acp announces that turn the moment the CLI
/// reports itself running again (milliseconds, measured up to about a second),
/// so this mostly buys margin, at the price of settling a little later.
pub const HOLD_QUIET: Duration = Duration::from_secs(15);

/// [`HoldTiming::cap`] where the setting that has it is off.
const DEFAULT_CAP: Duration = Duration::from_secs(3600);

/// What a run failed on whose wait was cut off ([`HoldResult::cut_off`]).
pub const CUT_OFF: &str = "The agent's process ended before all of its work was done.";

/// The async-task type claude-agent-acp gives a turn Claude Code started on
/// its own. It is the agent working, not work the agent left running, so it
/// keeps a hold open but is never listed as one of the things waited for.
const AUTONOMOUS_TURN_TASK_TYPE: &str = "turn";

/// The clock of a hold: how often it looks, how long it must stay quiet, and
/// the longest it may go with nothing moving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldTiming {
    pub poll: Duration,
    pub quiet: Duration,
    pub cap: Duration,
    /// Background work of the agent's own is waited for. What agents it started
    /// have left, and the user's answers, always are.
    pub own_work: bool,
}

impl HoldTiming {
    /// [`HOLD_POLL`] and [`HOLD_QUIET`], capped at the background keep-alive's
    /// window (`CODEG_ACP_BACKGROUND_KEEPALIVE_MAX_SECS`, default an hour) —
    /// the same answer the idle sweeps give to "how long may background work
    /// keep a connection alive". `0` there: such work isn't waited for.
    pub fn from_env() -> Self {
        Self::within(background_keepalive_max_age().to_std().unwrap_or_default())
    }

    fn within(cap: Duration) -> Self {
        let own_work = !cap.is_zero();
        Self {
            poll: HOLD_POLL,
            quiet: HOLD_QUIET,
            cap: if own_work { cap } else { DEFAULT_CAP },
            own_work,
        }
    }
}

/// Whether this agent carries on by itself once its background work ends, so
/// that keeping the connection up gets the work's result read. Claude Code
/// starts a turn for every `<task-notification>`, and so does the native
/// Antigravity CLI (the legacy 1.5.0 adapter has no task store, so its
/// connections never count background work and never hold); Grok starts turns
/// of its own on its idle loop, and Copilot one for a background command's or
/// sub-agent's end; Codex starts one for a sub-agent's end, and the
/// driver has it start one for a command's (`drivers/codex/ended.rs`); OpenCode
/// and ZCode start one for the end of either, which only their own servers tell:
/// one that a custom agent runs over ACP counts among the others. Those wait to be
/// prompted — keeping their connection up would only keep the run from
/// settling, with nobody left to read what the work produced.
/// Otherwise a custom agent is as the built-in one whose CLI it launches.
pub fn agent_resumes_after_background_work(agent_type: AgentType) -> bool {
    matches!(agent_type, AgentType::OpenCode | AgentType::ZCode)
        || matches!(
            crate::acp::agent_family::builtin_family(agent_type),
            AgentType::ClaudeCode
                | AgentType::Codex
                | AgentType::Grok
                | AgentType::Antigravity
                | AgentType::Copilot
        )
}

/// A wire label for a [`ConnectionBusy`] reason (timeline payloads, logs).
pub fn busy_label(reason: ConnectionBusy) -> &'static str {
    match reason {
        ConnectionBusy::Turn => "turn",
        ConnectionBusy::PendingPermission => "pending_permission",
        ConnectionBusy::BackgroundWork => "background_work",
        ConnectionBusy::RemoteControl => "remote_control",
        ConnectionBusy::DelegatedChild => "delegated_child",
        ConnectionBusy::Goal => "goal",
        ConnectionBusy::ScheduledJob => "scheduled_job",
    }
}

/// [`TurnEndProbe::activity`]: the watcher's clock, the async-task table's,
/// and the newest async-task output.
pub type ActivityClocks = (
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
);

/// What a connection is doing after its turn ended, read in one go.
#[derive(Debug, Clone)]
pub struct TurnEndProbe {
    /// The first reason the run must not settle yet (see [`turn_end_blocker`]).
    pub blocker: Option<ConnectionBusy>,
    /// The clocks the agent's background work moves: the transcript
    /// watcher's (which a task's output moves too), the async-task table's,
    /// and the newest output a running async-task row wrote
    /// ([`SessionState::latest_async_task_output`]). A change between two
    /// looks is activity even when nothing is running at either instant — a
    /// background task's terminal frame, say, just before the turn that reads
    /// it opens.
    pub activity: ActivityClocks,
    /// How many events a natively hosted session has published: a change is
    /// activity like the clocks'. An ACP connection has those, and counts its
    /// events only while a turn runs; else 0.
    pub events: u64,
    /// See [`SessionState::last_background_reply`].
    pub last_background_reply: Option<(DateTime<Utc>, String)>,
    /// When the connection's last turn ended
    /// ([`SessionState::last_turn_completed_at`]), with the answer it gave, if
    /// any — on the same clock as `last_background_reply`, so the two can be
    /// ordered.
    pub last_turn: Option<(DateTime<Utc>, Option<String>)>,
    /// The turn in flight waits for a usage limit to reset, which can take
    /// hours: it shows nothing meanwhile, and that is no sign of a stall.
    pub waits_on_limit: bool,
    /// The user hasn't answered a question the agent asked, which can take as
    /// long.
    pub waits_on_user: bool,
    /// Agents of its own have work left ([`SessionState::agents_left`]).
    pub agents_left: bool,
    /// The background work still running and the agents at work, one short
    /// description each.
    pub running: Vec<String>,
}

/// Why a connection whose turn just ended must stay up, or `None` when its
/// run can settle now.
///
/// The idle sweep's reasons ([`crate::acp::manager`]'s `teardown_blocker`),
/// narrowed to what the agent itself is still doing:
/// - a permission the agent is waiting on;
/// - background work, for an agent that carries on by itself once it ends
///   ([`agent_resumes_after_background_work`]);
/// - a question of its own that the user hasn't answered: the answer comes as
///   a message;
/// - agents it started that have work left, or something to tell it still
///   ([`SessionState::agents_left`]): they are part of the work, whatever the
///   agent. So is a turn that takes in what they said, which may have begun by
///   the time an engine hears of the one before;
/// - a turn in flight — one the agent started on its own (Grok), or a prompt
///   someone sent the session meanwhile. Last, because it alone never STARTS
///   a hold (see [`should_hold`]); it only keeps one going.
///
/// Not Remote Control, an open goal loop or a job the agent scheduled: none is
/// work the turn left behind, and a run doesn't wait for them (it settles, the
/// connection ends).
pub fn turn_end_blocker(
    state: &SessionState,
    agent_type: AgentType,
    now: DateTime<Utc>,
) -> Option<ConnectionBusy> {
    if state.pending_permission.is_some() || state.agents_asks {
        return Some(ConnectionBusy::PendingPermission);
    }
    if agent_resumes_after_background_work(agent_type)
        && background_work_running(state, agent_type, now)
    {
        return Some(ConnectionBusy::BackgroundWork);
    }
    if state.agents_left() {
        return Some(ConnectionBusy::DelegatedChild);
    }
    if state.turn_in_flight || state.status == ConnectionStatus::Prompting {
        return Some(ConnectionBusy::Turn);
    }
    None
}

/// Whether this agent's async-task table carries every kind of background
/// work it runs but its sub-agents, so that the table can stand in for the
/// watcher's count of everything else. claude-agent-acp publishes every
/// background shell and monitor there (a sub-agent's own included), and the
/// agent's own follow-up turn — but never a sub-agent (`isSubagentTask`):
/// those the watcher alone counts ([`watcher_only_task`]). Grok publishes only
/// its workflow runs: its background sub-agents are counted by
/// `BackgroundActivity` alone, and so is everything else when the table is
/// not complete.
fn async_table_is_complete(agent_type: AgentType) -> bool {
    matches!(agent_type, AgentType::ClaudeCode)
}

/// Whether a watcher task is one the complete async-task table never carries:
/// a background sub-agent.
fn watcher_only_task(task: &BackgroundOutstandingTask) -> bool {
    task.kind == BackgroundTaskKind::Agent
}

/// Whether the async-task table decides what still runs, the watcher keeping
/// only what the table never carries ([`watcher_only_task`]) — see
/// [`background_work_running`].
fn async_table_decides(state: &SessionState, agent_type: AgentType) -> bool {
    async_table_is_complete(agent_type) && !state.async_tasks.is_empty()
}

/// Whether background work still runs, for a hold.
///
/// The idle sweeps OR the transcript watcher's count with the async-task table
/// ([`SessionState::has_active_background_work`]): a false "still running"
/// costs them one idle connection. A hold pays more for one — a task stuck in
/// "running" until the cap — so once an adapter whose table is complete
/// ([`async_table_is_complete`]) has published a row, that table decides
/// for everything it carries: it holds an explicit terminal state per task,
/// where the watcher infers its count from transcript records that can go
/// missing. What the table never carries — a background sub-agent — the
/// watcher still decides: a finished shell's row must not hide a sub-agent
/// still running. Any other adapter — one that never published a row, or one
/// whose table covers only part of its work — keeps the OR: a source that
/// only one of them reports must not settle the run under work still running.
fn background_work_running(
    state: &SessionState,
    agent_type: AgentType,
    now: DateTime<Utc>,
) -> bool {
    if async_table_decides(state, agent_type) {
        state.has_live_async_task(now) || state.has_outstanding_background_agent(now)
    } else {
        state.has_active_background_work(now)
    }
}

/// Most descriptions kept per probe — what a card or a timeline entry has room
/// for, not a functional limit.
pub(crate) const MAX_RUNNING_LISTED: usize = 8;
/// Longest single description, in chars.
pub(crate) const MAX_DESCRIPTION_CHARS: usize = 120;

/// The background work still running on this connection, described: the
/// async-task rows that are not terminal (the agent's own autonomous turn
/// aside), and what the transcript watcher still counts — only what the table
/// never carries when the table decides (the same source rule as
/// [`background_work_running`]).
///
/// The agents of its own that have work left come after.
fn running_work(state: &SessionState, agent_type: AgentType) -> Vec<String> {
    fn push(text: &str, out: &mut Vec<String>) {
        let text: String = text.trim().chars().take(MAX_DESCRIPTION_CHARS).collect();
        if !text.is_empty() && !out.contains(&text) {
            out.push(text);
        }
    }
    let mut ids = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for task in state.async_tasks.values() {
        if async_task_state_is_terminal(&task.state) || task.task_type == AUTONOMOUS_TURN_TASK_TYPE
        {
            continue;
        }
        ids.insert(task.task_id.as_str());
        let label = if task.description.trim().is_empty() {
            &task.name
        } else {
            &task.description
        };
        push(label, &mut out);
    }
    let table_decides = async_table_decides(state, agent_type);
    for task in &state.background_outstanding_tasks {
        if table_decides && !watcher_only_task(task) {
            continue;
        }
        if ids.insert(task.task_id.as_str()) {
            push(
                task.description.as_deref().unwrap_or(&task.task_id),
                &mut out,
            );
        }
    }
    for agent in &state.agents_at_work {
        push(&agent.label(), &mut out);
    }
    out.truncate(MAX_RUNNING_LISTED);
    out
}

/// Read a connection for [`TurnEndProbe`]. `None` when it is no longer usable:
/// gone from the map, or its agent ended (`Disconnected` / `Error`).
pub fn probe(
    state: &SessionState,
    agent_type: AgentType,
    now: DateTime<Utc>,
) -> Option<TurnEndProbe> {
    if matches!(
        state.status,
        ConnectionStatus::Disconnected | ConnectionStatus::Error
    ) {
        return None;
    }
    if let Some(hosted) = hosted::of(&state.connection_id) {
        return Some(hosted.turn_end_probe(state, now));
    }
    let runs = state.turn_in_flight || state.status == ConnectionStatus::Prompting;
    Some(TurnEndProbe {
        blocker: turn_end_blocker(state, agent_type, now),
        activity: (
            state.background_activity_at,
            state.async_task_activity_at.max(state.agents_moved_at),
            state.latest_async_task_output(),
        ),
        events: if runs { state.event_seq } else { 0 },
        last_background_reply: state.last_background_reply.clone(),
        last_turn: state
            .last_turn_completed_at
            .map(|at| (at, turn_reply_of(state).map(|(_, text)| text))),
        waits_on_limit: session_host::of(&state.connection_id)
            .is_some_and(|host| host.shell().turn_status().waiting_on_limit()),
        waits_on_user: state.agents_asks,
        agents_left: state.agents_left(),
        running: running_work(state, agent_type),
    })
}

/// Whether the run whose turn on `conn_id` just ended with `stop_reason` should
/// be held open instead of settled — and if so, what the connection is doing.
///
/// Only a turn that ended normally (`end_turn`) is held: a cancel, an error or
/// a refused prompt settles at once, as it always has. And only for work the
/// turn left behind — a turn already running again (a prompt someone sent the
/// session the moment it ended) is not that, and settles as before; once a
/// hold is on, though, such a turn keeps it going. An engine may add conditions
/// of its own on top: for a work task, that the agent did not close it with
/// `task_complete` already.
pub async fn should_hold(
    manager: &ConnectionManager,
    conn_id: &str,
    stop_reason: &str,
    timing: &HoldTiming,
) -> Option<TurnEndProbe> {
    if stop_reason != "end_turn" {
        return None;
    }
    let mut probe = manager.turn_end_probe(conn_id).await?;
    // Also where work of its own holds it already: some callers wait for what
    // the agents have left alone.
    if !probe.agents_left && manager.agents_hold(conn_id).await {
        probe.blocker.get_or_insert(ConnectionBusy::DelegatedChild);
        probe.agents_left = true;
    }
    let held_by = probe.waits_for(timing);
    held_by.is_some_and(|b| b != ConnectionBusy::Turn).then_some(probe)
}

/// How a hold ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldOutcome {
    /// Nothing ran and nothing moved for [`HoldTiming::quiet`].
    Drained,
    /// [`HoldTiming::cap`] ran out with work still going.
    TimedOut,
    /// The caller cancelled the wait.
    Stopped,
    /// The user stopped the conversation meanwhile.
    Cancelled,
    /// The connection went away by itself (its agent exited, or something else
    /// ended it).
    ConnectionLost,
}

impl HoldOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            HoldOutcome::Drained => "drained",
            HoldOutcome::TimedOut => "timeout",
            HoldOutcome::Stopped => "stopped",
            HoldOutcome::Cancelled => "cancelled",
            HoldOutcome::ConnectionLost => "connection_lost",
        }
    }
}

/// The answer the connection's last turn gave, stamped when that turn ended
/// ([`SessionState::last_turn_completed_at`]).
fn turn_reply_of(state: &SessionState) -> Option<(DateTime<Utc>, String)> {
    if let Some(hosted) = hosted::of(&state.connection_id) {
        return hosted.last_reply();
    }
    let at = state.last_turn_completed_at?;
    let text = state
        .last_assistant_text
        .clone()
        .filter(|text| !text.trim().is_empty())?;
    Some((at, text))
}

/// Read [`turn_reply_of`] off a live connection: what a turn that just ended
/// on a held connection leaves for the settle ([`LaterTurns::record`]).
pub async fn last_turn_reply(
    manager: &ConnectionManager,
    conn_id: &str,
) -> Option<(DateTime<Utc>, String)> {
    let (state, _) = manager.get_state_and_emitter(conn_id).await?;
    let state = state.read().await;
    turn_reply_of(&state)
}

impl TurnEndProbe {
    /// [`Self::blocker`], as far as `timing` has it waited for.
    fn waits_for(&self, timing: &HoldTiming) -> Option<ConnectionBusy> {
        self.blocker
            .filter(|busy| timing.own_work || self.agents_left || *busy == ConnectionBusy::Turn)
    }

    /// The answer the connection's last turn gave, with when it ended.
    fn turn_reply(&self) -> Option<(DateTime<Utc>, String)> {
        match &self.last_turn {
            Some((at, Some(text))) => Some((*at, text.clone())),
            _ => None,
        }
    }

    /// When the turn this probe followed ended — the start of a hold begun on
    /// it, on the clock its answers are stamped with
    /// ([`HoldResult::latest_reply`]). Now, for a connection that never
    /// recorded one.
    pub fn turn_ended_at(&self) -> DateTime<Utc> {
        self.last_turn
            .as_ref()
            .map(|(at, _)| *at)
            .unwrap_or_else(Utc::now)
    }
}

/// What the turns that ended on a held connection after the held one leave
/// for its settle. A turn the agent starts on its own (Grok), or a prompt
/// someone sends the task's session while it waits, ends with a
/// `TurnComplete` of its own — a later word on the run than the held turn's
/// `end_turn` and answer.
#[derive(Debug, Default)]
pub struct LaterTurns {
    /// The newest answer one of them gave, stamped by the session when its
    /// turn ended ([`last_turn_reply`]). Kept here because the session keeps
    /// only its last turn's answer — a turn that said nothing clears it — and
    /// goes with the connection.
    pub reply: Option<(DateTime<Utc>, String)>,
    /// How the first such turn that did not end normally (`end_turn`) ended:
    /// stopped, refused, failed. The run settles that way.
    pub ended: Option<String>,
}

impl LaterTurns {
    /// Note a later turn's end, with the connection's last turn answer read
    /// as it was handled. `true` when it ends the wait: a turn that was
    /// stopped or failed is how the run ends now, as it would have been for
    /// the held turn itself.
    pub fn record(
        &mut self,
        stop_reason: &str,
        reply: Option<(DateTime<Utc>, String)>,
    ) -> bool {
        if let Some(reply) = reply {
            if self.reply.as_ref().is_none_or(|(at, _)| *at < reply.0) {
                self.reply = Some(reply);
            }
        }
        if stop_reason == "end_turn" {
            return false;
        }
        self.ended.get_or_insert_with(|| stop_reason.to_string());
        true
    }
}

/// What [`wait_until_settled`] saw last.
#[derive(Debug, Clone)]
pub struct HoldResult {
    pub outcome: HoldOutcome,
    /// The last look at the connection, `None` once it is gone. Read the
    /// agent's final answer and what is still running from it — before ending
    /// the connection, after which there is nothing left to read.
    pub last: Option<TurnEndProbe>,
}

impl HoldResult {
    /// The newest answer the agent gave after `since` — the held turn's end
    /// ([`TurnEndProbe::turn_ended_at`]) — if any: what it wrote in a turn of
    /// its own (the result it read once its background work finished), or the
    /// answer of a later turn on the connection (as the last look found it, or
    /// as `later` kept it), whichever came last. All are stamped by the
    /// session as they arrive, so the order is theirs, not that of whoever
    /// read them.
    pub fn latest_reply(&self, since: DateTime<Utc>, later: &LaterTurns) -> Option<String> {
        let probe = self.last.as_ref();
        let background = probe.and_then(|probe| probe.last_background_reply.clone());
        let turn = probe.and_then(TurnEndProbe::turn_reply);
        [background, turn, later.reply.clone()]
            .into_iter()
            .flatten()
            .filter(|(at, _)| *at > since)
            .max_by_key(|(at, _)| *at)
            .map(|(_, text)| text)
    }

    /// What the run ends with, its held turn having ended with `held`: a stop
    /// of the user's cancels it, and a later turn that ended otherwise than
    /// normally ends it so.
    pub fn stop_reason(&self, later: &LaterTurns, held: &str) -> String {
        match (self.outcome, &later.ended) {
            (HoldOutcome::Cancelled, _) => "cancelled".to_owned(),
            (_, Some(ended)) => ended.clone(),
            _ => held.to_owned(),
        }
    }

    /// The connection went while agents it started had work left, or a question
    /// its answer to come: nobody can take that in, and what was said last isn't
    /// the end of it.
    pub fn cut_off(&self) -> bool {
        self.outcome == HoldOutcome::ConnectionLost
            && self.last.as_ref().is_some_and(|probe| probe.agents_left)
    }

    /// What was still running when the wait ended (empty once drained).
    pub fn leftover(&self) -> &[String] {
        match self.outcome {
            HoldOutcome::TimedOut | HoldOutcome::Stopped | HoldOutcome::Cancelled => self
                .last
                .as_ref()
                .map(|probe| probe.running.as_slice())
                .unwrap_or(&[]),
            HoldOutcome::Drained | HoldOutcome::ConnectionLost => &[],
        }
    }
}

/// Wait until the run held on `conn_id` can settle. See the module docs.
#[codeg_macros::boxed_async]
pub async fn wait_until_settled(
    manager: &ConnectionManager,
    conn_id: &str,
    timing: HoldTiming,
    stop: &CancellationToken,
) -> HoldResult {
    // No sweep lets the connection go meanwhile.
    let _awaited = match manager.get_state(conn_id).await {
        Some(state) => Some(state.write().await.await_done()),
        None => None,
    };
    // The cap counts from the last time the agent's background reports moved
    // (the hold's start, at first), not from the start: a run that keeps
    // working is waited for however long it takes, and only one that has
    // shown nothing for the whole window times out.
    let mut last_moved = tokio::time::Instant::now();
    let mut quiet_since: Option<tokio::time::Instant> = None;
    let mut last: Option<TurnEndProbe> = None;
    loop {
        if stop.is_cancelled() {
            // Looked at afresh: the last poll may be a whole interval old, or
            // not have happened yet when the stop came straight away.
            let last = manager.turn_end_probe(conn_id).await.or(last);
            return HoldResult {
                outcome: HoldOutcome::Stopped,
                last,
            };
        }
        let Some(probe) = manager.turn_end_probe(conn_id).await else {
            // The last look is all that is left of what the agent said: a
            // follow-up reply it gave before going away still counts.
            return HoldResult {
                outcome: HoldOutcome::ConnectionLost,
                last,
            };
        };
        // Before what is left is looked at: what waits for one the user stopped
        // doesn't count there.
        if manager.stopped_by_user(conn_id).await {
            return HoldResult {
                outcome: HoldOutcome::Cancelled,
                last: Some(probe),
            };
        }
        let now = tokio::time::Instant::now();
        // Without agents, what moves is the work that isn't waited for.
        let moved = (timing.own_work || probe.agents_left)
            && last
                .as_ref()
                .is_some_and(|prev| (prev.activity, prev.events) != (probe.activity, probe.events));
        let busy = probe.waits_for(&timing).is_some() || moved;
        if moved || probe.waits_on_limit || probe.waits_on_user {
            last_moved = now;
        }
        last = Some(probe);
        if busy {
            quiet_since = None;
        } else if now.duration_since(*quiet_since.get_or_insert(now)) >= timing.quiet {
            // By what is kept, before it counts as over: the connection may
            // not have been told yet.
            if manager.agents_hold(conn_id).await {
                quiet_since = None;
            } else {
                return HoldResult {
                    outcome: HoldOutcome::Drained,
                    last,
                };
            }
        }
        if now.duration_since(last_moved) >= timing.cap {
            return HoldResult {
                outcome: HoldOutcome::TimedOut,
                last,
            };
        }
        tokio::select! {
            _ = tokio::time::sleep(timing.poll) => {}
            _ = stop.cancelled() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::types::{AcpEvent, AsyncTaskDelta};
    use crate::web::event_bridge::EventEmitter;

    const CONN: &str = "conn-held";

    fn timing(cap_secs: u64) -> HoldTiming {
        HoldTiming {
            poll: HOLD_POLL,
            quiet: HOLD_QUIET,
            cap: Duration::from_secs(cap_secs),
            own_work: true,
        }
    }

    fn delta(task_id: &str, task_type: &str, state: &str, spawned: bool) -> AcpEvent {
        let delta: AsyncTaskDelta = serde_json::from_value(serde_json::json!({
            "task_id": task_id,
            "spawned": spawned,
            "name": format!("{task_type} {task_id}"),
            "task_type": task_type,
            "description": format!("run {task_id}"),
            "state": state,
        }))
        .expect("delta");
        AcpEvent::AsyncTask { delta }
    }

    async fn connection(agent_type: AgentType) -> ConnectionManager {
        let manager = ConnectionManager::new();
        manager
            .insert_test_connection(CONN, agent_type, None, EventEmitter::Noop)
            .await;
        manager
    }

    async fn apply(manager: &ConnectionManager, event: AcpEvent) {
        let state = manager.get_state(CONN).await.expect("state");
        state.write().await.apply_event(&event);
    }

    #[tokio::test]
    async fn only_self_resuming_agents_hold_for_background_work() {
        for (agent_type, held) in [
            (AgentType::ClaudeCode, true),
            (AgentType::Grok, true),
            (AgentType::Antigravity, true),
            (AgentType::Copilot, true),
            (AgentType::Codex, true),
            (AgentType::OpenCode, true),
            (AgentType::ZCode, true),
            (AgentType::Gemini, false),
        ] {
            let manager = connection(agent_type).await;
            apply(&manager, delta("b1", "shell", "running", true)).await;
            let probe = should_hold(&manager, CONN, "end_turn", &timing(3600)).await;
            assert_eq!(probe.is_some(), held, "{agent_type:?}");
            if let Some(probe) = probe {
                assert_eq!(probe.blocker, Some(ConnectionBusy::BackgroundWork));
                assert_eq!(probe.running, vec!["run b1".to_string()]);
            }
        }
    }

    /// Its turns end with work running as the built-in one's do.
    #[test]
    fn a_custom_agent_resumes_as_the_cli_it_launches_does() {
        use crate::acp::custom_registry::{
            hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
            NpxSpec,
        };
        let def = |id: &str, cmd: &str| CustomAgentDef {
            registry_id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            version: String::new(),
            distribution_kind: CustomDistributionKind::Npx,
            spec: CustomAgentSpec {
                npx: Some(NpxSpec {
                    package: format!("{id}@1.0.0"),
                    cmd: Some(cmd.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            icon_url: None,
            skills_shared_store: false,
            skills_dir: None,
            source: Default::default(),
            version_probe: None,
            supports_mcp: true,
            client_capabilities: Default::default(),
        };
        let _guard = hydrate_test_guard();
        let errors = hydrate(&[
            def("my-copilot", "copilot"),
            def("my-zcode", "zcode-acp-server"),
            def("other", "other-cli"),
        ]);
        assert!(errors.is_empty(), "{errors:?}");
        for (id, resumes) in [("my-copilot", true), ("my-zcode", false), ("other", false)] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(agent_resumes_after_background_work(agent), resumes, "{id}");
        }
        hydrate(&[]);
    }

    #[tokio::test]
    async fn only_a_normal_turn_end_with_work_left_holds() {
        let manager = connection(AgentType::ClaudeCode).await;
        assert!(
            should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_none(),
            "nothing running: settle now"
        );
        apply(&manager, delta("b1", "shell", "running", true)).await;
        for stop_reason in ["cancelled", "max_tokens", "refusal", "rejected"] {
            assert!(
                should_hold(&manager, CONN, stop_reason, &timing(3600)).await.is_none(),
                "{stop_reason}"
            );
        }
        assert!(should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_some());
        assert!(
            should_hold(&manager, "conn-gone", "end_turn", &timing(3600))
                .await
                .is_none(),
            "no connection, nothing to hold"
        );
    }

    /// What agents it started have left is part of the work, whatever the agent.
    #[tokio::test]
    async fn agents_at_work_hold_any_agent() {
        let manager = connection(AgentType::Codex).await;
        let state = manager.get_state(CONN).await.expect("state");
        let left = |agents: &[&str], mail, asks| AcpEvent::AgentsAtWork {
            agents: agents
                .iter()
                .map(|name| crate::acp::types::AgentAtWork {
                    conversation_id: 7,
                    title: (*name).to_owned(),
                })
                .collect(),
            mail,
            asks,
        };
        for (left, blocker) in [
            (left(&["ui"], false, false), Some(ConnectionBusy::DelegatedChild)),
            (left(&[], true, false), Some(ConnectionBusy::DelegatedChild)),
            (left(&[], false, true), Some(ConnectionBusy::PendingPermission)),
            (left(&[], false, false), None),
        ] {
            state.write().await.apply_event(&left);
            let probe = should_hold(&manager, CONN, "end_turn", &timing(3600)).await;
            assert_eq!(probe.and_then(|probe| probe.blocker), blocker);
        }
    }

    /// An engine may hear of a turn's end when the next one, with what an agent
    /// said, runs already.
    #[tokio::test]
    async fn a_turn_that_takes_in_a_message_of_its_agents_holds() {
        for (delivery, held) in [(Some("cd-1"), true), (Some("goes-on"), false), (None, false)] {
            let manager = connection(AgentType::Codex).await;
            {
                let state = manager.get_state(CONN).await.expect("state");
                let mut state = state.write().await;
                state.turn_in_flight = true;
                state.collab_delivery = delivery.map(str::to_owned);
            }
            let probe = should_hold(&manager, CONN, "end_turn", &timing(3600)).await;
            assert_eq!(probe.is_some(), held, "{delivery:?}");
        }
    }

    /// It takes as long as the user does, however short the cap.
    #[tokio::test(start_paused = true)]
    async fn a_question_to_the_user_never_times_out() {
        let manager = connection(AgentType::Codex).await;
        let asks = |asks| AcpEvent::AgentsAtWork {
            agents: Vec::new(),
            mail: false,
            asks,
        };
        apply(&manager, asks(true)).await;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            tokio::spawn(async move { wait_until_settled(&manager, CONN, timing(120), &stop).await })
        };
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(!waiter.is_finished());
        apply(&manager, asks(false)).await;
        assert_eq!(waiter.await.expect("waiter").outcome, HoldOutcome::Drained);
    }

    /// An open question alone doesn't keep a connection, unless a run is to be
    /// settled by it.
    #[tokio::test]
    async fn an_idle_sweep_leaves_a_connection_a_run_waits_for() {
        let manager = connection(AgentType::Codex).await;
        let asks = AcpEvent::AgentsAtWork {
            agents: Vec::new(),
            mail: false,
            asks: true,
        };
        apply(&manager, asks).await;
        let state = manager.get_state(CONN).await.expect("state");
        state.write().await.status = ConnectionStatus::Connected;
        let stop = CancellationToken::new();
        let waiter = {
            let (manager, stop) = (manager.clone_ref(), stop.clone());
            tokio::spawn(async move { wait_until_settled(&manager, CONN, timing(60), &stop).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(manager.sweep_idle(Duration::ZERO).await, 0);
        assert!(!manager.release_removed(CONN).await.expect("there"));

        stop.cancel();
        assert_eq!(waiter.await.expect("waiter").outcome, HoldOutcome::Stopped);
        assert_eq!(manager.sweep_idle(Duration::ZERO).await, 1);
    }

    /// Whether anything is left goes by what is kept, told to the connection
    /// or not.
    #[tokio::test]
    async fn a_hold_ends_by_what_is_kept() {
        use crate::db::service::pending_question_service::{ask, close};
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/hold").await;
        let conversation = seed_conversation(&db, folder, AgentType::Codex).await;
        let manager = connection(AgentType::Codex).await;
        manager.install_collab(crate::acp::collab::testing::idle(&db.conn));
        let state = manager.get_state(CONN).await.expect("state");
        state.write().await.conversation_id = Some(conversation);
        assert!(should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_none());

        ask(&db.conn, "q1", conversation, "[]".into(), None).await.expect("asked");
        let probe = should_hold(&manager, CONN, "end_turn", &timing(3600)).await.expect("held");
        assert_eq!(probe.blocker, Some(ConnectionBusy::DelegatedChild));

        let quick = HoldTiming {
            poll: Duration::from_millis(5),
            quiet: Duration::from_millis(20),
            cap: Duration::from_secs(60),
            own_work: true,
        };
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            tokio::spawn(async move { wait_until_settled(&manager, CONN, quick, &stop).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiter.is_finished());
        assert!(close(&db.conn, "q1").await.expect("closed"));
        assert_eq!(waiter.await.expect("waiter").outcome, HoldOutcome::Drained);
    }

    /// The user stops the conversation while it waits for its agents: that is
    /// how the run ends, not the turn before.
    #[tokio::test]
    async fn a_stop_of_the_users_cancels_what_is_held() {
        use crate::acp::collab::testing::{idle, start_under};
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/stopped").await;
        let conversation = seed_conversation(&db, folder, AgentType::Codex).await;
        let manager = connection(AgentType::Codex).await;
        manager.install_collab(idle(&db.conn));
        let state = manager.get_state(CONN).await.expect("state");
        state.write().await.conversation_id = Some(conversation);
        start_under(&db.conn, conversation, "ui").await;

        let stop = CancellationToken::new();
        let quick = HoldTiming {
            poll: Duration::from_millis(5),
            ..timing(3600)
        };
        let waiter = {
            let manager = manager.clone_ref();
            tokio::spawn(async move { wait_until_settled(&manager, CONN, quick, &stop).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiter.is_finished());
        manager.collab().expect("engine").user_stops(conversation).await;
        let result = waiter.await.expect("waiter");
        assert_eq!(result.outcome, HoldOutcome::Cancelled);
        assert_eq!(result.stop_reason(&LaterTurns::default(), "end_turn"), "cancelled");
    }

    /// Keeping connections alive for background work can be turned off. What
    /// agents have left is waited for all the same.
    #[tokio::test(start_paused = true)]
    async fn agents_are_waited_for_where_background_work_is_not() {
        let off = HoldTiming::within(Duration::ZERO);
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, delta("dev", "shell", "running", true)).await;
        assert!(should_hold(&manager, CONN, "end_turn", &off).await.is_none());

        let left = |mail| AcpEvent::AgentsAtWork {
            agents: Vec::new(),
            mail,
            asks: false,
        };
        apply(&manager, left(true)).await;
        assert!(should_hold(&manager, CONN, "end_turn", &off).await.is_some());
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            tokio::spawn(async move { wait_until_settled(&manager, CONN, off, &stop).await })
        };
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(!waiter.is_finished());

        // The shell still runs, and nobody waits for that.
        apply(&manager, left(false)).await;
        assert_eq!(waiter.await.expect("waiter").outcome, HoldOutcome::Drained);
    }

    /// A turn that goes on by itself for longer than the cap isn't quiet.
    #[tokio::test(start_paused = true)]
    async fn a_long_turn_on_a_held_connection_never_times_out() {
        let manager = connection(AgentType::Gemini).await;
        let state = manager.get_state(CONN).await.expect("state");
        state.write().await.turn_in_flight = true;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            tokio::spawn(async move { wait_until_settled(&manager, CONN, timing(120), &stop).await })
        };
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            state.write().await.event_seq += 1;
        }
        assert!(!waiter.is_finished());
        state.write().await.turn_in_flight = false;
        assert_eq!(waiter.await.expect("waiter").outcome, HoldOutcome::Drained);
    }

    /// The connection of a conversation whose agents work is gone: what was
    /// said last isn't the end of it.
    #[tokio::test(start_paused = true)]
    async fn a_connection_lost_under_agents_at_work_is_cut_off() {
        for (names, cut_off) in [(vec!["ui"], true), (vec![], false)] {
            let manager = connection(AgentType::ClaudeCode).await;
            apply(&manager, delta("b1", "shell", "running", true)).await;
            let agents = names
                .into_iter()
                .map(|name| crate::acp::types::AgentAtWork {
                    conversation_id: 7,
                    title: name.to_owned(),
                })
                .collect();
            let left = AcpEvent::AgentsAtWork {
                agents,
                mail: false,
                asks: false,
            };
            apply(&manager, left).await;
            let stop = CancellationToken::new();
            let waiter = {
                let manager = manager.clone_ref();
                tokio::spawn(
                    async move { wait_until_settled(&manager, CONN, timing(3600), &stop).await },
                )
            };
            tokio::time::sleep(Duration::from_secs(10)).await;
            manager.let_go(CONN).await.expect("gone");
            let result = waiter.await.expect("waiter");
            assert_eq!(result.outcome, HoldOutcome::ConnectionLost);
            assert_eq!(result.cut_off(), cut_off);
        }
    }

    /// What the transcript watcher (or Grok's sub-agent accounting) reports:
    /// `outstanding` tasks, the one listed described as "watched build".
    fn watcher(outstanding: u32) -> AcpEvent {
        watcher_of(outstanding, BackgroundTaskKind::Shell, "watched build")
    }

    fn watcher_of(outstanding: u32, kind: BackgroundTaskKind, description: &str) -> AcpEvent {
        AcpEvent::BackgroundActivity {
            session_id: "sid".into(),
            turns: vec![],
            outstanding,
            outstanding_tasks: (outstanding > 0)
                .then(|| BackgroundOutstandingTask {
                    task_id: "w1".into(),
                    kind,
                    tool_use_id: None,
                    description: Some(description.into()),
                    started_at_ms: 0,
                })
                .into_iter()
                .collect(),
            settled: vec![],
            watermark: 0,
        }
    }

    /// claude-agent-acp never puts a sub-agent in the async-task table, only
    /// the shells it (or one of its sub-agents) runs. A finished shell's
    /// terminal row must not hide a background sub-agent the watcher still
    /// counts (#1198) — while a stale watcher shell still yields to the table.
    #[tokio::test]
    async fn a_finished_async_row_does_not_hide_a_running_sub_agent() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(
            &manager,
            watcher_of(1, BackgroundTaskKind::Agent, "background reviewer"),
        )
        .await;
        apply(&manager, delta("b1", "shell", "running", true)).await;
        apply(&manager, delta("b1", "shell", "completed", false)).await;
        let probe = should_hold(&manager, CONN, "end_turn", &timing(3600))
            .await
            .expect("the sub-agent still runs");
        assert_eq!(probe.blocker, Some(ConnectionBusy::BackgroundWork));
        assert_eq!(probe.running, vec!["background reviewer".to_string()]);

        apply(&manager, watcher_of(0, BackgroundTaskKind::Agent, "")).await;
        assert!(should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_none());
    }

    /// With async tasks published, their terminal states decide: a watcher
    /// count that never settled must not keep a run waiting for an hour. With
    /// none published, the watcher is all there is.
    #[tokio::test]
    async fn the_async_task_table_outranks_the_watcher_count() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, watcher(1)).await;
        let probe = should_hold(&manager, CONN, "end_turn", &timing(3600)).await.expect("held");
        assert_eq!(probe.running, vec!["watched build".to_string()]);

        apply(&manager, delta("b1", "shell", "running", true)).await;
        apply(&manager, delta("b1", "shell", "completed", false)).await;
        assert!(
            should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_none(),
            "every published task is terminal"
        );
    }

    /// Grok's table holds only its workflow runs; a background sub-agent is
    /// counted by `BackgroundActivity` alone. A finished workflow must not
    /// hide a sub-agent still running.
    #[tokio::test]
    async fn a_partial_async_task_table_does_not_outrank_the_other_count() {
        let manager = connection(AgentType::Grok).await;
        apply(&manager, watcher(1)).await;
        apply(&manager, delta("wf1", "workflow", "running", true)).await;
        let probe = should_hold(&manager, CONN, "end_turn", &timing(3600)).await.expect("held");
        assert_eq!(
            probe.running,
            vec!["run wf1".to_string(), "watched build".to_string()]
        );

        apply(&manager, delta("wf1", "workflow", "completed", false)).await;
        let probe = should_hold(&manager, CONN, "end_turn", &timing(3600))
            .await
            .expect("the sub-agent still runs");
        assert_eq!(probe.blocker, Some(ConnectionBusy::BackgroundWork));
        assert_eq!(probe.running, vec!["watched build".to_string()]);

        apply(&manager, watcher(0)).await;
        assert!(should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_none());
    }

    /// A turn in flight keeps a hold going but never starts one: what the
    /// held turn left behind is the question, not a turn someone started next.
    #[tokio::test]
    async fn a_turn_in_flight_alone_does_not_start_a_hold() {
        let manager = connection(AgentType::Grok).await;
        {
            let state = manager.get_state(CONN).await.expect("state");
            state.write().await.turn_in_flight = true;
        }
        assert!(should_hold(&manager, CONN, "end_turn", &timing(3600)).await.is_none());
        assert_eq!(
            manager.turn_end_probe(CONN).await.expect("probe").blocker,
            Some(ConnectionBusy::Turn),
            "but it is still work a running hold waits out"
        );
    }

    #[tokio::test]
    async fn the_agents_own_turn_keeps_the_hold_but_is_not_listed() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(
            &manager,
            delta("autonomous-turn-1", "turn", "running", true),
        )
        .await;
        apply(&manager, delta("b2", "monitor", "running", true)).await;
        let probe = manager.turn_end_probe(CONN).await.expect("probe");
        assert_eq!(probe.blocker, Some(ConnectionBusy::BackgroundWork));
        assert_eq!(probe.running, vec!["run b2".to_string()]);
    }

    /// The shape of a real hold: the gate runs, finishes, the agent's own turn
    /// opens to read it and closes; the run settles once all of that has been
    /// quiet for `HOLD_QUIET`, and not before.
    #[tokio::test(start_paused = true)]
    async fn drains_once_the_work_and_the_follow_up_turn_are_quiet() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, delta("b1", "shell", "running", true)).await;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            let stop = stop.clone();
            tokio::spawn(
                async move { wait_until_settled(&manager, CONN, timing(3600), &stop).await },
            )
        };
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!waiter.is_finished(), "the gate is still running");

        apply(&manager, delta("b1", "shell", "completed", false)).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        apply(
            &manager,
            delta("autonomous-turn-1", "turn", "running", true),
        )
        .await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!waiter.is_finished(), "the agent is reading the result");

        apply(
            &manager,
            delta("autonomous-turn-1", "turn", "completed", false),
        )
        .await;
        let settled_at = tokio::time::Instant::now();
        let result = waiter.await.expect("waiter");
        assert_eq!(result.outcome, HoldOutcome::Drained);
        let waited = tokio::time::Instant::now().duration_since(settled_at);
        assert!(
            waited >= HOLD_QUIET && waited <= HOLD_QUIET + 3 * HOLD_POLL,
            "settles one quiet window after the last activity, took {waited:?}"
        );
        assert!(result.leftover().is_empty());
        assert!(
            manager.get_state(CONN).await.is_some(),
            "waiting never ends the connection itself"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn times_out_with_what_is_still_running() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, delta("dev", "shell", "running", true)).await;
        let stop = CancellationToken::new();
        let result = wait_until_settled(&manager, CONN, timing(120), &stop).await;
        assert_eq!(result.outcome, HoldOutcome::TimedOut);
        assert_eq!(result.leftover(), ["run dev".to_string()]);
    }

    /// The cap counts from the last sign of work, not from the hold's start: a
    /// run whose background work keeps reporting is waited for past it, and
    /// times out one cap after it went quiet.
    #[tokio::test(start_paused = true)]
    async fn the_cap_counts_from_the_last_sign_of_work() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, delta("dev", "shell", "running", true)).await;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            let stop = stop.clone();
            tokio::spawn(
                async move { wait_until_settled(&manager, CONN, timing(120), &stop).await },
            )
        };
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            apply(&manager, watcher(1)).await;
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(
            !waiter.is_finished(),
            "240 s in, past a 120 s cap, but it reported a minute ago"
        );
        let quiet_from = tokio::time::Instant::now() - Duration::from_secs(60);
        let result = waiter.await.expect("waiter");
        assert_eq!(result.outcome, HoldOutcome::TimedOut);
        let waited = tokio::time::Instant::now().duration_since(quiet_from);
        assert!(
            waited >= Duration::from_secs(120)
                && waited <= Duration::from_secs(120) + 3 * HOLD_POLL,
            "times out one cap after the last report, took {waited:?}"
        );
    }

    /// A running async-task row that only writes to its output file — no
    /// frames after its announcement — is still work moving: the hold waits
    /// past the cap while the file changes, and times out one cap after it
    /// stopped.
    #[tokio::test(start_paused = true)]
    async fn an_async_task_writing_its_output_file_keeps_the_hold() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("dev.output");
        std::fs::write(&output, "").unwrap();
        let manager = connection(AgentType::ClaudeCode).await;
        let AcpEvent::AsyncTask { mut delta } = delta("dev", "shell", "running", true) else {
            unreachable!()
        };
        delta.output_file_path = Some(output.display().to_string());
        apply(&manager, AcpEvent::AsyncTask { delta }).await;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            let stop = stop.clone();
            tokio::spawn(
                async move { wait_until_settled(&manager, CONN, timing(120), &stop).await },
            )
        };
        for written in 1..=3u64 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&output)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(written))
                .unwrap();
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(
            !waiter.is_finished(),
            "240 s in, past a 120 s cap, but the file changed a minute ago"
        );
        let quiet_from = tokio::time::Instant::now() - Duration::from_secs(60);
        let result = waiter.await.expect("waiter");
        assert_eq!(result.outcome, HoldOutcome::TimedOut);
        let waited = tokio::time::Instant::now().duration_since(quiet_from);
        assert!(
            waited >= Duration::from_secs(120)
                && waited <= Duration::from_secs(120) + 3 * HOLD_POLL,
            "times out one cap after the last write, took {waited:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_the_wait_at_once() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, delta("dev", "shell", "running", true)).await;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            let stop = stop.clone();
            tokio::spawn(
                async move { wait_until_settled(&manager, CONN, timing(3600), &stop).await },
            )
        };
        tokio::time::sleep(Duration::from_secs(30)).await;
        stop.cancel();
        let result = waiter.await.expect("waiter");
        assert_eq!(result.outcome, HoldOutcome::Stopped);
        assert_eq!(result.leftover(), ["run dev".to_string()]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_goes_away_ends_the_wait() {
        let manager = connection(AgentType::ClaudeCode).await;
        apply(&manager, delta("b1", "shell", "running", true)).await;
        let stop = CancellationToken::new();
        let waiter = {
            let manager = manager.clone_ref();
            let stop = stop.clone();
            tokio::spawn(
                async move { wait_until_settled(&manager, CONN, timing(3600), &stop).await },
            )
        };
        let since = Utc::now();
        {
            let state = manager.get_state(CONN).await.expect("state");
            // Stamped strictly after `since`: two back-to-back `Utc::now()`
            // reads can be equal, and `latest_reply` only keeps `> since`.
            state.write().await.last_background_reply =
                Some((since + chrono::Duration::seconds(1), "all green".into()));
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        manager.disconnect(CONN).await.expect("disconnect");
        let result = waiter.await.expect("waiter");
        assert_eq!(result.outcome, HoldOutcome::ConnectionLost);
        assert_eq!(
            result
                .latest_reply(since, &LaterTurns::default())
                .as_deref(),
            Some("all green"),
            "what the agent said before going away is kept"
        );
    }

    fn answered(
        background: Option<(DateTime<Utc>, &str)>,
        turn: Option<(DateTime<Utc>, Option<&str>)>,
    ) -> HoldResult {
        HoldResult {
            outcome: HoldOutcome::Drained,
            last: Some(TurnEndProbe {
                blocker: None,
                activity: (None, None, None),
                events: 0,
                last_background_reply: background.map(|(at, text)| (at, text.to_string())),
                last_turn: turn.map(|(at, text)| (at, text.map(str::to_string))),
                waits_on_limit: false,
                waits_on_user: false,
                agents_left: false,
                running: Vec::new(),
            }),
        }
    }

    #[test]
    fn a_follow_up_reply_counts_only_after_the_hold_began() {
        let since = Utc::now();
        let secs = chrono::Duration::seconds;
        let none = LaterTurns::default();
        assert_eq!(
            answered(Some((since + secs(5), "all green")), None).latest_reply(since, &none),
            Some("all green".to_string())
        );
        assert_eq!(
            answered(Some((since - secs(5), "all green")), None).latest_reply(since, &none),
            None,
            "an answer from before the hold is the turn's own, already captured"
        );
        assert_eq!(
            answered(None, Some((since, Some("still running")))).latest_reply(since, &none),
            None,
            "the held turn's own answer is not a later one"
        );
    }

    /// A background reply and a later turn's answer: the newer one is the
    /// run's result, whichever kind it is — by when the session stamped each.
    #[test]
    fn the_newest_of_the_two_kinds_of_answer_wins() {
        let since = Utc::now();
        let at = |secs: i64| since + chrono::Duration::seconds(secs);
        let none = LaterTurns::default();
        let background = Some((at(5), "gate failed"));
        assert_eq!(
            answered(background, Some((at(9), Some("gate passed"))))
                .latest_reply(since, &none)
                .as_deref(),
            Some("gate passed")
        );
        assert_eq!(
            answered(background, Some((at(2), Some("looking into it"))))
                .latest_reply(since, &none)
                .as_deref(),
            Some("gate failed")
        );
    }

    /// A later turn's answer the engine kept outlives what the session still
    /// shows: a turn after it that said nothing, or the connection gone before
    /// the next look.
    #[test]
    fn a_kept_later_answer_outlives_the_session() {
        let since = Utc::now();
        let at = |secs: i64| since + chrono::Duration::seconds(secs);
        let mut later = LaterTurns::default();
        assert!(!later.record("end_turn", Some((at(7), "gate failed".into()))));
        let empty_turn_after = answered(Some((at(5), "gate passed")), Some((at(9), None)));
        assert_eq!(
            empty_turn_after.latest_reply(since, &later).as_deref(),
            Some("gate failed")
        );
        let gone = HoldResult {
            outcome: HoldOutcome::ConnectionLost,
            last: None,
        };
        assert_eq!(
            gone.latest_reply(since, &later).as_deref(),
            Some("gate failed")
        );
        // An older read never replaces a newer one.
        assert!(!later.record("end_turn", Some((at(6), "stale".into()))));
        assert_eq!(
            later.reply.as_ref().map(|(_, t)| t.as_str()),
            Some("gate failed")
        );
    }

    /// A later turn that ended otherwise than normally ends the wait, and the
    /// first such end is the one the run settles on.
    #[test]
    fn a_later_turn_that_did_not_end_normally_ends_the_wait() {
        let mut later = LaterTurns::default();
        assert!(!later.record("end_turn", None));
        assert!(later.ended.is_none());
        assert!(later.record("cancelled", None));
        assert!(later.record("refusal", None));
        assert_eq!(later.ended.as_deref(), Some("cancelled"));
    }

    /// The probe reads the last turn's answer with the time the session
    /// stamped it, and a hold begun on that turn starts from that time.
    #[tokio::test]
    async fn the_last_turn_is_read_with_the_sessions_stamp() {
        let manager = connection(AgentType::ClaudeCode).await;
        let ended = Utc::now() - chrono::Duration::seconds(3);
        {
            let state = manager.get_state(CONN).await.expect("state");
            let mut s = state.write().await;
            s.last_assistant_text = Some("done".into());
            s.last_turn_completed_at = Some(ended);
        }
        let probe = manager.turn_end_probe(CONN).await.expect("probe");
        assert_eq!(probe.last_turn, Some((ended, Some("done".to_string()))));
        assert_eq!(probe.turn_ended_at(), ended);
    }
}
