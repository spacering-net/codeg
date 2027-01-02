use std::collections::BTreeMap;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::sync::Mutex;

use codeg_history::segments::{label_of, opening_seq, segment_label};
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, DispatchOutcome, ForkSupport, ItemId, PickReason,
    PromptCapabilities, ResolvedLaunch, RewindSupport, SessionCapabilities, SteeringMode, TurnId,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ActiveValue::Set, DatabaseConnection, EntityTrait,
    TransactionTrait,
};

use crate::acp::connection::{
    hosted, session_host, spawn_agent_connection, AgentConnection, ConnectionCommand,
    GoalControlAction, SetterOutcome, SetterReply, SteerOutcome,
};
use crate::acp::account_moves::{AccountMoves, MODE_OPTION};
use crate::acp::agent_mentions::{is_delivery_id, strip_route_separator_from_prompt};
use crate::acp::connect_requests::{pick_taken, ConnectRequests, PickAnswer};
use crate::acp::error::AcpError;
use crate::acp::feedback::{
    bounded_feedback_batch, FeedbackItem, FeedbackStatus, PendingFeedback,
    SessionFeedbackAccess, MAX_FEEDBACK_CHARS, MAX_FEEDBACK_RESPONSE_BYTES, STEER_REFUSAL_WAIT,
};
use crate::acp::plan_approval::{
    PlanApprovalAnswer, PlanApprovalDecision, RegisteredPlanApproval, SessionPlanApprovalAccess,
};
use crate::acp::question::{
    build_outcome, QuestionAnswer, QuestionOutcome, QuestionSpec, RegisteredQuestion,
    SessionQuestionAccess,
};
use crate::acp::send_requests::SendRequests;
use crate::acp::standby_pool::{
    discard_empty_antigravity_session, StandbyEntry, StandbyKey, StandbyPool,
};
#[cfg(any(test, feature = "test-utils"))]
use crate::acp::standby_pool::StandbyPoolConfig;
use crate::acp::terminal_runtime::TerminalShellRuntimeConfig;
use crate::acp::types::{
    AcpEvent, AgentOptionsSnapshot, ConfigStaleKind, ConnectionInfo, ConnectionStatus,
    ForkResultInfo, PermissionAnswerOrigin, PromptCapabilitiesInfo, PromptInputBlock,
};
use crate::commands::after_restart::ThisRun;
use crate::commands::history_transcript::ConversationHistory;
use crate::db::entities::conversation::{self, ConversationKind, ConversationStatus};
use crate::db::error::DbError;
use crate::db::service::{
    collab_service, conversation_search_service, conversation_service, conversation_source_service,
    pending_question_service,
};
use crate::db::AppDatabase;
use crate::driver::shell::{asked_call, CloseCause, HistorySource};
use crate::driver::DriverError;
use crate::drivers::codex::pool::{CodexPool, DrainReason, ServerPlan};
use crate::drivers::codex::session::split_launch;
use crate::models::agent::AgentType;
use crate::models::{ConversationSelection, CutOff};
use crate::moves::{copy_moves_for_fork, ForkedSession};
use crate::native_cutover::to_native;
use crate::sources::another_agent::{self, Draft};
use crate::sources::before::{self, Finds};
use crate::sources::stops::{asks_to_go_on, own_text, GivesWay};
use crate::acp::emit::{emit_with_state, emit_with_state_gated};
use crate::acp::feedback::FeedbackSubmitOutcome;
use crate::acp::fork_moves::CameBack;
use crate::acp::kept_questions::KeptQuestions;
use crate::acp::lifecycle::tell_turn_status;
use crate::acp::mirror::Mirror;
use crate::acp::collab::sessions::Outgoing;
use crate::acp::collab::stand_in;
use crate::acp::collab::{Collab, GOES_ON};
use crate::acp::prompt_admission::{
    self, AdmissionDecision, PromptAdmission, PromptAdmissionRequest, PromptExtras, PromptKind,
    PromptSource,
};
use crate::acp::types::{PromptDisplayCopy, PromptHandle, PromptReroute, PromptSendOutcome};
use crate::web::event_bridge::EventEmitter;

/// Cap on the number of prompt-text chars kept in the `user_prompt_sent`
/// preview. Past this, `truncate_str` keeps this many chars and appends a short
/// `...` marker (so the rendered string can be a few chars longer). Bounds the
/// event payload so a large paste can't bloat the ring buffer, the per-channel
/// IM message, or the webhook body.
const USER_PROMPT_PREVIEW_MAX_CHARS: usize = 500;

/// Grace window `disconnect_all` waits after firing every `Disconnect` before
/// hard-killing surviving agent process trees. Long enough for a driver thread
/// to unwind and run its own post-loop cleanup (delegation/question/plan-approval
/// reclaim), short enough not to stall a quit noticeably. It is NOT there to
/// make the agent's death gentler — the graceful path ends in the same
/// `kill_tree`.
const DISCONNECT_ALL_GRACE: Duration = Duration::from_millis(500);

/// How much longer a quit gives a CLI whose turn is being brought to its end
/// (`driver::process::ending`).
const DISCONNECT_ALL_ENDS: Duration = Duration::from_secs(3);

/// How long a quit waits for the conversations it cuts off to be marked. Only
/// a stuck database takes this long.
const MARK_CUT_OFF_WITHIN: Duration = Duration::from_secs(2);

/// How long the polite signal gets before [`kill_tree_and_wait`] escalates to
/// `SIGKILL`. Counted from the first signal, which itself only lands after
/// [`DISCONNECT_ALL_GRACE`] of graceful shutdown, so anything still here has
/// already had a second to leave of its own accord.
const ESCALATE_TO_SIGKILL_AFTER: Duration = Duration::from_millis(500);

/// How often that sweep re-checks while it waits.
const CONFIRM_GONE_POLL: Duration = Duration::from_millis(50);

/// How long that sweep waits after `SIGKILL` for the reap to land. `kill(2)`
/// returns once the signal is queued, not once the target has been descheduled,
/// so on another core it can still be executing — briefly. Bounded tightly
/// because the wait can also end in no answer at all: a child that has already
/// exited but that nobody has reaped yet never zeroes its cell.
const SIGKILL_SETTLE: Duration = Duration::from_millis(200);

/// Why [`ConnectionManager::send_prompt_gated`] did not queue a prompt.
#[derive(Debug)]
enum SendGateError {
    /// The concurrency gate turned it away: a turn is in flight, or the
    /// session is held for an edited message. `TurnInProgress` to a caller
    /// with nothing admitted; a reroute for one with an admission.
    Busy,
    /// An activation the prompt's admission depended on was revoked between
    /// the caller's re-check and the enqueue: nothing was queued.
    Revoked(String),
    /// The connection was stopped since the prompt's admission began (plan
    /// §7.1, §7.3): the send is void, nothing was queued.
    Stopped,
    /// Any other failure, as it always was.
    Failed(AcpError),
}

impl From<AcpError> for SendGateError {
    fn from(error: AcpError) -> Self {
        SendGateError::Failed(error)
    }
}

impl From<SendGateError> for AcpError {
    fn from(error: SendGateError) -> Self {
        match error {
            SendGateError::Busy => AcpError::TurnInProgress,
            SendGateError::Revoked(why) => AcpError::protocol(why),
            SendGateError::Stopped => {
                AcpError::PromptDenied(prompt_admission::stopped_denial().reason)
            }
            SendGateError::Failed(error) => error,
        }
    }
}

/// The prompt lock for a send an extension admission let through, or the
/// refusal its re-admission came to (see `ConnectionManager::lock_admitted`).
type AdmittedLock = Result<tokio::sync::OwnedMutexGuard<()>, crate::acp::types::PromptDenial>;

/// A prompt's hold on its connection's prompt lock, with the cut-off mark it
/// took off the conversation (`conversation.cut_off_at`). Dropped with the mark
/// still in it, the prompt never went out: the mark goes back, and only then
/// the lock, so the next prompt finds it.
struct PromptGuard {
    lock: Option<tokio::sync::OwnedMutexGuard<()>>,
    cut_off: Option<CutOffMark>,
    /// The conversation's stop, which is over once the prompt went.
    stop: Option<GivesWay>,
}

/// A mark taken off a conversation, and what putting it back needs.
struct CutOffMark {
    db: DatabaseConnection,
    emitter: EventEmitter,
    conversation_id: i32,
    cut_off: CutOff,
}

impl PromptGuard {
    fn new(lock: tokio::sync::OwnedMutexGuard<()>, stop: Option<GivesWay>) -> Self {
        Self {
            lock: Some(lock),
            cut_off: None,
            stop,
        }
    }

    /// Take the mark off the conversation the prompt goes to, and tell every
    /// client. `false`: it had none.
    async fn take_cut_off(
        &mut self,
        db: &DatabaseConnection,
        emitter: &EventEmitter,
        conversation_id: i32,
    ) -> Result<bool, AcpError> {
        let taken = conversation_service::take_cut_off(db, conversation_id)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
        let Some(cut_off) = taken else {
            return Ok(false);
        };
        self.cut_off = Some(CutOffMark {
            db: db.clone(),
            emitter: emitter.clone(),
            conversation_id,
            cut_off,
        });
        crate::commands::conversation_ops::emit_conversation_upsert(emitter, db, conversation_id)
            .await;
        Ok(true)
    }

    /// The mark this holds.
    fn cut_off(&self) -> Option<CutOff> {
        self.cut_off.as_ref().map(|mark| mark.cut_off.clone())
    }

    /// The prompt is with the connection: the mark stays off, and what stopped
    /// the conversation is over.
    fn sent(&mut self) {
        self.cut_off = None;
        if let Some(stop) = self.stop.take() {
            stop.went();
        }
    }
}

impl Drop for PromptGuard {
    fn drop(&mut self) {
        let Some(mark) = self.cut_off.take() else {
            return;
        };
        let lock = self.lock.take();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                mark.put_back().await;
                drop(lock);
            });
        }
    }
}

impl CutOffMark {
    async fn put_back(self) {
        let Self {
            db,
            emitter,
            conversation_id,
            cut_off,
        } = self;
        match conversation_service::put_back_cut_off(&db, conversation_id, &cut_off).await {
            Ok(true) => {
                crate::commands::conversation_ops::emit_conversation_upsert(
                    &emitter,
                    &db,
                    conversation_id,
                )
                .await;
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(target: "codeg_lib::acp::manager",
                conversation_id,
                error = %e,
                "[manager] a turn that was cut off no longer offers to continue"
            ),
        }
    }
}

/// What one pass of [`kill_tree_pass`] established about the target itself.
#[derive(Debug, PartialEq, Eq)]
enum KillPass {
    /// The OS says there is no such process — the only report that positively
    /// means "not running".
    AlreadyGone,
    /// The signal was delivered to the target.
    Signalled,
    /// Neither could be established.
    Failed,
}

/// One signal pass over the process tree rooted at `pid`, reporting what
/// happened to the target itself (its descendants are killed either way).
///
/// `signal` is a `kill_tree` signal name; Windows ignores it and terminates
/// unconditionally. Blocking — call from `spawn_blocking`.
fn kill_tree_pass(pid: u32, signal: &str) -> KillPass {
    let config = kill_tree::Config {
        signal: signal.to_string(),
        ..Default::default()
    };
    match crate::process_tree::blocking::kill_tree_with_config(pid, &config) {
        Ok(outputs) => outputs
            .iter()
            .find_map(|o| match o {
                kill_tree::Output::MaybeAlreadyTerminated { process_id, .. }
                    if *process_id == pid =>
                {
                    Some(KillPass::AlreadyGone)
                }
                kill_tree::Output::Killed { process_id, .. } if *process_id == pid => {
                    Some(KillPass::Signalled)
                }
                _ => None,
            })
            .unwrap_or(KillPass::Failed),
        Err(e) => {
            tracing::debug!(target: "codeg_lib::acp::manager", "[ACP] kill_tree pid={pid} signal={signal}: {e}");
            KillPass::Failed
        }
    }
}

/// Wait for `on_exit` to zero a connection's pid cell. `true` if it did within
/// roughly `budget` — the check follows the sleep, so the transition it sees
/// can be up to one poll late. Costs nothing per poll: no signal, no
/// process-table walk.
fn wait_for_reap(cell: &std::sync::atomic::AtomicU32, budget: Duration) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < budget {
        std::thread::sleep(CONFIRM_GONE_POLL);
        if cell.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            return true;
        }
    }
    false
}

/// Kill the process tree behind a connection's live pid cell and wait for the
/// target to stop running. Two signals at most: `SIGTERM`, then `SIGKILL` if
/// that was not enough.
///
/// `kill_tree` returns as soon as the signal is delivered, and its default
/// `SIGTERM` is both catchable and ignorable, so "the call returned" is not
/// "the agent is finished". That does not matter at quit — the OS cleans up
/// whatever is left — but it does for a caller that is about to touch state the
/// agent also writes (see [`ConnectionManager::disconnect_source`]). So:
/// signal, give it the grace it deserves, then escalate.
///
/// Between the signals it waits on the pid CELL rather than re-signalling.
/// A second `SIGTERM` buys nothing — the first was delivered — while each extra
/// pass re-walks the whole process table and re-aims at a pid NUMBER that, once
/// the target exits, the OS is free to hand to something else.
///
/// The pid is loaded from the cell HERE, at the last possible moment, for the
/// reasons [`ConnectionManager::disconnect_all`] spells out. A cell reading
/// zero needs nothing: `on_exit` only zeroes it on a real reap, and a child
/// that never spawned has nothing to kill.
///
/// What `true` means, exactly, weakest case first:
/// - `SIGKILL` was delivered and [`SIGKILL_SETTLE`] passed without the reap
///   landing. `SIGKILL` cannot be caught, ignored or blocked, so the process
///   cannot run userspace code again; it is either unreaped, or stuck in an
///   uninterruptible syscall and will die on the way out of it. An in-flight
///   write already issued to the kernel may still complete.
/// - Or the reap landed, or the OS reported no such process. Then it is gone
///   outright.
///
/// `false` means the ESCALATION did not land: the `SIGKILL` pass came back with
/// neither a delivery nor a no-such-process. An earlier `SIGTERM` may well have
/// been delivered — see the call site for what is done about it.
///
/// One hazard survives all of this, and cannot be closed from here: between the
/// target exiting and its cell being zeroed, the pid NUMBER may be recycled, and
/// the escalation would then signal whatever now holds it. It is the same
/// exposure `disconnect_all` accepts — narrowed here to a single signal, where
/// re-probing in the wait loop would have spent one per poll — and closing it
/// properly needs a handle rather than a number: a pidfd, a process group, a job
/// object, all of them decided at spawn time.
///
/// Note the asymmetry: "the pid is out of the process table" is deliberately
/// NOT the bar, because it is not waitable. A child that has already exited but
/// has not been reaped yet answers signals exactly like a live one, so a
/// wait-for-the-pid-to-vanish loop would burn its whole window on a process
/// that died instantly.
///
/// Scope: this tracks the ROOT. Each pass re-walks and signals the whole tree,
/// but a descendant that ignores `SIGTERM` and outlives its parent is
/// reparented out of that tree and left to the OS — the same limit
/// `disconnect_all` has always had. Fine for the sign-out this exists for: the
/// credential lives in the agent process itself, not in the MCP servers it
/// starts. Closing it properly would mean giving every agent a process group or
/// a job object at spawn time.
///
/// Blocking — call from `spawn_blocking`.
pub(crate) fn kill_tree_and_wait(cell: &std::sync::atomic::AtomicU32) -> bool {
    let pid = cell.load(std::sync::atomic::Ordering::SeqCst);
    if pid == 0 {
        return true;
    }
    if kill_tree_pass(pid, "SIGTERM") == KillPass::AlreadyGone {
        return true;
    }
    if wait_for_reap(cell, ESCALATE_TO_SIGKILL_AFTER) {
        return true;
    }

    if kill_tree_pass(pid, "SIGKILL") == KillPass::Failed {
        // Neither gone nor reachable: someone else owns that pid now (recycled
        // onto another user's process, say), so it is not ours to wait for.
        // Reported, not acted on — retrying would not change the answer.
        tracing::warn!(target: "codeg_lib::acp::manager", "[ACP] pid={pid} could not be signalled or confirmed gone");
        return false;
    }
    wait_for_reap(cell, SIGKILL_SETTLE);
    true
}

/// True for ids in the parsers' turn-id namespace (`turn-<digits>`), which every
/// parser assigns via `format!("turn-{}", n)`. A broadcast `message_id` must
/// never land here: it would collide with a persisted transcript turn id and let
/// id-keyed cross-client dedup suppress or hide a prompt. Used to reject an
/// untrusted client-supplied `message_id` of that shape.
pub(crate) fn is_reserved_turn_id(id: &str) -> bool {
    matches!(id.strip_prefix("turn-"), Some(rest)
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a message from `source` may go by `id`: not one that a transcript
/// has for something else ([`is_reserved_turn_id`]), and by a delivery's only
/// when it is one of `acp::collab`'s, which it is shown as.
pub(crate) fn may_go_by(id: &str, source: &PromptSource) -> bool {
    !is_reserved_turn_id(id) && (source.is_between_agents() || !is_delivery_id(id))
}

/// Build the bounded preview string for a `user_prompt_sent` notification from
/// the `Text` blocks of a user prompt. Joins the (trimmed, non-empty) text
/// blocks with a space and caps the kept text at `USER_PROMPT_PREVIEW_MAX_CHARS`
/// chars (a `...` marker is appended past the cap). Returns `None` when the
/// prompt carries no text of the user's (e.g. image-only, or Codeg's word to the
/// agent to go on) — the notification fires for text messages only.
fn user_prompt_text_preview(blocks: &[PromptInputBlock]) -> Option<String> {
    let joined = blocks
        .iter()
        .filter_map(|b| match b {
            PromptInputBlock::Text { text } => {
                let t = own_text(text)?.trim();
                (!t.is_empty()).then_some(t)
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(crate::parsers::truncate_str(
            trimmed,
            USER_PROMPT_PREVIEW_MAX_CHARS,
        ))
    }
}

/// Seed title for a conversation, derived from its first prompt's text blocks.
/// Uses the parser's own
/// `title_from_user_text` (folds reference links, caps at 100 chars) so the value
/// matches what `refresh_auto_title` would later compute from that same first
/// turn — the conditional UPDATE then sees no change and doesn't churn. Kept
/// unlocked by the caller so an AI-generated title can still replace it later.
///
/// A prompt with no prose at all — one dropped-in file and nothing else — is
/// named after what it carries instead. That row would otherwise read
/// "Untitled" forever: for an agent with no store parser, ACP has no title
/// channel and the history parse honestly reports no title. This value only
/// ever reaches `seed_auto_title_if_empty` / a fresh row's `title`, never
/// `refresh_auto_title`, so it cannot displace a name the agent published.
fn title_from_prompt(blocks: &[PromptInputBlock]) -> Option<String> {
    let joined = blocks
        .iter()
        .filter_map(|b| match b {
            PromptInputBlock::Text { text } => {
                let t = text.trim();
                (!t.is_empty()).then_some(t)
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = joined.trim();
    if !trimmed.is_empty() {
        return Some(crate::parsers::title_from_user_text(trimmed));
    }
    crate::acp::types::attachment_names_from_prompt(blocks)
        .map(|names| crate::parsers::title_from_user_text(&names))
}

/// Composite key identifying a logical agent session for spawn-time dedup.
/// Two `acp_connect` calls with the same triple race for the same `Mutex`,
/// so the second one observes the first's freshly-spawned connection in
/// `find_connection_for_reuse` instead of starting a duplicate process. The
/// instance (its kind included) is part of it: a session resumed on another
/// account is another process.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SpawnDedupKey {
    instance: AgentInstanceId,
    working_dir: Option<PathBuf>,
    session_id: String,
}

/// Default upper bound on how long `spawn_agent` will hold the per-session
/// dedup lock waiting for `SessionStarted`. Picked to comfortably cover
/// cold-start agents (claude-code/codex warm: <2s; npx-fetched cold: 10–30s)
/// without deadlocking the next concurrent acp_connect when an agent is
/// genuinely broken.
pub const SPAWN_HANDSHAKE_TIMEOUT_SECS: u64 = 60;

/// Whether the turn a steer was admitted against is no longer the turn now in
/// flight — the guard `submit_feedback_native` applies across attachment
/// hydration, the one await between admission and the enqueue.
///
/// Both halves are needed. `turn_in_flight` alone cannot see "turn N ended and
/// N+1 started while we hydrated" — it reads true both times.
/// `SessionState.turns_completed` closes exactly that: it moves only on
/// `TurnComplete`, so it is stable for a turn's whole life and differs across
/// turns, whatever the new turn did to the flag. It is also independent of
/// whether the turn ever published a user message, which
/// `pending_user_message_started_at` is not (`user_message` is `None` for
/// delegation children and unbound conversations, so those turns would have
/// carried no identity at all).
fn steered_turn_changed(
    admitted_turns_completed: u64,
    now_in_flight: bool,
    now_turns_completed: u64,
) -> bool {
    !now_in_flight || now_turns_completed != admitted_turns_completed
}

/// Read the spawn-handshake timeout from `CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS`,
/// falling back to `SPAWN_HANDSHAKE_TIMEOUT_SECS`. Returns the configured
/// `Duration`. Tests can construct the manager with a custom value via
/// `with_spawn_handshake_timeout` instead of mutating env.
fn spawn_handshake_timeout_from_env() -> Duration {
    let secs = std::env::var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(SPAWN_HANDSHAKE_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// Outcome of the `spawn_agent` dedup wait. Logged so production can audit
/// how often the timeout fires vs. the agent handshake completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandshakeWaitOutcome {
    /// `SessionStarted` applied; `external_id` is now set on the state. Or a
    /// trust card opened first, which the client answers once its connect has
    /// returned (`hosted::started_on` finds the connection meanwhile).
    Ready,
    /// Sender was dropped before SessionStarted fired (typically the
    /// connection died during init — `run_connection` returned Err).
    Aborted,
    /// Timeout elapsed before either of the above. Releases the dedup lock
    /// so the next caller can proceed; the slow agent is no worse off.
    TimedOut,
}

impl HandshakeWaitOutcome {
    fn as_str(self) -> &'static str {
        match self {
            HandshakeWaitOutcome::Ready => "ready",
            HandshakeWaitOutcome::Aborted => "aborted",
            HandshakeWaitOutcome::TimedOut => "timeout",
        }
    }
}

/// Wait for the spawn-time `SessionStarted` signal, bounded by `timeout`.
/// Extracted so the outcome enum can be unit-tested without spawning a
/// real agent process.
async fn wait_for_session_started(
    rx: tokio::sync::oneshot::Receiver<()>,
    timeout: Duration,
) -> (HandshakeWaitOutcome, Duration) {
    let start = std::time::Instant::now();
    let outcome = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(())) => HandshakeWaitOutcome::Ready,
        Ok(Err(_)) => HandshakeWaitOutcome::Aborted,
        Err(_) => HandshakeWaitOutcome::TimedOut,
    };
    (outcome, start.elapsed())
}

/// A connection that has left the map while its process may still be running.
struct DrainingChild {
    agent: AgentType,
    source: AgentInstanceId,
    /// The connection's live pid cell. `on_spawn` publishes the pid and
    /// `on_exit` zeroes it on a real reap.
    pid: Arc<std::sync::atomic::AtomicU32>,
    /// The connection, when a native driver hosts it: the driver keeps the
    /// pid to itself, and the connection's thread ends after the process.
    hosted: Option<String>,
    parked_at: std::time::Instant,
}

type DrainingChildren = Vec<DrainingChild>;

/// How long a child whose pid reads zero is still treated as possibly running.
///
/// Zero is ambiguous: it means "reaped" AND "not spawned yet". A connection
/// torn down mid-spawn can publish a live pid moments later, so dropping it
/// immediately would hide a real writer. The grace resolves the ambiguity in
/// the safe direction — a false positive only downgrades a restore to the side
/// location, while a false negative unlinks a file an agent is writing.
const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a session that is opened again waits for the connection it was on
/// to close: longer than a driver takes to end a process that won't go.
const CLOSING_WAIT: Duration = Duration::from_secs(15);

/// Drop entries that are provably finished: a hosted connection's thread
/// ended, or its pid back to zero and long enough ago that it cannot be a
/// spawn still in flight.
fn prune_reaped(draining: &mut DrainingChildren) {
    draining.retain(|c| {
        if let Some(connection_id) = &c.hosted {
            return hosted::of(connection_id).is_some();
        }
        c.pid.load(std::sync::atomic::Ordering::SeqCst) != 0
            || c.parked_at.elapsed() < DRAIN_GRACE
    });
}

/// What waits on the owner in a live session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionWait {
    /// `permission` | `question` | `plan`; in the inbox also `source`.
    pub kind: &'static str,
    /// The tool call's title, the question, the plan's first line.
    pub text: String,
    /// What the owner is asked about, at a glance: the command a permission
    /// would run when it runs one, `text` otherwise. The inbox shows it.
    pub preview: String,
    pub since: chrono::DateTime<chrono::Utc>,
}

/// One live session at a glance ([`ConnectionManager::session_glances`]).
#[derive(Debug, Clone)]
pub struct SessionGlance {
    pub connection_id: String,
    pub conversation_id: Option<i32>,
    pub folder_id: Option<i32>,
    pub agent_type: AgentType,
    pub status: ConnectionStatus,
    /// An assistant's own brain session.
    pub personal_agent: bool,
    pub wait: Option<SessionWait>,
    /// A turn runs.
    pub running: bool,
    pub turn_started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_activity_at: chrono::DateTime<chrono::Utc>,
    /// Permission requests queued behind the one waiting (`wait`).
    pub queued: u32,
    /// The last turn's failure, in the agent's words, while the connection
    /// is still there to remember it.
    pub last_error: Option<String>,
}

pub struct ConnectionManager {
    pub connections: Arc<Mutex<HashMap<String, AgentConnection>>>,
    /// Connections whose teardown was requested but whose child process has
    /// not been reaped yet.
    ///
    /// `disconnect` drops the map entry immediately and only then signals the
    /// child, so without this an agent that is still exiting — and still able
    /// to append to its transcript — is invisible to the backup restore gate,
    /// which would then unlink files it is still writing.
    ///
    /// Each entry holds the connection's live `child_pid` cell. `on_exit`
    /// zeroes it on a REAL reap; a connection that merely ended keeps its pid,
    /// because `ChildGuard::drop` signals the tree without waiting. So
    /// "non-zero" is exactly the codebase's existing definition of "this
    /// process may still be running", the same one the shutdown backstop
    /// relies on. Pruned on every push and every read, so it stays small.
    draining: Arc<Mutex<DrainingChildren>>,
    /// Read-held for the whole of `spawn_agent`, write-held while a backup
    /// restore writes transcripts back to the agents' own directories.
    ///
    /// Enumerating live connections and then writing is a check-then-use with
    /// a gap wide enough to drive through: staging a large archive takes
    /// minutes, and automations, the work-task engine and MCP delegation all
    /// start connections without a user clicking anything. Taking the write
    /// lock BEFORE enumerating closes it — no connection can appear between
    /// the count and the writes.
    external_restore_lock: Arc<tokio::sync::RwLock<()>>,
    /// Per-(agent, working_dir, session_id) async mutex. Held across the
    /// dedup-lookup + spawn + SessionStarted-wait critical section so two
    /// concurrent `spawn_agent` calls for the same logical session can't
    /// both miss dedup during the handshake window. Entries persist for
    /// process lifetime — bounded by the number of distinct sessions ever
    /// connected.
    spawn_locks: Arc<Mutex<HashMap<SpawnDedupKey, Arc<Mutex<()>>>>>,
    /// Bound on how long `spawn_agent` waits for the agent's handshake
    /// before releasing the dedup lock. Configurable per-instance for
    /// tests; in production initialized from env via
    /// `spawn_handshake_timeout_from_env`.
    spawn_handshake_timeout: Duration,
    /// Shared General Settings shell used by ACP terminal fallbacks. Cloned
    /// into each connection runtime so a setting update applies to existing
    /// model sessions as well as newly spawned ones.
    terminal_shell_config: TerminalShellRuntimeConfig,
    /// The agents' engine, token registry and socket path, installed during app
    /// bootstrap (`install_delegation`). When present, `spawn_agent` propagates
    /// the injection to `spawn_agent_connection`, which makes
    /// `codeg-mcp` appear in the agent's MCP server list during ACP
    /// init. `Arc<OnceLock>` so the inner `Self` cloned from `clone_ref` sees
    /// the install too — the lock is set once at startup and never mutated.
    delegation_injection: Arc<std::sync::OnceLock<crate::acp::connection::DelegationInjection>>,
    /// Chat-channel bridge installed during bootstrap so live title writes
    /// can sync Telegram topic names without threading the chat channels
    /// through every `send_prompt_linked` caller. Optional in tests.
    chat_channel: Arc<std::sync::OnceLock<Arc<dyn crate::acp::chat_bridge::ChatChannelBridge>>>,
    /// Per-agent-type serialization for `probe_agent_options`. Without
    /// this, rapid agent-tab clicks in the settings UI would fan out one
    /// real CLI process per click — each one running up to 60s. The
    /// mutex bounds concurrent probes for the same agent_type to one;
    /// different agent_types remain parallel.
    probe_locks: Arc<Mutex<HashMap<AgentType, Arc<tokio::sync::Mutex<()>>>>>,
    /// The questions agents ask by themselves (their own ask tool, a form)
    /// that await the user's answer, keyed by the globally-unique
    /// `question_id`. The connection's handler parks on the receiver; the
    /// answer / cancel path resolves (and removes) the matching sender. Shared
    /// across `clone_ref` clones so `register_question` and the command-facing
    /// `answer_question` touch the same map. Size tracks live concurrency (the
    /// agent is blocked per ask) — no cap, no cumulative growth; entries are
    /// removed on answer / cancel / connection teardown.
    pending_questions: Arc<Mutex<HashMap<String, PendingQuestionEntry>>>,
    /// Those asked with codeg-mcp's `ask_user_question`, which outlive the
    /// connection (`acp::kept_questions`).
    pub(crate) kept_questions: Arc<KeptQuestions>,
    /// In-flight Grok `exit_plan_mode` approvals awaiting the user's decision,
    /// keyed by the globally-unique `approval_id`. The connection's ext handler
    /// parks on the receiver; the answer / cancel path resolves (and removes) the
    /// matching sender. Shared across `clone_ref` clones so the connection-facing
    /// `register_plan_approval` and the command-facing `answer_plan_approval`
    /// touch the same map. At most one per connection (the agent is blocked in
    /// its `exit_plan_mode` call) — no cap, no cumulative growth.
    pending_plan_approvals: Arc<Mutex<HashMap<String, PendingPlanApprovalEntry>>>,
    /// How the latest questions and plan approvals settled, by request id
    /// (7.3.1): the one record of whose answer took effect, read by a later
    /// answer that came too late. Written under the pending map's lock, in the
    /// same step that takes the entry out, so a second answer racing the first
    /// always finds it. Bounded ([`ANSWER_LOG_CAP`]).
    answers: Arc<std::sync::Mutex<AnswerLog>>,
    /// Conversations a user moved to another folder during this process's
    /// life (root and the delegation children that moved with it).
    ///
    /// Membership only. The fences that consult it — prompt admission in
    /// `send_prompt_linked_full` and live-connection discovery — read the
    /// row's CURRENT folder from the database and compare it with the
    /// connection's launch directory, so a second move, or a move into a
    /// worktree that is later removed and re-parented, is judged by where the
    /// row is now, never by where some earlier move put it. Conversations that
    /// were never moved are not in here, so nothing about them changes: a
    /// to-do task's retry still resumes its session wherever the task put it.
    /// Bounded by the number of conversations moved in one process lifetime.
    relocated: Arc<std::sync::Mutex<std::collections::HashSet<i32>>>,
    /// Per-conversation selection persistence: the serialized persister and
    /// the one-writer-per-row authority map (see `acp::selection`).
    pub selection: Arc<crate::acp::selection::SelectionPersister>,
    /// Bounded pool of pre-warmed / recycled pristine standby connections
    /// keyed by `(instance, working_dir)` (see `acp::standby_pool`).
    standby: Arc<Mutex<StandbyPool>>,
    /// Where a natively hosted connection reads its conversation's history:
    /// the database and the data dir ([`Self::install_history`]).
    history: Arc<std::sync::OnceLock<(DatabaseConnection, PathBuf)>>,
    /// What moves a conversation to another source ([`Self::install_moves`]).
    moves: Arc<std::sync::OnceLock<Arc<AccountMoves>>>,
    /// The latest connections a conversation left for another agent's, oldest
    /// first, and that conversation: what still comes for one is told where it
    /// went ([`Self::replace_connection`]). Bounded ([`REPLACED_CAP`]).
    replaced: Arc<std::sync::Mutex<VecDeque<(String, i32)>>>,
    /// The connects clients ask for over a network, by the id they gave them.
    pub(crate) connect_requests: Arc<ConnectRequests>,
    /// The messages and notes clients send, by the id they gave them.
    pub(crate) send_requests: Arc<SendRequests>,
    /// The forks given up last, the oldest first: the connection each was made
    /// on, and its session ([`Self::give_up_fork`]).
    pub(crate) forks_given_up: Arc<std::sync::Mutex<VecDeque<(String, String)>>>,
    /// What this run of Codeg writes down for the next one
    /// ([`Self::install_this_run`]).
    this_run: Arc<std::sync::OnceLock<Arc<ThisRun>>>,
    /// Agents that start and tell one another ([`Self::install_collab`]).
    collab: Arc<std::sync::OnceLock<Collab>>,
}

/// A live connection, as an account move works on it.
#[derive(Clone)]
pub(crate) struct LiveConnection {
    pub id: String,
    pub state: Arc<tokio::sync::RwLock<crate::acp::SessionState>>,
    pub emitter: EventEmitter,
    pub commands: tokio::sync::mpsc::Sender<ConnectionCommand>,
    pub child_pid: Arc<std::sync::atomic::AtomicU32>,
    /// The conversation it hosts: linked by its first prompt, or the one it
    /// was opened for.
    pub conversation_id: Option<i32>,
    /// Who opened it.
    pub owner_window_label: String,
}

impl LiveConnection {
    async fn of(conn: &AgentConnection) -> Self {
        let conversation_id = {
            let state = conn.state.read().await;
            state
                .conversation_id
                .or(state.opened_conversation_id)
                .or(state.selection_conversation_id)
        };
        Self {
            id: conn.id.clone(),
            state: Arc::clone(&conn.state),
            emitter: conn.emitter.clone(),
            commands: conn.cmd_tx.clone(),
            child_pid: Arc::clone(&conn.child_pid),
            conversation_id,
            owner_window_label: conn.owner_window_label.clone(),
        }
    }
}

/// How many replaced connections the manager remembers.
const REPLACED_CAP: usize = 512;

/// How long a connection the conversation left may take to end before its
/// clients are told where that went.
const REPLACED_WAIT: Duration = Duration::from_secs(5);

/// How many settled questions and plan approvals the manager remembers.
const ANSWER_LOG_CAP: usize = 512;

/// The settled requests, oldest first, and their resolutions by id.
#[derive(Default)]
struct AnswerLog {
    order: std::collections::VecDeque<String>,
    by_id: HashMap<String, crate::acp::types::AnswerResolution>,
}

impl AnswerLog {
    fn record(&mut self, id: &str, resolution: crate::acp::types::AnswerResolution) {
        if self.by_id.insert(id.to_string(), resolution).is_none() {
            self.order.push_back(id.to_string());
        }
        while self.order.len() > ANSWER_LOG_CAP {
            if let Some(old) = self.order.pop_front() {
                self.by_id.remove(&old);
            }
        }
    }
}

/// A question of the agent's own awaiting its answer. The `sender` resolves the
/// blocked handler; `questions` is retained so `answer_question` can
/// build the self-describing outcome without a `SessionState` read (race-free).
struct PendingQuestionEntry {
    parent_connection_id: String,
    questions: Vec<QuestionSpec>,
    sender: tokio::sync::oneshot::Sender<QuestionOutcome>,
}

/// A parked Grok `exit_plan_mode` approval awaiting the user's decision. The
/// `sender` resolves the blocked ext-request round-trip in the connection's
/// handler. `parent_connection_id` routes the resolved event + answer.
struct PendingPlanApprovalEntry {
    parent_connection_id: String,
    sender: tokio::sync::oneshot::Sender<PlanApprovalAnswer>,
}

/// What a card nobody answered is answered with.
enum Unanswered {
    Question(QuestionAnswer),
    Plan(PlanApprovalAnswer),
}

/// Why ending a connection right now would kill work the user started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionBusy {
    /// A turn is in flight.
    Turn,
    /// The agent is waiting on a permission answer.
    PendingPermission,
    /// Launched-but-unresolved background work (async sub-agent, background
    /// shell) — it runs inside the agent CLI and dies with it.
    BackgroundWork,
    /// Claude Code's Remote Control: the session was handed to claude.ai/code
    /// or a phone.
    RemoteControl,
    /// Agents it started have work left, or something to tell it still; or a
    /// run waits for it to be done.
    DelegatedChild,
    /// A goal loop is open and driving work the agent starts on its own.
    Goal,
    /// A job the agent scheduled in its session waits for its time; it runs
    /// inside the agent CLI and dies with it.
    ScheduledJob,
}

/// Whether the open turn of the connection does nothing until someone answers
/// why it stopped. That outlives the connection, which counts as idle.
fn only_asks(state: &crate::acp::session_state::SessionState) -> bool {
    session_host::of(&state.connection_id)
        .is_some_and(|host| host.shell().turn_status().waits_for_answer())
}

/// The work a connection is carrying that its teardown would kill — the
/// conditions the idle sweep honours on a `Connected` connection, shared with
/// "move conversation", which must not pull a working agent out of its folder
/// either.
fn teardown_blocker(
    state: &crate::acp::session_state::SessionState,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<ConnectionBusy> {
    let hosted = hosted::of(&state.connection_id);
    let hosted = hosted.as_deref();
    // A hosted connection's turn is its shell's: the status follows it a
    // moment later.
    if hosted.is_some_and(|hosted| hosted.turn_in_flight(state)) && !only_asks(state) {
        return Some(ConnectionBusy::Turn);
    }
    if hosted.map_or(state.pending_permission.is_some(), |hosted| {
        hosted.waits_on_answer()
    }) {
        return Some(ConnectionBusy::PendingPermission);
    }
    if hosted.map_or_else(
        || state.has_active_background_work(now),
        |hosted| hosted.has_background_work(now),
    ) {
        return Some(ConnectionBusy::BackgroundWork);
    }
    // Claude Code's Remote Control runs in the agent CLI: the user handed the
    // session to claude.ai/code or a phone, and disconnecting would end it
    // there. It stays until they turn it off or close the connection
    // themselves. Not Remote Control that started with the session on its
    // own (`RemoteControlInfo::at_startup`): nobody handed that one over, and
    // with the setting on every Claude session would stay up for good.
    let handed_over = match hosted {
        Some(hosted) => hosted.remote_controlled(),
        None => state
            .remote_control
            .as_ref()
            .is_some_and(|remote_control| !remote_control.at_startup),
    };
    if handed_over {
        return Some(ConnectionBusy::RemoteControl);
    }
    // Agents it started that are at work: they go on without it, and it would
    // be opened again for their reports in a moment.
    if !state.agents_at_work.is_empty() || state.agents_mail {
        return Some(ConnectionBusy::DelegatedChild);
    }
    // A run is settled by it: also one with nothing left but a question to the
    // user, which alone doesn't keep a connection.
    if state.awaited() {
        return Some(ConnectionBusy::DelegatedChild);
    }
    // Last: what a removed source doesn't wait for (`release_removed`).
    if state.waits_until.is_some_and(|until| now < until) {
        return Some(ConnectionBusy::ScheduledJob);
    }
    None
}

/// Shared policy gate for standby pool eligibility across `spawn_agent_seeded`,
/// `prewarm_agent`, and `recycle_or_release`.
fn standby_policy_allows(agent_type: AgentType, owner_window_label: &str) -> bool {
    !agent_type.is_extension_agent()
        && crate::acp::session_state::owner_composes_prompts(owner_window_label)
        && !crate::acp::ext_launch::runs_session_open(
            crate::acp::ext_launch::LaunchPurpose::Session,
        )
}

/// Extract current `config_id -> value` selections from `SessionState`.
fn current_config_values(state: &crate::acp::SessionState) -> BTreeMap<String, String> {
    state
        .config_options
        .as_deref()
        .map(|opts| {
            opts.iter()
                .map(|o| match &o.kind {
                    crate::acp::types::SessionConfigKindInfo::Select(sel) => {
                        (o.id.clone(), sel.current_value.clone())
                    }
                    crate::acp::types::SessionConfigKindInfo::Boolean(b) => {
                        (o.id.clone(), b.current_value.to_string())
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Collect `(antigravity_sessions_dir, session_id)` pairs for unused standby
/// Antigravity connections torn down in bulk (window close, sign-out, quit).
async fn collect_antigravity_standby_cleanups(
    removed_states: &[(
        String,
        AgentType,
        Arc<tokio::sync::RwLock<crate::acp::SessionState>>,
    )],
    removed_standby: &[StandbyEntry],
) -> Vec<(PathBuf, String)> {
    let mut targets = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (id, agent_type, state) in removed_states {
        if *agent_type != AgentType::Antigravity {
            continue;
        }
        let guard = state.read().await;
        if guard.standby && guard.turns_completed == 0 && guard.conversation_id.is_none() {
            let entry = removed_standby.iter().find(|e| e.connection_id == *id);
            let dir = guard
                .antigravity_sessions_dir
                .clone()
                .or_else(|| entry.and_then(|e| e.antigravity_sessions_dir.clone()));
            let sid = guard
                .external_id
                .clone()
                .or_else(|| entry.and_then(|e| e.antigravity_session_id.clone()));
            if let Some((dir, sid)) = dir.zip(sid) {
                if seen.insert(sid.clone()) {
                    targets.push((dir, sid));
                }
            }
        }
    }
    // Also cover self-exited standby entries that had already left `connections`.
    for entry in removed_standby {
        if entry.key.agent_type() != AgentType::Antigravity {
            continue;
        }
        if let Some((dir, sid)) = entry
            .antigravity_sessions_dir
            .clone()
            .zip(entry.antigravity_session_id.clone())
        {
            if seen.insert(sid.clone()) {
                targets.push((dir, sid));
            }
        }
    }
    targets
}

/// Schedule 0-step Antigravity `.db` cleanup on a background task after a
/// brief pause so the exiting `agy acp` process can release its SQLite handle.
fn schedule_antigravity_zero_step_cleanup(targets: Vec<(PathBuf, String)>) {
    if targets.is_empty() {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = tokio::task::spawn_blocking(move || {
            for (sessions_dir, session_id) in targets {
                discard_empty_antigravity_session(&sessions_dir, &session_id);
            }
        })
        .await;
    });
}

/// What this session can do (DESIGN §2.2): its kind's static capabilities
/// (`catalog::static_caps`) narrowed by what the session negotiated; a hosted
/// connection's are the ones its session published.
pub(crate) fn session_capabilities(
    state: &crate::acp::session_state::SessionState,
) -> SessionCapabilities {
    if let Some(hosted) = hosted::of(&state.connection_id) {
        return hosted.capabilities();
    }
    negotiated_capabilities(&crate::agents::catalog::static_caps(state.agent_type), state)
}

/// `declared` ∩ what `state` negotiated (`driver::capabilities::effective`).
/// The connection negotiates fork, rewind, native steering and prompt content
/// at initialize: a negotiated "yes" allows as much as `declared` does and a
/// "no" takes the flag away, so `declared` is the upper bound. Prompt content
/// not published yet narrows nothing, and every other flag is `declared`'s
/// alone.
fn negotiated_capabilities(
    declared: &SessionCapabilities,
    state: &crate::acp::session_state::SessionState,
) -> SessionCapabilities {
    let negotiated = SessionCapabilities {
        fork: if state.fork_supported {
            ForkSupport::Checkpoint
        } else {
            ForkSupport::None
        },
        rewind: if state.rewind_supported {
            RewindSupport::Files
        } else {
            RewindSupport::None
        },
        steering: if state.native_steering.is_some() {
            SteeringMode::Inject
        } else {
            SteeringMode::Queue
        },
        prompt: match &state.prompt_capabilities {
            Some(prompt) => PromptCapabilities {
                image: prompt.image,
                audio: prompt.audio,
                embedded_context: prompt.embedded_context,
            },
            None => declared.prompt,
        },
        ..*declared
    };
    crate::driver::capabilities::effective(declared, &negotiated, None)
}

/// Refuse to cut or fork a session that waits to take the conversation over
/// from another one: the history to cut is still the other one's.
fn not_while_moving(conn_id: &str) -> Result<(), AcpError> {
    if session_host::of(conn_id).is_some_and(|host| host.is_moving()) {
        return Err(AcpError::protocol(
            "This conversation goes on with another connection from its next message: send one \
             first, or switch back"
                .to_string(),
        ));
    }
    Ok(())
}

/// Whether `item_id` is in the session `conversation_id` is in now. Its agent may
/// know one of a session it has left still, when the conversation came back to it:
/// what the others did in between would be gone.
async fn in_current_segment(
    db: &DatabaseConnection,
    conversation_id: i32,
    instance: &AgentInstanceId,
    item_id: &ItemId,
) -> bool {
    let Some(segment) = segment_of(item_id) else {
        return true;
    };
    segment == hosted::current_segment(Some(db), Some(conversation_id), instance).await
}

/// The label of the transcript segment `item_id` is in; an item that is no
/// session's own (`codeg:stop:…`) has none.
fn segment_of(item_id: &ItemId) -> Option<&str> {
    let label = label_of(item_id);
    (label == segment_label(Some(opening_seq(label)))).then_some(label)
}

/// Read the transcript of `conn_id` again, whose conversation is in the
/// session `session_id` now. `mirror`: that of a connection no driver hosts.
async fn read_again(
    conn_id: &str,
    mirror: Option<&Mirror>,
    conversation_id: i32,
    session_id: String,
) {
    if let Some(mirror) = mirror {
        mirror.reseed(Some(conversation_id), session_id).await;
        return;
    }
    let Some(shell) = crate::driver::shell::shell_of(conn_id) else {
        return;
    };
    if let Err(error) = shell.reload_history().await {
        tracing::warn!(target: "codeg_lib::acp::manager",
            connection_id = %conn_id,
            "[ACP] the fork's transcript could not be read again: {error}"
        );
    }
}

/// Refuse an edited message the session can't rewind for (`rewind`), the files
/// with it when `restore_files`.
fn check_rewind_capability(
    capabilities: &SessionCapabilities,
    restore_files: bool,
) -> Result<(), AcpError> {
    match capabilities.rewind {
        RewindSupport::None => Err(AcpError::protocol(
            "This agent does not support editing a sent message".to_string(),
        )),
        RewindSupport::Conversation if restore_files => Err(AcpError::protocol(
            "This agent does not support restoring files".to_string(),
        )),
        RewindSupport::Conversation | RewindSupport::Files => Ok(()),
    }
}

/// Whether a live-feedback note is injected into the running turn
/// (`steering = inject`) rather than left to the pull tool.
fn steers_natively(capabilities: &SessionCapabilities) -> bool {
    capabilities.steering == SteeringMode::Inject
}

/// What a prompt may carry, in the shape callers read (`prompt`).
fn prompt_capabilities_info(capabilities: &SessionCapabilities) -> PromptCapabilitiesInfo {
    PromptCapabilitiesInfo {
        image: capabilities.prompt.image,
        audio: capabilities.prompt.audio,
        embedded_context: capabilities.prompt.embedded_context,
    }
}

/// Whether a connection launched in `launch` is running in `current` (a folder
/// path from the database). Compared as the parsers compare paths first, then
/// — only if that says no — with both sides canonicalized, so a symlinked or
/// differently-spelled path to the same directory still matches. A connection
/// with no launch directory never matches.
pub fn launch_dir_matches(launch: Option<&std::path::Path>, current: &str) -> bool {
    let Some(launch) = launch else {
        return false;
    };
    if crate::parsers::path_eq_for_matching(&launch.to_string_lossy(), current) {
        return true;
    }
    match (
        std::fs::canonicalize(launch),
        std::fs::canonicalize(current),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A conversation "move to project" is about to relocate: what identifies the
/// connections working on it.
#[derive(Debug, Clone)]
pub struct RelocatingConversation {
    pub id: i32,
    pub agent_type: AgentType,
    pub external_id: Option<String>,
}

/// The prompt locks of every connection working on a set of conversations,
/// held — in connection-id order — while they are checked for work in flight,
/// the rows are moved, and the idle connections are ended. No prompt can be
/// admitted on any of them meanwhile. Dropping it releases the locks.
pub struct ConversationConnectionsLock {
    connection_ids: Vec<String>,
    _guards: Vec<tokio::sync::OwnedMutexGuard<()>>,
}

impl ConversationConnectionsLock {
    pub fn connection_ids(&self) -> &[String] {
        &self.connection_ids
    }
}

/// What [`ConnectionManager::spawn_agent_with_outcome`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnOutcome {
    pub connection_id: String,
    /// The connection already existed and was handed back by the dedup.
    pub reused: bool,
    /// The connection ended before its session opened, and this is why.
    /// `None` too when it gave no reason, and for a new session, whose start
    /// isn't waited for.
    pub failure: Option<crate::acp::session_state::SessionLastError>,
}

impl SpawnOutcome {
    /// The connection, or why it ended before its session opened.
    pub fn opened(self) -> Result<String, AcpError> {
        match self.failure {
            Some(failure) => Err(AcpError::SessionNotOpened {
                message: crate::acp::stderr_tail::sanitize_diagnostic(&failure.message),
                code: failure.code,
            }),
            None => Ok(self.connection_id),
        }
    }
}

impl Default for ConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionManager {
    pub fn new() -> Self {
        Self {
            connections: Arc::new(Mutex::new(HashMap::new())),
            external_restore_lock: Arc::new(tokio::sync::RwLock::new(())),
            draining: Arc::new(Mutex::new(Vec::new())),
            spawn_locks: Arc::new(Mutex::new(HashMap::new())),
            spawn_handshake_timeout: spawn_handshake_timeout_from_env(),
            terminal_shell_config: TerminalShellRuntimeConfig::new(),
            delegation_injection: Arc::new(std::sync::OnceLock::new()),
            chat_channel: Arc::new(std::sync::OnceLock::new()),
            probe_locks: Arc::new(Mutex::new(HashMap::new())),
            pending_questions: Arc::new(Mutex::new(HashMap::new())),
            kept_questions: Arc::default(),
            pending_plan_approvals: Arc::new(Mutex::new(HashMap::new())),
            answers: Arc::new(std::sync::Mutex::new(AnswerLog::default())),
            relocated: Arc::new(std::sync::Mutex::new(Default::default())),
            selection: Arc::new(crate::acp::selection::SelectionPersister::default()),
            standby: Arc::new(Mutex::new(StandbyPool::from_env())),
            history: Arc::default(),
            moves: Arc::default(),
            replaced: Arc::default(),
            connect_requests: Arc::default(),
            send_requests: Arc::default(),
            forks_given_up: Arc::default(),
            this_run: Arc::default(),
            collab: Arc::default(),
        }
    }

    /// Returns a shallow clone sharing the same underlying connection map.
    pub fn clone_ref(&self) -> Self {
        Self {
            connections: self.connections.clone(),
            external_restore_lock: self.external_restore_lock.clone(),
            draining: self.draining.clone(),
            spawn_locks: self.spawn_locks.clone(),
            spawn_handshake_timeout: self.spawn_handshake_timeout,
            terminal_shell_config: self.terminal_shell_config.clone(),
            delegation_injection: self.delegation_injection.clone(),
            chat_channel: self.chat_channel.clone(),
            probe_locks: self.probe_locks.clone(),
            pending_questions: self.pending_questions.clone(),
            kept_questions: self.kept_questions.clone(),
            pending_plan_approvals: self.pending_plan_approvals.clone(),
            answers: self.answers.clone(),
            relocated: self.relocated.clone(),
            selection: self.selection.clone(),
            standby: self.standby.clone(),
            history: self.history.clone(),
            moves: self.moves.clone(),
            replaced: self.replaced.clone(),
            connect_requests: self.connect_requests.clone(),
            send_requests: self.send_requests.clone(),
            forks_given_up: self.forks_given_up.clone(),
            this_run: self.this_run.clone(),
            collab: self.collab.clone(),
        }
    }

    /// Override standby pool configuration in tests without mutating process env.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn set_standby_config_for_test(&self, config: StandbyPoolConfig) {
        *self.standby.lock().await = StandbyPool::with_config(config);
    }

    /// Number of currently parked standby connections (for diagnostics/tests).
    pub async fn standby_count(&self) -> usize {
        self.standby.lock().await.len()
    }

    /// Set the delegation injection context exactly once during bootstrap.
    /// Calling twice is a no-op — protects against accidental re-init in
    /// the unlikely event a second `build_delegation_stack` runs.
    pub fn install_delegation(&self, injection: crate::acp::connection::DelegationInjection) {
        let _ = self.delegation_injection.set(injection);
    }

    /// Install the chat channels (the root package's `ChatChannelManager`)
    /// exactly once during bootstrap so live title writes can sync bound
    /// forum topics. Calling twice is a no-op. Tests leave this unset and skip
    /// the remote sync.
    pub fn install_chat_channel(
        &self,
        bridge: impl crate::acp::chat_bridge::ChatChannelBridge + 'static,
    ) {
        let _ = self.chat_channel.set(Arc::new(bridge));
    }

    pub fn chat_channel(
        &self,
    ) -> Option<Arc<dyn crate::acp::chat_bridge::ChatChannelBridge>> {
        self.chat_channel.get().cloned()
    }

    fn delegation_snapshot(&self) -> Option<crate::acp::connection::DelegationInjection> {
        self.delegation_injection.get().cloned()
    }

    /// Whether a session opened now gets `get_session_info`, if its agent takes
    /// codeg-mcp at all (`agent_takes_codeg_mcp`).
    pub(crate) async fn offers_session_info(&self) -> bool {
        match self.delegation_injection.get() {
            Some(injection) => injection.sessions.is_enabled().await,
            None => false,
        }
    }

    /// [`Self::cancel`] for an explicit stop of the work a connection does: its
    /// turn, what it left running, and every agent it started, the connection
    /// itself staying up.
    #[codeg_macros::boxed_async]
    pub async fn stop_work(&self, db: &DatabaseConnection, conn_id: &str) -> Result<(), AcpError> {
        if let (Some(collab), Some(id)) = (self.collab(), self.conversation_on(conn_id).await) {
            collab.work_is_over(id).await;
        }
        self.stop_own_work(db, conn_id).await
    }

    /// The turn, and what the ones before it left running. The agents it
    /// started go on.
    pub(crate) async fn stop_own_work(
        &self,
        db: &DatabaseConnection,
        conn_id: &str,
    ) -> Result<(), AcpError> {
        self.send_cancel(db, conn_id, ConnectionCommand::StopWork)
            .await
    }

    /// The conversation `conn_id` is on, or was opened for.
    async fn conversation_on(&self, conn_id: &str) -> Option<i32> {
        self.get_state(conn_id).await?.read().await.known_conversation_id()
    }

    /// Returns the shared terminal-shell setting consumed by ACP terminal
    /// runtimes. Keeping the handle shared makes saves apply immediately to
    /// connections that are already running.
    pub fn terminal_shell_config(&self) -> TerminalShellRuntimeConfig {
        self.terminal_shell_config.clone()
    }

    /// Test-only constructor that overrides the spawn-handshake timeout.
    /// Production code should use `new()`.
    #[cfg(test)]
    fn with_spawn_handshake_timeout(timeout: Duration) -> Self {
        Self {
            connections: Arc::new(Mutex::new(HashMap::new())),
            external_restore_lock: Arc::new(tokio::sync::RwLock::new(())),
            draining: Arc::new(Mutex::new(Vec::new())),
            spawn_locks: Arc::new(Mutex::new(HashMap::new())),
            spawn_handshake_timeout: timeout,
            terminal_shell_config: TerminalShellRuntimeConfig::new(),
            delegation_injection: Arc::new(std::sync::OnceLock::new()),
            chat_channel: Arc::new(std::sync::OnceLock::new()),
            probe_locks: Arc::new(Mutex::new(HashMap::new())),
            pending_questions: Arc::new(Mutex::new(HashMap::new())),
            kept_questions: Arc::default(),
            pending_plan_approvals: Arc::new(Mutex::new(HashMap::new())),
            answers: Arc::new(std::sync::Mutex::new(AnswerLog::default())),
            relocated: Arc::new(std::sync::Mutex::new(Default::default())),
            selection: Arc::new(crate::acp::selection::SelectionPersister::default()),
            standby: Arc::new(Mutex::new(StandbyPool::from_env())),
            history: Arc::default(),
            moves: Arc::default(),
            replaced: Arc::default(),
            connect_requests: Arc::default(),
            send_requests: Arc::default(),
            forks_given_up: Arc::default(),
            this_run: Arc::default(),
            collab: Arc::default(),
        }
    }

    /// Insert a synthetic `AgentConnection` for tests that need to exercise
    /// downstream code (attach, event broadcast, conversation linking)
    /// without spawning a real agent process. The returned connection is
    /// marked `Connected` and has a dropped `cmd_tx` receiver, so any
    /// attempt to send a prompt resolves to `ProcessExited` — fine for
    /// tests asserting on event-bus or session-state behavior.
    ///
    /// Gated behind `cfg(test)` (in-crate unit tests) and the `test-utils`
    /// feature (integration tests in `tests/*.rs`); the item is physically
    /// uncompiled in release builds so no production caller can reach it.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn insert_test_connection(
        &self,
        id: &str,
        agent_type: AgentType,
        working_dir: Option<PathBuf>,
        emitter: EventEmitter,
    ) {
        use crate::acp::session_state::SessionState;
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let mut state = SessionState::new(
            id.to_string(),
            agent_type,
            working_dir,
            "test-window".to_string(),
            None,
        );
        state.status = ConnectionStatus::Connected;
        let conn = AgentConnection {
            id: id.to_string(),
            agent_type,
            instance: AgentInstanceId::default_for(agent_type),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(tokio::sync::RwLock::new(state)),
            emitter,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        };
        let mut map = self.connections.lock().await;
        map.insert(id.to_string(), conn);
    }

    /// As [`insert_test_connection`], but keeps the command receiver ALIVE and
    /// returns it, so `send_prompt` can reach the concurrency gate (a dropped
    /// receiver fails `reserve()` with `ProcessExited` BEFORE the gate check,
    /// making the `TurnInProgress` branch untestable). Hold the returned
    /// receiver for the test's duration; drop it to simulate the process dying.
    ///
    /// Gated identically to [`insert_test_connection`] so it never compiles into
    /// a release build.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn insert_test_connection_live(
        &self,
        id: &str,
        agent_type: AgentType,
        working_dir: Option<PathBuf>,
        emitter: EventEmitter,
    ) -> tokio::sync::mpsc::Receiver<crate::acp::connection::ConnectionCommand> {
        let instance = AgentInstanceId::default_for(agent_type);
        self.insert_test_connection_on(id, instance, working_dir, emitter)
            .await
    }

    /// [`Self::insert_test_connection_live`] on `instance`'s account.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn insert_test_connection_on(
        &self,
        id: &str,
        instance: AgentInstanceId,
        working_dir: Option<PathBuf>,
        emitter: EventEmitter,
    ) -> tokio::sync::mpsc::Receiver<crate::acp::connection::ConnectionCommand> {
        use crate::acp::session_state::SessionState;
        let agent_type = instance.kind();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let mut state = SessionState::new(
            id.to_string(),
            agent_type,
            working_dir,
            "test-window".to_string(),
            None,
        );
        state.status = ConnectionStatus::Connected;
        let conn = AgentConnection {
            id: id.to_string(),
            agent_type,
            instance,
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(tokio::sync::RwLock::new(state)),
            emitter,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        };
        self.connections.lock().await.insert(id.to_string(), conn);
        rx
    }

    /// Start (or, for a resumed session, reuse) a connection. `purpose` says
    /// why: only [`crate::acp::ext_launch::LaunchPurpose::Session`] asks the
    /// extensions (`session.open.before`, extension MCP servers and tools).
    ///
    /// The agent runs under `instance` (DESIGN §5), its kind the agent
    /// launched, with `launch` — `instance`'s resolution
    /// (`commands::acp::resolve_for_spawn`); a launch resolved for another
    /// instance is refused. A reused connection runs on the same instance.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent(
        &self,
        purpose: crate::acp::ext_launch::LaunchPurpose,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        session_id: Option<String>,
        launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
    ) -> Result<String, AcpError> {
        self.spawn_agent_with_outcome(
            purpose,
            instance,
            working_dir,
            session_id,
            launch,
            owner_window_label,
            emitter,
            preferred_mode_id,
            preferred_config_values,
        )
        .await
        .map(|outcome| outcome.connection_id)
    }

    /// [`Self::spawn_agent`], also saying whether the connection was REUSED:
    /// for a resumed session (`session_id` given), the dedup below hands back a
    /// live connection that already represents it — one a user may be driving
    /// in an open tab — instead of spawning. The answer is the dedup's own,
    /// decided under its lock, so it cannot be fooled by a connection that
    /// appears between a caller's look-up and this call.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_with_outcome(
        &self,
        purpose: crate::acp::ext_launch::LaunchPurpose,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        session_id: Option<String>,
        launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
    ) -> Result<SpawnOutcome, AcpError> {
        self.spawn_agent_seeded(
            purpose,
            instance,
            working_dir,
            session_id,
            launch,
            owner_window_label,
            emitter,
            preferred_mode_id,
            preferred_config_values,
            crate::acp::connection::SpawnSeed::default(),
        )
        .await
    }

    /// [`Self::spawn_agent`] for a saved conversation being opened (a
    /// resume from history, or a conversation created before its first
    /// prompt): `session.open.before` and the extensions' session events are
    /// told `conversation_id` and `folder_id`. The row is still bound to the
    /// connection by its first prompt, as before.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_for_conversation(
        &self,
        purpose: crate::acp::ext_launch::LaunchPurpose,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        session_id: Option<String>,
        launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
        conversation_id: Option<i32>,
        folder_id: Option<i32>,
    ) -> Result<SpawnOutcome, AcpError> {
        self.spawn_agent_seeded(
            purpose,
            instance,
            working_dir,
            session_id,
            launch,
            owner_window_label,
            emitter,
            preferred_mode_id,
            preferred_config_values,
            crate::acp::connection::SpawnSeed {
                conversation_id,
                folder_id,
                ..Default::default()
            },
        )
        .await
    }

    /// A fresh connection for the root of a `codeg-cli` run, marked as the
    /// run's from the moment it exists — before its agent starts, so the
    /// codeg-mcp it is given knows the run ([`crate::cli_run::RootSeed`]).
    #[allow(clippy::too_many_arguments)]
    #[codeg_macros::boxed_async]
    pub async fn spawn_cli_root(
        &self,
        purpose: crate::acp::ext_launch::LaunchPurpose,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
        seed: crate::cli_run::RootSeed,
    ) -> Result<String, AcpError> {
        self.spawn_agent_seeded(
            purpose,
            instance,
            working_dir,
            None,
            launch,
            owner_window_label,
            emitter,
            preferred_mode_id,
            preferred_config_values,
            crate::acp::connection::SpawnSeed::of_cli_run(seed),
        )
        .await
        .map(|outcome| outcome.connection_id)
    }

    /// A connection for the personal agent: marked as its own before its agent
    /// starts, so the codeg-mcp it is given carries the personal-agent tools and
    /// none of the delegation or board-authoring ones. `session_id` resumes the
    /// segment's session; `reused` is reported like [`Self::spawn_agent_with_outcome`].
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_personal_agent(
        &self,
        purpose: crate::acp::ext_launch::LaunchPurpose,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        session_id: Option<String>,
        launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
    ) -> Result<SpawnOutcome, AcpError> {
        self.spawn_agent_seeded(
            purpose,
            instance,
            working_dir,
            session_id,
            launch,
            owner_window_label,
            emitter,
            preferred_mode_id,
            preferred_config_values,
            crate::acp::connection::SpawnSeed {
                personal_agent: true,
                ..Default::default()
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn spawn_agent_seeded(
        &self,
        purpose: crate::acp::ext_launch::LaunchPurpose,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        session_id: Option<String>,
        mut launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
        mut seed: crate::acp::connection::SpawnSeed,
    ) -> Result<SpawnOutcome, AcpError> {
        // Held for the whole establishment. A restore writing back to the
        // agents' own directories takes the write side, so it can never see an
        // empty connection list and then have one appear underneath it. Not
        // re-entrant: nothing reachable from here calls `spawn_agent` again.
        let _restore_guard = self.external_restore_lock.read().await;

        // The launch is the instance's own: one resolved for another account
        // would run this connection under the wrong credentials.
        if launch.instance != instance {
            return Err(AcpError::protocol(format!(
                "the launch was resolved for {}, not for {instance}",
                launch.instance
            )));
        }
        let agent_type = instance.kind();

        // Connection dedup: when resuming an agent session (session_id is
        // Some), look for a live AgentConnection that already represents
        // the same external session in the same working_dir for the same
        // instance and is not torn down. If found, reuse it instead of
        // spawning a fresh process — this is what makes a browser refresh
        // mid-turn re-attach to the existing live state rather than orphan it.
        let working_dir_path = working_dir.as_ref().map(PathBuf::from);

        // Acquire a per-(agent, working_dir, session_id) async mutex so two
        // concurrent connects for the same logical session can't both miss
        // dedup during the handshake window. The lookup → spawn → wait-for-
        // SessionStarted critical section runs under this lock; the second
        // waiter, on entry, observes the first call's connection with
        // `state.external_id` already populated and returns its id via
        // `find_connection_for_reuse`. Skipped entirely when `session_id`
        // is None (fresh sessions can't dedup — by design — since the
        // agent assigns the id).
        let session_id_for_log = session_id.clone();
        let dedup_lock = if let Some(sid) = session_id.as_deref() {
            let key = SpawnDedupKey {
                instance: instance.clone(),
                working_dir: working_dir_path.clone(),
                session_id: sid.to_string(),
            };
            let mu = {
                let mut locks = self.spawn_locks.lock().await;
                locks
                    .entry(key)
                    .or_insert_with(|| Arc::new(Mutex::new(())))
                    .clone()
            };
            Some(mu.lock_owned().await)
        } else {
            None
        };

        if let Some(existing) = self
            .find_connection_for_reuse(&instance, working_dir_path.as_ref(), session_id.as_deref())
            .await
        {
            tracing::info!(target: "codeg_lib::acp::manager", 
                "[ACP] reusing connection id={} for session_id={}",
                existing,
                session_id.as_deref().unwrap_or("")
            );
            // The conversation is opened again: with what another program
            // wrote into its session meanwhile.
            if let Some(hosted) = hosted::of(&existing) {
                hosted.reload_if_free().await;
            }
            return Ok(SpawnOutcome {
                connection_id: existing,
                reused: true,
                failure: None,
            });
        }
        if let Some(session_id) = session_id.as_deref() {
            self.wait_until_let_go(session_id).await;
        }

        // Standby pool claim: for a fresh interactive UI session (no
        // session_id, no active extension session hooks, not automation/CLI/PA),
        // try taking a pre-warmed or recycled pristine connection with the same
        // (agent_type, working_dir, config_fingerprint) instead of cold-spawning.
        let standby_eligible = session_id.is_none()
            && matches!(purpose, crate::acp::ext_launch::LaunchPurpose::Session)
            && seed.cli_root.is_none()
            && !seed.personal_agent
            && !seed.standby
            && standby_policy_allows(agent_type, &owner_window_label);
        if standby_eligible {
            let spawn_env = crate::acp::connection::acp_spawn_env(&launch);
            if let Some(claimed_id) = self
                .try_claim_standby(
                    &instance,
                    working_dir_path.clone(),
                    &spawn_env,
                    &owner_window_label,
                    &preferred_mode_id,
                    &preferred_config_values,
                    seed.conversation_id,
                    seed.folder_id,
                )
                .await
            {
                return Ok(SpawnOutcome {
                    connection_id: claimed_id,
                    reused: true,
                    failure: None,
                });
            }
        }

        // Extension seam (§7.2): a real launch for a session asks the
        // extensions here — after the reuse check, before the agent is built.
        // Standby prewarms abort cleanly if extension hooks became active
        // between `prewarm_agent` and here, so `session.open.before` never runs
        // speculatively for an unclaimed standby session.
        if seed.standby && crate::acp::ext_launch::runs_session_open(purpose) {
            return Err(AcpError::protocol(
                "standby prewarm skipped while extension session hooks are active".to_string(),
            ));
        }
        seed.launch = if crate::acp::ext_launch::runs_session_open(purpose) {
            crate::acp::ext_launch::open_session(crate::acp::ext_launch::LaunchRequest {
                purpose,
                agent_type,
                working_dir: working_dir.as_deref(),
                session_id: session_id.as_deref(),
                owner_window_label: &owner_window_label,
                conversation_id: seed.conversation_id,
                folder_id: seed.folder_id,
            })
            .await?
        } else {
            crate::acp::ext_launch::LaunchExtensions::for_purpose(purpose)
        };

        let connection_id = uuid::Uuid::new_v4().to_string();
        tracing::info!(target: "codeg_lib::acp::manager", 
            "[ACP] spawning connection id={} owner_window={} agent={:?} instance={}",
            connection_id, owner_window_label, agent_type, instance
        );
        // Every connection's processes know which connection they belong to,
        // whoever started it (UI, automation, delegation, CLI), so a nested
        // `codeg-cli` call can be traced back to it. Kept out of the config
        // fingerprint (`is_volatile_fingerprint_key`).
        launch
            .env_remove
            .retain(|name| name != crate::cli_run::CLI_CALLER_ENV);
        launch.env_set.insert(
            crate::cli_run::CLI_CALLER_ENV.to_string(),
            connection_id.clone(),
        );
        // A native driver hosts the kinds that have one
        // (`connection::hosted`); every other connection runs on ACP.
        let driver = seed
            .driver
            .take()
            .or_else(|| hosted::driver_of(agent_type));
        seed.unattended |= purpose == crate::acp::ext_launch::LaunchPurpose::Probe;
        seed.instance = Some(instance.clone());
        seed.route = match self.moves.get() {
            Some(moves) => moves.route(&instance).await,
            None => None,
        };
        let start_failure = Arc::clone(&seed.start_failure);

        // Both spawns insert the entry into `self.connections`,
        // install the SessionStarted dedup signal on the state, register
        // a cleanup hook, and return the rx half of the signal. Any spawn
        // failure short-circuits before we touch the rx wait.
        //
        // Both start the transcript the clients render with what is saved of
        // the conversation.
        let db = self.selection.db();
        let conversation_id = match (seed.conversation_id, db, session_id.as_deref()) {
            (None, Some(db), Some(session_id)) => {
                hosted::conversation_of(db, &instance, session_id).await
            }
            (known, ..) => known,
        };
        if let Some((id, moves)) = conversation_id.zip(self.moves.get()) {
            let now = seed.route.as_ref();
            seed.from_elsewhere = moves.comes_from_elsewhere(id, &instance, now).await;
        }
        if let Some((id, collab)) = conversation_id.zip(self.collab()) {
            seed.stand_in = collab.stand_in(id).await;
        }
        let segment = hosted::current_segment(db, conversation_id, &instance).await;
        let history = self.history_of(conversation_id);
        let session_started_rx = if let Some(factory) = driver {
            hosted::spawn_hosted_connection(hosted::HostedSpawn {
                factory,
                connection_id: connection_id.clone(),
                working_dir,
                session_id,
                segment,
                history,
                resolved: launch,
                owner_window_label,
                emitter,
                connections: self.connections.clone(),
                preferred_mode_id,
                preferred_config_values,
                delegation_injection: self.delegation_snapshot(),
                seed,
                selection: self.selection.clone(),
            })
            .await?
        } else {
            spawn_agent_connection(
                connection_id.clone(),
                working_dir,
                session_id,
                launch,
                owner_window_label,
                emitter,
                self.connections.clone(),
                preferred_mode_id,
                preferred_config_values,
                self.delegation_snapshot(),
                self.terminal_shell_config.clone(),
                seed,
                Some(self.selection.clone()),
                segment,
                history,
            )
            .await?
        };

        // When dedup is active, hold the lock until the agent's
        // SessionStarted has applied (so external_id is populated for the
        // next waiter), a trust card waits for the client, the connection
        // died, or the timeout fires.
        // Logged on every wait so production can audit real-world handshake
        // latencies and tune `CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS`.
        let mut failure = None;
        if dedup_lock.is_some() {
            let timeout = self.spawn_handshake_timeout;
            let (outcome, elapsed) = wait_for_session_started(session_started_rx, timeout).await;
            tracing::info!(target: "codeg_lib::acp::manager", 
                "[ACP] dedup_wait connection_id={} session_id={} outcome={} \
                 elapsed_ms={} timeout_ms={}",
                connection_id,
                session_id_for_log.as_deref().unwrap_or(""),
                outcome.as_str(),
                elapsed.as_millis(),
                timeout.as_millis(),
            );
            if outcome == HandshakeWaitOutcome::Aborted {
                failure = start_failure
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
            }
        } else {
            // Nobody waits for a new session to open: should it fail to, a
            // client that had not followed it yet asks why.
            self.connect_requests
                .note_start(&connection_id, start_failure);
        }
        // session_started_rx (in the no-dedup branch) is dropped here. tx
        // staying inside SessionState gets dropped naturally when the
        // connection terminates, no leak.

        drop(dedup_lock);

        Ok(SpawnOutcome {
            connection_id,
            reused: false,
            failure,
        })
    }

    /// Every live connection that belongs to the CLI run `run_id`: its root and
    /// the agents started under it, which inherited its tag.
    pub async fn connections_of_cli_run(
        &self,
        run_id: &str,
    ) -> Vec<(String, Arc<tokio::sync::RwLock<crate::acp::SessionState>>)> {
        let all: Vec<_> = {
            let conns = self.connections.lock().await;
            conns
                .iter()
                .map(|(id, conn)| (id.clone(), conn.state.clone()))
                .collect()
        };
        let mut tagged = Vec::new();
        for (id, state) in all {
            let belongs = state
                .read()
                .await
                .cli_run
                .as_ref()
                .is_some_and(|tag| tag.run_id == run_id);
            if belongs {
                tagged.push((id, state));
            }
        }
        tagged
    }

    /// Bump `last_activity_at` for a live connection so the idle sweep
    /// won't reap it. Used by the frontend keepalive loop to protect
    /// connections backing currently-open conversation tabs (the
    /// frontend is the only side that knows which tabs the user has
    /// open). Silently no-ops if the connection is missing or already
    /// in a terminal state — touch must never resurrect a dead
    /// connection or contend with the spawn/disconnect paths.
    pub async fn touch(&self, conn_id: &str) -> bool {
        let (state_arc, instance) = {
            let connections = self.connections.lock().await;
            match connections.get(conn_id) {
                Some(conn) => (conn.state.clone(), conn.instance().clone()),
                None => return false,
            }
        };
        let working_dir = {
            let mut state = state_arc.write().await;
            if state.standby
                || matches!(
                    state.status,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error
                )
            {
                return false;
            }
            state.last_activity_at = chrono::Utc::now();
            state.working_dir.clone()
        };
        // Heartbeat coupling: while the user has an active tab in this folder
        // for this agent instance, slide the matching standby connection's TTL
        // forward so it stays warm throughout the active work session.
        self.standby.lock().await.touch_matching(
            &StandbyKey {
                instance,
                working_dir,
            },
            std::time::Instant::now(),
        );
        true
    }

    /// Silenced background pre-warm for `(instance, working_dir)`.
    ///
    /// Deduplicates against both already-parked standby entries and in-flight
    /// prewarms for the same key. Returns `true` if a new background warm-up
    /// task was started, `false` if skipped (disabled, already warm/warming,
    /// extension hooks active, or non-interactive owner).
    #[allow(clippy::too_many_arguments)]
    #[codeg_macros::boxed_async]
    pub async fn prewarm_agent(
        &self,
        instance: AgentInstanceId,
        working_dir: Option<String>,
        launch: ResolvedLaunch,
        owner_window_label: String,
        emitter: EventEmitter,
        preferred_mode_id: Option<String>,
        preferred_config_values: BTreeMap<String, String>,
    ) -> bool {
        let agent_type = instance.kind();
        if !standby_policy_allows(agent_type, &owner_window_label) {
            return false;
        }
        let key = StandbyKey {
            instance: instance.clone(),
            working_dir: working_dir.as_ref().map(PathBuf::from),
        };
        let now = std::time::Instant::now();
        let (ttl, started_generation) = {
            let mut pool = self.standby.lock().await;
            if !pool.begin_prewarm(key.clone(), now) {
                return false;
            }
            (pool.config().ttl, pool.current_generation())
        };

        let mgr = self.clone_ref();
        tokio::spawn(async move {
            let spawn_env = crate::acp::connection::acp_spawn_env(&launch);
            let fp = crate::commands::acp::fingerprint_config(agent_type, &spawn_env);
            let spawn_res = mgr
                .spawn_agent_seeded(
                    crate::acp::ext_launch::LaunchPurpose::Session,
                    instance,
                    working_dir,
                    None,
                    launch,
                    owner_window_label,
                    emitter,
                    preferred_mode_id.clone(),
                    preferred_config_values.clone(),
                    crate::acp::connection::SpawnSeed {
                        standby: true,
                        ..Default::default()
                    },
                )
                .await;
            match spawn_res {
                Ok(outcome) => {
                    // Verify the spawned connection is still alive and standby
                    // (teardown, sign-out, or self-exit may have happened while
                    // `spawn_agent_seeded` was running).
                    let live_meta = {
                        let state_arc = {
                            let conns = mgr.connections.lock().await;
                            conns
                                .get(&outcome.connection_id)
                                .filter(|c| !c.cmd_tx.is_closed())
                                .map(|c| Arc::clone(&c.state))
                        };
                        match state_arc {
                            Some(state) => {
                                let s = state.read().await;
                                let still_usable = s.standby
                                    && matches!(
                                        s.status,
                                        ConnectionStatus::Connected | ConnectionStatus::Connecting
                                    );
                                still_usable.then(|| {
                                    (
                                        s.antigravity_sessions_dir.clone(),
                                        s.external_id.clone(),
                                    )
                                })
                            }
                            None => None,
                        }
                    };
                    let parked_now = std::time::Instant::now();
                    let (antigravity_sessions_dir, antigravity_session_id) =
                        live_meta.clone().unwrap_or((None, None));
                    let entry = StandbyEntry {
                        connection_id: outcome.connection_id.clone(),
                        key: key.clone(),
                        config_fingerprint: fp,
                        preferred_mode_id,
                        preferred_config_values,
                        parked_at: parked_now,
                        last_heartbeat_at: parked_now,
                        expires_at: parked_now + ttl,
                        antigravity_sessions_dir,
                        antigravity_session_id,
                    };
                    let hooks_active = crate::acp::ext_launch::runs_session_open(
                        crate::acp::ext_launch::LaunchPurpose::Session,
                    );
                    let evicted = {
                        let mut pool = mgr.standby.lock().await;
                        pool.finish_prewarm(&key);
                        if live_meta.is_none()
                            || hooks_active
                            || pool.current_generation() != started_generation
                        {
                            vec![entry]
                        } else {
                            pool.park(entry)
                        }
                    };
                    if !evicted.is_empty() {
                        mgr.discard_standby_entries(evicted).await;
                    }
                    if live_meta.is_some() && !hooks_active {
                        tracing::info!(
                            target: "codeg_lib::acp::manager",
                            "[ACP][standby] prewarmed connection_id={} agent={:?} dir={:?}",
                            outcome.connection_id,
                            agent_type,
                            key.working_dir
                        );
                    }
                }
                Err(err) => {
                    mgr.standby.lock().await.finish_prewarm(&key);
                    tracing::debug!(
                        target: "codeg_lib::acp::manager",
                        "[ACP][standby] prewarm skipped/failed agent={:?} dir={:?}: {err}",
                        agent_type,
                        key.working_dir
                    );
                }
            }
        });

        true
    }

    /// Try to claim a parked standby connection for `(instance, working_dir)`
    /// whose config fingerprint matches `runtime_env`.
    #[allow(clippy::too_many_arguments)]
    async fn try_claim_standby(
        &self,
        instance: &AgentInstanceId,
        working_dir: Option<PathBuf>,
        runtime_env: &BTreeMap<String, String>,
        owner_window_label: &str,
        preferred_mode_id: &Option<String>,
        preferred_config_values: &BTreeMap<String, String>,
        opened_conversation_id: Option<i32>,
        opened_folder_id: Option<i32>,
    ) -> Option<String> {
        let agent_type = instance.kind();
        let key = StandbyKey {
            instance: instance.clone(),
            working_dir: working_dir.clone(),
        };
        let expected_fp = crate::commands::acp::fingerprint_config(agent_type, runtime_env);
        let (claimed, stale) = {
            let mut pool = self.standby.lock().await;
            if !pool.is_enabled() {
                return None;
            }
            pool.take_matching(&key, &expected_fp, std::time::Instant::now())
        };
        if !stale.is_empty() {
            self.discard_standby_entries(stale).await;
        }
        let entry = claimed?;

        let conn_info = {
            let mut connections = self.connections.lock().await;
            match connections.get_mut(&entry.connection_id) {
                Some(conn)
                    if !conn.cmd_tx.is_closed()
                        && conn.agent_type == agent_type
                        && conn.instance() == instance
                        && conn.config_fingerprint == expected_fp =>
                {
                    let state = Arc::clone(&conn.state);
                    let prev_owner = conn.owner_window_label.clone();
                    conn.owner_window_label = owner_window_label.to_string();
                    Some((state, prev_owner))
                }
                _ => None,
            }
        };

        let Some((state_arc, prev_owner)) = conn_info else {
            self.discard_standby_entries(vec![entry]).await;
            return None;
        };

        let claim_details = {
            let mut s = state_arc.write().await;
            let usable = s.standby
                && s.turns_completed == 0
                && s.conversation_id.is_none()
                && !s.turn_in_flight
                && !s.config_stale
                && matches!(
                    s.status,
                    ConnectionStatus::Connected | ConnectionStatus::Connecting
                )
                // If still mid-handshake, only claim when preferences match;
                // once selectors_ready is true we can diff-apply changes below.
                && (s.selectors_ready
                    || (entry.preferred_mode_id == *preferred_mode_id
                        && entry.preferred_config_values == *preferred_config_values));
            if !usable {
                None
            } else {
                s.standby = false;
                s.owner_window_label = owner_window_label.to_string();
                s.opened_conversation_id = opened_conversation_id;
                s.opened_folder_id = opened_folder_id;
                s.composer_mode_id = None;
                s.composer_mode_touched = false;
                s.last_activity_at = chrono::Utc::now();
                let current_mode = s.current_mode.clone();
                let current_configs = current_config_values(&s);
                Some((
                    s.external_id.clone(),
                    s.selectors_ready,
                    current_mode,
                    current_configs,
                ))
            }
        };

        let Some((external_id, selectors_ready, current_mode, current_configs)) = claim_details
        else {
            // Restore owner label before discarding unusable standby connection.
            if let Some(conn) = self.connections.lock().await.get_mut(&entry.connection_id) {
                conn.owner_window_label = prev_owner;
            }
            self.discard_standby_entries(vec![entry]).await;
            return None;
        };

        // Write deferred transcript header for Codeg-owned transcript agents
        // now that a real conversation has claimed this session.
        if let Some(sid) = external_id.as_deref() {
            let cwd_str = working_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            crate::acp::connection::record_transcript_header(agent_type, sid, &cwd_str);
        }

        // If the session is already ready and the caller's saved preferences
        // drifted from what the standby connection currently has, push the diff.
        if selectors_ready {
            if let Some(pref_mode) = preferred_mode_id.as_deref() {
                if current_mode.as_deref() != Some(pref_mode) {
                    let _ = self
                        .set_mode(&entry.connection_id, pref_mode.to_string())
                        .await;
                }
            }
            for (cfg_id, val_id) in preferred_config_values {
                if current_configs.get(cfg_id).map(String::as_str) != Some(val_id.as_str()) {
                    let _ = self
                        .set_config_option(&entry.connection_id, cfg_id.clone(), val_id.clone())
                        .await;
                }
            }
        }

        tracing::info!(
            target: "codeg_lib::acp::manager",
            "[ACP][standby] claimed connection_id={} agent={:?} dir={:?} selectors_ready={}",
            entry.connection_id,
            agent_type,
            working_dir,
            selectors_ready
        );
        Some(entry.connection_id)
    }

    /// Park a pristine, unused draft connection back into the standby pool
    /// instead of tearing down its process, or fall back to normal disconnect /
    /// `release_idle` if it is not eligible for recycling.
    #[codeg_macros::boxed_async]
    pub async fn recycle_or_release(
        &self,
        conn_id: &str,
        only_if_idle: bool,
    ) -> Result<bool, AcpError> {
        let pool_enabled = {
            let pool = self.standby.lock().await;
            pool.is_enabled()
        };
        if pool_enabled {
            let candidate = {
                let connections = self.connections.lock().await;
                connections.get(conn_id).and_then(|conn| {
                    if conn.cmd_tx.is_closed()
                        || !standby_policy_allows(conn.agent_type, &conn.owner_window_label)
                    {
                        return None;
                    }
                    let state = conn.state.try_read().ok()?;
                    let now = chrono::Utc::now();
                    let pristine = !state.standby
                        && state.status == ConnectionStatus::Connected
                        && state.selectors_ready
                        && !state.turn_in_flight
                        && state.turns_completed == 0
                        && state.conversation_id.is_none()
                        && state.opened_conversation_id.is_none()
                        && !state.personal_agent
                        && state.cli_run.is_none()
                        && !state.config_stale
                        && teardown_blocker(&state, now).is_none();
                    if !pristine {
                        return None;
                    }
                    Some((
                        Arc::clone(&conn.state),
                        conn.instance().clone(),
                        conn.config_fingerprint.clone(),
                    ))
                })
            };

            if let Some((state_arc, instance, config_fingerprint)) = candidate {
                let agent_type = instance.kind();
                let entry_meta = {
                    let mut s = state_arc.write().await;
                    // Re-verify under write lock so a prompt cannot slip in.
                    if s.standby
                        || s.status != ConnectionStatus::Connected
                        || !s.selectors_ready
                        || s.turn_in_flight
                        || s.turns_completed != 0
                        || s.conversation_id.is_some()
                        || s.opened_conversation_id.is_some()
                        || s.config_stale
                    {
                        None
                    } else {
                        s.standby = true;
                        s.composer_mode_id = None;
                        s.composer_mode_touched = false;
                        let current_configs = current_config_values(&s);
                        Some((
                            s.working_dir.clone(),
                            s.current_mode.clone(),
                            current_configs,
                            s.antigravity_sessions_dir.clone(),
                            s.external_id.clone(),
                        ))
                    }
                };

                if let Some((
                    working_dir,
                    preferred_mode_id,
                    preferred_config_values,
                    antigravity_sessions_dir,
                    antigravity_session_id,
                )) = entry_meta
                {
                    let now = std::time::Instant::now();
                    let evicted = {
                        let mut pool = self.standby.lock().await;
                        let ttl = pool.config().ttl;
                        pool.park(StandbyEntry {
                            connection_id: conn_id.to_string(),
                            key: StandbyKey {
                                instance,
                                working_dir: working_dir.clone(),
                            },
                            config_fingerprint,
                            preferred_mode_id,
                            preferred_config_values,
                            parked_at: now,
                            last_heartbeat_at: now,
                            expires_at: now + ttl,
                            antigravity_sessions_dir,
                            antigravity_session_id,
                        })
                    };
                    if !evicted.is_empty() {
                        self.discard_standby_entries(evicted).await;
                    }
                    tracing::info!(
                        target: "codeg_lib::acp::manager",
                        "[ACP][standby] recycled pristine draft connection_id={} agent={:?} dir={:?}",
                        conn_id,
                        agent_type,
                        working_dir
                    );
                    return Ok(true);
                }
            }
        }

        if only_if_idle {
            self.release_idle(conn_id, chrono::Utc::now()).await
        } else {
            self.let_go(conn_id).await.map(|()| true)
        }
    }

    /// Periodic standby pool heartbeat & maintenance (called from `idle_sweep_task`).
    ///
    /// - Evicts entries whose sliding TTL has expired.
    /// - Probes liveness of remaining parked entries (removing any whose child
    ///   exited or entered `Error` / `Disconnected`) and refreshes heartbeat
    ///   timestamps for healthy entries.
    /// - Disconnects and cleans up 0-step Antigravity sessions for any evicted
    ///   entries.
    pub async fn maintain_standby_pool(&self) -> usize {
        let now = std::time::Instant::now();
        let mut to_discard = {
            let mut pool = self.standby.lock().await;
            pool.take_expired(now)
        };

        let parked_ids = self.standby.lock().await.parked_connection_ids();
        let mut dead_ids = Vec::new();
        let mut alive_states = Vec::new();
        if !parked_ids.is_empty() {
            let connections = self.connections.lock().await;
            for id in parked_ids {
                match connections.get(&id) {
                    Some(conn) if !conn.cmd_tx.is_closed() => {
                        alive_states.push((id, Arc::clone(&conn.state)));
                    }
                    _ => dead_ids.push(id),
                }
            }
        }

        let mut healthy = Vec::new();
        for (id, state_arc) in alive_states {
            let mut state = state_arc.write().await;
            if !state.standby
                || matches!(
                    state.status,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error
                )
            {
                dead_ids.push(id);
            } else {
                state.last_activity_at = chrono::Utc::now();
                let agy_sid = (state.agent_type == AgentType::Antigravity)
                    .then(|| state.external_id.clone())
                    .flatten();
                healthy.push((id, agy_sid));
            }
        }

        {
            let mut pool = self.standby.lock().await;
            for (id, agy_sid) in healthy {
                pool.mark_heartbeat(&id, now, agy_sid);
            }
            for id in dead_ids {
                if let Some(entry) = pool.remove_by_connection_id(&id) {
                    to_discard.push(entry);
                }
            }
        }

        let evicted_count = to_discard.len();
        if evicted_count > 0 {
            self.discard_standby_entries(to_discard).await;
        }
        evicted_count
    }

    /// Tear down discarded standby entries and schedule 0-step Antigravity
    /// session cleanup so unused pre-warmed sessions leave no empty files.
    async fn discard_standby_entries(&self, entries: Vec<StandbyEntry>) {
        for entry in entries {
            let cleanup_target = {
                let state_arc = self
                    .connections
                    .lock()
                    .await
                    .get(&entry.connection_id)
                    .map(|c| Arc::clone(&c.state));
                match state_arc {
                    Some(s) => {
                        let guard = s.read().await;
                        if entry.key.agent_type() == AgentType::Antigravity
                            && guard.turns_completed == 0
                            && guard.conversation_id.is_none()
                        {
                            let dir = guard
                                .antigravity_sessions_dir
                                .clone()
                                .or(entry.antigravity_sessions_dir);
                            let sid = guard.external_id.clone().or(entry.antigravity_session_id);
                            dir.zip(sid)
                        } else {
                            None
                        }
                    }
                    // Self-exited standby connection already left `self.connections`;
                    // fall back to the cached Antigravity coordinates on the entry.
                    None if entry.key.agent_type() == AgentType::Antigravity => entry
                        .antigravity_sessions_dir
                        .zip(entry.antigravity_session_id),
                    None => None,
                }
            };

            let _ = self.disconnect(&entry.connection_id).await;

            if let Some((sessions_dir, session_id)) = cleanup_target {
                schedule_antigravity_zero_step_cleanup(vec![(sessions_dir, session_id)]);
            }
        }
    }

    /// Disconnect connections that have been idle longer than `idle_timeout`.
    /// "Idle" means: status is `Connected`, no `pending_permission`, no
    /// launched-but-unresolved background work (async sub-agent / background
    /// shell — disconnecting kills the agent CLI and the background work with
    /// it), no Claude Remote Control (it runs in the same CLI), no agents it
    /// started with work left (it would be opened again for their reports), no
    /// run that waits to be settled by it (`turn_end_hold`),
    /// no job the agent scheduled that still waits (it ends with the CLI too),
    /// and no activity (no events, no commands) for at least
    /// `idle_timeout`. `Prompting` connections are always preserved (a turn is
    /// in flight), unless the turn only waits for an answer ([`only_asks`]).
    /// Returns the number of connections that were disconnected.
    pub async fn sweep_idle(&self, idle_timeout: Duration) -> usize {
        let now = chrono::Utc::now();
        let timeout = match chrono::Duration::from_std(idle_timeout) {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let to_disconnect: Vec<String> = {
            let connections = self.connections.lock().await;
            let mut victims = Vec::new();
            for (id, conn) in connections.iter() {
                let Ok(state) = conn.state.try_read() else {
                    // Per-state writer holds the lock; a future tick will
                    // re-evaluate this entry. Don't block the connections
                    // mutex on it.
                    continue;
                };
                if state.standby
                    || (state.status != ConnectionStatus::Connected && !only_asks(&state))
                {
                    continue;
                }
                if teardown_blocker(&state, now).is_some() {
                    continue;
                }
                let elapsed = now.signed_duration_since(state.last_activity_at);
                if elapsed >= timeout {
                    victims.push(id.clone());
                }
            }
            victims
        };
        let mut disconnected = 0;
        for id in to_disconnect {
            if matches!(self.release_idle(&id, now - timeout).await, Ok(true)) {
                tracing::info!(target: "codeg_lib::acp::manager", "[ACP] idle sweep disconnected connection={}", id);
                disconnected += 1;
            }
        }
        disconnected
    }

    /// Compare each running connection's spawn-time config fingerprint against a
    /// freshly recomputed one (keyed by agent type in `fresh`) and notify those
    /// that drifted. Drives the conversation-side "restart to apply" banner after
    /// a settings save.
    ///
    /// Emit policy, per connection:
    /// - emit `SessionConfigStale { stale }` only when the current fingerprint
    ///   differs from the one we last observed for it — a no-op save (identical
    ///   values) stays silent, while a second real change re-emits so a dismissed
    ///   banner reappears.
    /// - `stale = (current != spawn)`, so reverting a setting back to its
    ///   launch-time value emits `stale = false` and clears the banner.
    ///
    /// Returns the count of running connections currently on stale config across
    /// the affected agents (for the settings-side "N sessions need restart"
    /// toast). Connections whose agent type isn't in `fresh` are left untouched,
    /// and so are those on an added instance: `fresh` is each kind's default
    /// instance, which is not what they were launched with.
    ///
    /// `emit_with_state` is deferred until AFTER the connections-map lock is
    /// released (we collect targets first) so the SessionState write lock is
    /// never taken while holding the map lock.
    pub async fn refresh_connection_staleness(
        &self,
        fresh: &HashMap<AgentType, String>,
        kind: ConfigStaleKind,
    ) -> usize {
        // Evict any standby connections whose config drifted — a stale standby
        // should never be handed to a new conversation or trigger a banner.
        let stale_standby = self.standby.lock().await.take_stale_fingerprints(fresh);
        if !stale_standby.is_empty() {
            self.discard_standby_entries(stale_standby).await;
        }

        let mut targets = Vec::new();
        let mut stale_count = 0usize;
        {
            let mut connections = self.connections.lock().await;
            for conn in connections.values_mut() {
                if !conn.instance().is_default()
                    || conn.state.try_read().is_ok_and(|s| s.standby)
                {
                    continue;
                }
                let Some(current) = fresh.get(&conn.agent_type) else {
                    continue;
                };
                let stale = *current != conn.config_fingerprint;
                if stale {
                    stale_count += 1;
                }
                if *current != conn.last_observed_fingerprint {
                    conn.last_observed_fingerprint = current.clone();
                    targets.push((Arc::clone(&conn.state), conn.emitter.clone(), stale));
                }
            }
        }
        for (state, emitter, stale) in targets {
            emit_with_state(&state, &emitter, AcpEvent::SessionConfigStale { stale, kind }).await;
        }
        stale_count
    }

    /// Look up an existing live connection that we can reuse instead of
    /// spawning a new process. Reuse criteria, ALL must hold:
    /// - `session_id` is Some (we never dedup speculative / fresh connects)
    /// - the connection's `state.external_id` equals `session_id`, or it has
    ///   none yet and is a hosted one started on `session_id`
    /// - the connection runs on the requested instance (its kind and its
    ///   account: a session resumed on another account is not this process)
    /// - the connection's `working_dir` equals the requested one (compared as
    ///   `Option<PathBuf>` so canonicalization is the caller's concern)
    /// - the connection's `state.status` is neither `Disconnected` nor `Error`
    ///
    /// Per-session state is acquired via `read().await` rather than `try_read`:
    /// the only writer is `emit_with_state`, whose critical section is
    /// microseconds (apply_event + seq++ + broadcast::send), so contention
    /// resolves quickly and the previous "skip on writer" behavior was just
    /// trading correctness (false-negative dedup → duplicate process spawn)
    /// for an imperceptible latency win. The connections-map mutex is held
    /// across the awaits — fine because no path takes `state.write()` while
    /// holding the connections mutex (no lock-cycle).
    pub async fn find_connection_for_reuse(
        &self,
        instance: &AgentInstanceId,
        working_dir: Option<&PathBuf>,
        session_id: Option<&str>,
    ) -> Option<String> {
        // No session_id → caller is opening a fresh session; never dedup.
        let session_id = session_id?;
        let connections = self.connections.lock().await;
        for (id, conn) in connections.iter() {
            if conn.agent_type != instance.kind() || conn.instance() != instance {
                continue;
            }
            let state = conn.state.read().await;
            if state.standby {
                continue;
            }
            let on_it = match state.external_id.as_deref() {
                Some(open) => open == session_id,
                // Still opening it: a trust card may hold that back.
                None => hosted::started_on(id, session_id),
            };
            if !on_it && !hosted::holds_session(id, session_id) {
                continue;
            }
            if state.working_dir.as_ref() != working_dir {
                continue;
            }
            if matches!(
                state.status,
                ConnectionStatus::Disconnected | ConnectionStatus::Error
            ) {
                continue;
            }
            return Some(id.clone());
        }
        None
    }

    /// Forwards a prompt to the connection's command channel without
    /// touching `prompt_lock`. Internal helper — both `send_prompt` and
    /// `send_prompt_linked` acquire the lock externally and then call
    /// [`Self::send_prompt_gated`], of which this is the form without an
    /// admission (the gate's tests drive it). Re-entering through
    /// `send_prompt` from `send_prompt_linked` while holding the lock would
    /// deadlock, hence the split.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    async fn send_prompt_inner(
        &self,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        user_message: Option<(String, Vec<crate::acp::UserMessageBlock>)>,
        internal_suffix: Vec<PromptInputBlock>,
        reply_token: Option<String>,
        receipt: Option<crate::acp::prompt_receipt::PromptReceipt>,
        hold_token: Option<&str>,
        extras: PromptExtras,
    ) -> Result<(), AcpError> {
        self.send_prompt_gated(
            conn_id,
            blocks,
            user_message,
            internal_suffix,
            reply_token,
            receipt,
            hold_token,
            extras,
            None,
            None,
        )
        .await
        .map_err(AcpError::from)
    }

    /// [`Self::send_prompt_inner`] for a prompt an extension admission let
    /// through (plan §7.3 "准入阶段" 3): `admission`'s result is used inside
    /// the revocation gate together with the enqueue — the flag, the hold
    /// release and `permit.send` run as the gate's synchronous effect, so the
    /// "no await between `turn_in_flight` and the enqueue" invariant holds and
    /// a result whose activation was revoked after the caller's re-check is
    /// never sent ([`SendGateError::Revoked`]). The gate turning it away is
    /// [`SendGateError::Busy`], for the caller to reroute. `None` is exactly
    /// `send_prompt_inner`.
    #[allow(clippy::too_many_arguments)]
    async fn send_prompt_gated(
        &self,
        conn_id: &str,
        mut blocks: Vec<PromptInputBlock>,
        user_message: Option<(String, Vec<crate::acp::UserMessageBlock>)>,
        internal_suffix: Vec<PromptInputBlock>,
        reply_token: Option<String>,
        receipt: Option<crate::acp::prompt_receipt::PromptReceipt>,
        // The token of a `RewindHold` this prompt is the edited message for.
        hold_token: Option<&str>,
        // What admission adds to the command (frames, the echo's origin);
        // `Default` when no extension touched the prompt.
        extras: PromptExtras,
        // The admission whose result this enqueue uses, if any.
        admission: Option<&PromptAdmission>,
        // The cut-off mark it took off the conversation
        // (`SessionState::cut_off_taken`).
        cut_off: Option<CutOff>,
    ) -> Result<(), SendGateError> {
        // Reject an empty prompt BEFORE touching the concurrency gate. An empty
        // prompt produces no turn — and thus no `TurnComplete` to clear the gate
        // — so enqueuing one with the gate set would wedge the connection into
        // rejecting every future send. `map_prompt_blocks` is 1:1, so empty
        // input blocks is the only way the loop could see an empty prompt; we
        // stop it here at the single shared enqueue path.
        if blocks.is_empty() {
            return Err(SendGateError::Failed(AcpError::protocol(
                "prompt must contain at least one content block".to_string(),
            )));
        }
        if strip_route_separator_from_prompt(&mut blocks) {
            tracing::debug!(target: "codeg_lib::acp::manager", 
                "[ACP][{conn_id}] removed the reserved routing separator from an outgoing prompt"
            );
        }
        let (cmd_tx, state_arc) = {
            let connections = self.connections.lock().await;
            let conn = connections.get(conn_id).ok_or_else(|| self.gone(conn_id))?;
            (conn.cmd_tx.clone(), conn.state.clone())
        };
        // Concurrency gate: reject a second prompt while a turn is already in
        // flight on this connection. Reserve channel capacity FIRST — that
        // `reserve().await` is the only point that can block or be cancelled.
        // Then check+set the gate and hand the command to the permit
        // synchronously: because there is NO await between setting
        // `turn_in_flight` and the infallible `permit.send`, a dropped/cancelled
        // future can never strand the flag true (it is either never set — when
        // cancelled during reserve or the lock acquisition — or always followed
        // by the enqueue). The flag is set BEFORE the enqueue so it is in place
        // before the loop can dequeue and clear it on `TurnComplete`. Without
        // the gate the second `Prompt` would queue behind the active turn and be
        // silently dropped by the loop's in-turn handler (`_ => {}`) while the
        // caller saw success. `send_prompt` callers (e.g. the chat channel)
        // rely on this gate alone (no `prompt_lock`).
        let permit = cmd_tx
            .reserve()
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        let mut s = state_arc.write().await;
        // Stopped since the admission began: void, in the same critical
        // section as the enqueue below (a later stop ends the turn instead).
        // Not for an edited message: its stop boundary was before the
        // rewind, and once the history changed it has to go out.
        if hold_token.is_none()
            && admission
                .is_some_and(|admitted| prompt_admission::stopped_since_admitted(admitted, &s))
        {
            tracing::debug!(target: "codeg_lib::acp::manager",
                connection_id = %conn_id,
                "[ACP] prompt dropped at the send gate: the connection was stopped while it was admitted"
            );
            return Err(SendGateError::Stopped);
        }
        let host = session_host::of(conn_id);
        if host
            .as_ref()
            .map_or(s.turn_in_flight, |host| host.turn_in_flight(&s))
        {
            // Names the gate, not just the outcome: the linked path checks
            // the same flag once before its side effects and again here, and
            // the two lines share a module target with no file/line in the
            // default format — identical text would be unattributable.
            tracing::debug!(target: "codeg_lib::acp::manager", 
                connection_id = %conn_id,
                "[ACP] prompt rejected at the send gate: a turn is already in flight"
            );
            return Err(SendGateError::Busy);
        }
        // The conversation is on its way to another agent, with the message that
        // takes it there: any other one is for that agent, and waits for it.
        // Not an edited one, whose history is cut by now: it goes out, and the
        // move, which waits for this send to be over, finds its turn.
        let takes_it_there = host.as_ref().is_some_and(|host| host.expects_first());
        if hold_token.is_none() && !takes_it_there && self.leaves(&s) {
            tracing::debug!(target: "codeg_lib::acp::manager",
                connection_id = %conn_id,
                "[ACP] prompt rejected at the send gate: the conversation goes to another agent"
            );
            return Err(SendGateError::Busy);
        }
        // A rewound session is reserved for its edited message (see
        // `RewindHold`); that message releases it.
        let message_id =
            hold_token.or_else(|| user_message.as_ref().map(|(id, _)| id.as_str()));
        if crate::acp::rewind::hold_blocks(s.rewind_hold.as_ref(), message_id) {
            tracing::debug!(target: "codeg_lib::acp::manager", 
                connection_id = %conn_id,
                "[ACP] prompt rejected at the send gate: the session waits for an edited message"
            );
            return Err(SendGateError::Busy);
        }
        let command = ConnectionCommand::Prompt {
            blocks,
            user_message,
            internal_suffix,
            reply_token,
            receipt,
            extension_frames: extras.extension_frames,
            origin: extras.origin,
        };
        // Set the flag, release the hold and enqueue — synchronously, with no
        // await in between — as ONE effect: under the extensions' revocation
        // gate when an admission's result is being used (plan §7.1: checked,
        // used and registered in one critical section), plainly otherwise.
        // The state write guard is lent to the effect; the gate takes no
        // session lock, so holding it here cannot invert the lock order.
        prompt_admission::commit_admitted(admission, || {
            s.rewind_hold = None;
            s.turn_in_flight = true;
            s.cut_off_taken = cut_off;
            s.collab_delivery = extras.delivery;
            // The turn this prompt starts, by which its flag is told from a
            // stale one (`SessionHost::turn_in_flight`). An ACP turn's end
            // counts itself.
            if let Some(hosted) = hosted::of(conn_id) {
                s.turns_completed = hosted.shell().turn_status().completed;
            }
            // A session on another account that waits for this message is
            // handed it behind the conversation so far.
            let command = match &host {
                Some(host) => host.keep_first(command),
                None => Some(command),
            };
            if let Some(command) = command {
                permit.send(command);
            }
        })
        .map_err(|e| SendGateError::Revoked(e.to_string()))?;
        drop(s);
        Ok(())
    }

    /// Clone the connection's `prompt_lock` under a short connections-map lock.
    /// Returned Arc allows the caller to hold the prompt lock without
    /// keeping the connections map locked.
    async fn clone_prompt_lock(
        &self,
        conn_id: &str,
    ) -> Result<Arc<tokio::sync::Mutex<()>>, AcpError> {
        let connections = self.connections.lock().await;
        let conn = connections.get(conn_id).ok_or_else(|| self.gone(conn_id))?;
        Ok(conn.prompt_lock.clone())
    }

    /// Send a prompt without linking a conversation row (an IM channel's
    /// unlinked session, a one-shot run). `source` is who sends it, for its
    /// admission (plan §7.3); a one-shot run passes
    /// [`PromptSource::internal`], which no hook sees.
    ///
    /// `Admitted` (with no conversation) once the prompt is queued; `Denied`
    /// when an extension refused it; `Rerouted` when it was admitted and a
    /// turn took the connection first. Every failure it had before is the
    /// same error.
    #[codeg_macros::boxed_async]
    pub async fn send_prompt(
        &self,
        conn_id: &str,
        mut blocks: Vec<PromptInputBlock>,
        source: PromptSource,
    ) -> Result<PromptSendOutcome, AcpError> {
        if let Some(id) = another_agent::leads_there(self, conn_id, None, &source).await? {
            let draft = Draft::new(blocks, source);
            return another_agent::send(self, id, draft, None, None).await;
        }
        // Extensions' `prompt.before` (plan §7.3): before the prompt lock and
        // before anything is queued. Skipped outright while no extension
        // takes part in it — no input built, no lock, no await.
        let mut admission = None;
        if prompt_admission::admits_prompts() && source.is_admitted() && !blocks.is_empty() {
            match prompt_admission::admit_prompt(
                self,
                PromptAdmissionRequest {
                    conn_id,
                    kind: PromptKind::Prompt,
                    source: &source,
                    blocks: &blocks,
                    folder_id: None,
                    conversation_id: None,
                },
            )
            .await?
            {
                AdmissionDecision::Admit(admitted) => admission = Some(admitted),
                AdmissionDecision::Deny(denial) => return Ok(PromptSendOutcome::Denied(denial)),
            }
        }
        let mut stop = None;
        let finds = if source.goes_on() {
            Finds::Conversation
        } else {
            stop = before::stop_of(self, conn_id, None).await;
            before::before_message(self, conn_id, None, None).await?
        };
        if let Some(stop) = stop.as_ref().filter(|_| finds != Finds::Turn) {
            stop.goes_out_on(conn_id, &source).await;
        }
        let prompt_lock = self.clone_prompt_lock(conn_id).await?;
        // With an admission: re-checked under the lock, admitted again when
        // an activation it depended on changed meanwhile (plan §7.3 "准入阶段"
        // 3). Without one: the lock, exactly as before.
        let lock = if admission.is_some() {
            match self
                .lock_admitted(conn_id, &prompt_lock, &mut admission)
                .await?
            {
                Ok(guard) => guard,
                Err(denial) => return Ok(PromptSendOutcome::Denied(denial)),
            }
        } else {
            prompt_lock.lock_owned().await
        };
        let mut guard = PromptGuard::new(lock, stop);
        let mut extension_frames = Vec::new();
        if let Some(admitted) = admission.as_ref() {
            blocks = admitted.visible.clone();
            extension_frames = admitted.extension_frames.clone();
        }
        let extras = PromptExtras {
            extension_frames,
            origin: source.event_origin(),
            delivery: None,
        };
        if let Some(hosted) = hosted::of(conn_id) {
            hosted.reload_if_changed().await;
        }
        // The conversation it is bound to (an IM follow-up) goes on: a cut-off
        // turn of it no longer offers to continue.
        if let (Some(db), Some((state, emitter))) =
            (self.selection.db(), self.get_state_and_emitter(conn_id).await)
        {
            let bound = {
                let state = state.read().await;
                state.conversation_id.filter(|_| !hosted::turn_in_flight(&state))
            };
            if let Some(cid) = bound {
                guard.take_cut_off(db, &emitter, cid).await?;
            }
        }
        // A rewritten prompt on a connection bound to a conversation (an IM
        // follow-up): its original is kept for "view original" like a linked
        // send's. Prepared before the enqueue — under the prompt lock, which
        // every link takes — so nothing after the enqueue awaits before it is
        // handed to a detached write. Nothing to do without a rewrite
        // (extensions off): no lock, no await.
        let mut rewrite_record = None;
        if let Some(admitted) = admission.as_ref().filter(|a| a.rewrite.is_some()) {
            if let (Some(db), Some(state)) =
                (self.selection.db().cloned(), self.get_state(conn_id).await)
            {
                let bound = state.read().await.conversation_id;
                if let Some(cid) = bound {
                    rewrite_record =
                        prompt_admission::rewrite_record(cid, admitted).map(|record| (db, record));
                }
            }
        }
        let sent = if finds == Finds::Turn {
            Err(SendGateError::Busy)
        } else {
            self.send_prompt_gated(
                conn_id,
                blocks,
                None,
                Vec::new(),
                None,
                None,
                None,
                extras,
                admission.as_ref(),
                guard.cut_off(),
            )
            .await
        };
        match sent {
            Ok(()) => {
                guard.sent();
                // Detached, with no await before it: a caller going away now
                // cannot skip it; a failed write costs the marker, never the
                // send.
                if let Some((db, record)) = rewrite_record {
                    tokio::spawn(async move {
                        if let Err(e) = prompt_admission::record_prompt_rewrite(&db, &record).await
                        {
                            tracing::warn!(target: "codeg_lib::acp::manager",
                                conversation_id = record.conversation_id,
                                error = %e,
                                "[manager] could not keep a rewritten prompt's original"
                            );
                        }
                    });
                }
                before::message_sent(self, conn_id, finds == Finds::Nothing).await;
                Ok(PromptSendOutcome::admitted(None))
            }
            // Admitted, then a turn took the connection first: kept under a
            // handle for the caller to queue — unless nothing was admitted
            // (or an extension sent it), which is the rejection it always was.
            Err(SendGateError::Busy) => {
                match prompt_admission::reroute_prompt(admission, conn_id, None) {
                    Some(reroute) => Ok(PromptSendOutcome::Rerouted(reroute)),
                    None => Err(AcpError::TurnInProgress),
                }
            }
            // Stopped while it was admitted: void (plan §7.1, §7.3).
            Err(SendGateError::Stopped) => {
                Ok(PromptSendOutcome::Denied(prompt_admission::stopped_denial()))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Take `prompt_lock` for a send `admission` let through, re-checking the
    /// admission under it (plan §7.3 "准入阶段" 3): while every activation it
    /// depends on is current, the guard comes back with the admission as it
    /// was; when one changed between the admission and the lock, the lock is
    /// let go, the original is admitted again (no lock held: the chain may
    /// take seconds) and the lock taken anew. A re-admission that refuses is
    /// `Ok(Err(denial))` — nothing has changed yet. Gives up after
    /// [`prompt_admission::MAX_READMISSIONS`] rounds.
    async fn lock_admitted(
        &self,
        conn_id: &str,
        prompt_lock: &Arc<tokio::sync::Mutex<()>>,
        admission: &mut Option<PromptAdmission>,
    ) -> Result<AdmittedLock, AcpError> {
        let mut readmissions = 0usize;
        loop {
            let guard = prompt_lock.clone().lock_owned().await;
            let previous = match admission.take() {
                Some(admitted) if !prompt_admission::still_current(&admitted) => admitted,
                current => {
                    // Stopped since the admission began (plan §7.1, §7.3):
                    // void, before anything below changes (rewind, row,
                    // `InProgress`). Checked again at the send gate.
                    if let Some(admitted) = current.as_ref() {
                        if let Some(state) = self.get_state(conn_id).await {
                            let stopped = prompt_admission::stopped_since_admitted(
                                admitted,
                                &*state.read().await,
                            );
                            if stopped {
                                return Ok(Err(prompt_admission::stopped_denial()));
                            }
                        }
                    }
                    *admission = current;
                    return Ok(Ok(guard));
                }
            };
            drop(guard);
            readmissions += 1;
            if readmissions > prompt_admission::MAX_READMISSIONS {
                return Err(AcpError::protocol(
                    "the extensions that admit this prompt kept changing while it was sent; \
                     nothing was sent"
                        .to_string(),
                ));
            }
            tracing::debug!(target: "codeg_lib::acp::manager",
                connection_id = %conn_id,
                "[ACP] an extension changed while a prompt waited for the lock; admitting it again"
            );
            match prompt_admission::readmit_admission(self, conn_id, &previous).await? {
                AdmissionDecision::Admit(fresh) => *admission = Some(fresh),
                AdmissionDecision::Deny(denial) => return Ok(Err(denial)),
            }
        }
    }

    /// Send a prompt while ensuring a `Conversation` DB row is bound to this
    /// connection. On the first call (when `state.conversation_id` is None),
    /// either:
    /// - **Caller-supplied path** — if `conversation_id` is `Some(id)`, the
    ///   caller (the frontend) has already created the row and we adopt it via
    ///   `ConversationLinked`. Requires `folder_id` to be `Some` so the event
    ///   carries both ids without forcing subscribers to re-query the DB.
    /// - **Backend-creates path** — if `conversation_id` is `None`, we create
    ///   the row from `folder_id` (required) and emit `ConversationLinked`.
    ///   Returns an error if `folder_id` is also `None`.
    ///
    /// Subsequent calls (when state is already linked) ignore both
    /// `folder_id` and `conversation_id` and just forward the prompt.
    ///
    /// For callers that don't supply a client message id (internal and test
    /// paths). The UI send path uses
    /// [`send_prompt_linked_with_message_id`] so the sender's optimistic turn
    /// dedups against the broadcast `UserMessage` echo by exact id.
    ///
    /// Admitted as a person's prompt.
    /// What comes back: see [`PromptSendOutcome`]; the bound row is
    /// `Admitted::conversation_id`.
    pub async fn send_prompt_linked(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_with_message_id(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            None,
            PromptSource::user(),
        )
        .await
    }

    /// As [`send_prompt_linked`], plus an optional `client_message_id`: the
    /// id the sending UI assigned to its own optimistic user turn. When the
    /// user prompt is broadcast as [`AcpEvent::UserMessage`] (for cross-client
    /// viewers), this id becomes the event's `message_id`, so the sender's
    /// runtime dedups the echo against its optimistic turn by EXACT id rather
    /// than a heuristic — and an unrelated optimistic turn on another client
    /// never suppresses a different sender's prompt. `None` falls back to a
    /// connection-scoped id for non-UI senders.
    ///
    /// `source` is who sends it, for its admission (plan §7.3): the composer
    /// passes [`PromptSource::user`], an automation, a board task or the
    /// assistant theirs, an extension's host-API send
    /// [`PromptSource::extension`].
    #[allow(clippy::too_many_arguments)]
    #[codeg_macros::boxed_async]
    pub async fn send_prompt_linked_with_message_id(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
        source: PromptSource,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            client_message_id,
            Vec::new(),
            None,
            None,
            None,
            source,
            false,
        )
        .await
    }

    /// Send a message that continues the turn codeg went away in the middle of
    /// (`conversation.cut_off_at`), a person's or one that has the conversation
    /// go on by itself ([`crate::sources::after_restart`]): as
    /// [`Self::send_prompt_linked_with_message_id`], but only the first one to
    /// come goes out. Any after it is [`PromptSendOutcome::AlreadyContinued`]
    /// and sends nothing, also while the first one's turn still runs.
    #[allow(clippy::too_many_arguments)]
    #[codeg_macros::boxed_async]
    pub async fn send_prompt_continuing(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
        source: PromptSource,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            client_message_id,
            Vec::new(),
            None,
            None,
            None,
            source,
            true,
        )
        .await
    }

    /// Send what a one-shot prompt handle stands for (plan §7.3): a prompt or
    /// a steer that was admitted and rerouted to the composer's queue, or a
    /// feedback note exchanged for a resend
    /// ([`Self::exchange_feedback_handle`]). The kept admission is used while
    /// every activation it depends on is current; otherwise the kept original
    /// is admitted again. Otherwise as
    /// [`Self::send_prompt_linked_with_message_id`] for a person's send.
    ///
    /// An unknown, used, expired or foreign handle — and any handle while
    /// extensions are off, when none can have been handed out — is
    /// [`AcpError::PromptHandleRejected`], and nothing is sent.
    #[codeg_macros::boxed_async]
    pub async fn send_prompt_by_handle(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        handle: PromptHandle,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
    ) -> Result<PromptSendOutcome, AcpError> {
        if !prompt_admission::enabled() {
            return Err(AcpError::PromptHandleRejected(
                "extensions are off, so no prompt handle is valid".to_string(),
            ));
        }
        // What was admitted for one agent isn't for another: the draft is.
        let source = PromptSource::user();
        if let Some(id) =
            another_agent::leads_there(self, conn_id, conversation_id, &source).await?
        {
            let (blocks, source, reservation) =
                prompt_admission::reserve_prompt_handle(&handle, conn_id, id)?;
            let draft = Draft {
                message_id: client_message_id,
                ..Draft::new(blocks, source.by_client())
            };
            return another_agent::send(self, id, draft, None, Some(reservation)).await;
        }
        // The handle is taken under a reservation that puts it back unless
        // the send consumes it — enqueued, refused, or kept under a fresh
        // handle — so neither a failure nor a caller going away mid-send
        // loses the queued row.
        let (decision, mut reservation) =
            prompt_admission::resolve_prompt_handle(self, conn_id, conversation_id, &handle)
                .await?;
        let admitted = match decision {
            AdmissionDecision::Admit(admitted) => admitted,
            AdmissionDecision::Deny(denial) => {
                reservation.consume();
                return Ok(PromptSendOutcome::Denied(denial));
            }
        };
        let source = admitted.source.clone().by_client();
        let visible = admitted.visible.clone();
        self.send_on_connection(
            db,
            conn_id,
            visible,
            folder_id,
            conversation_id,
            client_message_id,
            Vec::new(),
            None,
            None,
            None,
            source,
            Some(prompt_admission::PreparedSend {
                admission: admitted,
                reservation: Some(reservation),
            }),
            false,
            false,
        )
        .await
    }

    /// The personal agent engine's send: as [`Self::send_prompt_linked`],
    /// tagged with `reply_token` so the connection builds the reply of this
    /// prompt's turn under it (see [`crate::acp::reply_turn`]).
    pub async fn send_personal_agent_prompt(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        reply_token: Option<String>,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            None,
            Vec::new(),
            reply_token,
            None,
            None,
            PromptSource::assistant(),
            false,
        )
        .await
    }

    /// The personal agent's follow-up into a dispatched conversation: as
    /// [`Self::send_prompt_linked_with_message_id`], with `internal_suffix`
    /// (the prompt's operation frame) and the `receipt` that proves — or
    /// refuses — the send (see [`crate::acp::prompt_receipt`]). `source` is
    /// the assistant's, superseding the handle of a guidance that was rerouted
    /// when it is sent as the next turn.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_prompt_with_receipt(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
        internal_suffix: Vec<PromptInputBlock>,
        receipt: crate::acp::prompt_receipt::PromptReceipt,
        source: PromptSource,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            client_message_id,
            internal_suffix,
            None,
            Some(receipt),
            None,
            source,
            false,
        )
        .await
    }

    /// Begin a turn with a message of `acp::collab`'s, which names itself in
    /// `suffix` and hears of its fate through `receipt`. Its id is the id of
    /// the message the clients see, by which they know that nobody typed it.
    pub(crate) async fn send_delivery(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        folder_id: i32,
        message: &Outgoing,
        suffix: Vec<PromptInputBlock>,
        receipt: crate::acp::prompt_receipt::PromptReceipt,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            vec![PromptInputBlock::Text {
                text: message.text.clone(),
            }],
            Some(folder_id),
            Some(message.conversation_id),
            Some(message.delivery_id.clone()),
            suffix,
            None,
            Some(receipt),
            None,
            PromptSource::between_agents(message.asks),
            false,
        )
        .await
    }

    /// Whether a message can be put into the running turn of the session of
    /// `state`, and be known to have got there. An agent that refused one in
    /// this turn ([`Self::steer_delivery`]) gets no more till the next.
    pub(crate) fn steers(&self, state: &crate::acp::SessionState) -> bool {
        steers_natively(&session_capabilities(state))
            && state.steer_refused_in != Some(hosted::turns_completed(state))
    }

    /// `message`, on its way into a running turn, as the extensions leave it:
    /// what the agent is shown, and their own frames. They have no say in what
    /// asks for nothing.
    pub(crate) async fn admit_delivery(
        &self,
        conn_id: &str,
        message: &Outgoing,
    ) -> Result<(Vec<PromptInputBlock>, Vec<PromptInputBlock>), AcpError> {
        let blocks = vec![PromptInputBlock::Text {
            text: message.text.clone(),
        }];
        let source = PromptSource::between_agents(message.asks);
        if !source.is_admitted() || !prompt_admission::admits_prompts() {
            return Ok((blocks, Vec::new()));
        }
        let admitted = prompt_admission::admit_prompt(
            self,
            PromptAdmissionRequest {
                conn_id,
                kind: PromptKind::Steer,
                source: &source,
                blocks: &blocks,
                folder_id: None,
                conversation_id: None,
            },
        )
        .await?;
        match admitted {
            AdmissionDecision::Admit(admitted) => {
                Ok((admitted.visible.clone(), admitted.extension_frames.clone()))
            }
            AdmissionDecision::Deny(denial) => Err(AcpError::PromptDenied(denial.reason)),
        }
    }

    /// Put `message`, `acp::collab`'s, with the `frame` that names it into the
    /// running turn `turn`, or nowhere: [`AcpError::NoActiveTurn`] when that is over,
    /// or the agent refuses it. Finishes once it began, whoever waits for it.
    pub(crate) async fn steer_delivery(
        &self,
        conn_id: &str,
        turn: u64,
        frame: PromptInputBlock,
        message: &Outgoing,
    ) -> Result<SteerOutcome, AcpError> {
        let cmd_tx = self.cmd_sender(conn_id).await?;
        let (state, _) = self
            .get_state_and_emitter(conn_id)
            .await
            .ok_or_else(|| self.gone(conn_id))?;
        let (mut blocks, extension_frames) = self.admit_delivery(conn_id, message).await?;
        blocks.push(frame);
        let note_id = message.delivery_id.clone();
        let text = match blocks.first() {
            Some(PromptInputBlock::Text { text }) => text.clone(),
            _ => message.text.clone(),
        };
        let steering = tokio::spawn(async move {
            let (reply, answer) = tokio::sync::oneshot::channel();
            let (published, recorded) = tokio::sync::oneshot::channel();
            cmd_tx
                .send(ConnectionCommand::Steer {
                    note_id: note_id.clone(),
                    admitted_turns_completed: turn,
                    blocks,
                    expect_turns_completed: Some(turn),
                    only_into_turn: true,
                    extension_frames,
                    reply,
                    recorded,
                })
                .await
                // Not taken off the queue: it went nowhere.
                .map_err(|_| AcpError::NoActiveTurn)?;
            let steered = answer.await.map_err(|_| AcpError::ProcessExited)?;
            // A hosted agent says the message back. Of another one's only we
            // know, and it shows ahead of what the agent makes of it.
            if matches!(
                steered,
                Ok(SteerOutcome::Injected | SteerOutcome::StartedNewTurn | SteerOutcome::Submitted)
            ) {
                let mirror = state.read().await.mirror.clone();
                if let Some(mirror) = mirror {
                    mirror.delivered(&note_id, text);
                }
            }
            if !matches!(steered, Ok(SteerOutcome::Submitted)) {
                let _ = published.send(note_id);
                return steered;
            }
            // No receipt: it refuses it at once, or has it.
            let (refuse, refused) = tokio::sync::oneshot::channel();
            state
                .write()
                .await
                .steer_refusals
                .insert(note_id.clone(), refuse);
            let _ = published.send(note_id.clone());
            let _ = tokio::time::timeout(STEER_REFUSAL_WAIT, refused).await;
            let mut state = state.write().await;
            if state.steer_refusals.remove(&note_id).is_some() {
                return steered;
            }
            state.steer_refused_in = Some(turn);
            Err(AcpError::NoActiveTurn)
        });
        let steered = steering
            .await
            .map_err(|error| AcpError::protocol(error.to_string()))??;
        if steered != SteerOutcome::Submitted {
            return Ok(steered);
        }
        match self.get_state(conn_id).await {
            Some(_) => Ok(SteerOutcome::Injected),
            // It went away meanwhile, and nobody can tell.
            None => Err(AcpError::ProcessExited),
        }
    }

    /// Have the agent work in `mode` as its parent does. Not the user's pick.
    pub(crate) async fn follow_mode(&self, conn_id: &str, mode_id: String) -> Result<(), AcpError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.cmd_sender(conn_id)
            .await?
            .send(ConnectionCommand::SetMode {
                mode_id,
                reply: Some(reply),
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        Self::await_setter_reply(answer).await.map(drop)
    }

    /// As [`send_prompt_linked`], plus `internal_suffix`: Codeg-authored
    /// blocks appended after `blocks` at the final agent boundary only. They
    /// never reach the conversation row, a broadcast, the ledger or the title
    /// seed — see [`ConnectionCommand::Prompt`]. `source`: a
    /// `codeg-cli run`'s.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_prompt_linked_with_suffix(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        internal_suffix: Vec<PromptInputBlock>,
        source: PromptSource,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            None,
            internal_suffix,
            None,
            None,
            None,
            source,
            false,
        )
        .await
    }

    /// [`Self::send_prompt_linked_with_suffix`] under `client_message_id`:
    /// the personal agent's first round of a dispatched session, whose
    /// `UserMessage` it knows its own turn by (`personal_agent::guide`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_prompt_linked_with_suffix_as(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        internal_suffix: Vec<PromptInputBlock>,
        client_message_id: String,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            Some(client_message_id),
            internal_suffix,
            None,
            None,
            None,
            PromptSource::assistant(),
            false,
        )
        .await
    }

    /// Send a prompt into a conversation, or have it take the conversation to
    /// the agent picked for it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_prompt_linked_full(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
        internal_suffix: Vec<PromptInputBlock>,
        reply_token: Option<String>,
        receipt: Option<crate::acp::prompt_receipt::PromptReceipt>,
        rewind: Option<crate::acp::rewind::RewindTarget>,
        source: PromptSource,
        continues_cut_off: bool,
    ) -> Result<PromptSendOutcome, AcpError> {
        if rewind.is_some() {
            another_agent::before_rewind(self, conn_id, conversation_id).await?;
        } else if let Some(id) =
            another_agent::leads_there(self, conn_id, conversation_id, &source).await?
        {
            let draft = Draft {
                message_id: client_message_id,
                internal_suffix,
                reply_token,
                receipt,
                continues_cut_off,
                ..Draft::new(blocks, source)
            };
            return another_agent::send(self, id, draft, None, None).await;
        }
        self.send_on_connection(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            client_message_id,
            internal_suffix,
            reply_token,
            receipt,
            rewind,
            source,
            None,
            continues_cut_off,
            false,
        )
        .await
    }

    /// Send `draft` on `conn_id`, where its conversation is now. `there`: a
    /// switch to another agent opened the connection for it, and nothing about
    /// the source is looked at again.
    #[codeg_macros::boxed_async]
    pub(crate) async fn send_draft(
        &self,
        conn_id: &str,
        folder_id: i32,
        conversation_id: i32,
        draft: Draft,
        there: bool,
    ) -> Result<PromptSendOutcome, AcpError> {
        let moves = self
            .moves()
            .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
        let Draft {
            blocks,
            source,
            message_id,
            internal_suffix,
            reply_token,
            receipt,
            continues_cut_off,
            admission,
        } = draft;
        let blocks = match &admission {
            Some(admitted) => admitted.visible.clone(),
            None => blocks,
        };
        let prepared = admission.map(|admission| prompt_admission::PreparedSend {
            admission,
            reservation: None,
        });
        self.send_on_connection(
            &moves.db,
            conn_id,
            blocks,
            Some(folder_id),
            Some(conversation_id),
            message_id,
            internal_suffix,
            reply_token,
            receipt,
            None,
            source,
            prepared,
            continues_cut_off,
            there,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_on_connection(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        mut blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
        internal_suffix: Vec<PromptInputBlock>,
        reply_token: Option<String>,
        receipt: Option<crate::acp::prompt_receipt::PromptReceipt>,
        // An edited message's rewind, done in the same step as its admission
        // (see `send_prompt_linked_rewinding`).
        rewind: Option<crate::acp::rewind::RewindTarget>,
        // Who sends it, for the extensions' admission (plan §7.3).
        source: PromptSource,
        // An admission already made — a one-shot handle's, resolved by
        // `send_prompt_by_handle` — instead of admitting `blocks` here, with
        // the handle's reservation: consumed once the prompt is enqueued,
        // refused or kept under a fresh handle; put back otherwise.
        prepared: Option<prompt_admission::PreparedSend>,
        // It continues a turn that was cut off: sent only when it is the one
        // to claim the conversation's mark, else `AlreadyContinued`.
        continues_cut_off: bool,
        // The conversation was just taken where this goes: its source isn't
        // looked at again.
        there: bool,
    ) -> Result<PromptSendOutcome, AcpError> {
        // Reject an empty prompt up front, BEFORE any side effects: linking /
        // creating the conversation row, flipping it to InProgress, or emitting
        // events. An empty prompt is never accepted, so it must not mutate
        // persisted state (create a row, or flip an existing one — which would
        // then be rolled back to Cancelled). `send_prompt_inner` keeps a
        // defensive copy of this guard for the non-linked `send_prompt` path.
        if blocks.is_empty() {
            return Err(AcpError::protocol(
                "prompt must contain at least one content block".to_string(),
            ));
        }
        // Scrub the reserved separator HERE, before the conversation row, the
        // optimistic broadcast, and the ledger all take their copy of `blocks`,
        // so every persisted / displayed / on-the-wire copy is byte-identical.
        if strip_route_separator_from_prompt(&mut blocks) {
            tracing::debug!(target: "codeg_lib::acp::manager", 
                "[ACP][{conn_id}] removed the reserved routing separator from an outgoing prompt"
            );
        }
        // Caller-supplied conversation_id requires folder_id (we include it in
        // the emitted ConversationLinked event so subscribers don't have to
        // re-query the DB). Validate before touching any state.
        if conversation_id.is_some() && folder_id.is_none() {
            return Err(AcpError::protocol(
                "conversation_id provided without folder_id".to_string(),
            ));
        }

        // Extensions' `prompt.before` (plan §7.3): before the prompt lock and
        // before every state change below — the rewind, linking or creating
        // the row, `InProgress`, the display copy. Skipped outright while no
        // extension takes part in it: no input built, no lock, no await.
        let mut reservation: Option<prompt_admission::HandleReservation> = None;
        let mut admission = match prepared {
            Some(prepared) => {
                reservation = prepared.reservation;
                Some(prepared.admission)
            }
            None if prompt_admission::admits_prompts() && source.is_admitted() => {
                match prompt_admission::admit_prompt(
                    self,
                    PromptAdmissionRequest {
                        conn_id,
                        kind: PromptKind::Prompt,
                        source: &source,
                        blocks: &blocks,
                        folder_id,
                        conversation_id,
                    },
                )
                .await?
                {
                    AdmissionDecision::Admit(admitted) => Some(admitted),
                    AdmissionDecision::Deny(denial) => {
                        return Ok(PromptSendOutcome::Denied(denial));
                    }
                }
            }
            None => None,
        };

        // Extensions' `conversation.create.before` (plan §7.6): when this send
        // may create the conversation row, its title is asked for here,
        // before `prompt_lock`; under the lock it is only used (or dropped
        // for the default title), never asked again. Skipped outright while
        // no extension handles the hook: no lock, no await.
        let mut title_admission = None;
        if conversation_id.is_none()
            && folder_id.is_some()
            && codeg_extension::hooks::workspace::workspace_hook_bridge_installed()
            && codeg_extension::hooks::workspace::workspace_hook_bridge()
                .wants(codeg_extension::capability::HookEvent::ConversationCreateBefore)
        {
            let agent = self
                .connections
                .lock()
                .await
                .get(conn_id)
                .map(|conn| conn.agent_type);
            if let Some(agent) = agent {
                let shown = admission
                    .as_ref()
                    .map_or(blocks.as_slice(), |admitted| admitted.visible.as_slice());
                title_admission = codeg_core::commands::ext_workspace::conversation_create_before(
                    codeg_core::commands::ext_workspace::ConversationCandidate {
                        agent,
                        folder_id,
                        kind: codeg_extension::hooks::ConversationCreateKind::Regular,
                        parent_conversation_id: None,
                        title: title_from_prompt(shown),
                        // CCR(E2Efix6-1): what its `conversation.created` says.
                        origin: source.origin().cloned(),
                    },
                )
                .await;
            }
        }

        // The source the conversation goes on with comes first, before the
        // lock a change of it takes itself.
        let looks = !there && !source.goes_on();
        let stop = match looks {
            true => before::stop_of(self, conn_id, conversation_id).await,
            false => None,
        };
        let finds = if !looks {
            Finds::Conversation
        } else if rewind.is_some() {
            before::before_rewind(self, conn_id, conversation_id).await?;
            Finds::Conversation
        } else {
            before::before_message(self, conn_id, conversation_id, folder_id).await?
        };
        // Before the prompt lock: the work it belongs to has locks of its own.
        if let Some(stop) = stop.as_ref().filter(|_| finds != Finds::Turn) {
            stop.goes_out_on(conn_id, &source).await;
        }

        // Acquire the per-connection prompt lock for the entire link-check
        // + DB write + emit + cmd_tx.send sequence. Two concurrent prompts
        // (multiple browser tabs of the same conversation; chat-channel
        // racing the UI) are now strictly serialized — the second waiter
        // observes `already_linked == true` after the first commits, so
        // it can't double-create a conversation row.
        //
        // An admitted prompt is re-checked under the lock (plan §7.3 "准入阶段"
        // 3): an activation that changed while the chain ran voids its result,
        // and the prompt is admitted again before anything below happens.
        let prompt_lock = self.clone_prompt_lock(conn_id).await?;
        let lock = if admission.is_some() {
            match self
                .lock_admitted(conn_id, &prompt_lock, &mut admission)
                .await?
            {
                Ok(guard) => guard,
                Err(mut denial) => {
                    // A send by handle hands the person's own draft back with
                    // the refusal (CCR X3-3): its queue row only had the
                    // display copy. The reservation is consumed only once the
                    // answer is ready, so a caller going away meanwhile puts
                    // the handle back.
                    if let Some(reservation) = reservation.as_mut() {
                        if let Some(original) = reservation.original().map(<[_]>::to_vec) {
                            denial.original =
                                Some(prompt_admission::denied_original(&original).await);
                        }
                        reservation.consume();
                    }
                    return Ok(PromptSendOutcome::Denied(denial));
                }
            }
        } else {
            prompt_lock.lock_owned().await
        };
        let mut prompt_guard = PromptGuard::new(lock, stop);
        let mut extension_frames = Vec::new();
        if let Some(admitted) = admission.as_ref() {
            blocks = admitted.visible.clone();
            extension_frames = admitted.extension_frames.clone();
        }

        // Snapshot what we need from the connection map under one short lock.
        // The conversation-linked check happens INSIDE the prompt lock so
        // any racing send sees a consistent post-link state.
        let (
            state_arc,
            emitter,
            agent_type,
            instance,
            already_linked,
            turn_in_flight,
            bound_conversation_id,
            launch_dir,
        ) = {
            let connections = self.connections.lock().await;
            let conn = connections.get(conn_id).ok_or_else(|| self.gone(conn_id))?;
            let (bound, in_flight, launch_dir) = {
                let s = conn.state.read().await;
                (
                    s.conversation_id,
                    // A session held for an edited message is busy for any
                    // other prompt (see `RewindHold`), checked here before any
                    // side effect like the flag itself. So is one whose turn
                    // ended since the conversation's source was to be looked
                    // at.
                    hosted::turn_in_flight(&s)
                        || finds == Finds::Turn
                        || crate::acp::rewind::hold_blocks(
                            s.rewind_hold.as_ref(),
                            client_message_id.as_deref(),
                        ),
                    s.working_dir.clone(),
                )
            };
            (
                conn.state.clone(),
                conn.emitter.clone(),
                conn.agent_type,
                conn.instance().clone(),
                bound.is_some(),
                in_flight,
                bound,
                launch_dir,
            )
        };

        // A handle goes into the conversation it was kept for: checked again
        // here, under the prompt lock, against the row this connection is
        // now bound to (a first send may have linked it meanwhile).
        if let (Some(kept_for), Some(bound)) = (
            reservation.as_ref().and_then(|r| r.conversation_id()),
            bound_conversation_id,
        ) {
            if kept_for != bound {
                return Err(AcpError::PromptHandleRejected(format!(
                    "the prompt handle belongs to conversation {kept_for}, not {bound}"
                )));
            }
        }

        // A "Continue" claims the cut-off turn's mark before it can be turned
        // away as busy: a second one is told so even while the first one's
        // turn runs. Any other prompt that is not turned away takes the mark
        // too: the conversation goes on. `prompt_guard` puts it back if the
        // prompt does not go out after all.
        if continues_cut_off || !turn_in_flight {
            let marked = match bound_conversation_id.or(conversation_id) {
                Some(cid) => prompt_guard.take_cut_off(&db.conn, &emitter, cid).await?,
                None => false,
            };
            if continues_cut_off && !marked {
                return Ok(PromptSendOutcome::AlreadyContinued);
            }
        }

        // Reject a concurrent prompt while a turn is already in flight, BEFORE
        // any side effects (row creation, InProgress emit, user-message
        // broadcast). `send_prompt_inner` re-checks and sets the flag
        // authoritatively below; doing it here too — while still holding
        // `prompt_lock`, so the value can't change underneath us (the loop only
        // ever clears it) — keeps a rejected prompt from flipping the row to
        // InProgress or broadcasting a phantom user message. The frontend turns
        // this rejection into a queued message above the input box.
        if turn_in_flight {
            // Distinct from `send_prompt_inner`'s send-gate line so a log reader
            // can tell which of the two checks bounced the prompt.
            tracing::debug!(target: "codeg_lib::acp::manager", 
                connection_id = %conn_id,
                "[ACP] prompt rejected before admission: a turn is already in flight"
            );
            // Admitted by the extensions and not consumed: kept under a
            // one-shot handle for the composer's queue. Nothing was admitted
            // (extensions off): the rejection it always was. An edited
            // message is not kept — a handle sends a plain prompt and would
            // lose the rewind — and is refused as it always was.
            if rewind.is_none() {
                if let Some(reroute) = prompt_admission::reroute_prompt(
                    admission.take(),
                    conn_id,
                    bound_conversation_id.or(conversation_id),
                ) {
                    if let Some(reservation) = reservation.as_mut() {
                        reservation.consume();
                    }
                    return Ok(PromptSendOutcome::Rerouted(reroute));
                }
            }
            return Err(AcpError::TurnInProgress);
        }

        // A conversation the user moved to another folder must not run a turn
        // on a connection started in the folder it left — on the already-linked
        // fast path, or when adopting the caller's row (Branch A). Checked under
        // `prompt_lock`, which the move holds while it writes the row and marks
        // it, so a prompt is judged either entirely before the move (and the
        // move waits for it, then sees the turn and skips) or after it. Before
        // any side effect: a refusal changes no row and broadcasts nothing.
        if let Some(cid) = bound_conversation_id.or(conversation_id) {
            self.admit_relocated(&db.conn, cid, launch_dir.as_deref())
                .await?;
        }

        // What another program wrote into the session meanwhile comes first:
        // the prompt, or the edited message's cut, is made on top of it.
        if let Some(hosted) = hosted::of(conn_id) {
            hosted.reload_if_changed().await;
        }

        // Re-hydrate uploaded image attachments (web / remote-workspace mode
        // sends empty-payload marker blocks with a `file://` uri into the
        // uploads root; see `prompt_hydration`). Deliberately placed AFTER
        // admission — the connection-exists check (`clone_prompt_lock` above)
        // and the busy reject — so garbage or concurrent prompts never
        // trigger file reads, and the prompt lock we hold serializes
        // hydration per connection (a natural concurrency bound). Still
        // BEFORE any side effect (linking / row creation / status flip) and
        // before the `user_blocks_from_prompt` projection below, so a failure
        // aborts cleanly and the viewer broadcast, the sender echo, and the
        // agent all see the full bytes.
        crate::acp::prompt_hydration::hydrate_prompt_blocks(
            &mut blocks,
            &crate::paths::codeg_uploads_root(),
        )
        .await?;

        // An edited message: cut the session back to just before the message
        // it replaces, still before any side effect and under the prompt lock,
        // so the prompt below is the cut session's first turn — no other
        // prompt, fork or rewind takes the lock in between, and the hold keeps
        // out the one path that does not take it. A declined rewind changes
        // nothing and sends nothing.
        // An edited message's admission, held in flight across the rewind
        // (see `prompt_admission::hold_admitted`): the cut below cannot be
        // undone, so the result it is cut for is checked before it and its
        // use registered — a revocation after this waits for the enqueue
        // instead of leaving the conversation cut with nothing sent.
        let mut admission_in_flight = None;
        let hold_token = match rewind.as_ref() {
            None => None,
            Some(target) => {
                // Everything the admission below can still refuse is checked
                // first: a cut the edited prompt then fails to follow would
                // leave the conversation shortened with nothing in its place.
                // An edited message replaces one in an existing row — this
                // connection's, or the one the caller names (the first-link
                // adoption below; a NEW row needs nothing rewound).
                if !already_linked && conversation_id.is_none() {
                    return Err(AcpError::protocol(
                        "Editing a message requires its conversation".to_string(),
                    ));
                }
                // The first-link adoption below binds the caller's row to the
                // session this connection runs, and refuses when another row
                // holds that session (a stale reconnect after a fork). Cutting
                // the session first would then leave it shortened with no
                // prompt. An edit adopts only the row that already names it.
                if !already_linked {
                    let row_id = conversation_id.unwrap_or_default();
                    let row = conversation_service::get_by_id(&db.conn, row_id)
                        .await
                        .map_err(|e| AcpError::protocol(e.to_string()))?;
                    let session = state_arc.read().await.external_id.clone();
                    if session.is_none() || row.external_id != session {
                        return Err(AcpError::protocol(
                            "This conversation is not the session the agent is running; \
                             reopen it and edit the message again"
                                .to_string(),
                        ));
                    }
                }
                // The edit's one stop boundary (plan §7.1, §7.3): stopped
                // since its admission began, it is void before the history
                // changes; once rewound, the edited message goes out.
                if let Some(admitted) = admission.as_ref() {
                    let stopped = prompt_admission::stopped_since_admitted(
                        admitted,
                        &*state_arc.read().await,
                    );
                    if stopped {
                        let mut denial = prompt_admission::stopped_denial();
                        if let Some(reservation) = reservation.as_mut() {
                            if let Some(original) = reservation.original().map(<[_]>::to_vec) {
                                denial.original =
                                    Some(prompt_admission::denied_original(&original).await);
                            }
                            reservation.consume();
                        }
                        return Ok(PromptSendOutcome::Denied(denial));
                    }
                }
                admission_in_flight =
                    prompt_admission::hold_admitted(admission.as_ref()).map_err(AcpError::from)?;
                let token = client_message_id
                    .clone()
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| format!("rewind-{}", uuid::Uuid::new_v4()));
                let rewound = self
                    .rewind_locked(
                        db,
                        conn_id,
                        &state_arc,
                        bound_conversation_id.or(conversation_id),
                        target,
                        &token,
                        admission.as_ref(),
                    )
                    .await?;
                // Stopped since the edit's admission began: void, nothing
                // rewound.
                let Some(outcome) = rewound else {
                    let mut denial = prompt_admission::stopped_denial();
                    if let Some(reservation) = reservation.as_mut() {
                        if let Some(original) = reservation.original().map(<[_]>::to_vec) {
                            denial.original =
                                Some(prompt_admission::denied_original(&original).await);
                        }
                        reservation.consume();
                    }
                    return Ok(PromptSendOutcome::Denied(denial));
                };
                if !outcome.rewound {
                    return Err(AcpError::RewindRefused(outcome.reason.unwrap_or_else(
                        || crate::acp::rewind::REASON_UNAVAILABLE.to_string(),
                    )));
                }
                Some(token)
            }
        };

        // CANCELLATION SHIELD around the first link, same shape and for the same
        // reason as `fork_session` below.
        //
        // Everything above this point is side-effect-free: drop this future and
        // `prompt_guard` drops with it, having changed nothing. What follows is
        // not. `bind_external_id` COMMITS ownership of the agent session to a
        // row, and only the publication after it makes that row reachable —
        // `ConversationLinked` latches `state.conversation_id` (which is exactly
        // what `already_linked` reads), and the upsert puts the row in every
        // client's sidebar. Leaving that pair tied to this future means a
        // dropped caller (server mode: an HTTP client disconnecting
        // mid-request) can commit the bind and never publish, stranding a row
        // that owns the session but that nothing was told about — after which
        // Branch B fails EVERY retry with a `Conflict` naming that invisible
        // row, until the connection is re-established.
        //
        // Reordering does not solve it, it only moves the damage: publishing
        // first means a drop during the bind leaves the link latched onto a row
        // that does NOT hold the session, so the next prompt takes the
        // `already_linked` fast path and silently misfiles into the holder's
        // transcript. Both orderings are unsafe under cancellation, so the
        // phase must not be cancellable at all. It runs in a DETACHED task that
        // OWNS the guard and hands it back: dropping this future no longer
        // aborts the phase, it runs to completion and releases the lock when its
        // result is dropped. The handle is awaited only to hand the outcome to a
        // caller that is still there.
        let mut prompt_guard = if already_linked {
            prompt_guard
        } else {
            // The extensions' title for the row Branch B creates (plan §7.6),
            // committed through the gate now, under the prompt lock, when its
            // activations are all still current; `None` keeps the default.
            // Synchronous. The detached task below owns it: its in-flight
            // guard lives exactly until the row is written.
            let ext_title =
                codeg_core::commands::ext_workspace::use_conversation_title(title_admission.take());
            let db_conn = db.conn.clone();
            let task_state = state_arc.clone();
            let task_emitter = emitter.clone();
            let task_conn_id = conn_id.to_string();
            let task_selection = self.selection.clone();
            let task_instance = instance;
            // Why it runs there, when it was opened for a new conversation.
            let task_picked = session_host::of(conn_id).and_then(|host| host.picked());
            // Who created the row Branch B may create, for `conversation.created`.
            let task_origin = source.origin().cloned();
            let handle = tokio::spawn(async move {
                // Holding the owned guard for the whole task is what shields the
                // bind + publication from caller cancellation.
                let guard = prompt_guard;
                let outcome: Result<(), AcpError> = async {
                    // Resolve which row this prompt belongs to WITHOUT
                    // announcing it yet — the announce is held back until the
                    // session id has actually been bound to that row below.
                    let (linked_conversation_id, linked_folder_id) = match (
                        conversation_id,
                        folder_id,
                    ) {
                        // Branch A: caller already owns a row — adopt it. No DB write.
                        // Its creator wrote the source it runs on, a
                        // connection on another is refused; or left that to
                        // the connection.
                        (Some(caller_conv_id), Some(caller_folder_id)) => {
                            begin_on_instance(
                                &db_conn,
                                caller_conv_id,
                                &task_instance,
                                task_picked.as_ref(),
                            )
                            .await?;
                            (caller_conv_id, caller_folder_id)
                        }
                        // Function-entry guard rejects this combination.
                        (Some(_), None) => unreachable!(
                            "conversation_id without folder_id should have been rejected at function entry"
                        ),
                        // Branch B: backend creates the row from caller-supplied
                        // folder_id. Phase 3c-1 made folder_id required here —
                        // every production caller that reaches this branch passes
                        // one, and silent fallback to working_dir-based
                        // find-or-create masked contract violations.
                        (None, Some(folder_id)) => {
                            // An extension's title wins while its
                            // activations are current (read at the write).
                            // Without one the row is named after the send
                            // succeeds, so a failed enqueue does not name a
                            // cancelled row.
                            let title = ext_title
                                .as_ref()
                                .and_then(
                                    codeg_core::commands::ext_workspace::CommittedTitle::current,
                                )
                                .map(str::to_owned);
                            // Written on the account this connection runs on.
                            let row = conversation_service::create_on_instance(
                                &db_conn,
                                folder_id,
                                agent_type,
                                Some(&task_instance),
                                title,
                                None,
                                None,
                            )
                            .await
                            .map_err(|e| AcpError::protocol(e.to_string()))?;
                            // The title is written: release the extension.
                            drop(ext_title);
                            if let Some(reason) = &task_picked {
                                conversation_source_service::set_reason(
                                    &db_conn,
                                    row.id,
                                    Some(reason),
                                )
                                .await
                                .map_err(|e| AcpError::protocol(e.to_string()))?;
                            }
                            (row.id, folder_id)
                        }
                        (None, None) => {
                            return Err(AcpError::protocol(
                                "folder_id required for new conversation row".to_string(),
                            ));
                        }
                    };

                    // UI new-conversation path: SessionStarted applied
                    // state.external_id back during acp_connect, but
                    // conversation_id was None then so the lifecycle
                    // subscriber's SessionStarted handler skipped the DB write.
                    // Now that we have resolved the row in the same prompt_lock
                    // critical section, snapshot external_id and persist it
                    // synchronously — no dependence on broadcaster eventual
                    // consistency. The chat_channel reverse-order path (link
                    // before SessionStarted) is unaffected and continues to be
                    // handled by the lifecycle subscriber.
                    // A session an account move opened afresh is the move's
                    // to write, once it commits.
                    let eid_opt = task_state
                        .read()
                        .await
                        .external_id
                        .clone()
                        .filter(|eid| !hosted::moves_write(&task_conn_id, eid));
                    let preserved = if let Some(eid) = eid_opt {
                        // THE codeg#500 write. Branch A above adopts a row the
                        // caller supplied, which may still be bound to an older
                        // session — a connection spawned with `session_id = None`
                        // (a reconnect that lost the id, or an unclassified
                        // `session/load` failure that fell through to
                        // `session/new`) arrives here holding a session that has
                        // nothing to do with the row's history.
                        // `bind_external_id` splits that history onto its own row
                        // instead of overwriting it.
                        let continues =
                            crate::acp::continued_session_ids(&task_conn_id, agent_type, &eid);
                        match conversation_service::bind_external_id(
                            &db_conn,
                            linked_conversation_id,
                            &eid,
                            &continues,
                        )
                        .await
                        {
                            Ok(preserved) => preserved,
                            Err(e) => {
                                // Refused, or a genuine DB failure. Either way
                                // this row does not hold the session, so the
                                // prompt must not go out and the link must not
                                // stick.
                                //
                                // Branch B minted a row moments ago that no
                                // client has been told about — it was never
                                // announced, because the announce is below this
                                // bind. Drop it, or every refused attempt would
                                // leave another empty conversation behind for the
                                // sidebar's next full refetch to surface. Branch
                                // A creates nothing and has nothing to undo.
                                if conversation_id.is_none() {
                                    if let Err(cleanup) = conversation_service::soft_delete(
                                        &db_conn,
                                        linked_conversation_id,
                                    )
                                    .await
                                    {
                                        tracing::warn!(target: "codeg_lib::acp::manager", 
                                            conversation_id = linked_conversation_id,
                                            error = %cleanup,
                                            "[manager] failed to drop the unannounced row left \
                                             by a refused bind"
                                        );
                                    }
                                }
                                return Err(AcpError::protocol(e.to_string()));
                            }
                        }
                    } else {
                        tracing::info!(target: "codeg_lib::acp::manager",
                            "[manager] send_prompt_linked: conversation resolved but \
                             no external_id to bind on state yet (conn={task_conn_id}); the \
                             lifecycle subscriber will catch up when SessionStarted arrives, \
                             or the account move that opened the session when it commits"
                        );
                        None
                    };

                    // Bound (or nothing to bind). NOW the link is real, so
                    // announce it: this is the write that makes `already_linked`
                    // true for every subsequent prompt on this connection.
                    //
                    // The connection becomes the row's selection writer here,
                    // synchronously — not when the lifecycle worker gets to the
                    // event, which may be after the connection ended
                    // (codeg#1179).
                    task_selection
                        .take_authority_on_link(&task_conn_id, &task_state, linked_conversation_id)
                        .await;
                    let parent_conversation_id =
                        collab_service::session(&db_conn, linked_conversation_id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|own| own.parent_id);
                    emit_with_state(
                        &task_state,
                        &task_emitter,
                        AcpEvent::ConversationLinked {
                            conversation_id: linked_conversation_id,
                            folder_id: linked_folder_id,
                            parent_conversation_id,
                        },
                    )
                    .await;
                    // Sidebar sync: a conversation born here (agent path — a
                    // prompt sent without a pre-created row, not the create
                    // button) must reach every client immediately via the global
                    // `conversation://changed` channel. Emitted after the bind, so — unlike before, when
                    // Branch B broadcast an `external_id: null` summary and a
                    // second upsert corrected it — this carries the complete
                    // summary first time.
                    //
                    // The extensions' `conversation.created` (plan §6.4,
                    // §7.6) for a row Branch B created: sent with the same
                    // announcement, never for an adopted row.
                    if conversation_id.is_none()
                        && codeg_extension::events::backend_events_enabled()
                    {
                        codeg_extension::events::emit_backend_event(
                            codeg_extension::events::BackendEvent::ConversationCreated {
                                conversation_id: linked_conversation_id,
                                origin: task_origin.clone(),
                            },
                        );
                    }
                    crate::commands::conversation_ops::emit_conversation_upsert(
                        &task_emitter,
                        &db_conn,
                        linked_conversation_id,
                    )
                    .await;
                    crate::commands::conversation_ops::emit_preserved_conversation(
                        &task_emitter,
                        &db_conn,
                        preserved,
                    )
                    .await;
                    Ok(())
                }
                .await;
                // Logged HERE, not just returned. Once the phase is detached the
                // caller may be gone by now, and `handle.await`'s result is then
                // dropped unread — a `Conflict` (or any failure) would leave no
                // trace at all in exactly the disconnect case this shield exists
                // to handle.
                if let Err(e) = &outcome {
                    tracing::warn!(target: "codeg_lib::acp::manager", 
                        connection_id = %task_conn_id,
                        error = %e,
                        "[manager] conversation link phase failed"
                    );
                }
                (outcome, guard)
            });
            let (outcome, guard) = handle.await.map_err(|e| {
                AcpError::protocol(format!("conversation link phase failed to join: {e}"))
            })?;
            outcome?;
            guard
        };

        // Centralized status transition: every prompt send flips the
        // conversation row to InProgress. This MUST happen on every call
        // (including the already-linked path) so that a follow-up turn whose
        // row is currently `pending_review` correctly transitions back. The
        // DB write precedes the event emit so any subscriber observing
        // `ConversationStatusChanged` can assume the row is consistent.
        // `update_status` is a single UPDATE — idempotent with respect to
        // the same status value, so re-writing `InProgress` is a benign no-op
        // on the row (touches `updated_at` only).
        let conversation_id_for_status = state_arc.read().await.conversation_id;
        if let Some(cid) = conversation_id_for_status {
            let row = Arc::clone(&state_arc.read().await.row_status_write);
            let _writing = row.lock().await;
            conversation_service::update_status(&db.conn, cid, ConversationStatus::InProgress)
                .await
                .map_err(|e| AcpError::protocol(e.to_string()))?;
            {
                let mut s = state_arc.write().await;
                let turns_completed = hosted::turns_completed(&s);
                s.take_row_status(turns_completed);
            }
            emit_with_state(
                &state_arc,
                &emitter,
                AcpEvent::ConversationStatusChanged {
                    conversation_id: cid,
                    status: ConversationStatus::InProgress,
                },
            )
            .await;
        }

        // Capture a bounded preview of the user's message BEFORE `blocks` is
        // moved into `send_prompt_inner`. What one agent
        // tells another is no message of the user's. Emitted after the send succeeds (below) so a prompt that
        // never reached the agent produces no "user message" notification.
        let typed = !source.is_between_agents();
        let user_prompt_preview = if typed {
            user_prompt_text_preview(&blocks)
        } else {
            None
        };
        // Seed an unlocked title from the first prompt so the sidebar is not
        // "Untitled" while the agent is still working. Native ACP titles
        // (session_info_update) replace this later via refresh_auto_title.
        // An agent's row is named as it is started, and Codeg's word to the
        // agent to go on names nothing.
        let goes_on = blocks
            .iter()
            .any(|block| matches!(block, PromptInputBlock::Text { text } if asks_to_go_on(text)));
        let first_prompt_title = if typed && !goes_on {
            title_from_prompt(&blocks)
        } else {
            None
        };

        // Project the user's prompt blocks for the cross-client viewer
        // broadcast BEFORE `send_prompt_inner` consumes `blocks`, and hand the
        // payload to the connection loop (via `ConnectionCommand::Prompt`) so it
        // emits the `UserMessage` event in-order, right before the agent
        // request — guaranteeing its seq precedes the turn's agent events and
        // that it only fires for a prompt actually processed (a failed enqueue
        // delivers no command, so nothing strands a `pending_user_message`).
        // Gated on a bound conversation row (a sidebar-visible turn). The
        // `message_id` prefers the sender's client-supplied id (exact echo
        // dedup), falling back to a connection-scoped id for non-UI senders.
        let user_message: Option<(String, Vec<crate::acp::UserMessageBlock>)> =
            if conversation_id_for_status.is_some() {
                let user_blocks = crate::acp::user_blocks_from_prompt(&blocks);
                if user_blocks.is_empty() {
                    None
                } else {
                    // A client-supplied id in the parsers' turn-id namespace
                    // (`turn-<digits>`, which every parser assigns) would collide
                    // with a persisted transcript turn id and break id-keyed dedup
                    // — a colliding id can suppress or hide a prompt. The id is
                    // untrusted (the web/Tauri prompt API accepts it verbatim), so
                    // reject that shape and fall back to a connection-scoped id;
                    // legitimate UI senders use `optimistic-<uuid>`. A delivery's
                    // id would pass the message off as an agent's.
                    let message_id = match client_message_id.clone() {
                        Some(id) if may_go_by(&id, &source) => id,
                        _ => format!("user-{}-{}", conn_id, state_arc.read().await.event_seq),
                    };
                    Some((message_id, user_blocks))
                }
            } else {
                None
            };

        // We hold `prompt_guard` here, so call the lock-free inner helper —
        // re-entering `send_prompt` would try to acquire the same mutex and
        // deadlock. The helper reserves channel capacity FIRST and only then
        // sets the turn-in-flight gate, with no await before the infallible
        // `permit.send`; so a failure (channel closed / process exited) happens
        // at the reserve step, BEFORE the gate is set — there is nothing to roll
        // back. On that failure we still flip the row to `Cancelled` so the UI
        // doesn't strand on `in_progress`: no `TurnComplete` will ever arrive
        // for a prompt that never reached the agent, so without this the
        // lifecycle subscriber's PendingReview write also never fires and the
        // row would be stuck until a follow-up `send_prompt_linked` re-flipped it.
        let extras = PromptExtras {
            extension_frames,
            origin: source.event_origin(),
            // One that goes on with a turn goes on with what that was for.
            delivery: match source.goes_on() {
                true => Some(GOES_ON.to_owned()),
                false => client_message_id
                    .clone()
                    .filter(|_| source.is_between_agents()),
            },
        };
        // The user goes on in it once this is out: so do the agents, if they
        // had stopped it.
        let wrote = match (self.collab(), conversation_id_for_status) {
            (Some(collab), Some(cid)) if !source.is_between_agents() && !source.goes_on() => {
                Some((collab, cid, collab.stops_of(cid).await))
            }
            _ => None,
        };
        // An extension rewrote what the person sees: the same message id
        // echoes the approved copy (`prompt_rewritten`, below), projected
        // from the same hydrated blocks as the `UserMessage` echo; and the
        // original is kept for "view original" in a bound conversation.
        let rewrite_event = admission.as_ref().and_then(|admitted| {
            user_message.as_ref().and_then(|(id, echo)| {
                prompt_admission::rewrite_event_for_echo(id, admitted, echo)
            })
        });
        let rewrite_record = match (conversation_id_for_status, admission.as_ref()) {
            (Some(cid), Some(admitted)) => prompt_admission::rewrite_record(cid, admitted),
            _ => None,
        };
        // With the admission held in flight (an edited message), the guard
        // already stands for its use; the gate is not asked again.
        let commit_with = if admission_in_flight.is_some() {
            None
        } else {
            admission.as_ref()
        };
        // Last of all a client's message is put on record. The one that takes its
        // conversation to another agent is by the move.
        let on_record = match (&client_message_id, conversation_id_for_status) {
            (Some(id), Some(cid)) if source.is_by_client() && !there => {
                self.put_on_record(&db.conn, conn_id, id, cid)
                    .await
                    .map(Some)
            }
            _ => Ok(None),
        };
        let sent = match on_record {
            Ok(on_record) => {
                let (heard, on_record) = on_record.unzip();
                let sent = self
                    .send_prompt_gated(
                        conn_id,
                        blocks,
                        user_message,
                        internal_suffix,
                        reply_token,
                        receipt.or(heard),
                        hold_token.as_deref(),
                        extras,
                        commit_with,
                        prompt_guard.cut_off(),
                    )
                    .await;
                match on_record {
                    Some(on_record) if sent.is_ok() => on_record.follow(),
                    Some(on_record) => on_record.take_back().await,
                    None => {}
                }
                sent
            }
            Err(error) => Err(SendGateError::Failed(error)),
        };
        drop(admission_in_flight);
        match sent {
            Ok(()) => {
                // Enqueued: the handle it came from, if any, is used up. No
                // await between the enqueue and here, so a caller going away
                // cannot put it back.
                if let Some(reservation) = reservation.as_mut() {
                    reservation.consume();
                }
                prompt_guard.sent();
                if let Some((collab, cid, stops)) = wrote {
                    collab.user_wrote(cid, stops).await;
                }
                // Rewritten by an extension (plan §7.3 "显示"): the original
                // is written first, then the sender's optimistic copy and
                // every viewer's echo are replaced by the approved copy under
                // the same id. Run in a task the send then awaits — the
                // cancellation shield `fork_session` and the first link use:
                // a caller going away after the enqueue cannot skip either,
                // and a caller still there gets its answer only once the
                // echo is out, ahead of anything the turn produces later. A
                // failed write costs the "view original", never the send.
                if rewrite_event.is_some() || rewrite_record.is_some() {
                    let db_conn = db.conn.clone();
                    let task_state = state_arc.clone();
                    let task_emitter = emitter.clone();
                    let publication = tokio::spawn(async move {
                        if let Some(record) = rewrite_record {
                            if let Err(e) =
                                prompt_admission::record_prompt_rewrite(&db_conn, &record).await
                            {
                                tracing::warn!(target: "codeg_lib::acp::manager",
                                    conversation_id = record.conversation_id,
                                    error = %e,
                                    "[manager] could not keep a rewritten prompt's original"
                                );
                            }
                        }
                        if let Some(event) = rewrite_event {
                            emit_with_state(&task_state, &task_emitter, event).await;
                        }
                    });
                    if let Err(e) = publication.await {
                        tracing::warn!(target: "codeg_lib::acp::manager",
                            connection_id = %conn_id,
                            error = %e,
                            "[manager] a rewritten prompt's publication did not complete"
                        );
                    }
                }
                // The prompt reached the agent: surface it to the chat-channel
                // "user message" event feed. Notification-only — never gates the
                // send result.
                if let Some(text_preview) = user_prompt_preview {
                    emit_with_state(
                        &state_arc,
                        &emitter,
                        AcpEvent::UserPromptSent {
                            text_preview,
                            origin: source.event_origin(),
                        },
                    )
                    .await;
                }
                if let (Some(cid), Some(title)) =
                    (conversation_id_for_status, first_prompt_title)
                {
                    match conversation_service::seed_auto_title_if_empty(&db.conn, cid, title)
                        .await
                    {
                        Ok(true) => {
                            crate::commands::conversation_ops::emit_conversation_upsert(
                                &emitter, &db.conn, cid,
                            )
                            .await;
                            if let Some(ccm) = self.chat_channel() {
                                ccm.spawn_sync_conversation_title_until_current(
                                    db.conn.clone(),
                                    cid,
                                );
                            }
                        }
                        Ok(false) => {}
                        Err(e) => tracing::warn!(target: "codeg_lib::acp::manager", 
                            conversation_id = cid,
                            error = %e,
                            "[manager] first-prompt title seed failed"
                        ),
                    }
                }
                before::message_sent(self, conn_id, finds == Finds::Nothing).await;
                Ok(PromptSendOutcome::admitted(conversation_id_for_status))
            }
            Err(gate_err) => {
                let busy = matches!(gate_err, SendGateError::Busy);
                let stopped = matches!(gate_err, SendGateError::Stopped);
                let send_err = AcpError::from(gate_err);
                // It gets no turn of its own.
                state_arc.write().await.row_prompt = None;
                if let Some((cid, _held)) = self.speaks_for(&db.conn, conn_id, &state_arc).await {
                    let status = ConversationStatus::Cancelled;
                    // One that was stopped, or found a turn running, has not
                    // failed.
                    let written = if stopped || busy {
                        conversation_service::update_status(&db.conn, cid, status.clone()).await
                    } else {
                        conversation_service::fail_turn(&db.conn, cid).await
                    };
                    match written {
                        Ok(()) => {
                            tell_turn_status(&db.conn, &state_arc, &emitter, cid, status).await;
                        }
                        Err(rollback_err) => {
                            // Best-effort: original send error is the load-bearing
                            // signal; rollback failure is logged but not surfaced.
                            tracing::error!(target: "codeg_lib::acp::manager", 
                                "[ACP][ERROR] failed to mark conversation {cid} cancelled \
                                 after send failure (original={send_err}): {rollback_err}"
                            );
                        }
                    }
                }
                // Stopped while it was admitted (plan §7.1, §7.3): void; a
                // send by handle hands the person's own draft back, as a
                // refusal does (CCR X3-3).
                if stopped {
                    let mut denial = prompt_admission::stopped_denial();
                    if let Some(reservation) = reservation.as_mut() {
                        if let Some(original) = reservation.original().map(<[_]>::to_vec) {
                            denial.original =
                                Some(prompt_admission::denied_original(&original).await);
                        }
                        reservation.consume();
                    }
                    return Ok(PromptSendOutcome::Denied(denial));
                }
                // Admitted, then the send gate found a turn running: kept
                // under a handle for the composer's queue. Nothing admitted
                // (extensions off) or an extension's own send: the rejection
                // it always was.
                if busy && hold_token.is_none() {
                    if let Some(reroute) = prompt_admission::reroute_prompt(
                        admission.take(),
                        conn_id,
                        conversation_id_for_status.or(conversation_id),
                    ) {
                        if let Some(reservation) = reservation.as_mut() {
                            reservation.consume();
                        }
                        return Ok(PromptSendOutcome::Rerouted(reroute));
                    }
                }
                Err(send_err)
            }
        }
    }

    /// The user picked `mode` for the session on `conn_id`, before the agent
    /// hears of it.
    pub(crate) async fn note_picked_mode(&self, conn_id: &str, mode: &str) {
        let Some((state, _)) = self.get_state_and_emitter(conn_id).await else {
            return;
        };
        let mut state = state.write().await;
        // An old client still sends the adapters' ids.
        let picked = ConversationSelection {
            mode_id: Some(mode.to_owned()),
            ..ConversationSelection::default()
        };
        if let Some(mode) = to_native(state.agent_type, picked).mode_id {
            state.picked_mode = Some(mode);
        }
    }

    pub async fn set_mode(&self, conn_id: &str, mode_id: String) -> Result<(), AcpError> {
        self.ask_mode(conn_id, mode_id).await.map(drop)
    }

    /// [`Self::set_mode`], and whether it was taken, as
    /// [`Self::set_config_option_once`] tells it.
    pub async fn set_mode_taken(&self, conn_id: &str, mode_id: String) -> Result<bool, AcpError> {
        let answer = self.ask_mode(conn_id, mode_id).await?;
        Ok(pick_taken(answer).await)
    }

    async fn ask_mode(&self, conn_id: &str, mode_id: String) -> Result<PickAnswer, AcpError> {
        self.note_picked_mode(conn_id, &mode_id).await;
        let (tell, answer) = tokio::sync::watch::channel(None);
        let reply = self.setter_reply(conn_id, None, Some(tell)).await;
        self.cmd_sender(conn_id)
            .await?
            .send(ConnectionCommand::SetMode { mode_id, reply })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        Ok(answer)
    }

    /// [`Self::set_mode`], then wait for the agent's answer to this request —
    /// see [`SetterOutcome`] for why the broadcasts cannot stand in for it.
    /// Unbounded: the caller sets the deadline. A connection that ends before
    /// answering drops the reply and reads as `ProcessExited`; an agent error
    /// is `Protocol`.
    #[codeg_macros::boxed_async]
    pub async fn set_mode_and_wait(
        &self,
        conn_id: &str,
        mode_id: String,
    ) -> Result<SetterOutcome, AcpError> {
        self.note_picked_mode(conn_id, &mode_id).await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd_sender(conn_id)
            .await?
            .send(ConnectionCommand::SetMode {
                mode_id,
                reply: Some(tx),
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        let outcome = Self::await_setter_reply(rx).await?;
        self.persist_hosted_selection(conn_id).await;
        Ok(outcome)
    }

    pub async fn set_config_option(
        &self,
        conn_id: &str,
        config_id: String,
        value_id: String,
    ) -> Result<(), AcpError> {
        self.ask_config_option(None, conn_id, config_id, value_id)
            .await
            .map(drop)
    }

    /// [`Self::set_config_option`], once for each `request_id` however often
    /// it is asked for, and whether it was taken: `false` when the agent takes
    /// it between turns only and one runs, or when the connection ended first.
    /// Nothing changed then, and the client asks again later. What the agent
    /// itself refuses is told as an error of the connection.
    pub async fn set_config_option_once(
        &self,
        request_id: Option<String>,
        conn_id: &str,
        config_id: String,
        value_id: String,
    ) -> Result<bool, AcpError> {
        let answer = self
            .ask_config_option(request_id, conn_id, config_id, value_id)
            .await?;
        Ok(pick_taken(answer).await)
    }

    async fn ask_config_option(
        &self,
        request_id: Option<String>,
        conn_id: &str,
        config_id: String,
        value_id: String,
    ) -> Result<PickAnswer, AcpError> {
        if config_id == MODE_OPTION {
            self.note_picked_mode(conn_id, &value_id).await;
        }
        let (tell, answer) = tokio::sync::watch::channel(None);
        let reply = self
            .setter_reply(conn_id, Some(config_id.clone()), Some(tell))
            .await;
        let commands = self.cmd_sender(conn_id).await?;
        let room = commands
            .reserve()
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        // Only once there is room: nothing is waited for between this and the
        // pick being sent, so no other ask for it can come in between.
        let first = request_id.and_then(|id| self.connect_requests.note_pick(id, &answer));
        if let Some(first) = first {
            return Ok(first);
        }
        room.send(ConnectionCommand::SetConfigOption {
            config_id,
            value_id,
            reply,
        });
        Ok(answer)
    }

    /// The reply of a setter nobody waits for. An ACP connection needs none:
    /// its loop tells the clients of a refusal, and the change it broadcasts
    /// is what saves the conversation's selection. A hosted one answers only
    /// here, so both follow the answer. `tell` hears then whether it was taken.
    async fn setter_reply(
        &self,
        conn_id: &str,
        option: Option<String>,
        tell: Option<tokio::sync::watch::Sender<Option<bool>>>,
    ) -> Option<SetterReply> {
        hosted::of(conn_id)?;
        let (state, emitter) = self.get_state_and_emitter(conn_id).await?;
        let selection = self.selection.clone();
        let conn_id = conn_id.to_owned();
        let (reply, answered) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let answered = answered.await;
            let taken = !matches!(answered, Ok(Ok(SetterOutcome::TurnRuns)) | Err(_));
            match answered {
                Ok(Ok(SetterOutcome::TurnRuns)) => {}
                Ok(Ok(SetterOutcome::Refused { message }) | Err(message)) => {
                    let agent_type = state.read().await.agent_type;
                    let refused = hosted::setter_failed(agent_type, option.as_deref(), &message);
                    emit_with_state(&state, &emitter, refused).await;
                }
                Ok(Ok(_)) => selection.persist(&conn_id, &state, Some(&emitter)).await,
                // The connection ended first.
                Err(_) => {}
            }
            if let Some(tell) = tell {
                let _ = tell.send(Some(taken));
            }
        });
        Some(reply)
    }

    /// Save the conversation's selection after a setter of a hosted
    /// connection took effect (see [`Self::setter_reply`]).
    async fn persist_hosted_selection(&self, conn_id: &str) {
        if hosted::of(conn_id).is_none() {
            return;
        }
        if let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await {
            self.selection
                .persist(conn_id, &state, Some(&emitter))
                .await;
        }
    }

    /// [`Self::set_config_option`], then wait for the agent's answer, as
    /// [`Self::set_mode_and_wait`].
    pub async fn set_config_option_and_wait(
        &self,
        conn_id: &str,
        config_id: String,
        value_id: String,
    ) -> Result<SetterOutcome, AcpError> {
        if config_id == MODE_OPTION {
            self.note_picked_mode(conn_id, &value_id).await;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cmd_sender(conn_id)
            .await?
            .send(ConnectionCommand::SetConfigOption {
                config_id,
                value_id,
                reply: Some(tx),
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        let outcome = Self::await_setter_reply(rx).await?;
        self.persist_hosted_selection(conn_id).await;
        Ok(outcome)
    }

    async fn cmd_sender(
        &self,
        conn_id: &str,
    ) -> Result<tokio::sync::mpsc::Sender<ConnectionCommand>, AcpError> {
        let connections = self.connections.lock().await;
        connections
            .get(conn_id)
            .map(|conn| conn.cmd_tx.clone())
            .ok_or_else(|| self.gone(conn_id))
    }

    async fn await_setter_reply(
        rx: tokio::sync::oneshot::Receiver<Result<SetterOutcome, String>>,
    ) -> Result<SetterOutcome, AcpError> {
        match rx.await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(message)) => Err(AcpError::Protocol(message)),
            // The loop dropped the reply unanswered: the connection ended.
            Err(_) => Err(AcpError::ProcessExited),
        }
    }

    /// The user renamed conversation `conversation_id`: tell the live session
    /// it is open in, for an agent that keeps a title of its own (Codex's
    /// thread name). Best effort; the row has the name already.
    #[codeg_macros::boxed_async]
    pub async fn rename_live_session(&self, conversation_id: i32, title: &str) {
        let states: Vec<_> = {
            let connections = self.connections.lock().await;
            connections
                .iter()
                .map(|(id, conn)| (id.clone(), conn.state.clone()))
                .collect()
        };
        for (conn_id, state) in states {
            let (bound, titles) = {
                let s = state.read().await;
                (
                    s.conversation_id.or(s.selection_conversation_id),
                    s.standard.titles.clone(),
                )
            };
            if bound != Some(conversation_id) {
                continue;
            }
            let Some(hosted) = hosted::of(&conn_id) else {
                // An ACP agent, when it advertised `session/set_title`. A
                // closed channel is a connection that is gone.
                if let Some(titles) = titles {
                    let _ = titles.send(title.to_owned());
                }
                continue;
            };
            // On a task of its own: the rename doesn't wait for the agent.
            let title = title.to_owned();
            tokio::spawn(async move {
                match hosted.shell().set_title(&title).await {
                    Ok(()) | Err(DriverError::Unsupported { .. }) => {}
                    Err(error) => {
                        tracing::warn!(target: "codeg_lib::acp::manager", %error,
                            "[ACP] the agent did not take the new title connection={conn_id}");
                    }
                }
            });
        }
    }

    /// The credential of `binding` changed (a sign-in, a sign-out, another
    /// key): every native session on it starts again on the new one, each
    /// once it is idle. Codex sessions share an app-server, which is retired
    /// first, so that they get a fresh one.
    pub fn credentials_changed(&self, binding: &CredentialBinding, pool: &CodexPool) {
        let connections = self.connections.clone();
        session_host::forget_models(binding);
        let binding = binding.clone();
        let pool = pool.clone();
        tokio::spawn(async move {
            let on_it: Vec<_> = {
                let connections = connections.lock().await;
                connections
                    .keys()
                    .filter_map(|id| hosted::of(id))
                    .filter(|hosted| hosted.launch().credential_binding == binding)
                    .collect()
            };
            let servers: std::collections::HashSet<_> = on_it
                .iter()
                .filter(|hosted| hosted.launch().instance.kind() == AgentType::Codex)
                .filter_map(|hosted| {
                    ServerPlan::from_launch(&split_launch(&hosted.launch()).launch).ok()
                })
                .map(|plan| plan.key)
                .collect();
            for key in &servers {
                pool.drain(key, DrainReason::Reauth);
            }
            // The ones no session uses: a sign-in check's.
            pool.close_idle();
            for hosted in on_it {
                tokio::spawn(async move { hosted.restart_when_idle().await });
            }
        });
    }

    /// Pause, resume or clear the session's goal via the connection loop
    /// (codex-acp #293; the provider-neutral `_session/goal` since codex 1.2 /
    /// claude 0.66). Looked up by connectionId; the loop sources the sessionId
    /// from the live session, so callers only supply the action.
    ///
    /// Returns once the agent has done it or refused. Why it refused, the
    /// connection's `Error` event says, to everyone who watches it.
    #[codeg_macros::boxed_async]
    pub async fn goal_control(
        &self,
        conn_id: &str,
        action: GoalControlAction,
    ) -> Result<(), AcpError> {
        let cmd_tx = {
            let connections = self.connections.lock().await;
            connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?
                .cmd_tx
                .clone()
        };
        let (reply, answered) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(ConnectionCommand::GoalControl {
                action,
                reply: Some(reply),
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        answered
            .await
            .map(|_landed| ())
            .map_err(|_| AcpError::ProcessExited)
    }

    /// Stop one AIR async task (`_session/async_task/stop`).
    ///
    /// Returns the adapter's own verdict, not "the request went through": it
    /// answers `false` for a task it declines to stop. Unshielded, unlike
    /// `submit_feedback_native` — there is nothing to persist on this path, so a
    /// caller that disconnects mid-await leaves no half-written state, and the
    /// user-visible result arrives on the session channel regardless of who is
    /// still listening for the reply.
    ///
    /// The task id is NOT pre-validated against `SessionState.async_tasks`. The
    /// adapter owns that table's real lifecycle (its `claimStop` already refuses
    /// unknown, terminal, and already-stopping tasks), and a local check could
    /// only ever be staler than the adapter's — it would turn a race into a
    /// silent no-op rather than the `false` the caller can report.
    pub async fn stop_async_task(&self, conn_id: &str, task_id: &str) -> Result<bool, AcpError> {
        let cmd_tx = {
            let connections = self.connections.lock().await;
            connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?
                .cmd_tx
                .clone()
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(ConnectionCommand::StopAsyncTask {
                task_id: task_id.to_string(),
                reply: reply_tx,
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        reply_rx
            .await
            .map_err(|_| AcpError::protocol("Async task stop reply channel closed".to_string()))?
    }

    /// Send an edited message in place of the one it replaces: as
    /// [`Self::send_prompt_linked_with_message_id`], but the session is first
    /// cut back to just before that message (`_session/rewind`, see
    /// `crate::acp::rewind`) — in the same call and under the same prompt lock
    /// as the admission, so the edited message is the cut session's next turn.
    /// A declined rewind is [`AcpError::RewindRefused`] and sends nothing.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_prompt_linked_rewinding(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        blocks: Vec<PromptInputBlock>,
        folder_id: Option<i32>,
        conversation_id: Option<i32>,
        client_message_id: Option<String>,
        rewind: crate::acp::rewind::RewindTarget,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.send_prompt_linked_full(
            db,
            conn_id,
            blocks,
            folder_id,
            conversation_id,
            client_message_id,
            Vec::new(),
            None,
            None,
            Some(rewind),
            PromptSource::user().by_client(),
            false,
        )
        .await
    }

    /// The rewind half of [`Self::send_prompt_linked_rewinding`]; the caller
    /// holds the prompt lock and has checked that no turn is in flight.
    ///
    /// The message is named by its item id and checked by its text against the
    /// connection's transcript. An ACP agent is asked with an id of its own,
    /// read off a fresh parse of its history.
    /// Protocol only: the transcript is the agent's, and so is the session. An
    /// agent that puts another in its place (Pi) reports that one, and it is
    /// bound to the same conversation (`SessionHost::rewinding`). The hold named
    /// `hold_token` is set before the rewind goes out and stays only when it
    /// cut the session; the edited prompt's admission releases it.
    #[allow(clippy::too_many_arguments)]
    async fn rewind_locked(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        state_arc: &Arc<tokio::sync::RwLock<crate::acp::session_state::SessionState>>,
        conversation_id: Option<i32>,
        target: &crate::acp::rewind::RewindTarget,
        hold_token: &str,
        // The edited message's admission: a stop since it began voids the
        // edit before the rewind (`Ok(None)`).
        admission: Option<&PromptAdmission>,
    ) -> Result<Option<crate::acp::rewind::RewindOutcome>, AcpError> {
        let (cmd_tx, instance) = {
            let connections = self.connections.lock().await;
            let conn = connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
            (conn.cmd_tx.clone(), conn.instance().clone())
        };
        // A reopened conversation is bound to its row (`selection`) before
        // its first prompt links it; either names the transcript to read.
        let (conversation_id, capabilities) = {
            let state = state_arc.read().await;
            (
                conversation_id
                    .or(state.conversation_id)
                    .or(state.selection_conversation_id),
                session_capabilities(&state),
            )
        };
        check_rewind_capability(&capabilities, target.restore_files)?;
        let hosted = hosted::of(conn_id);
        not_while_moving(conn_id)?;
        let item_id = ItemId::new(target.item_id.as_str());
        let shell = crate::driver::shell::shell_of(conn_id).ok_or(AcpError::ProcessExited)?;
        let is_its_own = match conversation_id {
            Some(id) => in_current_segment(&db.conn, id, &instance, &item_id).await,
            None => true,
        };
        if !is_its_own || shell.would_forget(&item_id, false) {
            let reason = crate::acp::rewind::REASON_UNAVAILABLE;
            return Err(AcpError::RewindRefused(reason.to_string()));
        }
        let item_cursor = shell.rewind_cursor(&item_id, &target.text)?;
        let shown = crate::conversation_search::Shown::of(&shell);
        // Where a conversation that came back to its agent did, for a session
        // the rewind may open. Asked before that is the conversation's.
        let came_back = match conversation_id {
            Some(id) if hosted.is_some() => CameBack::of(&db.conn, id).await,
            _ => Ok(None),
        };
        let cursor_id = if hosted.is_some() {
            Some(item_cursor)
        } else {
            let conversation_id = conversation_id.ok_or_else(|| {
                AcpError::protocol("Editing a message requires a saved conversation".to_string())
            })?;
            // What the agent can cut is in its current session.
            let (detail, _) =
                crate::commands::conversation_ops::get_current_session_conversation_core(
                    &db.conn,
                    conversation_id,
                )
                .await
                .map_err(|e| {
                    AcpError::protocol(format!(
                        "Cannot read the conversation to locate the message to edit: {e}"
                    ))
                })?;
            let place = shell
                .message_place(&item_id)
                .ok_or(AcpError::ProcessExited)?;
            crate::acp::rewind::resolve_rewind_cursor(&detail.turns, &place)?
        };

        // Capacity first: the stop check, the hold and the enqueue below are
        // one critical section under the session's write guard.
        let permit = cmd_tx
            .reserve()
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let rewinds = cursor_id.is_some();
        let mut session_id = None;
        {
            let mut s = state_arc.write().await;
            // The edit's stop boundary (plan §7.1, §7.3): stopped since its
            // admission began, it is void before the history changes. Once the
            // rewind is queued, the edited message has to go out.
            if admission
                .is_some_and(|admitted| prompt_admission::stopped_since_admitted(admitted, &s))
            {
                return Ok(None);
            }
            s.rewind_hold = Some(crate::acp::rewind::RewindHold::new(hold_token.to_string()));
            if let Some(cursor_id) = cursor_id {
                session_id = hosted.as_ref().and_then(|hosted| hosted.rewinding());
                permit.send(ConnectionCommand::Rewind {
                    cursor_id,
                    restore_files: target.restore_files,
                    reply: reply_tx,
                });
            }
        }
        let outcome = if rewinds {
            reply_rx
                .await
                .map_err(|_| AcpError::protocol("Rewind reply channel closed".to_string()))
                .and_then(|r| r)
        } else {
            // The agent never wrote the message down: only the transcript has
            // it to cut.
            Ok(crate::acp::rewind::RewindOutcome {
                rewound: true,
                reason: None,
            })
        };
        let goes_on_in = hosted.as_ref().and_then(|hosted| hosted.rewound(session_id));
        if matches!(outcome, Ok(ref o) if o.rewound) {
            // An ACP agent's session was cut: so is its transcript.
            let mirror = state_arc.read().await.mirror.clone();
            if let Some(mirror) = mirror {
                mirror.truncate(item_id);
            }
            if let Some(conversation_id) = conversation_id {
                if let Some(session_id) = goes_on_in {
                    // Before its text goes: whoever reads the conversation in
                    // between, another process too, would read what the old
                    // session still says.
                    let kind = instance.kind();
                    let bound = self
                        .bind_session(&db.conn, conversation_id, conn_id, kind, &session_id)
                        .await;
                    let begins = match (&bound, came_back) {
                        (Ok((true, _)), Ok(Some(came_back))) => {
                            came_back.goes_on_in(&db.conn, &session_id).await
                        }
                        (Ok((true, _)), Err(error)) => Err(error),
                        _ => Ok(()),
                    };
                    if let Err(error) = bound {
                        tracing::warn!(target: "codeg_lib::acp::manager",
                            conversation_id,
                            "the session a rewind opened isn't its conversation's yet: {error}"
                        );
                    }
                    if let Err(error) = begins {
                        tracing::warn!(target: "codeg_lib::acp::manager",
                            conversation_id,
                            "where the conversation came back isn't known in the session a \
                             rewind opened: {error}"
                        );
                    }
                }
                shown.forget_what_went(&shell, db, conversation_id).await;
            }
        } else {
            state_arc.write().await.rewind_hold = None;
        }
        outcome.map(Some)
    }

    #[codeg_macros::boxed_async]
    pub async fn cancel(&self, db: &DatabaseConnection, conn_id: &str) -> Result<(), AcpError> {
        self.send_cancel(db, conn_id, ConnectionCommand::Cancel)
            .await
    }

    /// [`Self::cancel`], by the user: an agent's work ends with it, and the
    /// agents of a conversation of theirs no longer set it going.
    pub async fn user_cancels(
        &self,
        db: &DatabaseConnection,
        conn_id: &str,
    ) -> Result<(), AcpError> {
        if let (Some(collab), Some(id)) = (self.collab(), self.conversation_on(conn_id).await) {
            collab.user_stops(id).await;
        }
        self.cancel(db, conn_id).await
    }

    /// Stop the running turn so another prompt can follow it straight away
    /// (a work task's guidance, see `work_task::engine::guide`). The same
    /// `Cancel` as [`Self::cancel`], minus its eager `Cancelled` write on the
    /// conversation row: the session is not being stopped, the next prompt
    /// marks it `InProgress` again, and that write — landing after it — would
    /// leave a running session shown as stopped.
    pub async fn interrupt_turn(&self, conn_id: &str) -> Result<(), AcpError> {
        let cmd_tx = {
            let connections = self.connections.lock().await;
            connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?
                .cmd_tx
                .clone()
        };
        cmd_tx
            .send(ConnectionCommand::Cancel)
            .await
            .map_err(|_| AcpError::ProcessExited)
    }

    /// [`Self::interrupt_turn`] for one turn only: the turn whose
    /// `SessionState.turns_completed` is `expect_turns_completed`, as the
    /// connection sees it when it takes the command. A turn that ended
    /// meanwhile is not stopped, nor the one after it; one that is stopped
    /// shows in `SessionState.cancel_applied_for_turn`.
    pub async fn interrupt_turn_if(
        &self,
        conn_id: &str,
        expect_turns_completed: u64,
    ) -> Result<(), AcpError> {
        let cmd_tx = {
            let connections = self.connections.lock().await;
            connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?
                .cmd_tx
                .clone()
        };
        cmd_tx
            .send(ConnectionCommand::CancelTurn {
                expect_turns_completed,
            })
            .await
            .map_err(|_| AcpError::ProcessExited)
    }

    /// Queue `command` — [`ConnectionCommand::Cancel`] or
    /// [`ConnectionCommand::StopWork`] — and settle the row the way a cancel
    /// does.
    async fn send_cancel(
        &self,
        db: &DatabaseConnection,
        conn_id: &str,
        command: ConnectionCommand,
    ) -> Result<(), AcpError> {
        let (cmd_tx, state_arc, emitter) = {
            let connections = self.connections.lock().await;
            let conn = connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
            (
                conn.cmd_tx.clone(),
                conn.state.clone(),
                conn.emitter.clone(),
            )
        };
        // A prompt the extensions are still admitting is void from here
        // (plan §7.1, §7.3): stopping covers what has not gone out yet.
        let own_turn = {
            let mut s = state_arc.write().await;
            s.admission_cancels = s.admission_cancels.wrapping_add(1);
            s.admission_stopped.notify_waiters();
            // The turn this stops, by the count of those before it, when it is
            // one the agent began by itself and no prompt waits behind it.
            (s.agent_initiated_turn && !s.turn_in_flight).then_some(s.turns_completed)
        };
        cmd_tx
            .send(command)
            .await
            .map_err(|_| AcpError::ProcessExited)?;

        // Eagerly flip the row to `Cancelled` so the sidebar/tabs leave the
        // "running" state immediately. The agent typically replies with
        // `TurnComplete{cancelled}` which the lifecycle subscriber ignores,
        // and stays connected (so `handle_terminal_event` doesn't fire either)
        // — without this write the row would strand on `InProgress`.
        // CAS-guarded so we don't overwrite a `PendingReview`/`Completed`
        // status if the turn happened to end just before the user clicked.
        let row = Arc::clone(&state_arc.read().await.row_status_write);
        let _writing = row.lock().await;
        if let Some((cid, _held)) = self.speaks_for(db, conn_id, &state_arc).await {
            let mut written = conversation_service::update_status_if(
                db,
                cid,
                ConversationStatus::InProgress,
                ConversationStatus::Cancelled,
            )
            .await;
            // One that ended well before the stop reached it stays as it ended.
            let own_turn = {
                let s = state_arc.read().await;
                own_turn.is_some_and(|turn| {
                    s.turns_completed == turn || s.last_turn_ended_abnormally
                })
            };
            // No prompt set the row `InProgress` for a turn of the agent's own:
            // it is so only while the end before is still to be written.
            if own_turn && matches!(written, Ok(false)) {
                written = conversation_service::stop_own_turn(db, cid).await;
            }
            if own_turn && matches!(written, Ok(true)) {
                state_arc.write().await.stop_row_status();
            }
            match written {
                // The row may have told a failure before: it is told again.
                Ok(true) if own_turn => {
                    let status = ConversationStatus::Cancelled;
                    tell_turn_status(db, &state_arc, &emitter, cid, status).await;
                }
                Ok(true) => {
                    emit_with_state(
                        &state_arc,
                        &emitter,
                        AcpEvent::ConversationStatusChanged {
                            conversation_id: cid,
                            status: ConversationStatus::Cancelled,
                        },
                    )
                    .await;
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::error!(target: "codeg_lib::acp::manager", 
                        "[ACP][ERROR] failed to mark conversation {cid} cancelled \
                         on user cancel (conn={conn_id}): {e}"
                    );
                }
            }
        }

        Ok(())
    }

    /// Answer a permission card as the person looking at it.
    #[codeg_macros::boxed_async]
    pub async fn respond_permission(
        &self,
        conn_id: &str,
        request_id: &str,
        option_id: &str,
    ) -> Result<crate::acp::ext_permission::PermissionSettlement, AcpError> {
        self.respond_permission_from(conn_id, request_id, option_id, PermissionAnswerOrigin::User)
            .await
    }

    /// Answer a permission card on behalf of `origin`, and wait for the
    /// connection to settle it: `Settled` when this answer is the one that
    /// took effect (`PermissionResolved` names it), `NotFound` when the
    /// request is no longer open (answered first by someone else, withdrawn,
    /// or ended with its turn), `InvalidState` when the request is open but
    /// may not be settled by this answer (an extension's, refused — §7.4).
    /// Only `Settled` may trigger what depends on the answer having worked.
    ///
    /// The wait is on the connection's own loop, which settles the answer
    /// once it takes the command — but that loop may be busy awaiting an
    /// agent RPC (`SetMode`, …) for as long as the agent takes. So call it
    /// holding no lock that loop could need (the connection's state or
    /// permission queue), and never from a loop that serves other
    /// connections too: there, use [`Self::submit_permission_answer`] and
    /// await the settlement on a task of its own, or drop it. A loop that
    /// ends before answering is `ProcessExited`, like one that is gone
    /// already.
    pub async fn respond_permission_from(
        &self,
        conn_id: &str,
        request_id: &str,
        option_id: &str,
        origin: PermissionAnswerOrigin,
    ) -> Result<crate::acp::ext_permission::PermissionSettlement, AcpError> {
        self.submit_permission_answer(conn_id, request_id, option_id, origin)
            .await?
            .settled()
            .await
    }

    /// The first half of [`Self::respond_permission_from`]: hands the answer
    /// to the connection's loop, in call order, and returns without waiting
    /// for it to settle — exactly what answering did before answers reported
    /// a settlement. Await [`PendingSettlement::settled`] for the outcome, or
    /// drop it when nothing depends on the outcome.
    ///
    /// [`PendingSettlement::settled`]: crate::acp::ext_permission::PendingSettlement::settled
    #[codeg_macros::boxed_async]
    pub async fn submit_permission_answer(
        &self,
        conn_id: &str,
        request_id: &str,
        option_id: &str,
        origin: PermissionAnswerOrigin,
    ) -> Result<crate::acp::ext_permission::PendingSettlement, AcpError> {
        let cmd_tx = {
            let connections = self.connections.lock().await;
            let conn = connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
            conn.cmd_tx.clone()
        };
        let (reply, settlement) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(ConnectionCommand::RespondPermission {
                request_id: request_id.into(),
                option_id: option_id.into(),
                origin,
                reply,
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        Ok(crate::acp::ext_permission::PendingSettlement::new(settlement))
    }

    /// Answer the open permission request `request_id` on `conn_id` with the
    /// option of that request `decision` picks (`select_option` over the
    /// request's own options), as `origin`; settled by the one settle path
    /// like [`Self::respond_permission_from`]. The connection finds the
    /// request anywhere in its permission queue — on screen, queued behind the
    /// card, or still being decided by an extension chain — and picks the
    /// option under the queue's lock; `reason` goes with a rejection, for the
    /// person. Returns the settlement and, when an option was picked, its id.
    /// Same waiting rules as `respond_permission_from`: hold no lock the
    /// connection's loop could need while awaiting it.
    ///
    /// A thin forward (CCR M1-1, the extensions' `permissions/respond`): the
    /// lookup, the option choice and the settlement are the connection's
    /// (X1).
    pub async fn respond_permission_decision(
        &self,
        conn_id: &str,
        request_id: &str,
        decision: codeg_extension::hooks::PermissionDecision,
        reason: Option<String>,
        origin: PermissionAnswerOrigin,
    ) -> Result<(crate::acp::ext_permission::PermissionSettlement, Option<String>), AcpError> {
        let cmd_tx = {
            let connections = self.connections.lock().await;
            let conn = connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
            conn.cmd_tx.clone()
        };
        let (reply, settlement) = tokio::sync::oneshot::channel();
        // CCR(M1-1): the command and its handling in both connection loops
        // are X1's; the variant is the one the CCR proposes.
        cmd_tx
            .send(ConnectionCommand::RespondPermissionDecision {
                request_id: request_id.into(),
                decision,
                reason,
                origin,
                reply,
            })
            .await
            .map_err(|_| AcpError::ProcessExited)?;
        settlement.await.map_err(|_| AcpError::ProcessExited)
    }

    /// Fork the agent's session and persist the resulting two-row layout in
    /// one backend call: the current row gets re-pointed at S2 (the forked
    /// session) with a `[Fork]` title prefix, and a freshly-created sibling
    /// row preserves the pre-fork (S1) history at `PendingReview`. Frontend
    /// no longer touches `external_id` or fork-related row creation —
    /// the wire `ForkResultInfo` carries `sibling_conversation_id` for tab/UI
    /// reconciliation.
    #[codeg_macros::boxed_async]
    pub async fn fork_session(
        &self,
        db: &AppDatabase,
        conn_id: &str,
        // Caller-supplied linkage for a connection that resumed a historical
        // conversation but hasn't sent a prompt through it yet. Such a
        // connection is bound to its session via `session_id` (resume) but its
        // conversation ROW isn't linked until the first prompt fires
        // `ConversationLinked` (see `send_prompt_linked`). A fork-send forks
        // BEFORE that first prompt, so without adopting the row here the fork
        // would reject as unlinked. Ignored when the connection is already
        // linked (the common new-conversation-then-fork path), and both must be
        // `Some` to link (a `conversation_id` needs its `folder_id`, mirroring
        // `send_prompt_linked`'s Branch A contract).
        link_conversation_id: Option<i32>,
        link_folder_id: Option<i32>,
        // Fork at this rendered turn instead of at the tail ("fork from here").
        // Resolved to an agent-specific `ForkPoint` below.
        fork_from_turn_id: Option<String>,
    ) -> Result<ForkResultInfo, AcpError> {
        let (state_arc, cmd_tx, emitter, instance) = {
            let connections = self.connections.lock().await;
            let conn = connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
            (
                conn.state.clone(),
                conn.cmd_tx.clone(),
                conn.emitter.clone(),
                conn.instance().clone(),
            )
        };

        // Extension seam (§7.2, D17): an in-process fork launches nothing, so
        // its own `session.open.before` (reason `fork`) runs here, before the
        // prompt lock is taken. Neutral, and nothing awaited, while extensions
        // are off.
        let fork_launch = if crate::acp::ext_launch::runs_fork_open() {
            crate::acp::ext_launch::open_fork(conn_id, &state_arc).await?
        } else {
            crate::acp::ext_launch::LaunchExtensions::for_purpose(
                crate::acp::ext_launch::LaunchPurpose::Session,
            )
        };

        // Serialize the fork against concurrent prompts on this connection via
        // the same per-connection `prompt_lock` that `send_prompt`/
        // `send_prompt_linked` hold. A fork re-points the live session, so a
        // prompt must never start a turn underneath it. The lock is held for the
        // WHOLE operation (gate check → enqueue → protocol round-trip →
        // persistence); because the LOCK (not a flag) provides the exclusion,
        // the fork never SETS `turn_in_flight`, so there is no flag a dropped
        // future could strand and no window where a prompt's side effects (row
        // create / InProgress) commit only to lose the gate to a fork and roll
        // back to `Cancelled`.
        let prompt_lock = self.clone_prompt_lock(conn_id).await?;
        let prompt_guard = prompt_lock.lock_owned().await;

        // Link the conversation row on demand, under the prompt lock so it
        // can't race a concurrent first prompt. A conversation opened from
        // history resumes via `session_id`, but its row is bound to the
        // connection only when the first prompt fires `ConversationLinked`;
        // fork-send forks first, so adopt the caller-supplied row here (the
        // same existing-row path as `send_prompt_linked` Branch A). No-op when
        // already linked, or when the caller didn't supply both ids (the check
        // below then rejects, unchanged).
        if state_arc.read().await.conversation_id.is_none() {
            if let (Some(cid), Some(fid)) = (link_conversation_id, link_folder_id) {
                self.selection
                    .take_authority_on_link(conn_id, &state_arc, cid)
                    .await;
                emit_with_state(
                    &state_arc,
                    &emitter,
                    AcpEvent::ConversationLinked {
                        conversation_id: cid,
                        folder_id: fid,
                        parent_conversation_id: None,
                    },
                )
                .await;
            }
        }

        // Fork requires a linked conversation row — the sibling we're about
        // to create exists to preserve THIS row's pre-fork history. Without
        // a current row, fork would either orphan S1 or violate the
        // no-pre-prompt-row invariant.
        let conversation_id = state_arc.read().await.conversation_id.ok_or_else(|| {
            AcpError::protocol("fork_session requires a linked conversation row".to_string())
        })?;

        // Resolve the fork point BEFORE the cancellation shield below: this is
        // a read-only parse, so a caller that disappears here has changed
        // nothing. A historical Antigravity point must not silently select a later tail.
        let hosted = hosted::of(conn_id);
        if let Some(hosted) = &hosted {
            hosted.reload_if_changed().await;
        }
        if let Some(turn_id) = &fork_from_turn_id {
            let turn_id = TurnId::new(turn_id.as_str());
            // The fork keeps the turn.
            let last = crate::driver::shell::shell_of(conn_id)
                .and_then(|shell| Some((shell.last_item_of(&turn_id)?, shell)));
            if let Some((last, shell)) = last {
                let is_its_own = in_current_segment(&db.conn, conversation_id, &instance, &last);
                if !is_its_own.await || shell.would_forget(&last, true) {
                    return Err(AcpError::protocol(
                        "Only what came after the conversation last changed its agent or account \
                         can be forked",
                    ));
                }
            }
        }
        // The message the fork of an ACP conversation leaves out first.
        let mut left_out = None;
        let fork_point = match fork_from_turn_id {
            None => None,
            // A hosted connection's transcript has the turn under the id the
            // client names it by; the shell refuses one it doesn't know.
            Some(turn_id) if hosted.is_some() => Some(crate::acp::fork::ForkPoint {
                message_id: turn_id,
                message_fingerprint: None,
                message_occurrence: None,
            }),
            Some(turn_id) => {
                // Forking at the chosen reply rather than the tail is the
                // session's `fork` capability (`checkpoint`).
                let (agent_type, fork) = {
                    let s = state_arc.read().await;
                    (s.agent_type, session_capabilities(&s).fork)
                };
                match crate::commands::conversation_ops::get_current_session_conversation_core(
                    &db.conn,
                    conversation_id,
                )
                .await
                {
                    Ok((detail, _)) => {
                        // The turn as the parse names its last reply.
                        let shell = crate::driver::shell::shell_of(conn_id)
                            .filter(|_| fork == ForkSupport::Checkpoint);
                        let next = shell.as_ref().and_then(|shell| {
                            shell.message_after(&TurnId::new(turn_id.as_str()))
                        });
                        let turn_id = match (shell, next) {
                            (Some(shell), Some(next)) => {
                                let place = next.as_ref().and_then(|id| shell.message_place(id));
                                let reply = crate::acp::rewind::reply_before(
                                    &detail.turns,
                                    place.as_ref(),
                                )
                                .ok_or_else(|| {
                                    AcpError::protocol(
                                        "The agent's history does not match the conversation on \
                                         screen; reopen the conversation and try again",
                                    )
                                })?;
                                left_out = next;
                                reply.to_owned()
                            }
                            _ => turn_id,
                        };
                        let point = crate::acp::fork::requested_fork_point(
                            &detail.turns,
                            &turn_id,
                            agent_type,
                            fork,
                        )?;
                        let agent_info = state_arc.read().await.agent_info.clone();
                        crate::acp::fork::check_fork_point_support(
                            agent_type,
                            agent_info.as_ref().map(|(_, version)| version.as_str()),
                            point.as_ref(),
                        )?;
                        if point.is_none() {
                            tracing::info!(target: "codeg_lib::acp::manager",
                                connection_id = %conn_id,
                                turn_id = %turn_id,
                                agent = %agent_type,
                                "[ACP] no fork point for this turn; forking at the tail"
                            );
                        }
                        point
                    }
                    Err(e) => {
                        // A historical Antigravity point refuses rather than tail-forks;
                        // say why it could not be located, not just that it wasn't.
                        let point = crate::acp::fork::requested_fork_point(
                            &[],
                            &turn_id,
                            agent_type,
                            fork,
                        )
                        .map_err(|_| {
                            AcpError::protocol(format!(
                                "Cannot read the conversation to locate the selected \
                                 {agent_type} fork point {turn_id}: {e}"
                            ))
                        })?;
                        tracing::warn!(target: "codeg_lib::acp::manager", 
                            connection_id = %conn_id,
                            turn_id = %turn_id,
                            "[ACP] could not read the conversation to resolve a fork point \
                             ({e}); forking at the tail"
                        );
                        point
                    }
                }
            }
        };

        // Reject if a turn is already in flight. `prompt_lock` is FREE between a
        // prompt's enqueue and its `TurnComplete` (it is released the moment the
        // command is queued), so the lock alone can't catch a turn the loop is
        // mid-processing — only the gate can. We CHECK the gate (bouncing with
        // `TurnInProgress` so the caller re-queues) under the prompt lock, where
        // the loop is the only writer and the value can't flip to true
        // underneath us, but we never SET it: not setting the gate is precisely
        // why a dropped fork can't wedge the connection.
        if hosted::turn_in_flight(&*state_arc.read().await) {
            tracing::debug!(target: "codeg_lib::acp::manager", 
                connection_id = %conn_id,
                "[ACP] fork rejected: a turn is already in flight"
            );
            return Err(AcpError::TurnInProgress);
        }
        not_while_moving(conn_id)?;
        // A session cut for an edited message waits for it (`RewindHold`): a
        // fork now would move the connection off the session it was cut on.
        if crate::acp::rewind::hold_blocks(state_arc.read().await.rewind_hold.as_ref(), None) {
            return Err(AcpError::TurnInProgress);
        }
        // Where a conversation that came back to its agent did has to be found
        // in the fork too. What isn't known here isn't found there.
        let came_back = CameBack::of(&db.conn, conversation_id).await?;
        // Extension seam (§7.2, D17): under the prompt lock, the fork's result
        // is checked against the revocation gate before the fork is queued.
        let fork_launch = crate::acp::ext_launch::commit_fork(fork_launch)?;

        // CANCELLATION SHIELD. Up to here the fork is side-effect-free: if THIS
        // future is dropped now (e.g. an HTTP client disconnecting mid-fork), the
        // `prompt_guard` drops and nothing happened. But the instant we enqueue
        // `ConnectionCommand::Fork`, the connection loop executes the agent
        // `session/fork` and re-points the live session to S2 REGARDLESS of
        // whether this caller survives — `handle_fork_or_exit` ignores a dead
        // reply channel and still attaches + emits `SessionStarted{S2}`. So the
        // DB persistence (sibling row preserving S1 + `[Fork]` title) must NOT be
        // tied to this future; otherwise a dropped caller would strand the live
        // session on S2 with the pre-fork S1 history orphaned and no sibling row.
        // We run enqueue → reply → persist → emit in a DETACHED task that OWNS
        // the `prompt_guard`: dropping this future no longer aborts the
        // persistence — it runs to completion and only then releases the lock.
        // We await the task's handle purely to hand the result back to a live
        // caller; the result is harmlessly discarded if the caller is gone.
        let db_conn = db.conn.clone();
        let conn_id_for_task = conn_id.to_string();
        let selection = self.selection.clone();
        let mirror = state_arc.read().await.mirror.clone();
        let left_out = left_out.filter(|_| fork_point.is_some());
        let manager = self.clone_ref();
        let handle = tokio::spawn(async move {
            // Holding the owned guard for the whole task is what shields the
            // persistence from caller cancellation.
            let _prompt_guard = prompt_guard;
            // Before the fork's session can start: it may yet be given up.
            state_arc.write().await.fork_writes_session = came_back.is_some();
            let mut forked = None;
            let outcome: Result<ForkResultInfo, AcpError> = async {
                // Protocol-only round trip — no DB writes inside the loop.
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                cmd_tx
                    .send(ConnectionCommand::Fork {
                        fork_point,
                        extensions: fork_launch,
                        reply: reply_tx,
                    })
                    .await
                    .map_err(|_| AcpError::ProcessExited)?;
                let protocol_result = reply_rx
                    .await
                    .map_err(|_| AcpError::protocol("Fork reply channel closed".to_string()))??;
                let forked_session_id = protocol_result.forked_session_id;
                forked = Some(forked_session_id.clone());
                let original_session_id = protocol_result.original_session_id;
                let begins = match &came_back {
                    Some(came_back) => {
                        let copy = came_back.start_in(&forked_session_id).await?;
                        Some((came_back.start.to_string(), copy))
                    }
                    None => None,
                };
                // Forked at an earlier reply. The fork's own history, where it
                // can be read, says the same.
                if let (Some(mirror), Some(item_id)) = (&mirror, left_out) {
                    mirror.truncate(item_id);
                }

                // The re-pointed row is written only while this connection
                // holds its selection write authority (`acp::selection`) —
                // checked and written under the persister lock, so a newer
                // writer cannot bind and save in between.
                let owners = selection.lock().await;
                let write_current = owners
                    .get(&conversation_id)
                    .is_some_and(|owner| owner == &conn_id_for_task);
                let sibling_id = Self::persist_fork_outcome(
                    &db_conn,
                    conversation_id,
                    forked_session_id.clone(),
                    original_session_id.clone(),
                    begins,
                    Some(protocol_result.inherited_selection.to_json()),
                    write_current,
                )
                .await;
                drop(owners);
                let sibling_id = sibling_id?;
                if came_back.is_some() {
                    // The transcript was read before the conversation said
                    // where the fork's part of it begins.
                    state_arc.write().await.fork_writes_session = false;
                    read_again(
                        &conn_id_for_task,
                        mirror.as_deref(),
                        conversation_id,
                        forked_session_id.clone(),
                    )
                    .await;
                }

                // Fork mutates the sidebar in two ways the rest of the system
                // never sees otherwise: the current row's title (`[Fork] …`) and
                // external_id (→ S2) changed, and a brand-new sibling row now
                // exists (external_id S1, PendingReview). Broadcast both on
                // `conversation://changed` so every other client converges in
                // real time instead of waiting for a manual refresh. A forked
                // ask's sibling hangs off the same conversation, whose
                // `child_count` (its sidebar chevron) just grew — re-broadcast
                // it too.
                crate::commands::conversation_ops::emit_conversation_upsert(
                    &emitter,
                    &db_conn,
                    conversation_id,
                )
                .await;
                crate::commands::conversation_ops::emit_conversation_upsert(
                    &emitter, &db_conn, sibling_id,
                )
                .await;
                if let Ok(sibling) =
                    crate::db::service::conversation_service::get_by_id(&db_conn, sibling_id)
                        .await
                {
                    if let Some(parent_id) = sibling.parent_id {
                        crate::commands::conversation_ops::emit_conversation_upsert(
                            &emitter, &db_conn, parent_id,
                        )
                        .await;
                    }
                }

                Ok(ForkResultInfo {
                    forked_session_id,
                    original_session_id,
                    sibling_conversation_id: sibling_id,
                })
            }
            .await;
            // Surface failures even when the caller is gone (the detached task's
            // Result would otherwise be dropped silently).
            if let Err(ref e) = outcome {
                tracing::error!(target: "codeg_lib::acp::manager", "[ACP][ERROR] fork persistence failed (conn={conn_id_for_task}): {e}");
                if let Some(session_id) = forked.filter(|_| came_back.is_some()) {
                    // Given up: the conversation is in the session it was in,
                    // which its next connection opens. This one has left it.
                    manager.give_up_fork(&conn_id_for_task, &session_id);
                    let _ = manager.let_go(&conn_id_for_task).await;
                } else {
                    state_arc.write().await.fork_writes_session = false;
                }
            }
            outcome
        });

        match handle.await {
            Ok(result) => result,
            Err(join_err) => {
                tracing::error!(target: "codeg_lib::acp::manager", 
                    "[ACP][ERROR] fork persistence task did not complete (conn={conn_id}): \
                     {join_err}"
                );
                Err(AcpError::protocol(format!(
                    "fork persistence task did not complete: {join_err}"
                )))
            }
        }
    }

    /// Persist the two-row fork layout: re-point the current row at S2 under a
    /// locked `[Fork]` title prefix, and INSERT a sibling row preserving the
    /// pre-fork (S1) history at `PendingReview`, which inherits the original's
    /// title lock. Returns the sibling row id.
    ///
    /// Both titles outlive the per-turn auto-title backfill by design: neither
    /// the user's own name nor codeg's `[Fork] ` marker exists in the session
    /// file the backfill re-parses, so an unlocked row would silently revert to
    /// the parsed title on its next detail load.
    ///
    /// Both rows have the moves the conversation made (`fork_moves`): without
    /// them the sibling would show the last of its sessions only.
    ///
    /// Factored out of [`fork_session`] so the cancellation-shielded task body
    /// stays readable. Everything runs in one transaction so a mid-sequence
    /// failure can't leak: if INSERT fails we don't re-point the current row at
    /// S2 (it stays bound to S1; the lifecycle subscriber's eventual
    /// `SessionStarted{S2}` write would still occur, but the user-visible row
    /// layout stays consistent until then). If the current-row UPDATE fails we
    /// never insert a sibling — no orphan.
    ///
    /// The transaction is deliberately WRITE-FIRST. SeaORM's SQLite backend
    /// always opens a transaction with a plain (deferred) `BEGIN` — access mode
    /// isn't configurable per-transaction for SQLite — so a transaction that
    /// LED with the `SELECT` of the current row would take a read snapshot
    /// first; if any other pooled connection commits a write before this
    /// transaction's later UPDATE (routine under this app's concurrent
    /// multi-conversation load), SQLite can't promote that now-stale snapshot
    /// to a writer and fails the whole transaction with `SQLITE_BUSY_SNAPSHOT`
    /// (code 517) — surfaced to the user as "database is locked" even though
    /// nothing was actually deadlocked, and NOT retried by `busy_timeout` (that
    /// only covers ordinary lock contention). So the FIRST statement is a write
    /// (bump `updated_at`, which we want anyway and which claims the writer
    /// lock), and only THEN do we read the row. Reading under the held write
    /// lock has a second payoff: because no other writer can interpose between
    /// the read and the UPDATE/INSERT, the title/metadata we derive can't be a
    /// stale snapshot that a concurrent rename/soft-delete already superseded —
    /// the fork observes the latest committed row and never clobbers a newer
    /// title or forks from stale routing.
    ///
    /// The claim write is filtered on `deleted_at IS NULL` (the codebase-wide
    /// "live row" predicate). Forking a soft-deleted conversation would
    /// otherwise resurrect it as a fresh, visible sibling (`deleted_at = None`),
    /// so a claim that matches no LIVE row is treated as not-found and the whole
    /// fork aborts without writing anything.
    async fn persist_fork_outcome(
        db_conn: &DatabaseConnection,
        conversation_id: i32,
        forked_session_id: String,
        original_session_id: String,
        // For a conversation that came back to its agent (`CameBack`): the
        // item it did at, and that item's copy in the forked session.
        begins: Option<(String, String)>,
        // The selection the fork actually inherited (JSON
        // `ConversationSelection`), read in the connection loop. The sibling
        // always gets it — whichever path created it — and the re-pointed row
        // gets it when `write_current` (the connection owns its selection).
        inherited_selection: Option<String>,
        write_current: bool,
    ) -> Result<i32, AcpError> {
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait, QueryFilter};

        db_conn
            .transaction::<_, i32, sea_orm::DbErr>(|txn| {
                Box::pin(async move {
                    let now = chrono::Utc::now();

                    // WRITE FIRST — see the fn doc. Bumping `updated_at` is the
                    // transaction's opening statement so SQLite acquires the
                    // writer lock immediately instead of taking a deferred read
                    // snapshot it would later have to (and might fail to)
                    // promote. Filtered on `deleted_at IS NULL` so a soft-deleted
                    // conversation can't be forked back into a live sibling;
                    // `rows_affected == 0` means the row is gone OR deleted.
                    let claimed = conversation::Entity::update_many()
                        .col_expr(conversation::Column::UpdatedAt, Expr::value(now))
                        .filter(conversation::Column::Id.eq(conversation_id))
                        .filter(conversation::Column::DeletedAt.is_null())
                        .exec(txn)
                        .await?;
                    if claimed.rows_affected == 0 {
                        return Err(sea_orm::DbErr::Custom(format!(
                            "conversation {conversation_id} not found or already deleted"
                        )));
                    }

                    // Read UNDER the write lock: this SELECT sees the latest
                    // committed state and no other writer can interpose before
                    // this transaction finishes, so the derived title/metadata
                    // below can't be superseded by a concurrent rename/delete.
                    // The successful live-row claim above guarantees this returns
                    // Some; the `ok_or_else` is defensive.
                    let current = conversation::Entity::find_by_id(conversation_id)
                        .one(txn)
                        .await?
                        .ok_or_else(|| {
                            sea_orm::DbErr::Custom(format!(
                                "conversation {conversation_id} not found"
                            ))
                        })?;

                    // Strip any `[Fork]` prefix tolerantly (matches the prior
                    // frontend regex `/^\[Fork]\s*/g` behaviour for both spaced
                    // and no-space variants). None title stays None.
                    let clean_title: Option<String> = current.title.as_ref().map(|t| {
                        t.strip_prefix("[Fork]")
                            .map(str::trim_start)
                            .unwrap_or(t.as_str())
                            .to_string()
                    });

                    let folder_id = current.folder_id;
                    let agent_type_str = current.agent_type.clone();
                    let git_branch = current.git_branch.clone();
                    // The lock rides along with the title it protects: the
                    // sibling holds the pre-fork history of the very row the
                    // user renamed, so a hand-picked name has to stay locked
                    // there too. Born unlocked, the sibling's first detail load
                    // re-parses S1 and lets `refresh_auto_title` adopt the
                    // session-file title — the rename silently reverting on the
                    // conversation the fork was supposed to leave untouched.
                    // Inheriting (not forcing) keeps an auto-titled sibling
                    // eligible for later backfills.
                    let title_locked = current.title_locked;
                    // The sibling keeps the original's sidebar routing (a forked
                    // chat conversation must stay in the Chat group, a forked
                    // ask or check under the same conversation). `Delegate` is
                    // unreachable here — children are never forked from the
                    // UI — but a delegation is one tool call of its parent's,
                    // which the sibling is not, so it degrades to a root
                    // `Regular`.
                    let (sibling_kind, sibling_parent_id) = match current.kind {
                        ConversationKind::Delegate => (ConversationKind::Regular, None),
                        ConversationKind::Ask => (ConversationKind::Ask, current.parent_id),
                        ConversationKind::Check => (ConversationKind::Check, current.parent_id),
                        ref kind => (kind.clone(), None),
                    };
                    // The pre-fork history was started where the original was.
                    let source = current.source.clone();
                    // ...and was recorded in the directory the original
                    // remembers as its origin (a worktree it was re-parented
                    // out of, the scratch dir of a chat it was moved out of).
                    // The stale-id history fallback matches on it, so the
                    // sibling must carry it too.
                    let origin_cwd = current.origin_cwd.clone();
                    // ...and ran on the original's agent instance, whose home
                    // holds S1; its pin rides along with it.
                    let agent_instance = current.agent_instance.clone();
                    let instance_pinned = current.instance_pinned;
                    // A turn that was cut off is one of S1's: the offer to
                    // continue it stays there.
                    let cut_off_at = current.cut_off_at;
                    let background_work = cut_off_at.and(current.background_work.clone());
                    let turn_failed = current.turn_failed;

                    // UPDATE current row → S2. Writing external_id explicitly
                    // here closes the race against `refreshConversations()`
                    // after this fn returns; the lifecycle subscriber's later
                    // SessionStarted{S2} write is an idempotent no-op.
                    let mut active: conversation::ActiveModel = current.into();
                    if let Some(ref clean) = clean_title {
                        active.title = Set(Some(format!("[Fork] {clean}")));
                        // ...and lock it. The `[Fork] ` marker is codeg's own —
                        // no parser derives it from a transcript — so on an
                        // unlocked row it survives only until the next detail
                        // load, where the auto-title backfill adopts the
                        // session-file title and the two rows this fork just
                        // created end up wearing the SAME name. Forking is a
                        // deliberate user action on a conversation the user
                        // named (or accepted the name of), so treating the
                        // result as user-set is honest; the cost is that the
                        // forked row stops tracking the session file's title,
                        // exactly as a rename would. A titleless row writes no
                        // title here and stays unlocked, so the backfill can
                        // still give it its first name.
                        active.title_locked = Set(true);
                    }
                    active.external_id = Set(Some(forked_session_id.clone()));
                    active.updated_at = Set(now);
                    active.cut_off_at = Set(None);
                    active.background_work = Set(None);
                    if write_current && inherited_selection.is_some() {
                        active.selector_state = Set(inherited_selection.clone());
                    }
                    active.update(txn).await?;

                    let copy_of = |start: &str| {
                        let begins = begins.as_ref().filter(|(of, _)| of == start);
                        begins.map(|(_, copy)| copy.clone())
                    };
                    let forked = ForkedSession {
                        conversation_id,
                        session_id: &forked_session_id,
                        item: &copy_of,
                    };
                    let not_copied = |e: DbError| sea_orm::DbErr::Custom(e.to_string());

                    // The lifecycle subscriber may have got here first. Its
                    // `SessionStarted{S2}` handler now runs the guarded
                    // `bind_external_id`, which preserves S1 on its own row
                    // when nothing else holds it — and that race is real, not
                    // theoretical: the fork reply is sent to us BEFORE
                    // `handle_fork_or_exit` emits `SessionStarted{S2}` (see
                    // `acp::connection`), so this detached persistence task and
                    // the lifecycle worker run concurrently from that point.
                    //
                    // Inserting a second S1 row would not merely duplicate it:
                    // `idx_conversation_external_agent` admits one row per
                    // session on an account, so the INSERT would fail and roll
                    // back the whole fork. Adopt whatever already holds S1
                    // instead and return ITS id — the caller feeds that straight
                    // into `ForkResultInfo.sibling_conversation_id` and the
                    // sidebar upsert, both of which must name a real row.
                    if let Some(existing) = conversation::Entity::find()
                        .filter(conversation_service::holds_session_on(
                            &original_session_id,
                            &agent_type_str,
                            agent_instance.as_deref(),
                        ))
                        .filter(conversation::Column::Id.ne(conversation_id))
                        .filter(conversation::Column::DeletedAt.is_null())
                        .one(txn)
                        .await?
                    {
                        // Adopted sibling: it copied whatever the column held
                        // when the lifecycle path split it off, which may
                        // predate the last pick — give it what the fork
                        // really inherited.
                        if let Some(sel) = inherited_selection.clone() {
                            conversation::Entity::update_many()
                                .col_expr(conversation::Column::SelectorState, Expr::value(sel))
                                .filter(conversation::Column::Id.eq(existing.id))
                                .exec(txn)
                                .await?;
                        }
                        // So did the text of S1, before the row had moves.
                        let label =
                            conversation_search_service::current_label(txn, existing.id).await?;
                        copy_moves_for_fork(txn, conversation_id, existing.id, &forked)
                            .await
                            .map_err(not_copied)?;
                        conversation_search_service::relabel(txn, existing.id, &label).await?;
                        return Ok(existing.id);
                    }

                    // INSERT sibling row preserving pre-fork (S1) history.
                    // PendingReview because no live agent is attached to S1.
                    let sibling = conversation::ActiveModel {
                        id: NotSet,
                        folder_id: Set(folder_id),
                        title: Set(clean_title),
                        title_locked: Set(title_locked),
                        agent_type: Set(agent_type_str),
                        status: Set(ConversationStatus::PendingReview),
                        kind: Set(sibling_kind),
                        model: Set(None),
                        git_branch: Set(git_branch),
                        external_id: Set(Some(original_session_id.clone())),
                        parent_id: Set(sibling_parent_id),
                        parent_tool_use_id: Set(None),
                        delegation_call_id: Set(None),
                        message_count: Set(0),
                        created_at: Set(now),
                        updated_at: Set(now),
                        deleted_at: Set(None),
                        pinned_at: Set(None),
                        origin_cwd: Set(origin_cwd),
                        assistant_id: Set(None),
                        assistant_snapshot: Set(None),
                        bot_uid: Set(None),
                        source: Set(source),
                        selector_state: Set(inherited_selection.clone()),
                        turn_ended_at: Set(None),
                        read_through_at: Set(None),
                        agent_instance: Set(agent_instance),
                        instance_pinned: Set(instance_pinned),
                        cut_off_at: Set(cut_off_at),
                        background_work: Set(background_work),
                        turn_failed: Set(turn_failed),
                    };
                    let inserted = sibling.insert(txn).await?;
                    copy_moves_for_fork(txn, conversation_id, inserted.id, &forked)
                        .await
                        .map_err(not_copied)?;
                    // The sibling keeps the pre-fork history under the
                    // original's name, so it keeps the original's tags too —
                    // without them the user's tagging would appear to have
                    // fallen off the conversation they forked FROM.
                    crate::db::service::conversation_tag_service::copy_conversation_tags(
                        txn,
                        conversation_id,
                        inserted.id,
                    )
                    .await?;
                    // Its text is found where its history now is.
                    conversation_search_service::move_text(txn, conversation_id, inserted.id)
                        .await?;
                    Ok(inserted.id)
                })
            })
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))
    }

    /// End a connection for good: the work of its conversation is over, and
    /// with it that of the agents it started, whether they are open or not.
    #[codeg_macros::boxed_async]
    pub async fn disconnect(&self, conn_id: &str) -> Result<(), AcpError> {
        if let (Some(collab), Some(id)) = (self.collab(), self.conversation_on(conn_id).await) {
            collab.work_is_over(id).await;
        }
        self.let_go(conn_id).await
    }

    /// End a connection, whatever it is at. The conversation may be opened
    /// again, and the agents it started go on.
    #[codeg_macros::boxed_async]
    pub async fn let_go(&self, conn_id: &str) -> Result<(), AcpError> {
        self.remove_connection(conn_id, None, true)
            .await
            .map(|_| ())
    }

    /// Passive releases recheck the authoritative state while removing the
    /// entry. A client can be one background frame behind, and a selected
    /// sweep victim can have received a prompt in the meantime.
    pub async fn release_idle(
        &self,
        conn_id: &str,
        deadline: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, AcpError> {
        self.remove_connection(conn_id, Some(deadline), true).await
    }

    /// [`Self::release_idle`] for a connection whose source was removed: a job
    /// that only waits for its time doesn't keep it, or it would go on with a
    /// login the user took away.
    pub async fn release_removed(&self, conn_id: &str) -> Result<bool, AcpError> {
        self.remove_connection(conn_id, Some(chrono::Utc::now()), false)
            .await
    }

    /// `for_jobs`: a scheduled job counts as work too.
    async fn remove_connection(
        &self,
        conn_id: &str,
        idle_before: Option<chrono::DateTime<chrono::Utc>>,
        for_jobs: bool,
    ) -> Result<bool, AcpError> {
        let removed = {
            // The map lock is held ACROSS the handoff into `draining`, and
            // readers take it in the same order, so an observer can never see
            // the connection in neither place.
            let mut connections = self.connections.lock().await;
            if let (Some(deadline), Some(conn)) = (idle_before, connections.get(conn_id)) {
                let Ok(state) = conn.state.try_read() else {
                    return Ok(false);
                };
                // Closing an unclaimed tab may still cancel an unused handshake.
                // A sweep selects connected sessions first and also rechecks
                // its original inactivity deadline below.
                let works = state.status == ConnectionStatus::Prompting
                    || hosted::turn_in_flight(&state);
                if (works && !only_asks(&state))
                    || state.last_activity_at > deadline
                    || teardown_blocker(&state, chrono::Utc::now())
                        .is_some_and(|busy| for_jobs || busy != ConnectionBusy::ScheduledJob)
                {
                    return Ok(false);
                }
            }
            let removed = connections.remove(conn_id);
            if let Some(conn) = &removed {
                self.park_draining(conn).await;
            }
            removed
        };
        if let Some(conn) = removed {
            self.standby.lock().await.remove_by_connection_id(conn_id);
            tracing::info!(target: "codeg_lib::acp::manager", "[ACP] disconnect connection={}", conn_id);
            // A dying process may never report its turn's end.
            crate::agent_turn_files::end_turn(conn_id, false, std::time::SystemTime::now());
            // What prompt admission kept for this connection alone (plan
            // §7.3): its pulled notes' payloads, its unbound handles.
            crate::acp::prompt_admission::forget_connection(conn_id);
            // First: a connection still in its handshake is not reading
            // `cmd_tx`, and a full channel would hold the send below until it
            // did. Cancelled, it stops and drops the receiver instead.
            conn.handshake.cancel();
            let _ = conn.cmd_tx.send(ConnectionCommand::Disconnect).await;
            Ok(true)
        } else {
            Err(AcpError::ConnectionNotFound(conn_id.into()))
        }
    }

    /// Wait until no connection that was disconnected is still closing the
    /// native session `session_id`: an agent refuses a second writer on it, or
    /// lets both write. Bounded ([`CLOSING_WAIT`]).
    async fn wait_until_let_go(&self, session_id: &str) {
        let closing: Vec<_> = {
            let mut draining = self.draining.lock().await;
            prune_reaped(&mut draining);
            draining
                .iter()
                .filter_map(|child| hosted::of(child.hosted.as_deref()?))
                .collect()
        };
        let let_go = async {
            for connection in &closing {
                if connection.is_on(session_id).await {
                    connection.ended().await;
                }
            }
        };
        if tokio::time::timeout(CLOSING_WAIT, let_go).await.is_err() {
            tracing::warn!(target: "codeg_lib::acp::manager",
                "[ACP] session {session_id} is opened again while the connection it was on still closes"
            );
        }
    }

    /// Remember a connection's child until it is provably finished. Call while
    /// holding the connections lock, immediately after removing the entry.
    async fn park_draining(&self, conn: &AgentConnection) {
        let mut draining = self.draining.lock().await;
        prune_reaped(&mut draining);
        draining.push(DrainingChild {
            agent: conn.agent_type,
            source: conn.instance().clone(),
            pid: conn.child_pid.clone(),
            hosted: hosted::of(&conn.id).map(|_| conn.id.clone()),
            parked_at: std::time::Instant::now(),
        });
    }

    /// Every agent that could still be writing to its own files: connected or
    /// prompting, plus any whose connection is gone but whose process is not.
    ///
    /// Taken under the connections lock so the `disconnect` handoff into
    /// `draining` is atomic from here — otherwise a restore could look between
    /// the two and conclude nothing is running.
    #[codeg_macros::boxed_async]
    pub async fn live_or_draining_agent_names(&self) -> Vec<String> {
        let connections = self.connections.lock().await;
        let mut names = Vec::new();
        for connection in connections.values() {
            let state = connection.state.read().await;
            if matches!(
                state.status,
                ConnectionStatus::Connecting
                    | ConnectionStatus::Connected
                    | ConnectionStatus::Prompting
            ) {
                names.push(connection.agent_type.to_string());
            }
        }
        let mut draining = self.draining.lock().await;
        prune_reaped(&mut draining);
        names.extend(draining.iter().map(|c| c.agent.to_string()));
        names.sort();
        names.dedup();
        names
    }

    /// Probe an agent for the modes / config_options it advertises on a fresh
    /// session, then immediately disconnect. An agent with `session/options` is
    /// asked without opening one, unless a preference has to be applied first
    /// (`connection::show_options_without_a_session`), and one that saves a
    /// session by opening it is made to forget this one
    /// (`AcpDialect::discard_session`). The probe runs with
    /// `EventEmitter::Noop` so no event reaches the desktop webview, the
    /// global `WebEventBroadcaster`, or the `InternalEventBus` — the events
    /// land only in this probe connection's own (unsubscribed) per-connection
    /// stream and in its `SessionState` (which is the read source here).
    ///
    /// Used by the delegation-settings UI to enumerate the options the user
    /// can override, with the guarantee that what the UI shows is exactly
    /// what `codeg-mcp` will pass through to `session/set_config_option`
    /// when a delegation actually fires.
    ///
    /// `preferred_config_values` are applied on the probe session before the
    /// snapshot is read, exactly as a real launch would apply them: an agent
    /// that derives one option's choices from another's value (opencode
    /// re-lists `effort` per selected model) then answers for the user's
    /// selection instead of its own default. A value the agent rejects is
    /// logged and skipped — the snapshot still comes back. Each applied
    /// option itself still reports the agent's own pick as its current value
    /// (see [`report_agent_chosen_values`]).
    ///
    /// Returns `Ok(snapshot)` even when the agent advertises no options
    /// (empty `config_options`, `None` modes) — that's a valid outcome the
    /// UI can render as "this agent has nothing to configure."
    ///
    /// The probe runs on `launch`'s instance, with that launch.
    pub async fn probe_agent_options(
        &self,
        working_dir: Option<String>,
        launch: ResolvedLaunch,
        preferred_config_values: BTreeMap<String, String>,
    ) -> Result<AgentOptionsSnapshot, AcpError> {
        let instance = launch.instance.clone();
        let agent_type = instance.kind();
        // Owner window label is informational only (used for
        // disconnect_by_owner_window), but worth being explicit so a probe
        // connection that somehow leaks past the disconnect below is easy to
        // identify in logs / debug snapshots.
        let owner_window = crate::acp::connection::PROBE_OWNER.to_string();
        // Serialize concurrent probes for the same agent_type. Rapid tab
        // switching in the settings UI would otherwise fan out one real
        // CLI process per click — each one running up to 60s. The mutex
        // bounds this to one in-flight probe per agent type; different
        // agent_types still probe in parallel.
        //
        // The outer `probe_locks` guard MUST be dropped BEFORE the
        // `.lock_owned().await` on the per-agent mutex. If we held it
        // across the await, a probe queued behind another for the SAME
        // agent_type would keep the outer map locked, blocking probes
        // for every OTHER agent_type too — silently turning the
        // per-agent serialization into a global one.
        let per_agent_lock: Arc<tokio::sync::Mutex<()>> = {
            let mut locks = self.probe_locks.lock().await;
            locks
                .entry(agent_type)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _probe_guard = per_agent_lock.lock_owned().await;
        let requested = preferred_config_values.clone();
        let conn_id = self
            .spawn_agent(
                crate::acp::ext_launch::LaunchPurpose::Probe,
                instance,
                working_dir,
                None, // brand-new session — no resume
                launch,
                owner_window,
                EventEmitter::Noop,
                None,
                preferred_config_values,
            )
            .await?;

        // Hold an `Arc<RwLock<SessionState>>` alongside the manager's own
        // entry so the state survives even if the connection task cleans
        // up its map slot mid-handshake. Without this, an agent that
        // errors during Initialize would trigger cleanup before the
        // probe's poll loop sees the `AcpEvent::Error` payload, and
        // `wait_for_session_options` would surface the unhelpful
        // `ConnectionNotFound` instead of the agent's own error text.
        let state_arc = self.get_state(&conn_id).await;

        // Generous timeout because some agents (Gemini in particular) take
        // 8-10s just to answer Initialize before session/new can even start;
        // a tight cap here would consistently return an empty snapshot and
        // make the settings UI claim those agents have nothing to configure.
        // Matches the per-step Initialize timeout in `acp::connection`.
        let probe_timeout = Duration::from_secs(60);
        let raw_snapshot = self.wait_for_session_options(&conn_id, probe_timeout).await;

        // If the wait errored, prefer the agent's own captured error
        // message over the generic ProbeTimedOut / ConnectionNotFound —
        // an agent that died on Initialize already explained why.
        let snapshot = match raw_snapshot {
            Ok(s) => {
                let (pinned, asserted, agent_chosen) = match state_arc.as_ref() {
                    Some(state) => {
                        let guard = state.read().await;
                        (
                            guard.env_pinned_config_option_ids.clone(),
                            guard.asserted_config_values.clone(),
                            guard.agent_chosen_config_values.clone(),
                        )
                    }
                    None => (Vec::new(), BTreeMap::new(), BTreeMap::new()),
                };
                Ok(finish_probe_snapshot(
                    s,
                    agent_type,
                    &pinned,
                    &requested,
                    &asserted,
                    &agent_chosen,
                ))
            }
            Err(wait_err) => {
                let captured = if let Some(state) = state_arc.as_ref() {
                    state.read().await.last_error.clone()
                } else {
                    None
                };
                Err(match captured {
                    Some(err) => AcpError::protocol(err.message),
                    None => wait_err,
                })
            }
        };

        // Always disconnect — including on Err — so a failed probe doesn't
        // leak an agent process. Ignore disconnect errors (best-effort
        // cleanup; the agent will exit when its stdio is dropped anyway).
        let _ = self.disconnect(&conn_id).await;
        snapshot
    }

    /// Poll a connection's `SessionState` until the agent signals it has
    /// finished publishing its initial selectors (`SelectorsReady`), then
    /// give a small grace window for any tightly-following follow-up updates
    /// before snapshotting. Waiting on `selectors_ready` — not just
    /// `config_options.is_some()` — matters because some agents emit an
    /// empty `SessionConfigOptions` first and then push the real options
    /// in a subsequent update; returning on the first `Some(vec![])` would
    /// race ahead of those updates and report the agent as having nothing
    /// to configure.
    ///
    /// The `SessionConfigOptions` / `SelectorsReady` ACP events populate
    /// `SessionState` via `apply_event` regardless of which `EventEmitter`
    /// variant the connection uses — that's why the probe can rely on
    /// `Noop` and still observe the values here.
    ///
    /// Returns `AcpError::ProbeTimedOut` when the timeout elapses without
    /// `selectors_ready` ever flipping to `true`. Distinguishing that case
    /// from a clean "ready with no options" snapshot lets the UI tell the
    /// user "the agent never published its options — retry" instead of
    /// silently claiming the agent has nothing to configure.
    pub(crate) async fn wait_for_session_options(
        &self,
        conn_id: &str,
        timeout: Duration,
    ) -> Result<AgentOptionsSnapshot, AcpError> {
        let start = std::time::Instant::now();
        let poll_interval = Duration::from_millis(50);
        // Grace window between `selectors_ready` flipping true and the
        // snapshot we return. Lets a stragging `ConfigOptionUpdate` that
        // an agent emits in the same tick land before we read.
        let grace_period = Duration::from_millis(500);
        let mut selectors_ready_at: Option<std::time::Instant> = None;
        let hosted = hosted::of(conn_id);
        loop {
            // A hosted session opens with its options, and its commands may
            // follow: the same grace.
            if let Some(snapshot) = hosted
                .as_ref()
                .filter(|hosted| hosted.is_open())
                .and_then(|hosted| hosted.options_snapshot())
            {
                let ready_at = *selectors_ready_at.get_or_insert_with(std::time::Instant::now);
                if ready_at.elapsed() >= grace_period {
                    return Ok(snapshot);
                }
            }
            let (
                config_options,
                modes,
                available_commands,
                prompt_capabilities,
                selectors_ready,
            ) = {
                let conns = self.connections.lock().await;
                let conn = conns
                    .get(conn_id)
                    .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
                let s = conn.state.read().await;
                (
                    s.config_options.clone(),
                    s.modes.clone(),
                    s.available_commands.clone(),
                    s.prompt_capabilities
                        .as_ref()
                        .map(|_| prompt_capabilities_info(&session_capabilities(&s))),
                    s.selectors_ready,
                )
            };
            if selectors_ready {
                let ready_at = *selectors_ready_at.get_or_insert_with(std::time::Instant::now);
                if ready_at.elapsed() >= grace_period {
                    // Commands ride along from the same probe session (the grace
                    // window lets a late `available_commands` land before we read).
                    return Ok(AgentOptionsSnapshot {
                        modes,
                        config_options: config_options.unwrap_or_default(),
                        available_commands,
                        prompt_capabilities,
                        // Filled by the probe, against this same snapshot.
                        unapplied_config_ids: Vec::new(),
                    });
                }
            }
            if start.elapsed() >= timeout {
                return Err(AcpError::ProbeTimedOut);
            }
            tokio::time::sleep(poll_interval).await;
        }
    }

    #[codeg_macros::boxed_async]
    pub async fn disconnect_by_owner_window(&self, owner_window_label: &str) -> usize {
        let (cmd_txs, closed_ids, closed_states) = {
            let mut connections = self.connections.lock().await;
            let ids: Vec<String> = connections
                .iter()
                .filter_map(|(id, conn)| {
                    if conn.owner_window_label == owner_window_label {
                        Some(id.clone())
                    } else {
                        None
                    }
                })
                .collect();

            let mut txs = Vec::with_capacity(ids.len());
            let mut states = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(conn) = connections.remove(id) {
                    crate::agent_turn_files::end_turn(id, false, std::time::SystemTime::now());
                    crate::acp::prompt_admission::forget_connection(id);
                    // Same handoff as `disconnect`: closing a window leaves
                    // the agents exiting, not exited.
                    self.park_draining(&conn).await;
                    conn.handshake.cancel();
                    txs.push(conn.cmd_tx);
                    states.push((id.clone(), conn.agent_type, conn.state));
                }
            }
            (txs, ids, states)
        };

        let disconnected = cmd_txs.len();
        let removed_standby: Vec<StandbyEntry> = {
            let mut pool = self.standby.lock().await;
            closed_ids
                .iter()
                .filter_map(|id| pool.remove_by_connection_id(id))
                .collect()
        };
        let cleanup_targets =
            collect_antigravity_standby_cleanups(&closed_states, &removed_standby).await;
        for cmd_tx in cmd_txs {
            let _ = cmd_tx.send(ConnectionCommand::Disconnect).await;
        }
        if !cleanup_targets.is_empty() {
            schedule_antigravity_zero_step_cleanup(cleanup_targets);
        }
        tracing::info!(target: "codeg_lib::acp::manager", 
            "[ACP] disconnect by owner window owner_window={} count={}",
            owner_window_label, disconnected
        );
        disconnected
    }

    /// End every live connection bound to `conversation_id` and report how many
    /// there were. Called when the conversation is deleted: that is the user
    /// saying they are done with it, so the agent working on it goes too —
    /// including one a closed tab deliberately left running because it still
    /// had work in flight (a background task, Remote Control), which nothing
    /// could otherwise reach again. Covers every client, not only the one that
    /// deleted it.
    #[codeg_macros::boxed_async]
    pub async fn disconnect_by_conversation_id(&self, conversation_id: i32) -> usize {
        // First, and by the database: what it started may be open while it
        // isn't.
        if let Some(collab) = self.collab() {
            collab.deleting(conversation_id).await;
        }
        // Read each state after letting go of the map, as `connections_of_cli_run`
        // does: never wait on a state lock while holding the map lock.
        let all: Vec<_> = {
            let conns = self.connections.lock().await;
            conns
                .iter()
                .map(|(id, conn)| (id.clone(), conn.state.clone()))
                .collect()
        };
        let mut disconnected = 0;
        for (id, state) in all {
            if state.read().await.known_conversation_id() != Some(conversation_id) {
                continue;
            }
            if self.let_go(&id).await.is_ok() {
                disconnected += 1;
            }
        }
        if disconnected > 0 {
            tracing::info!(target: "codeg_lib::acp::manager", 
                "[ACP] disconnect by deleted conversation conversation_id={} count={}",
                conversation_id,
                disconnected
            );
        }
        disconnected
    }

    /// End every live connection running on `source` and report how many there
    /// were, not returning until their processes — the ones just ended
    /// AND any it already had exiting — have been put past running, as far as
    /// the OS lets that be established ([`kill_tree_and_wait`] is precise about
    /// where that stops).
    ///
    /// For signing a source out: an agent may keep its login in memory. An
    /// Antigravity process caches its OAuth credentials in memory and writes
    /// them back to the keychain (or token file) on every silent refresh,
    /// behind a lock that is per-PROCESS. So a connection still running while
    /// the credential is cleared will, at its next token expiry, helpfully
    /// restore the account the user just signed out of — or overwrite the one
    /// they signed in as afterwards.
    ///
    /// That is why this borrows [`Self::disconnect_all`]'s shape rather than
    /// [`Self::disconnect_by_owner_window`]'s, despite reading like the latter.
    /// The caller needs "those processes are gone", not "those processes were
    /// asked to go", and it differs from the shutdown backstop in the two ways
    /// that follow from exactly that:
    ///
    /// - It sweeps the `draining` list, not just the map. A connection an
    ///   earlier `disconnect` (or a closed window) already removed is invisible
    ///   in the map while its process is still exiting — and that process holds
    ///   the same in-memory credential. Only `draining` knows about it, and
    ///   nothing else would ever kill it.
    /// - It waits for each process to be past acting, escalating to `SIGKILL`;
    ///   see [`kill_tree_and_wait`] for what that does and does not establish.
    ///   `kill_tree` on its own returns as soon as `SIGTERM` is delivered, and
    ///   `SIGTERM` can be caught or ignored, so its return says nothing about
    ///   whether the agent is still there to write the credential back.
    ///
    /// Everything `disconnect_all` says about `try_send`, about sleeping the
    /// WHOLE grace window, and about loading each pid only afterwards applies
    /// verbatim. In particular the pid must not be read early: a connection
    /// still `Connecting` reads zero now and publishes a live pid moments later,
    /// and that is exactly the child that would go on to rewrite the credential.
    ///
    /// The return value counts the LIVE connections ended, not the processes
    /// swept — a drainer was disconnected by whoever parked it, and counting it
    /// again here would report a teardown that did not happen. A pid the sweep
    /// could not settle is logged, not raised. On unix that means `kill(2)`
    /// answered something other than `ESRCH` — in practice `EPERM`, i.e. that
    /// pid is not ours to signal, which points at a recycled number rather than
    /// a surviving agent, though it does not prove either. Weighed against
    /// refusing to return on it, which would strand the sign-out in exactly the
    /// dead end it exists to undo: the agent restoring a credential costs the
    /// user another press of the button, and never signing out costs them the
    /// account.
    ///
    /// Callers that need no new connection to appear behind them must hold
    /// [`Self::lock_out_new_connections`] BEFORE calling, as `disconnect_all`'s
    /// shutdown caller does by construction.
    pub async fn disconnect_source(&self, source: &AgentInstanceId) -> usize {
        // Clear standby metadata for this source before tearing down its
        // connections (the processes themselves live in `self.connections` and
        // are torn down + swept below).
        let removed_standby = self.standby.lock().await.take_by_source(source);
        // What they started, of whatever kind, ends with them.
        let on: Vec<String> = {
            let connections = self.connections.lock().await;
            let of_source = connections.iter().filter(|(_, conn)| conn.instance() == source);
            of_source.map(|(id, _)| id.clone()).collect()
        };
        for conn_id in on {
            if let (Some(collab), Some(id)) = (self.collab(), self.conversation_on(&conn_id).await)
            {
                collab.work_is_over(id).await;
            }
        }
        let (cmd_txs, removed_states) = {
            let mut connections = self.connections.lock().await;
            let ids: Vec<String> = connections
                .iter()
                .filter(|(_, conn)| conn.instance() == source)
                .map(|(id, _)| id.clone())
                .collect();

            let mut txs = Vec::with_capacity(ids.len());
            let mut states = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(conn) = connections.remove(&id) {
                    crate::agent_turn_files::end_turn(&id, false, std::time::SystemTime::now());
                    crate::acp::prompt_admission::forget_connection(&id);
                    // Same handoff as every other teardown: the entry goes
                    // immediately, so the child is parked as draining to stay
                    // visible while it exits — and, here, to be swept below.
                    self.park_draining(&conn).await;
                    conn.handshake.cancel();
                    txs.push(conn.cmd_tx);
                    states.push((id, conn.agent_type, conn.state));
                }
            }
            (txs, states)
        };

        let cleanup_targets = if source.kind() == AgentType::Antigravity {
            collect_antigravity_standby_cleanups(&removed_states, &removed_standby).await
        } else {
            Vec::new()
        };

        let disconnected = cmd_txs.len();
        for cmd_tx in &cmd_txs {
            let _ = cmd_tx.try_send(ConnectionCommand::Disconnect);
        }
        tracing::info!(target: "codeg_lib::acp::manager", 
            "[ACP] disconnect source={source} count={disconnected}"
        );

        // Every child that could still be running on this source: the ones just
        // parked above AND the ones an earlier teardown left draining. Cells,
        // not pids — each pid is loaded at the last possible moment, inside the
        // sweep.
        let pid_cells: Vec<Arc<std::sync::atomic::AtomicU32>> = {
            let mut draining = self.draining.lock().await;
            prune_reaped(&mut draining);
            draining
                .iter()
                .filter(|c| c.source == *source)
                .map(|c| c.pid.clone())
                .collect()
        };
        if pid_cells.is_empty() {
            if !cleanup_targets.is_empty() {
                let _ = tokio::task::spawn_blocking(move || {
                    for (dir, sid) in cleanup_targets {
                        discard_empty_antigravity_session(&dir, &sid);
                    }
                })
                .await;
            }
            return disconnected;
        }

        tokio::time::sleep(DISCONNECT_ALL_GRACE).await;

        match tokio::task::spawn_blocking(move || {
            let unconfirmed = pid_cells
                .iter()
                .filter(|cell| !kill_tree_and_wait(cell))
                .count();
            for (dir, sid) in cleanup_targets {
                discard_empty_antigravity_session(&dir, &sid);
            }
            unconfirmed
        })
        .await
        {
            Ok(0) => {}
            Ok(unconfirmed) => tracing::warn!(target: "codeg_lib::acp::manager", 
                "[ACP] disconnect source={source}: {unconfirmed} process(es) could not be confirmed gone"
            ),
            // Only reachable if the sweep panicked or the runtime is shutting
            // down under it. Nothing to retry against — but it must not pass
            // silently for "everything was confirmed".
            Err(e) => tracing::warn!(target: "codeg_lib::acp::manager", 
                "[ACP] disconnect source={source}: sweep did not finish: {e}"
            ),
        }

        disconnected
    }

    /// Disconnect every connection, then hard-kill any surviving agent process
    /// trees as a shutdown backstop.
    ///
    /// The graceful path (send `Disconnect` → the connection driver thread
    /// breaks its command loop → `run_connection` unwinds →
    /// `driver::process`'s `ChildGuard::drop` runs `kill_tree`) is enough on its own
    /// *when it gets to run*. It doesn't at process exit: `run_connection` is
    /// driven on a dedicated `std::thread` (see `spawn_agent`), and when the
    /// quit handler returns the process terminates those threads
    /// mid-flight — often before the driver reaches `ChildGuard::drop` — so the
    /// agent CLI (and its own children, e.g. MCP servers / a forked `node`) is
    /// reparented and lingers until it independently notices its stdin EOF
    /// (~30s for Claude Code / node).
    ///
    /// So: fire every `Disconnect`, give the graceful path a short grace window,
    /// then synchronously `kill_tree` whatever is still running.
    ///
    /// What the window actually buys is NOT a gentler death for the agent — the
    /// graceful path ends in the same `kill_tree` — it is time for the driver
    /// thread's own post-loop cleanup (token revoke, letting go of questions and
    /// plan approvals), which at quit previously got no time at all.
    ///
    /// Each pid is read from its live cell as late as possible — after the
    /// window, inside the kill loop — never from an up-front snapshot. That is
    /// load-bearing in both directions:
    /// - A connection whose process was reaped during the window has already
    ///   had its cell zeroed by the `on_exit` callback, so the backstop skips it
    ///   instead of `kill_tree`-ing a pid the OS may have recycled onto an
    ///   unrelated process tree. A connection that merely *ended* keeps its pid
    ///   and still gets swept — `ChildGuard::drop` signals without waiting, so
    ///   "the driver returned" is not "the agent is gone".
    /// - A connection whose child spawned *after* quit began (still `Connecting`
    ///   when the map was drained) publishes its pid into the same cell, so the
    ///   backstop still reaches it — an up-front snapshot would read `0` and
    ///   leak exactly the orphan this exists to kill.
    ///
    /// A native driver's CLI has no cell: its driver ends it, over seconds a
    /// quit doesn't have, and the Codex app-server connections share is no
    /// single one's. Those are read from the set of live ones their spawner
    /// keeps (`driver::process::live_pids`), as late and for the same reasons.
    /// They are swept with no connection left, too. One that would go on with a
    /// turn it was killed in gets up to [`DISCONNECT_ALL_ENDS`] more to end it.
    ///
    /// Only processes Codeg spawned (and their descendants) are touched;
    /// `child_pid == 0` (never spawned, already finished, a native driver's, or
    /// a test/viewer entry that owns no process) is skipped.
    ///
    /// The conversations it cuts off in the middle of a turn are marked first
    /// ([`Self::mark_cut_off`]).
    #[codeg_macros::boxed_async]
    pub async fn disconnect_all(&self) -> usize {
        if let Some(collab) = self.collab() {
            collab.leave();
        }
        self.disconnect_all_with(crate::driver::process::live_pids)
            .await
    }

    /// [`Self::disconnect_all`], the native CLIs still running being
    /// `native_pids`. Tests narrow them to their own: the tests around them
    /// run CLIs in the same process.
    async fn disconnect_all_with(
        &self,
        native_pids: impl Fn() -> Vec<u32> + Send + 'static,
    ) -> usize {
        self.mark_cut_off().await;
        let removed_standby = self.standby.lock().await.take_all();
        let (handles, removed_states) = {
            let mut connections = self.connections.lock().await;
            let mut handles = Vec::with_capacity(connections.len());
            let mut states = Vec::with_capacity(connections.len());
            for (id, conn) in connections.drain() {
                crate::agent_turn_files::end_turn(&id, false, std::time::SystemTime::now());
                crate::acp::prompt_admission::forget_connection(&id);
                conn.handshake.cancel();
                handles.push((conn.cmd_tx, conn.child_pid));
                states.push((id, conn.agent_type, conn.state));
            }
            (handles, states)
        };
        let cleanup_targets =
            collect_antigravity_standby_cleanups(&removed_states, &removed_standby).await;
        let disconnected = handles.len();
        // `try_send`, not `send().await`: this is the shutdown path, and the
        // backstop below is only reachable if every send returns. A connection
        // whose command queue is full (32 deep) would otherwise park the whole
        // quit here — precisely the wedged connection whose tree most needs
        // killing. A dropped `Disconnect` just means that connection skips the
        // graceful path and gets hard-killed instead.
        for (cmd_tx, _) in &handles {
            let _ = cmd_tx.try_send(ConnectionCommand::Disconnect);
        }
        tracing::info!(target: "codeg_lib::acp::manager", "[ACP] disconnect_all count={}", disconnected);

        if disconnected == 0 && native_pids().is_empty() {
            if !cleanup_targets.is_empty() {
                let _ = tokio::task::spawn_blocking(move || {
                    for (dir, sid) in cleanup_targets {
                        discard_empty_antigravity_session(&dir, &sid);
                    }
                })
                .await;
            }
            return 0;
        }

        // Grace window: let the drivers unwind and run their own cleanup.
        tokio::time::sleep(DISCONNECT_ALL_GRACE).await;
        crate::driver::process::none_ending(DISCONNECT_ALL_ENDS).await;

        // Backstop: hard-kill whatever is still running. Runs on a blocking
        // thread so the synchronous `kill_tree` doesn't stall the async runtime
        // while a `block_on(disconnect_all())` shutdown caller waits on it.
        let pid_cells: Vec<Arc<std::sync::atomic::AtomicU32>> =
            handles.into_iter().map(|(_, pid)| pid).collect();
        let _ = tokio::task::spawn_blocking(move || {
            let kill = |pid: u32| match crate::process_tree::blocking::kill_tree(pid) {
                Ok(_) => {
                    tracing::info!(target: "codeg_lib::acp::manager",
                        "[ACP] disconnect_all backstop killed process tree pid={pid}"
                    );
                }
                Err(e) => {
                    // The process can still exit between the load and the
                    // kill; that error is expected, not a failure.
                    tracing::debug!(target: "codeg_lib::acp::manager", "[ACP] disconnect_all backstop kill_tree pid={pid}: {e}");
                }
            };
            for cell in pid_cells {
                // Load here, not before the window — see the doc comment.
                let pid = cell.load(std::sync::atomic::Ordering::SeqCst);
                if pid != 0 {
                    kill(pid);
                }
            }
            for pid in native_pids() {
                // Looked up again: it may have been reaped while the ones
                // before it were killed.
                if native_pids().contains(&pid) {
                    kill(pid);
                }
            }
            for (dir, sid) in cleanup_targets {
                discard_empty_antigravity_session(&dir, &sid);
            }
        })
        .await;

        disconnected
    }

    /// Mark every conversation whose turn is open or that has work running
    /// behind it, so it offers to continue after the restart. Before anything
    /// is closed: the teardown settles those turns as cancelled and that work
    /// as stopped, and then nothing tells them from what the user stopped. A
    /// turn waiting for an answer is open too; one whose source stopped working
    /// is its stop's (`sources::stops`). The next start learns with it that this
    /// run ended with a quit ([`ThisRun::quits`]). Never longer than
    /// [`MARK_CUT_OFF_WITHIN`]: a quit does not hang on it.
    async fn mark_cut_off(&self) {
        let Some(db) = self.selection.db().cloned() else {
            return;
        };
        let manager = self.clone_ref();
        let marking = tokio::spawn(async move {
            // First: no conversation goes on by itself from here on.
            if let Some(run) = manager.this_run() {
                if let Err(e) = run.quits().await {
                    tracing::warn!(target: "codeg_lib::acp::manager",
                        error = %e,
                        "[manager] the next start will take this quit for a crash"
                    );
                }
            }
            let live: Vec<_> = manager
                .connections
                .lock()
                .await
                .values()
                .map(|conn| (conn.id.clone(), conn.state.clone(), conn.emitter.clone()))
                .collect();
            let now = chrono::Utc::now();
            let mut marked = Vec::new();
            for (conn_id, state, emitter) in live {
                let cut_off = {
                    let state = state.read().await;
                    let work = state.background_work_here();
                    let open = hosted::turn_in_flight(&state);
                    let stopping = hosted::of(&state.connection_id)
                        .and_then(|hosted| hosted.shell().turn_status().open)
                        .is_some_and(|turn| turn.cancel_requested);
                    let cut_off = if open { !stopping } else { !work.is_empty() };
                    cut_off.then_some(work)
                };
                let Some(work) = cut_off else {
                    continue;
                };
                let Some((cid, _held)) = manager.speaks_for(&db, &conn_id, &state).await else {
                    continue;
                };
                let mark = async {
                    conversation_service::set_background_work(&db, cid, &work).await?;
                    conversation_service::mark_cut_off(&db, cid, now).await
                };
                match mark.await {
                    Ok(true) => marked.push((cid, emitter)),
                    Ok(false) => {}
                    Err(e) => tracing::warn!(target: "codeg_lib::acp::manager",
                        conversation_id = cid,
                        error = %e,
                        "[manager] a conversation cut off by the quit will not offer to continue"
                    ),
                }
            }
            for (cid, emitter) in marked {
                crate::commands::conversation_ops::emit_conversation_upsert(&emitter, &db, cid)
                    .await;
            }
        });
        if tokio::time::timeout(MARK_CUT_OFF_WITHIN, marking)
            .await
            .is_err()
        {
            tracing::warn!(target: "codeg_lib::acp::manager",
                "[ACP] marking the conversations the quit cuts off took too long; quitting"
            );
        }
    }

    /// The turn a prompt started on `conn_id` is over. If the agent refused
    /// that prompt without taking it in, the cut-off mark it took goes back:
    /// under the prompt lock, in its own task, so a prompt that went out
    /// meanwhile keeps its say ([`crate::acp::SessionState::cut_off_taken`]).
    pub(crate) async fn put_back_refused_cut_off(&self, conn_id: &str) {
        let ended = hosted::of(conn_id).and_then(|h| h.shell().turn_status().last_terminal);
        let refused = ended.is_some_and(|ended| {
            // A later attempt carries on what the first one may have taken in.
            ended.turn.attempt == 1
                && !ended.cancel_requested
                && matches!(
                    ended.dispatch.and_then(|dispatch| dispatch.outcome),
                    Some(DispatchOutcome::Rejected { .. })
                )
        });
        if !refused {
            return;
        }
        let Some(db) = self.selection.db().cloned() else {
            return;
        };
        let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await else {
            return;
        };
        let Ok(prompt_lock) = self.clone_prompt_lock(conn_id).await else {
            return;
        };
        tokio::spawn(async move {
            let _lock = prompt_lock.lock_owned().await;
            let (taken, conversation_id) = {
                let mut state = state.write().await;
                (state.cut_off_taken.take(), state.conversation_id)
            };
            if let (Some(cut_off), Some(conversation_id)) = (taken, conversation_id) {
                let mark = CutOffMark {
                    db,
                    emitter,
                    conversation_id,
                    cut_off,
                };
                mark.put_back().await;
            }
        });
    }

    /// Block new connections from being established until the returned guard
    /// is dropped. The caller must enumerate live connections only AFTER
    /// holding this, never before.
    pub async fn lock_out_new_connections(
        &self,
    ) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.external_restore_lock.clone().write_owned().await
    }

    pub async fn list_connections(&self) -> Vec<ConnectionInfo> {
        // Status comes from the shared SessionState: the connection driver
        // publishes every transition there (`emit_with_state`), and snapshots
        // and event consumers read the same field. Copy the state handles
        // while holding the map lock, then read them after releasing it, so
        // one connection's busy writer cannot stall the map for everyone.
        let entries = {
            let connections = self.connections.lock().await;
            connections
                .values()
                .map(|connection| {
                    (
                        connection.id.clone(),
                        connection.agent_type,
                        Arc::clone(&connection.state),
                    )
                })
                .collect::<Vec<_>>()
        };

        let mut result = Vec::with_capacity(entries.len());
        for (id, agent_type, state) in entries {
            let guard = state.read().await;
            if guard.standby {
                continue;
            }
            result.push(ConnectionInfo {
                id,
                agent_type,
                status: hosted::shown_status(&guard),
            });
        }
        result
    }

    /// Whether any live connection bound to `conversation_id`, or running in
    /// `folder_id`, has a turn going right now — prompted and not yet
    /// complete. Either id may be absent; with both absent nothing matches.
    /// Used by the work-task engine to hold an unattended merge off a task
    /// whose session (or worktree) someone is still working in.
    pub async fn has_turn_in_flight_for(
        &self,
        conversation_id: Option<i32>,
        folder_id: Option<i32>,
    ) -> bool {
        if conversation_id.is_none() && folder_id.is_none() {
            return false;
        }
        let states = {
            let connections = self.connections.lock().await;
            connections
                .values()
                .map(|connection| Arc::clone(&connection.state))
                .collect::<Vec<_>>()
        };
        for state in states {
            let state = state.read().await;
            let bound = (conversation_id.is_some() && state.conversation_id == conversation_id)
                || (folder_id.is_some() && state.folder_id == folder_id);
            if bound
                && (hosted::turn_in_flight(&state)
                    || matches!(state.status, ConnectionStatus::Prompting))
            {
                return true;
            }
        }
        false
    }

    /// Raw per-connection rows for the pet panel's active-session list.
    /// "Active" = the connection is currently `Prompting`, awaiting a
    /// permission, or in an `Error` state — the sessions a user would want to
    /// see or act on from the floating pet. Idle `Connected` sessions are
    /// excluded to keep the list focused (mirrors the Codex pet "signal"
    /// model).
    ///
    /// `title` is left empty here: this layer has no DB handle. The command
    /// layer (`pet_list_active_sessions_core`) fills it from the conversation
    /// row. Connections without both a bound `conversation_id` and `folder_id`
    /// are skipped — the panel needs both to render a row and to navigate to
    /// it. Lock discipline mirrors `find_connection_by_conversation_id`: hold
    /// the connections mutex while taking each per-session read lock (the
    /// reads are microseconds and released each iteration).
    pub async fn list_active_sessions(&self) -> Vec<crate::models::pet::PetSessionEntry> {
        let connections = self.connections.lock().await;
        let mut out = Vec::new();
        for (id, conn) in connections.iter() {
            let state = conn.state.read().await;
            let (Some(conversation_id), Some(folder_id)) =
                (state.conversation_id, state.folder_id)
            else {
                continue;
            };
            let mut pending = state
                .pending_permission
                .as_ref()
                .map(crate::models::pet::PetPermissionSummary::from);
            if let Some(permission) = pending.as_mut() {
                if let Some(call) = asked_call(id, &permission.request_id) {
                    permission.tool_call = call;
                }
            }
            let mut ask = pet_ask(&state);
            if let Some(waiting) = hosted::of(id).and_then(|hosted| hosted.waiting(&state)) {
                if waiting.permission.is_none() {
                    ask = Some(crate::models::pet::PetAsk {
                        kind: waiting.kind,
                        text: waiting.text,
                    });
                }
                pending = waiting.permission;
            }
            // One whose agents work runs, though no turn of its own does.
            let goes_on = !state.agents_at_work.is_empty() || state.agents_mail;
            let status = match hosted::shown_status(&state) {
                ConnectionStatus::Connected if goes_on => ConnectionStatus::Prompting,
                status => status,
            };
            let is_active = pending.is_some()
                || ask.is_some()
                || matches!(
                    status,
                    ConnectionStatus::Prompting | ConnectionStatus::Error
                );
            if !is_active {
                continue;
            }
            out.push(crate::models::pet::PetSessionEntry {
                connection_id: id.clone(),
                conversation_id,
                folder_id,
                agent_type: state.agent_type,
                title: String::new(),
                status,
                pending,
                ask,
                // Same reason as `title`: resolving a delegation child's parent
                // needs the DB. Filled by `pet_list_active_sessions_core`.
                parent: None,
                assistant_name: None,
            });
        }
        out
    }

    /// A glance at every live session (the assistants' `session_list` and
    /// `overview`, plan 8.1): what waits on the owner — an approval, an
    /// answer, a plan — and what runs. The handles are taken under the map
    /// lock and each state is read after it is let go, so one busy session
    /// holds up nobody.
    pub async fn session_glances(&self) -> Vec<SessionGlance> {
        let handles: Vec<(String, std::sync::Arc<tokio::sync::RwLock<crate::acp::SessionState>>)> = {
            let connections = self.connections.lock().await;
            connections
                .iter()
                .map(|(id, c)| (id.clone(), c.state.clone()))
                .collect()
        };
        let mut out = Vec::with_capacity(handles.len());
        for (id, state) in handles {
            let s = state.read().await;
            if s.standby {
                continue;
            }
            let hosted = hosted::of(&id);
            let mut queued = s.pending_permission.as_ref().map_or(0, |p| p.queued);
            let waiting = hosted.as_ref().and_then(|hosted| hosted.waiting(&s));
            let wait = if let Some(waiting) = waiting {
                queued = waiting.queued;
                Some(SessionWait {
                    kind: waiting.kind,
                    preview: waiting
                        .permission
                        .as_ref()
                        .and_then(|permission| permission_command_preview(&permission.tool_call))
                        .unwrap_or_else(|| waiting.text.clone()),
                    text: waiting.text,
                    since: waiting.since,
                })
            } else if let Some(p) = &s.pending_permission {
                let title = p
                    .tool_call
                    .get("title")
                    .and_then(|t| t.as_str())
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or("a tool call");
                let text: String = title.chars().take(200).collect();
                Some(SessionWait {
                    kind: "permission",
                    preview: permission_command_preview(&p.tool_call)
                        .unwrap_or_else(|| text.clone()),
                    text,
                    since: p.created_at,
                })
            } else {
                ask_wait(&s).map(|(kind, text, since)| SessionWait {
                    kind,
                    preview: text.clone(),
                    text,
                    since,
                })
            };
            let running =
                hosted::turn_in_flight(&s) || matches!(s.status, ConnectionStatus::Prompting);
            out.push(SessionGlance {
                connection_id: id,
                conversation_id: s.conversation_id,
                folder_id: s.folder_id,
                agent_type: s.agent_type,
                status: hosted::shown_status(&s),
                personal_agent: s.personal_agent,
                wait,
                running,
                turn_started_at: if running {
                    s.pending_user_message_started_at
                } else {
                    None
                },
                last_activity_at: s.last_activity_at,
                queued,
                last_error: match &hosted {
                    Some(hosted) => hosted.last_error(),
                    None => s.last_turn_error.clone(),
                },
            });
        }
        out
    }

    /// Install the database the selection persister writes to. Called once at
    /// bootstrap (`lifecycle_subscriber_task`).
    pub fn install_selection_db(&self, db: sea_orm::DatabaseConnection) {
        self.selection.install_db(db);
    }

    /// Install what a natively hosted connection reads its conversation's
    /// history from. Called once at startup (`drivers::startup::install`).
    pub fn install_history(&self, db: sea_orm::DatabaseConnection, data_dir: PathBuf) {
        let _ = self.history.set((db, data_dir));
    }

    /// Install what moves conversations between sources. Called once, by
    /// `acp::account_moves`; until then none does.
    pub(crate) fn install_moves(&self, moves: Arc<AccountMoves>) {
        let _ = self.moves.set(moves);
    }

    pub(crate) fn moves(&self) -> Option<Arc<AccountMoves>> {
        self.moves.get().cloned()
    }

    /// Install what this run writes down for the next one. Called once, by
    /// `sources::after_restart`; never where another runtime has the database
    /// too.
    pub(crate) fn install_this_run(&self, run: ThisRun) {
        let _ = self.this_run.set(Arc::new(run));
    }

    /// Install what runs the agents that agents start. Called once, by
    /// `collab::live::install`; without it a connection is only itself.
    pub fn install_collab(&self, collab: Collab) {
        let _ = self.collab.set(collab);
    }

    pub fn collab(&self) -> Option<&Collab> {
        self.collab.get()
    }

    /// Whether the agent of `conversation_id` shows a card that waits for the
    /// user.
    pub async fn waits_for_user(&self, conversation_id: i32) -> bool {
        let Some(live) = self.connection_of(conversation_id).await else {
            return false;
        };
        let state = live.state.read().await;
        state.blocking_prompt(0).is_some()
            || hosted::of(&live.id).is_some_and(|hosted| hosted.waits_on_answer())
    }

    /// Whether the work of the conversation on `conn_id` isn't over yet, by
    /// what `acp::collab` keeps of it.
    pub(crate) async fn agents_hold(&self, conn_id: &str) -> bool {
        match (self.collab(), self.conversation_on(conn_id).await) {
            (Some(collab), Some(id)) => collab.holds_open(id).await,
            _ => false,
        }
    }

    /// Whether the user stopped the conversation on `conn_id` and hasn't
    /// written to it since, as `acp::collab` keeps it.
    pub(crate) async fn stopped_by_user(&self, conn_id: &str) -> bool {
        match (self.collab(), self.conversation_on(conn_id).await) {
            (Some(collab), Some(id)) => collab.is_paused(id).await,
            _ => false,
        }
    }

    pub(crate) fn this_run(&self) -> Option<Arc<ThisRun>> {
        self.this_run.get().cloned()
    }

    /// `conn_id` was opened for a new conversation on the source `reason`
    /// picked: until its first message goes out, that is looked at again.
    pub fn note_picked(&self, conn_id: &str, reason: PickReason) {
        if let Some(host) = session_host::of(conn_id) {
            host.tell_picked(reason);
        }
    }

    pub(crate) async fn live_connection(&self, conn_id: &str) -> Option<LiveConnection> {
        let connections = self.connections.lock().await;
        match connections.get(conn_id) {
            Some(conn) => Some(LiveConnection::of(conn).await),
            None => None,
        }
    }

    /// The connection that hosts `conversation_id`: the one its prompts went
    /// to, else one it was only opened on. Not one that is going away.
    pub(crate) async fn connection_of(&self, conversation_id: i32) -> Option<LiveConnection> {
        let connections = self.connections.lock().await;
        let mut opened = None;
        for conn in connections.values() {
            let closing = session_host::of(&conn.id)
                .is_some_and(|host| host.shell().close_cause().is_some());
            let linked = {
                let state = conn.state.read().await;
                if closing
                    || matches!(
                        state.status,
                        ConnectionStatus::Disconnected | ConnectionStatus::Error
                    )
                {
                    continue;
                }
                state.conversation_id.is_some()
            };
            let live = LiveConnection::of(conn).await;
            if live.conversation_id != Some(conversation_id) {
                continue;
            }
            if linked {
                return Some(live);
            }
            opened.get_or_insert(live);
        }
        opened
    }

    /// Every connection that hosts a conversation, without those on their way
    /// out.
    pub(crate) async fn with_conversations(&self) -> Vec<LiveConnection> {
        let connections = self.connections.lock().await;
        let mut out = Vec::new();
        for conn in connections.values() {
            let closing = session_host::of(&conn.id)
                .is_some_and(|host| host.shell().close_cause().is_some());
            let live = LiveConnection::of(conn).await;
            let status = live.state.read().await.status.clone();
            let gone = matches!(
                status,
                ConnectionStatus::Disconnected | ConnectionStatus::Error
            );
            if !closing && !gone && live.conversation_id.is_some() {
                out.push(live);
            }
        }
        out
    }

    /// The connection a person's message goes out on: the one its sender names,
    /// or else the one the conversation is open on. For a conversation nobody
    /// has open that is an id no connection has, from where only a message that
    /// takes the conversation to another agent goes out.
    #[codeg_macros::boxed_async]
    pub async fn sends_on(
        &self,
        connection_id: Option<String>,
        conversation_id: Option<i32>,
    ) -> Result<String, AcpError> {
        if let Some(connection_id) = connection_id {
            return Ok(connection_id);
        }
        let id = conversation_id.ok_or_else(|| {
            AcpError::protocol("a message needs a connection or a conversation".to_string())
        })?;
        Ok(match self.connection_of(id).await {
            Some(live) => live.id,
            None => format!("conversation-{id}"),
        })
    }

    /// The connection `conn_id` that isn't there: the conversation it had went
    /// on at another one, or nobody knows it.
    fn gone(&self, conn_id: &str) -> AcpError {
        match self.replaced(conn_id) {
            Some(conversation_id) => AcpError::ConnectionReplaced { conversation_id },
            None => AcpError::ConnectionNotFound(conn_id.into()),
        }
    }

    /// The conversation that left `conn_id` for another agent's connection.
    pub(crate) fn replaced(&self, conn_id: &str) -> Option<i32> {
        let replaced = self.replaced.lock().unwrap_or_else(PoisonError::into_inner);
        let left = replaced.iter().rev().find(|(id, _)| id == conn_id);
        left.map(|(_, conversation_id)| *conversation_id)
    }

    /// Whether the conversation of the connection of `state` is on its way to
    /// another agent.
    fn leaves(&self, state: &crate::acp::SessionState) -> bool {
        let id = state
            .conversation_id
            .or(state.opened_conversation_id)
            .or(state.selection_conversation_id);
        id.zip(self.moves.get())
            .is_some_and(|(id, moves)| moves.is_changing(id))
    }

    /// `by`, on `instance`, takes the place of `before`, whose session a move
    /// let go of: that one ends, and the last its clients hear of it is where
    /// the conversation went. What waited there was for its session, and is
    /// answered as not done; no prompt did (`send_prompt_inner`).
    pub(crate) async fn replace_connection(
        &self,
        before: &LiveConnection,
        by: &str,
        instance: AgentInstanceId,
        conversation_id: i32,
    ) {
        {
            let mut replaced = self.replaced.lock().unwrap_or_else(PoisonError::into_inner);
            if replaced.len() == REPLACED_CAP {
                replaced.pop_front();
            }
            replaced.push_back((before.id.clone(), conversation_id));
        }
        let host = session_host::of(&before.id);
        let mut waited = Vec::new();
        if let Some(host) = &host {
            host.shell().mark_closing(CloseCause::Move);
            waited = host.shell().take_parked();
            host.finish_move();
        }
        // One that failed to open is gone already.
        let _ = self.let_go(&before.id).await;
        if let Some(host) = host {
            let _ = tokio::time::timeout(REPLACED_WAIT, host.ended()).await;
        }
        let told = AcpEvent::ConnectionReplaced {
            by_connection_id: by.to_owned(),
            instance,
        };
        emit_with_state(&before.state, &before.emitter, told).await;
        for command in waited {
            not_done(command, conversation_id);
        }
    }

    /// The session of `conn_id` runs on `instance` now, on a launch of
    /// `fingerprint`: up to date, whatever its last one was.
    pub(crate) async fn set_instance(
        &self,
        conn_id: &str,
        instance: AgentInstanceId,
        fingerprint: String,
    ) {
        let told_stale = {
            let mut connections = self.connections.lock().await;
            let Some(conn) = connections.get_mut(conn_id) else {
                return;
            };
            let stale = conn.last_observed_fingerprint != conn.config_fingerprint;
            conn.instance = instance;
            conn.config_fingerprint = fingerprint.clone();
            conn.last_observed_fingerprint = fingerprint;
            stale.then(|| (Arc::clone(&conn.state), conn.emitter.clone()))
        };
        if let Some((state, emitter)) = told_stale {
            let (stale, kind) = (false, ConfigStaleKind::AgentConfig);
            emit_with_state(&state, &emitter, AcpEvent::SessionConfigStale { stale, kind }).await;
        }
    }

    /// The history a hosted connection starts with. A new chat's
    /// conversation is known once its first prompt links it (`None` until
    /// then); its forks and reloads read it.
    fn history_of(&self, conversation_id: Option<i32>) -> Option<Arc<dyn HistorySource>> {
        let (db, data_dir) = self.history.get()?;
        Some(Arc::new(ConversationHistory::new(
            db.clone(),
            data_dir.clone(),
            conversation_id,
        )))
    }

    /// Bind a connection to an existing conversation row so its selection is
    /// persisted there before the first prompt links it (see
    /// `acp::selection::SelectionPersister::bind`).
    pub async fn bind_selection_conversation(
        &self,
        conn_id: &str,
        row_id: i32,
        stored_composer_mode_id: Option<String>,
    ) -> Result<(), AcpError> {
        let (state, emitter) = self
            .get_state_and_emitter(conn_id)
            .await
            .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
        self.selection
            .bind(conn_id, &state, &emitter, row_id, stored_composer_mode_id)
            .await?;
        // One that was open before for another client may be the
        // conversation's only now.
        if let Some(db) = self.selection.db() {
            self.show_questions(db, row_id).await;
        }
        Ok(())
    }

    /// Record the composer's pending mode pick on a connection, without
    /// talking to the agent (see `acp::selection::set_composer_mode`).
    #[codeg_macros::boxed_async]
    pub async fn set_composer_mode(
        &self,
        conn_id: &str,
        mode_id: Option<String>,
        initial: bool,
    ) -> Result<bool, AcpError> {
        let (state, emitter) = self
            .get_state_and_emitter(conn_id)
            .await
            .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.into()))?;
        crate::acp::selection::set_composer_mode(conn_id, &state, &emitter, mode_id, initial)
            .await
    }

    /// Clone the `Arc<RwLock<SessionState>>` for a given connection id so the
    /// caller can read/write state without holding the connections mutex.
    /// Returns `None` if no such connection is registered.
    pub async fn get_state(
        &self,
        conn_id: &str,
    ) -> Option<std::sync::Arc<tokio::sync::RwLock<crate::acp::SessionState>>> {
        let connections = self.connections.lock().await;
        connections.get(conn_id).map(|conn| conn.state.clone())
    }

    /// Like `get_state`, but also clones the connection's `EventEmitter`.
    /// Used by the lifecycle subscriber when it needs to both update the
    /// per-session state and re-broadcast a derived event (e.g. emitting
    /// `ConversationStatusChanged` after writing the row's status).
    /// One short lock on the connections map; both pieces are cheap to clone.
    pub async fn get_state_and_emitter(
        &self,
        conn_id: &str,
    ) -> Option<(
        std::sync::Arc<tokio::sync::RwLock<crate::acp::SessionState>>,
        EventEmitter,
    )> {
        let connections = self.connections.lock().await;
        connections
            .get(conn_id)
            .map(|conn| (conn.state.clone(), conn.emitter.clone()))
    }

    /// Wait (bounded) for the connected agent to say what a prompt may carry.
    ///
    /// `spawn_agent` returns as soon as the process is up and registered: it
    /// only holds for `SessionStarted` when deduplicating a RESUME, so a fresh
    /// session's `initialize` — which is what publishes these capabilities
    /// (`emit_prompt_capabilities`) — is still in flight when it returns. A
    /// caller that must know the encoding before its first prompt therefore has
    /// to ask, rather than read the state and find `None`.
    ///
    /// `None` means the wait ran out or the connection went away; callers treat
    /// that as "no information" and send what they already had, never as an
    /// error — the prompt itself is about to surface any real problem.
    pub async fn wait_for_prompt_capabilities(
        &self,
        conn_id: &str,
        timeout: Duration,
    ) -> Option<PromptCapabilitiesInfo> {
        let state = {
            let connections = self.connections.lock().await;
            connections.get(conn_id)?.state.clone()
        };
        let start = std::time::Instant::now();
        loop {
            {
                let s = state.read().await;
                // Published by the agent, then narrowed by what its kind can
                // carry (the session's `prompt` capability).
                let published = match hosted::of(conn_id) {
                    Some(hosted) => hosted.is_open(),
                    None => s.prompt_capabilities.is_some(),
                };
                if published {
                    return Some(prompt_capabilities_info(&session_capabilities(&s)));
                }
                // A connection that already died will never advertise anything.
                if matches!(
                    s.status,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error
                ) {
                    return None;
                }
            }
            if start.elapsed() >= timeout {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Append a live-feedback note to a connection's session and broadcast it.
    ///
    /// Validation: the text is trimmed and rejected when empty
    /// ([`AcpError::InvalidFeedback`]) or longer than [`MAX_FEEDBACK_CHARS`] —
    /// the full text rides in the broadcast event, the snapshot, and the MCP
    /// response, so a sanity bound keeps one pathological note from bloating
    /// them. (There is deliberately no per-turn COUNT cap: the set is cleared
    /// every turn, so its size scales with human typing, not unboundedly.)
    ///
    /// Rejected with [`AcpError::NoActiveTurn`] unless a turn is in flight —
    /// feedback is mid-turn steering, pulled by the agent via the
    /// `check_user_feedback` MCP tool; with no active turn there is nothing to
    /// steer and the note would strand (the frontend falls back to an ordinary
    /// prompt). The append rides `emit_with_state` so `SessionState.feedback`,
    /// the ring buffer, and every attached client stay in lockstep.
    /// `blocks`, when present, is the full prompt-block draft (text plus
    /// image attachments) to deliver on the native wire instead of the bare
    /// `text` — `text` then serves as the recorded note. Only the native
    /// channel can carry blocks; see the pull-path gate below.
    ///
    /// What comes back is a [`FeedbackSubmitOutcome`] (plan §11.4.1):
    /// `Submitted` with the stored note; `Rerouted` — every case this used to
    /// answer [`AcpError::NoActiveTurn`] — for a note that was not taken and
    /// goes as a prompt instead; `Denied` when an extension refused it. The
    /// errors that remain are the definite ones (`FeedbackDisabled`,
    /// `InvalidFeedback`, `ConnectionNotFound`) and the uncertain ones
    /// (`ProcessExited`, `Protocol`: the steer may have reached the agent).
    /// Admitted as a person's note; see [`Self::submit_feedback_for_turn`]
    /// for another source.
    #[codeg_macros::boxed_async]
    pub async fn submit_feedback(
        &self,
        conn_id: &str,
        text: String,
        blocks: Option<Vec<PromptInputBlock>>,
    ) -> Result<FeedbackSubmitOutcome, AcpError> {
        self.submit_feedback_for_turn(conn_id, text, blocks, None, PromptSource::user())
            .await
    }

    /// [`Self::submit_feedback`] aimed at one turn: `expect_turns_completed`
    /// is `SessionState.turns_completed` as the caller saw it while that
    /// turn ran. Should another turn be running by the time the note goes
    /// out — the one aimed at ended and the next began — it is answered
    /// [`AcpError::NoActiveTurn`], the caller's reroute, at admission and
    /// again where the connection takes the steer. Native channel only: the
    /// pull path's note waits for whatever turn pulls it.
    ///
    /// `source` is who sends it, for its admission (plan §7.3): a board task's
    /// guidance, the assistant's. Answers as [`Self::submit_feedback`].
    pub async fn submit_feedback_for_turn(
        &self,
        conn_id: &str,
        text: String,
        blocks: Option<Vec<PromptInputBlock>>,
        expect_turns_completed: Option<u64>,
        source: PromptSource,
    ) -> Result<FeedbackSubmitOutcome, AcpError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(AcpError::InvalidFeedback("empty note".into()));
        }
        if trimmed.chars().count() > MAX_FEEDBACK_CHARS {
            return Err(AcpError::InvalidFeedback(format!(
                "note exceeds {MAX_FEEDBACK_CHARS} characters"
            )));
        }
        let mut text = trimmed.to_string();
        let mut blocks = blocks.filter(|b| !b.is_empty());
        // Whether the note goes through the extensions' `prompt.before`
        // (below), taken before the connection is looked up and held until
        // the note is kept or not: a note admitted while its connection goes
        // away is then not kept (`prompt_admission::forget_connection`).
        let note_submission = prompt_admission::note_submission();
        let (state, cmd_tx, emitter) = {
            let connections = self.connections.lock().await;
            let conn = connections
                .get(conn_id)
                .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.to_string()))?;
            (
                conn.state.clone(),
                conn.cmd_tx.clone(),
                conn.emitter.clone(),
            )
        };
        // Channel-aware eligibility: a note is deliverable natively (the
        // `_session/steering` push, synthesized at initialize) or through the
        // `check_user_feedback` pull tool. Reject only when NEITHER channel
        // exists — e.g. a session launched before the feature was enabled (no
        // tool) on an adapter without proven native steering.
        // The negotiated channel is re-read on every call so a
        // `startedNewTurn` downgrade mid-session silently reroutes later
        // notes to the pull path. Native also needs the kind's static
        // `steering = inject`; `session_capabilities` combines the two.
        let (native, tool_available) = {
            let s = state.read().await;
            (
                steers_natively(&session_capabilities(&s)),
                s.feedback_tool_available,
            )
        };
        if !native && !tool_available {
            return Err(AcpError::FeedbackDisabled);
        }

        // Extensions' `prompt.before` (plan §7.3): a steer or a pulled note is
        // admitted like a prompt — before the steer's precheck, before a note
        // is queued, before anything is written. Skipped outright while no
        // extension takes part in it: no input built, no lock, no await.
        let mut admission = None;
        // The turn the note was sent at, read before the chain runs (a read,
        // not a state change): a chain can take seconds, and a note must not
        // land in a turn that started after the person sent it. Carried as
        // the steer's expected turn, and checked by a pulled note's gate.
        let mut admitted_turn = None;
        let mut admission_ran_idle = false;
        let mut expect_turns_completed = expect_turns_completed;
        if note_submission.is_some() && source.is_admitted() {
            let (in_flight, turns_completed) = {
                let s = state.read().await;
                (hosted::turn_in_flight(&s), hosted::turns_completed(&s))
            };
            if in_flight {
                admitted_turn = Some(turns_completed);
                expect_turns_completed = expect_turns_completed.or(Some(turns_completed));
            } else {
                admission_ran_idle = true;
            }
            let draft = match blocks.as_ref() {
                Some(blocks) => blocks.clone(),
                None => vec![PromptInputBlock::Text { text: text.clone() }],
            };
            let kind = if native {
                PromptKind::Steer
            } else {
                PromptKind::Feedback
            };
            let mut decision = prompt_admission::admit_prompt(
                self,
                PromptAdmissionRequest {
                    conn_id,
                    kind,
                    source: &source,
                    blocks: &draft,
                    folder_id: None,
                    conversation_id: None,
                },
            )
            .await?;
            // An activation revoked while the chain ran voids the result:
            // admitted again from the original, a bounded number of times.
            let mut readmissions = 0usize;
            loop {
                match decision {
                    AdmissionDecision::Deny(denial) => {
                        return Ok(FeedbackSubmitOutcome::Denied(denial));
                    }
                    AdmissionDecision::Admit(admitted)
                        if !prompt_admission::still_current(&admitted) =>
                    {
                        readmissions += 1;
                        if readmissions > prompt_admission::MAX_READMISSIONS {
                            return Err(AcpError::protocol(
                                "the extensions that admit this note kept changing while it \
                                 was sent; nothing was sent"
                                    .to_string(),
                            ));
                        }
                        decision =
                            prompt_admission::readmit_admission(self, conn_id, &admitted).await?;
                    }
                    AdmissionDecision::Admit(admitted) => {
                        admission = Some(admitted);
                        break;
                    }
                }
            }
        }
        // The note's rewrite mark (plan §7.3 "显示"): who rewrote it and what
        // the person wrote. Carried by the note itself, which has no
        // `prompt_rewrites` row (plan deltas D84).
        let rewrite = admission
            .as_ref()
            .and_then(|admitted| admitted.rewrite.as_ref())
            .map(|rewrite| crate::acp::feedback::FeedbackRewrite {
                send_id: rewrite.send_id.clone(),
                extensions: rewrite.extensions.clone(),
                original: rewrite.original_text.clone(),
            });
        // Admitted: the note goes as what the extensions approved — its text
        // is the display copy (what the note records and every viewer sees),
        // its blocks the approved visible blocks whenever a draft carried
        // attachments, or a steer's approved prompt is more than one text
        // block. A text-only note keeps the text-only shape: a steer that
        // stayed one block, a pulled note (the pull tool reads text; its wire
        // payload, frames included, is kept beside it).
        if let Some(admitted) = admission.as_ref() {
            text = admitted.display.text.clone();
            let text_only = admitted
                .visible
                .iter()
                .all(|block| matches!(block, PromptInputBlock::Text { .. }));
            let one_text_block = matches!(
                admitted.visible.as_slice(),
                [PromptInputBlock::Text { .. }]
            );
            blocks = if blocks.is_none() && text_only && (!native || one_text_block) {
                None
            } else {
                Some(admitted.visible.clone())
            };
        }
        // What a note that is not taken is shown as in the composer's queue.
        let note_text = text.clone();
        // Admitted while no turn was running: whatever started during the
        // chain is not the turn the person sent it into. Sent as a prompt
        // instead — what the precheck would have answered at the time. So is
        // a pulled note whose payload the extensions grew past what one
        // feedback response carries.
        if let Some(admitted) = admission.as_ref() {
            if admission_ran_idle
                || (!native && blocks.is_none() && !prompt_admission::pulled_note_fits(admitted))
            {
                return Ok(FeedbackSubmitOutcome::Rerouted(
                    prompt_admission::reroute_feedback(
                        admission,
                        conn_id,
                        PromptDisplayCopy::of_note(&note_text, None),
                    ),
                ));
            }
        }

        self.let_calls_go(conn_id).await;

        // A stop from here on holds, whenever the agent says that it has this.
        let wrote = match (self.collab(), self.conversation_on(conn_id).await) {
            (Some(collab), Some(id)) => Some((collab, id, collab.stops_of(id).await)),
            _ => None,
        };
        // Read again when the note is not taken (below).
        let stop_state = state.clone();
        let submitted = if native {
            Self::submit_feedback_native(
                conn_id,
                state,
                cmd_tx,
                emitter,
                text,
                blocks,
                expect_turns_completed,
                admission.clone(),
                rewrite,
            )
            .await
        } else if blocks.is_some() {
            // The pull tool delivers plain text (`PendingFeedback`), so a draft
            // carrying attachment blocks cannot ride it without silently dropping
            // them. Two ways to get here: an ordinary pull session (the composer
            // offers its mid-turn send on every session with a delivery channel,
            // so a codex/grok/gemini draft with an image lands right here), or a
            // native session that downgraded between the frontend's channel read
            // and this call (startedNewTurn latch). `NoActiveTurn` is the
            // rejection the caller already maps to its queue fallback, which
            // re-routes the WHOLE draft — attachments included — as the next
            // turn's prompt.
            Err(AcpError::NoActiveTurn)
        } else {
            let mut item = FeedbackItem::new_pending(
                uuid::Uuid::new_v4().to_string(),
                text,
                chrono::Utc::now(),
            );
            item.rewrite = rewrite;
            // An admitted note keeps its admission (wire payload, original,
            // activations) beside it, keyed by its id — kept inside the gate
            // below, under the session's write guard and right before the
            // append: never before the note is readable (the agent cannot pull
            // it without them), never without the note (the turn's clear, which
            // takes the same guard, drops both), and nothing kept when the
            // gate turns it away or the caller goes away first.
            let kept = admission.clone();
            let item_id = item.id.clone();
            // Gate on `turn_in_flight` and append in ONE critical section (via the
            // gated emit): a `TurnComplete` (flips the flag) or `UserMessage`
            // (clears `feedback`) can't slip between the gate and the append+seq, so
            // a note is never stranded on a finished turn nor re-added to a new one.
            // An admitted note also only joins the turn it was sent at.
            let applied = emit_with_state_gated(
                &state,
                &emitter,
                AcpEvent::FeedbackSubmitted { item: item.clone() },
                |s| {
                    let open = hosted::turn_in_flight(s)
                        && admitted_turn.is_none_or(|t| t == hosted::turns_completed(s));
                    if open {
                        if let Some(admitted) = kept {
                            prompt_admission::retain_pending_feedback(conn_id, &item_id, admitted);
                        }
                    }
                    open
                },
            )
            .await;
            if applied {
                Ok(item)
            } else {
                Err(AcpError::NoActiveTurn)
            }
        };
        // Not taken because the turn was stopped since its admission began
        // (plan §7.1, §7.3): void — a handle would have the composer send it
        // as the next prompt and start the turn the person just stopped.
        if matches!(submitted, Err(AcpError::NoActiveTurn)) {
            if let Some(admitted) = admission.as_ref() {
                let stopped =
                    prompt_admission::stopped_since_admitted(admitted, &*stop_state.read().await);
                if stopped {
                    return Ok(FeedbackSubmitOutcome::Denied(
                        prompt_admission::stopped_denial(),
                    ));
                }
            }
        }
        match submitted {
            Ok(item) => {
                // An agent's report says that they had a word in it.
                if let Some((collab, id, stops)) = wrote {
                    collab.user_wrote(id, stops).await;
                }
                Ok(FeedbackSubmitOutcome::Submitted { item })
            }
            // Not taken, nothing written: the caller sends it as a prompt
            // instead — by a one-shot handle when it was admitted.
            Err(AcpError::NoActiveTurn) => Ok(FeedbackSubmitOutcome::Rerouted(
                prompt_admission::reroute_feedback(
                    admission,
                    conn_id,
                    PromptDisplayCopy::of_note(&note_text, None),
                ),
            )),
            Err(e) => Err(e),
        }
    }

    /// Native `_session/steering` delivery — the push half of
    /// [`Self::submit_feedback`], cancellation-shielded.
    ///
    /// SHIELD (fork_session's pattern): once `ConnectionCommand::Steer` is
    /// enqueued, the connection loop performs the injection REGARDLESS of
    /// whether this caller survives. An HTTP caller disconnecting mid-await
    /// must not leave "injected but unrecorded" state — no `FeedbackItem`, no
    /// broadcast, absent from reconnect snapshots — so enqueue → outcome →
    /// record → emit runs in a DETACHED task and the caller merely awaits the
    /// JoinHandle to relay the result to a still-live client.
    ///
    /// Invariants (asserted by tests):
    /// * Native notes are recorded as `Sent` or `Delivered`. Only `Pending`
    ///   notes can be handed to `check_user_feedback`.
    /// * UNGATED EMIT. The pull path's `emit_with_state_gated(turn_in_flight)`
    ///   is exactly wrong here: the adapter's `injected` reply is the
    ///   authoritative fact the content reached the turn. Gating on a
    ///   just-settled turn would misreport `NoActiveTurn`, and the caller
    ///   would resubmit the same text as a prompt → duplicate. A delivered
    ///   note recorded right after `TurnComplete` is harmless — the notes
    ///   list renders only while prompting, and the next turn's `UserMessage`
    ///   clears `feedback`.
    /// * `created_at` PRECEDES THE INJECTION. It is taken before the `Steer`
    ///   command is enqueued, so it is earlier than any transcript entry the
    ///   injection can cause. The frontend relies on that ordering to tell the
    ///   agent's own copy of the message from the same words sent in an
    ///   earlier round (`suppressPersistedSteeredPrompts`).
    #[allow(clippy::too_many_arguments)]
    async fn submit_feedback_native(
        conn_id: &str,
        state: Arc<tokio::sync::RwLock<crate::acp::session_state::SessionState>>,
        cmd_tx: tokio::sync::mpsc::Sender<ConnectionCommand>,
        emitter: EventEmitter,
        text: String,
        blocks: Option<Vec<PromptInputBlock>>,
        expect_turns_completed: Option<u64>,
        // The steer's admission, if one ran: its frames ride the command, and
        // its result is used inside the revocation gate with the enqueue.
        admission: Option<PromptAdmission>,
        // Its rewrite mark, when an extension rewrote it.
        rewrite: Option<crate::acp::feedback::FeedbackRewrite>,
    ) -> Result<FeedbackItem, AcpError> {
        // Cheap pre-flight, NOT the authoritative check (that's the loop's
        // idle arm replying `NoActiveTurn`): skip the round-trip when no turn
        // is in flight at all. The counter read alongside it identifies WHICH
        // turn this steer was admitted against — see the re-check below.
        let admitted_turns_completed = {
            let s = state.read().await;
            let turns_completed = hosted::turns_completed(&s);
            if !hosted::turn_in_flight(&s) {
                return Err(AcpError::NoActiveTurn);
            }
            // Not the turn the caller aimed at: it ended meanwhile.
            if expect_turns_completed.is_some_and(|e| e != turns_completed) {
                return Err(AcpError::NoActiveTurn);
            }
            turns_completed
        };
        // The wire payload: the caller's full draft when it carried blocks
        // (attachments included), else the recorded text as a single block —
        // byte-identical to the historical text-only steer. Uploaded-image
        // markers (web / remote mode) are re-hydrated exactly like a prompt's,
        // AFTER the admission checks above so a rejected steer never triggers
        // file reads, and BEFORE the shield below so a failure aborts with no
        // side effects.
        // Whether the caller sent a real draft rather than bare text. Read
        // BEFORE `blocks` is consumed below, and the sole gate on recording a
        // block list at all: a text-only steer must keep producing exactly the
        // note it always produced.
        let had_blocks = blocks.is_some();
        let wire_blocks = match blocks {
            Some(mut blocks) => {
                crate::acp::prompt_hydration::hydrate_prompt_blocks(
                    &mut blocks,
                    &crate::paths::codeg_uploads_root(),
                )
                .await?;
                // Hydration is the ONLY await this path puts between admission
                // and the enqueue, and it runs for as long as reading the
                // uploads takes. The loop's idle arm already covers "the turn
                // ended" (it replies `NoActiveTurn`), but it cannot cover "the
                // NEXT turn started in the meantime": the loop would then be
                // in its active arm and inject the note into a turn the user
                // never aimed at, recorded `Delivered` while the composer
                // clears. Re-check the admitted turn's identity so that case
                // takes the caller's queue fallback instead — which re-routes
                // the whole draft, attachment included.
                let changed = {
                    let s = state.read().await;
                    steered_turn_changed(
                        admitted_turns_completed,
                        hosted::turn_in_flight(&s),
                        hosted::turns_completed(&s),
                    )
                };
                if changed {
                    return Err(AcpError::NoActiveTurn);
                }
                blocks
            }
            None => vec![PromptInputBlock::Text { text: text.clone() }],
        };
        // Project what the user sent for the broadcast, AFTER hydration and
        // from the same bytes the agent gets — the contract an ordinary prompt
        // already follows (`user_blocks_from_prompt` at the `UserMessage`
        // emit). Without it the note reaches the live transcript as `text`
        // alone, which is the composer's DISPLAY form: a steered image would
        // render as words about an image until a reload replaced it with the
        // agent's own copy.
        //
        // `None` for a text-only steer, so that path's note is unchanged and
        // the frontend keeps rendering it from `text`.
        //
        // Filtered on the ATTACHMENT bytes rather than on `blocks.is_some()`: a
        // draft that projects down to text alone says nothing `text` does not
        // already say, and recording a list for it would put one on a note the
        // field's contract calls text-only.
        //
        // No budget check here on purpose — the per-turn attachment bound lives
        // at the single authorized writer (`SessionState::apply_event`'s
        // `FeedbackSubmitted` arm), where the check and the append share one
        // critical section. Enforcing it here would be a read, an agent
        // round-trip, then a write: concurrent steers would both read the same
        // total and both pass it.
        let record_blocks = had_blocks
            .then(|| crate::acp::user_blocks_from_prompt(&wire_blocks))
            .filter(|projected| crate::acp::feedback::attachment_bytes(projected) > 0);
        let conn_id_for_task = conn_id.to_string();
        let handle = tokio::spawn(async move {
            let outcome: Result<FeedbackItem, AcpError> = async {
                // Stamped BEFORE the command goes out, so the note's instant is
                // causally earlier than anything the injection can cause. The
                // adapter pushes the text to the agent before it answers, and
                // the agent may write its own transcript copy of the message
                // while this task is still awaiting that answer — a note
                // stamped on the way back would then look NEWER than the copy
                // it produced, and the frontend (which folds a persisted copy
                // away only when it postdates the injection — see
                // `suppressPersistedSteeredPrompts`) would show the message
                // twice. Same clock, same host: `created_at` is when the note
                // was created, which is also what the pull path records.
                let created_at = chrono::Utc::now();
                let note_id = uuid::Uuid::new_v4().to_string();
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                let (published, recorded) = tokio::sync::oneshot::channel();
                match admission {
                    // No admission: the enqueue it always was.
                    None => cmd_tx
                        .send(ConnectionCommand::Steer {
                            note_id: note_id.clone(),
                            recorded,
                            admitted_turns_completed,
                            blocks: wire_blocks,
                            expect_turns_completed,
                            only_into_turn: false,
                            extension_frames: Vec::new(),
                            reply: reply_tx,
                        })
                        .await
                        .map_err(|_| AcpError::ProcessExited)?,
                    // Admitted: capacity first, then the result is checked
                    // and the command enqueued in one revocation-gate
                    // critical section (plan §7.1) — a result whose
                    // activation was revoked meanwhile is never sent.
                    Some(admitted) => {
                        let permit = cmd_tx
                            .reserve()
                            .await
                            .map_err(|_| AcpError::ProcessExited)?;
                        let extension_frames = admitted.extension_frames.clone();
                        prompt_admission::commit_admitted(Some(&admitted), || {
                            permit.send(ConnectionCommand::Steer {
                                note_id: note_id.clone(),
                                recorded,
                                admitted_turns_completed,
                                blocks: wire_blocks,
                                expect_turns_completed,
                                only_into_turn: false,
                                extension_frames,
                                reply: reply_tx,
                            })
                        })
                        .map_err(AcpError::from)?;
                    }
                }
                let steer = reply_rx.await.map_err(|_| {
                    AcpError::protocol("Steer reply channel closed".to_string())
                })??;
                match steer {
                    // Honored opt-in: the content was NOT consumed and is
                    // still host-owned. Surface the frontend's existing
                    // turn-end fallback (resubmit as a normal prompt).
                    SteerOutcome::PromptRequired => return Err(AcpError::NoActiveTurn),
                    SteerOutcome::Injected | SteerOutcome::Submitted => {}
                    SteerOutcome::StartedNewTurn => {
                        // The adapter ignored the opt-in and detached a turn
                        // (stale binary lying about its version?). The content
                        // IS consumed — record it delivered, NEVER resend —
                        // but this adapter can't be trusted with the idle race
                        // again: downgrade to the MCP pull channel for the
                        // rest of the session.
                        tracing::warn!(target: "codeg_lib::acp::manager", 
                            "[ACP][feedback] _session/steering returned startedNewTurn \
                             (conn={conn_id_for_task}); downgrading native steering for \
                             this session"
                        );
                        state.write().await.native_steering = None;
                    }
                }
                let mut item = FeedbackItem::new_native(
                    note_id,
                    text,
                    created_at,
                    record_blocks,
                    steer != SteerOutcome::Submitted,
                );
                item.rewrite = rewrite;
                // Ungated on purpose — see the invariant on this fn's doc.
                emit_with_state(
                    &state,
                    &emitter,
                    AcpEvent::FeedbackSubmitted { item: item.clone() },
                )
                .await;
                let _ = published.send(item.id.clone());
                Ok(item)
            }
            .await;
            // Surface real failures even when the caller is gone (the
            // detached task's Result would otherwise drop silently).
            // `NoActiveTurn` is an expected reroute, not a failure.
            if let Err(ref e) = outcome {
                if !matches!(e, AcpError::NoActiveTurn) {
                    tracing::error!(target: "codeg_lib::acp::manager", 
                        "[ACP][ERROR] native feedback submit failed (conn={conn_id_for_task}): {e}"
                    );
                }
            }
            outcome
        });
        match handle.await {
            Ok(result) => result,
            Err(join_err) => Err(AcpError::protocol(format!(
                "steer task did not complete: {join_err}"
            ))),
        }
    }

    /// Exchange an unread feedback note on `conn_id` for a one-shot prompt
    /// handle (plan §7.3 "重发"): its original is kept under the handle —
    /// beyond the next turn clearing the notes — until the handle is sent
    /// ([`Self::send_prompt_by_handle`], admitted again as an ordinary prompt)
    /// or released. `feedback_id` is the note's stable id, the one its
    /// `FeedbackSubmitted` event, the snapshot and its submission carry. A note
    /// that is gone is [`AcpError::PromptHandleRejected`].
    #[codeg_macros::boxed_async]
    pub async fn exchange_feedback_handle(
        &self,
        conn_id: &str,
        feedback_id: &str,
    ) -> Result<PromptReroute, AcpError> {
        prompt_admission::exchange_feedback_handle(self, conn_id, feedback_id)
            .await
            .map_err(AcpError::from)
    }

    /// Read the pending feedback for a connection WITHOUT marking it delivered.
    /// Returns an immediate snapshot. Read-only — backs the READ half of the
    /// `check_user_feedback` round-trip so the listener can commit delivery only
    /// after the response is actually written (a dropped / failed write leaves
    /// the notes pending for the agent's next check).
    pub async fn read_pending_feedback(&self, conn_id: &str) -> Vec<PendingFeedback> {
        let Some(state) = self.get_state(conn_id).await else {
            return Vec::new();
        };
        let pending: Vec<PendingFeedback> = {
            let s = state.read().await;
            s.feedback
                .iter()
                .filter(|f| f.status == FeedbackStatus::Pending)
                .map(|f| PendingFeedback {
                    id: f.id.clone(),
                    text: f.text.clone(),
                    created_at: f.created_at,
                })
                .collect()
        };
        // Notes an extension's admission withheld (refused on re-admission,
        // or grown past one response) stay pending for the person to resend;
        // they must not take the batch's room from the notes after them.
        // Only while extensions are on: switched off, every note goes as the
        // person wrote it (the listener hands over the kept originals).
        let pending = if prompt_admission::enabled() {
            prompt_admission::without_withheld_feedback(conn_id, pending)
        } else {
            pending
        };
        bounded_feedback_batch(pending, MAX_FEEDBACK_RESPONSE_BYTES)
    }

    /// Mark the named notes `Delivered` and broadcast the consumption. Called by
    /// the listener ONLY after the `check_user_feedback` response was written to
    /// the companion, so a dropped / failed write leaves the notes pending and
    /// the agent's next check re-delivers them (at-least-once).
    ///
    /// Delivery boundary: "delivered" means the response reached the agent's MCP
    /// companion over the UDS. The one remaining hop (companion → agent stdout)
    /// can only fail when the agent process is gone/closing — i.e. the turn is
    /// being torn down, at which point the note is moot (the agent won't act on
    /// it). A mid-wait cancel is already handled upstream by the listener's
    /// peer-close race (no commit), and after one that comes as the response is
    /// being written the companion commits nothing either. So this is the right boundary for a best-effort steering
    /// side-channel; an end-to-end ack would only cover the moot teardown tail.
    ///
    /// The mark happens under a single write lock; only notes still `Pending`
    /// flip (idempotent — a repeated commit, or a note already consumed by a
    /// racing call, is skipped) and only the ids actually flipped are emitted,
    /// so a double-commit can't double-broadcast.
    pub async fn commit_feedback_delivered(&self, conn_id: &str, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await else {
            return;
        };
        let id_set: std::collections::HashSet<&String> = ids.iter().collect();
        let delivered_at = chrono::Utc::now();
        let marked: Vec<String> = {
            let mut s = state.write().await;
            let mut marked = Vec::new();
            for f in s.feedback.iter_mut() {
                if f.status == FeedbackStatus::Pending && id_set.contains(&f.id) {
                    f.status = FeedbackStatus::Delivered;
                    f.delivered_at = Some(delivered_at);
                    marked.push(f.id.clone());
                }
            }
            marked
        };
        if !marked.is_empty() {
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::FeedbackConsumed {
                    ids: marked,
                    delivered_at,
                },
            )
            .await;
        }
    }

    /// Register a question the agent asks by itself on an ACP connection, and
    /// waits for (codeg-mcp's `ask_user_question` is `acp::kept_questions`'):
    /// park a one-shot
    /// in `pending_questions` keyed by a fresh `question_id`, broadcast the
    /// `QuestionRequest` (so every attached client renders the interactive card
    /// and a mid-turn attach recovers it from the snapshot), and hand the
    /// receiver back to the handler to await. `None` when the connection is
    /// gone (nothing to ask) OR when this connection already has a pending ask
    /// — see below.
    ///
    /// One pending ask per connection: `SessionState.pending_question` and the
    /// frontend card are single slots, so a second concurrent ask would
    /// overwrite the first's card/snapshot and orphan the first (still-parked)
    /// request with no way to answer it. The refused second one resolves as
    /// `declined`, so its agent proceeds with its own judgment instead of
    /// hanging. The check + insert are atomic under the registry lock.
    pub async fn register_question(
        &self,
        conn_id: &str,
        questions: Vec<QuestionSpec>,
    ) -> Option<RegisteredQuestion> {
        // Defense-in-depth: refuse to broadcast malformed/oversized specs
        // (None → the ask is declined, as for any other None path).
        if crate::acp::question::validate_specs(&questions).is_err() {
            return None;
        }
        let (state, emitter) = self.get_state_and_emitter(conn_id).await?;
        let question_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut reg = self.pending_questions.lock().await;
            if reg.values().any(|e| e.parent_connection_id == conn_id) {
                return None;
            }
            reg.insert(
                question_id.clone(),
                PendingQuestionEntry {
                    parent_connection_id: conn_id.to_string(),
                    questions: questions.clone(),
                    sender: tx,
                },
            );
        }
        // Ungated emit: the agent is blocked in the tool call, so the card must
        // show regardless of any turn-flag timing.
        emit_with_state(
            &state,
            &emitter,
            AcpEvent::QuestionRequest {
                question_id: question_id.clone(),
                questions,
            },
        )
        .await;
        // Teardown event-ordering race: `cancel_questions_by_parent` may have
        // drained this entry between the insert above and the emit just now. The
        // QuestionRequest we broadcast would then have no waiter, and the sweep's
        // QuestionResolved may have raced ahead of it — leaving a card up with no
        // live backend waiter. Emit a compensating QuestionResolved (ordered after
        // our QuestionRequest) and decline. (The listener's post-register token
        // re-check covers the complementary case: a register that lands entirely
        // after the sweep, which this presence check would not catch.)
        if self
            .compensate_if_question_drained(&question_id, &state, &emitter)
            .await
        {
            return None;
        }
        let nobodys = QuestionAnswer {
            declined: true,
            ..QuestionAnswer::default()
        };
        self.refuse_in_time(&state, conn_id, &question_id, Unanswered::Question(nobodys))
            .await;
        Some(RegisteredQuestion {
            question_id,
            answer_rx: rx,
        })
    }

    /// The card `id` of an agent another one started gets `answer` once nobody
    /// gave it another in time (`collab::stand_in`). One that is over by then
    /// stays as it ended.
    async fn refuse_in_time(
        &self,
        state: &Arc<tokio::sync::RwLock<crate::acp::SessionState>>,
        conn_id: &str,
        id: &str,
        answer: Unanswered,
    ) {
        if state.read().await.stand_in.is_none() {
            return;
        }
        let (this, conn_id, id) = (self.clone_ref(), conn_id.to_owned(), id.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(stand_in::ANSWER_WITHIN).await;
            let nobody = crate::acp::types::AnswerOrigin::Unattended;
            match answer {
                Unanswered::Question(answer) => {
                    this.answer_question_from(&conn_id, &id, answer, nobody).await
                }
                Unanswered::Plan(answer) => {
                    this.answer_plan_approval_from(&conn_id, &id, answer, nobody).await
                }
            }
        });
    }

    /// Put `what` in the report of the agent on `conn_id`, when nobody was there
    /// to give the answer it is about to get.
    async fn note_refused(
        &self,
        conn_id: &str,
        resolution: &crate::acp::types::AnswerResolution,
        what: String,
    ) {
        if resolution.origin != Some(crate::acp::types::AnswerOrigin::Unattended) {
            return;
        }
        let Some((state, _)) = self.get_state_and_emitter(conn_id).await else {
            return;
        };
        let stand_in = state.read().await.stand_in.clone();
        if let Some(stand_in) = stand_in {
            stand_in.refused(what).await;
        }
    }

    /// Returns `true` — after emitting a clearing `QuestionResolved` — when
    /// `question_id` is no longer pending, i.e. a teardown sweep drained it in the
    /// window after its `QuestionRequest` was broadcast. The compensating event is
    /// ordered after the request so no client keeps a card with no live backend
    /// waiter. Returns `false` (no emit) while the entry is still parked.
    async fn compensate_if_question_drained(
        &self,
        question_id: &str,
        state: &std::sync::Arc<tokio::sync::RwLock<crate::acp::SessionState>>,
        emitter: &EventEmitter,
    ) -> bool {
        let resolution = {
            let reg = self.pending_questions.lock().await;
            if reg.contains_key(question_id) {
                return false;
            }
            self.settled(question_id)
        };
        emit_with_state(
            state,
            emitter,
            AcpEvent::QuestionResolved {
                question_id: question_id.to_string(),
                resolution: Some(resolution),
            },
        )
        .await;
        true
    }

    /// How request `id` settled; a withdrawal is recorded when nothing was.
    /// Call with the request's pending map locked.
    fn settled(&self, id: &str) -> crate::acp::types::AnswerResolution {
        let mut log = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = log.by_id.get(id) {
            return r.clone();
        }
        let r = crate::acp::types::AnswerResolution::withdrawn();
        log.record(id, r.clone());
        r
    }

    /// Record how request `id` settled. Call with its pending map locked.
    pub(super) fn record_settled(&self, id: &str, resolution: crate::acp::types::AnswerResolution) {
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(id, resolution);
    }

    /// How a question or plan approval settled, when the manager still
    /// remembers it (7.3.1). `None`: still pending, or never seen here.
    pub fn resolution_of(&self, request_id: &str) -> Option<crate::acp::types::AnswerResolution> {
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_id
            .get(request_id)
            .cloned()
    }

    /// Mark connection `conn_id` as answered for the owner by an assistant
    /// (7.3.1), or not (`None`), and tell its windows.
    pub async fn set_ask_delegate(
        &self,
        conn_id: &str,
        delegate: Option<crate::acp::types::AskDelegate>,
    ) {
        if let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await {
            if state.read().await.ask_delegate == delegate {
                return;
            }
            state.write().await.ask_delegate = delegate;
            emit_with_state(&state, &emitter, AcpEvent::AskDelegate { delegate }).await;
        }
    }

    /// A question or plan approval of `conn_id` the assistant was answering
    /// is now the owner's: its windows notify them (7.3.1).
    pub async fn ask_forwarded(&self, conn_id: &str, request_id: &str, kind: &str) {
        if let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await {
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::AskForwarded {
                    request_id: request_id.to_string(),
                    kind: kind.to_string(),
                },
            )
            .await;
        }
    }

    /// Resolve a pending question with the user's submission (from any
    /// client). Removes the one-shot atomically (first answer wins; a duplicate /
    /// already-resolved id is an idempotent no-op), sends the self-describing
    /// outcome to the blocked handler, and broadcasts `QuestionResolved` so the
    /// card clears on every client. Routing uses the entry's stored parent
    /// connection (the `question_id` is the authoritative key), so a stale
    /// `conn_id` from the caller can't misroute.
    #[codeg_macros::boxed_async]
    pub async fn answer_question(
        &self,
        conn_id: &str,
        question_id: &str,
        answer: QuestionAnswer,
    ) -> Result<(), AcpError> {
        // One that couldn't be written down still waits.
        if pending_question_service::is_kept(question_id) {
            return self
                .answer_kept(question_id, &answer, crate::acp::types::AnswerOrigin::User)
                .await
                .map(|_| ())
                .map_err(|error| AcpError::protocol(error.to_string()));
        }
        // Already answered / canceled / gone elsewhere — idempotent success.
        self.answer_question_from(
            conn_id,
            question_id,
            answer,
            crate::acp::types::AnswerOrigin::User,
        )
        .await;
        Ok(())
    }

    /// Answer a pending question as `origin` — the one point every answer
    /// goes through (7.3.1). The first answer wins: the entry is taken out
    /// and its resolution recorded in one step, so a later answer learns
    /// whose took effect (`AlreadyAnswered`) instead of a bare success; one
    /// to a request no longer there is `Withdrawn`. Routing uses the entry's
    /// stored parent connection, so a stale `conn_id` can't misroute; only a
    /// question of a hosted connection, which has no entry, is answered on
    /// `conn_id`. One of codeg-mcp's goes by its id alone.
    pub async fn answer_question_from(
        &self,
        conn_id: &str,
        question_id: &str,
        answer: QuestionAnswer,
        origin: crate::acp::types::AnswerOrigin,
    ) -> crate::acp::types::AnswerOutcome {
        use crate::acp::types::{AnswerOutcome, AnswerResolution};
        if pending_question_service::is_kept(question_id) {
            return match self.answer_kept(question_id, &answer, origin).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::acp::manager",
                        question_id, %error, "[ask] an answer was not kept");
                    AnswerOutcome::Withdrawn
                }
            };
        }
        let (entry, outcome, resolution) = {
            let mut reg = self.pending_questions.lock().await;
            let Some(entry) = reg.remove(question_id) else {
                drop(reg);
                if let Some(earlier) = self.resolution_of(question_id).filter(|r| r.is_answer()) {
                    return AnswerOutcome::AlreadyAnswered(earlier);
                }
                let Some(hosted) = hosted::of(conn_id) else {
                    return AnswerOutcome::Withdrawn;
                };
                let outcome = hosted.answer_question(question_id, &answer, origin).await;
                if let AnswerOutcome::Answered(resolution) = &outcome {
                    self.record_settled(question_id, resolution.clone());
                }
                return outcome;
            };
            let outcome = build_outcome(&entry.questions, &answer);
            // The record is read back to people and assistants: a secret
            // the owner typed is the executor's alone.
            let recorded = crate::acp::question::redacted_outcome(&entry.questions, &answer);
            let resolution = AnswerResolution {
                answer: serde_json::to_value(&recorded).ok(),
                origin: Some(origin),
                at: chrono::Utc::now(),
            };
            self.record_settled(question_id, resolution.clone());
            (entry, outcome, resolution)
        };
        let asked = entry.questions.first().map(|spec| spec.question.as_str());
        let what = stand_in::question_in_words(asked);
        self.note_refused(&entry.parent_connection_id, &resolution, what)
            .await;
        // Ignore a dropped receiver: the listener may have abandoned the wait
        // (peer-close) at the same instant; the resolved-event below still clears
        // the card.
        let _ = entry.sender.send(outcome);
        if let Some((state, emitter)) = self.get_state_and_emitter(&entry.parent_connection_id).await
        {
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::QuestionResolved {
                    question_id: question_id.to_string(),
                    resolution: Some(resolution.clone()),
                },
            )
            .await;
        }
        AnswerOutcome::Answered(resolution)
    }

    /// Cancel a pending question of the agent's own — it took it back, or the
    /// connection is tearing down. Removes the one-shot (dropping the sender
    /// unblocks the handler with a declined outcome) and broadcasts
    /// `QuestionResolved` so the card clears. No-op if the question was already
    /// answered / gone, and for one that is kept.
    pub async fn cancel_question(&self, conn_id: &str, question_id: &str) {
        let _ = conn_id;
        let (entry, resolution) = {
            let mut reg = self.pending_questions.lock().await;
            let Some(entry) = reg.remove(question_id) else {
                return;
            };
            (entry, self.settled(question_id))
        };
        if let Some((state, emitter)) = self.get_state_and_emitter(&entry.parent_connection_id).await
        {
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::QuestionResolved {
                    question_id: question_id.to_string(),
                    resolution: Some(resolution),
                },
            )
            .await;
        }
    }

    /// Cancel every pending question of the agent's own parked on a connection
    /// whose turn is over or that is tearing down, so the entries — and the
    /// handlers parked on them — are reclaimed synchronously. Dropping each
    /// entry's sender unblocks its handler with a declined outcome; the
    /// `QuestionResolved` broadcast clears the card on every client. One asked
    /// with codeg-mcp's `ask_user_question` stays (`acp::kept_questions`).
    pub async fn cancel_questions_by_parent(&self, conn_id: &str) {
        // Remove every entry for this parent under the lock (dropping their
        // senders unblocks the parked handlers), then emit outside the lock —
        // the registry mutex is never held across an await.
        let drained: Vec<(String, crate::acp::types::AnswerResolution)> = {
            let mut reg = self.pending_questions.lock().await;
            let ids: Vec<String> = reg
                .iter()
                .filter(|(_, e)| e.parent_connection_id == conn_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .map(|id| {
                    reg.remove(&id);
                    let r = self.settled(&id);
                    (id, r)
                })
                .collect()
        };
        if drained.is_empty() {
            return;
        }
        // Best-effort card clear: depending on the teardown path the connection
        // may already be out of the map (`disconnect` removes it before the
        // run_connection cleanup guard fires this sweep), so tolerate `None` — the
        // core removal above already ran and the frontend clears on disconnect.
        if let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await {
            for (question_id, resolution) in drained {
                emit_with_state(
                    &state,
                    &emitter,
                    AcpEvent::QuestionResolved {
                        question_id,
                        resolution: Some(resolution),
                    },
                )
                .await;
            }
        }
    }

    /// Register a pending Grok `exit_plan_mode` approval on `conn_id`, broadcast
    /// `PlanApprovalRequest` (so every attached client renders the card and a
    /// mid-turn attach recovers it from the snapshot), and return the receiver
    /// the connection's ext handler awaits. `None` when the connection is gone
    /// (nothing to approve) OR when one is already pending on it (the agent is
    /// blocked in a single `exit_plan_mode` call; a second would orphan the
    /// first). Mirrors [`Self::register_question`].
    pub async fn register_plan_approval(
        &self,
        conn_id: &str,
        tool_call_id: String,
        plan_markdown: String,
    ) -> Option<RegisteredPlanApproval> {
        let (state, emitter) = self.get_state_and_emitter(conn_id).await?;
        let approval_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut reg = self.pending_plan_approvals.lock().await;
            if reg.values().any(|e| e.parent_connection_id == conn_id) {
                return None;
            }
            reg.insert(
                approval_id.clone(),
                PendingPlanApprovalEntry {
                    parent_connection_id: conn_id.to_string(),
                    sender: tx,
                },
            );
        }
        // Ungated emit: the agent is blocked in the tool call, so the card must
        // show regardless of any turn-flag timing.
        emit_with_state(
            &state,
            &emitter,
            AcpEvent::PlanApprovalRequest {
                approval_id: approval_id.clone(),
                tool_call_id,
                plan_markdown,
            },
        )
        .await;
        // Teardown event-ordering race (mirrors `register_question`): the
        // cleanup guard's `cancel_plan_approvals_by_parent` may have drained this
        // entry between the insert above and the emit just now — its
        // `PlanApprovalResolved` could then have raced ahead of our
        // `PlanApprovalRequest`, leaving a card up with no live backend waiter.
        // Emit a compensating `PlanApprovalResolved` (ordered after our request)
        // and decline.
        if self
            .compensate_if_plan_approval_drained(&approval_id, &state, &emitter)
            .await
        {
            return None;
        }
        let nobodys = PlanApprovalAnswer {
            decision: PlanApprovalDecision::RequestChanges,
            feedback: Some(stand_in::REFUSED.to_owned()),
        };
        self.refuse_in_time(&state, conn_id, &approval_id, Unanswered::Plan(nobodys))
            .await;
        Some(RegisteredPlanApproval {
            approval_id,
            answer_rx: rx,
        })
    }

    /// Returns `true` — after emitting a clearing `PlanApprovalResolved` — when
    /// `approval_id` is no longer pending, i.e. a teardown sweep drained it in the
    /// window after its `PlanApprovalRequest` was broadcast. Mirrors
    /// [`Self::compensate_if_question_drained`].
    async fn compensate_if_plan_approval_drained(
        &self,
        approval_id: &str,
        state: &std::sync::Arc<tokio::sync::RwLock<crate::acp::SessionState>>,
        emitter: &EventEmitter,
    ) -> bool {
        let resolution = {
            let reg = self.pending_plan_approvals.lock().await;
            if reg.contains_key(approval_id) {
                return false;
            }
            self.settled(approval_id)
        };
        emit_with_state(
            state,
            emitter,
            AcpEvent::PlanApprovalResolved {
                approval_id: approval_id.to_string(),
                resolution: Some(resolution),
            },
        )
        .await;
        true
    }

    /// Resolve a pending plan approval with the user's decision (from any
    /// client). Removes the one-shot atomically (first answer wins; a duplicate /
    /// already-resolved id is an idempotent no-op), sends the decision to the
    /// blocked ext handler, and broadcasts `PlanApprovalResolved` so the card
    /// clears on every client. Routing uses the entry's stored parent connection
    /// (the `approval_id` is the authoritative key), so a stale `conn_id` from the
    /// caller can't misroute. Mirrors [`Self::answer_question`].
    #[codeg_macros::boxed_async]
    pub async fn answer_plan_approval(
        &self,
        conn_id: &str,
        approval_id: &str,
        answer: PlanApprovalAnswer,
    ) -> Result<(), AcpError> {
        // Already answered / canceled / gone elsewhere — idempotent success.
        self.answer_plan_approval_from(
            conn_id,
            approval_id,
            answer,
            crate::acp::types::AnswerOrigin::User,
        )
        .await;
        Ok(())
    }

    /// Answer a pending plan approval as `origin`: the one point every answer
    /// goes through. As [`Self::answer_question_from`].
    pub async fn answer_plan_approval_from(
        &self,
        conn_id: &str,
        approval_id: &str,
        answer: PlanApprovalAnswer,
        origin: crate::acp::types::AnswerOrigin,
    ) -> crate::acp::types::AnswerOutcome {
        use crate::acp::types::{AnswerOutcome, AnswerResolution};
        let _ = conn_id;
        let (entry, resolution) = {
            let mut reg = self.pending_plan_approvals.lock().await;
            let Some(entry) = reg.remove(approval_id) else {
                let earlier = self.resolution_of(approval_id);
                return match earlier {
                    Some(r) if r.is_answer() => AnswerOutcome::AlreadyAnswered(r),
                    _ => AnswerOutcome::Withdrawn,
                };
            };
            let resolution = AnswerResolution {
                answer: serde_json::to_value(&answer).ok(),
                origin: Some(origin),
                at: chrono::Utc::now(),
            };
            self.record_settled(approval_id, resolution.clone());
            (entry, resolution)
        };
        let what = stand_in::PLAN.to_owned();
        self.note_refused(&entry.parent_connection_id, &resolution, what)
            .await;
        // Ignore a dropped receiver: the handler may have abandoned the wait
        // (teardown) at the same instant; the resolved event below still clears
        // the card.
        let _ = entry.sender.send(answer);
        if let Some((state, emitter)) =
            self.get_state_and_emitter(&entry.parent_connection_id).await
        {
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::PlanApprovalResolved {
                    approval_id: approval_id.to_string(),
                    resolution: Some(resolution.clone()),
                },
            )
            .await;
        }
        AnswerOutcome::Answered(resolution)
    }

    /// Cancel every pending plan approval parked on a connection that is tearing
    /// down (the `run_connection` cleanup guard calls this). Dropping each
    /// entry's sender resolves the handler's await as a disconnect (Grok keeps
    /// plan mode active, re-surfaces on reconnect); the `PlanApprovalResolved`
    /// broadcast clears the card. Mirrors [`Self::cancel_questions_by_parent`].
    pub async fn cancel_plan_approvals_by_parent(&self, conn_id: &str) {
        let drained: Vec<(String, crate::acp::types::AnswerResolution)> = {
            let mut reg = self.pending_plan_approvals.lock().await;
            let ids: Vec<String> = reg
                .iter()
                .filter(|(_, e)| e.parent_connection_id == conn_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .map(|id| {
                    reg.remove(&id);
                    let r = self.settled(&id);
                    (id, r)
                })
                .collect()
        };
        if drained.is_empty() {
            return;
        }
        // Best-effort card clear: the connection may already be out of the map
        // (disconnect removes it before this sweep), so tolerate `None`.
        if let Some((state, emitter)) = self.get_state_and_emitter(conn_id).await {
            for (approval_id, resolution) in drained {
                emit_with_state(
                    &state,
                    &emitter,
                    AcpEvent::PlanApprovalResolved {
                        approval_id,
                        resolution: Some(resolution),
                    },
                )
                .await;
            }
        }
    }

    /// Take the prompt locks of every connection working on `rows`: those bound
    /// to one of the conversations, plus those not bound to any conversation
    /// yet whose session is one of theirs (`agent_type` + `external_id`) — a
    /// connection binds its conversation only on its first prompt, so a
    /// conversation opened but not yet prompted is still worked on by it.
    /// Locks are taken in connection-id order, so two moves can't deadlock.
    ///
    /// A connection that appears after this returns is not covered; the
    /// relocation fence (see [`Self::mark_relocated`]) is what stops it from
    /// running a turn in the old folder.
    #[codeg_macros::boxed_async]
    pub async fn lock_conversation_connections(
        &self,
        rows: &[RelocatingConversation],
    ) -> ConversationConnectionsLock {
        // Read each state after letting go of the map: never wait on a state
        // lock while holding the map lock.
        let all: Vec<_> = {
            let conns = self.connections.lock().await;
            conns
                .iter()
                .map(|(id, conn)| {
                    (
                        id.clone(),
                        conn.agent_type,
                        conn.state.clone(),
                        conn.prompt_lock.clone(),
                    )
                })
                .collect()
        };
        let mut matched = Vec::new();
        for (id, agent_type, state, lock) in all {
            let s = state.read().await;
            let hit = match s.conversation_id {
                Some(cid) => rows.iter().any(|r| r.id == cid),
                None => s.external_id.as_deref().is_some_and(|eid| {
                    rows.iter().any(|r| {
                        r.agent_type == agent_type && r.external_id.as_deref() == Some(eid)
                    })
                }),
            };
            if hit {
                matched.push((id, lock));
            }
        }
        matched.sort_by(|a, b| a.0.cmp(&b.0));
        let mut guards = Vec::with_capacity(matched.len());
        let mut connection_ids = Vec::with_capacity(matched.len());
        for (id, lock) in matched {
            guards.push(lock.lock_owned().await);
            connection_ids.push(id);
        }
        ConversationConnectionsLock {
            connection_ids,
            _guards: guards,
        }
    }

    /// The first reason any connection under `lock` must not be ended now:
    /// everything the idle sweep honours, plus a turn in flight and an open
    /// goal loop (its continuations are turns the agent starts itself, which
    /// `Prompting` never shows). Read while the prompt locks are held, so no
    /// prompt can be admitted between this and the move.
    #[codeg_macros::boxed_async]
    pub async fn busy_reason(&self, lock: &ConversationConnectionsLock) -> Option<ConnectionBusy> {
        let now = chrono::Utc::now();
        let states: Vec<_> = {
            let conns = self.connections.lock().await;
            lock.connection_ids
                .iter()
                .filter_map(|id| conns.get(id).map(|c| c.state.clone()))
                .collect()
        };
        for state in states {
            let s = state.read().await;
            if matches!(
                s.status,
                ConnectionStatus::Disconnected | ConnectionStatus::Error
            ) {
                continue;
            }
            if hosted::turn_in_flight(&s) || s.status == ConnectionStatus::Prompting {
                return Some(ConnectionBusy::Turn);
            }
            if let Some(reason) = teardown_blocker(&s, now) {
                return Some(reason);
            }
            if s.goal_active {
                return Some(ConnectionBusy::Goal);
            }
        }
        None
    }

    /// What `conn_id` is still doing now that its turn has ended — the input
    /// of `acp::turn_end_hold`. `None` when the connection is gone or its
    /// agent has ended.
    pub async fn turn_end_probe(
        &self,
        conn_id: &str,
    ) -> Option<crate::acp::turn_end_hold::TurnEndProbe> {
        let now = chrono::Utc::now();
        let (state, agent_type) = {
            let conns = self.connections.lock().await;
            let conn = conns.get(conn_id)?;
            (conn.state.clone(), conn.agent_type)
        };
        let s = state.read().await;
        crate::acp::turn_end_hold::probe(&s, agent_type, now)
    }

    /// End every connection under `lock` (all idle — the caller checked
    /// [`Self::busy_reason`]) and then release the locks. `let_go` does not
    /// take the prompt lock, so ending them while it is held cannot deadlock.
    pub async fn disconnect_locked(&self, lock: ConversationConnectionsLock) -> usize {
        let mut ended = 0;
        for id in &lock.connection_ids {
            if self.let_go(id).await.is_ok() {
                ended += 1;
            }
        }
        drop(lock);
        ended
    }

    /// Record that the user moved `conversation_ids` to another folder. Call
    /// after the rows are written and before the connection locks are
    /// released, so no prompt is admitted on an old-folder connection in
    /// between.
    pub fn mark_relocated(&self, conversation_ids: &[i32]) {
        let mut set = self.relocated.lock().unwrap_or_else(|e| e.into_inner());
        set.extend(conversation_ids.iter().copied());
    }

    /// For a conversation moved during this process's life, the folder it is in
    /// now (`(folder_id, path)`, read from the database); `None` when it was
    /// never moved — or its row or folder is gone — and no fence applies.
    pub async fn relocation_fence(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
    ) -> Option<(i32, String)> {
        let moved = {
            let set = self.relocated.lock().unwrap_or_else(|e| e.into_inner());
            set.contains(&conversation_id)
        };
        if !moved {
            return None;
        }
        let row = conversation::Entity::find_by_id(conversation_id)
            .one(db)
            .await
            .ok()
            .flatten()?;
        let folder = crate::db::entities::folder::Entity::find_by_id(row.folder_id)
            .one(db)
            .await
            .ok()
            .flatten()?;
        Some((folder.id, folder.path))
    }

    /// Refuse a prompt for a moved conversation on a connection launched
    /// anywhere but the folder the conversation is in now.
    async fn admit_relocated(
        &self,
        db: &DatabaseConnection,
        conversation_id: i32,
        launch_dir: Option<&std::path::Path>,
    ) -> Result<(), AcpError> {
        match self.relocation_fence(db, conversation_id).await {
            Some((folder_id, path)) if !launch_dir_matches(launch_dir, &path) => {
                tracing::info!(target: "codeg_lib::acp::manager", 
                    conversation_id,
                    folder_id,
                    "[ACP] prompt refused: the conversation was moved out of this \
                     connection's folder"
                );
                Err(AcpError::ConversationMoved {
                    conversation_id,
                    folder_id,
                })
            }
            _ => Ok(()),
        }
    }

    /// [`Self::find_connection_by_conversation_id`] restricted to connections
    /// on `instance` (`None`: any) launched in `dir` (`None`: any).
    pub async fn find_connection_by_conversation_id_in(
        &self,
        conversation_id: i32,
        instance: Option<&AgentInstanceId>,
        dir: Option<&str>,
    ) -> Option<String> {
        let connections = self.connections.lock().await;
        for (id, conn) in connections.iter() {
            if instance.is_some_and(|instance| conn.instance() != instance) {
                continue;
            }
            let state = conn.state.read().await;
            if state.standby || state.conversation_id != Some(conversation_id) {
                continue;
            }
            if let Some(dir) = dir {
                if !launch_dir_matches(state.working_dir.as_deref(), dir) {
                    continue;
                }
            }
            return Some(id.clone());
        }
        None
    }

    /// [`Self::find_connection_by_external_id`] restricted to connections
    /// on `instance` (`None`: any of `agent_type`) launched in `dir` (`None`:
    /// any). One session id can be live on two accounts of one agent (a
    /// shared history): only the conversation's own account is its.
    pub async fn find_connection_by_external_id_in(
        &self,
        external_id: &str,
        agent_type: AgentType,
        instance: Option<&AgentInstanceId>,
        dir: Option<&str>,
    ) -> Option<String> {
        let connections = self.connections.lock().await;
        for (id, conn) in connections.iter() {
            if conn.agent_type != agent_type {
                continue;
            }
            if instance.is_some_and(|instance| conn.instance() != instance) {
                continue;
            }
            let state = conn.state.read().await;
            if state.standby
                || (state.external_id.as_deref() != Some(external_id)
                    && !hosted::holds_session(id, external_id))
            {
                continue;
            }
            if let Some(dir) = dir {
                if !launch_dir_matches(state.working_dir.as_deref(), dir) {
                    continue;
                }
            }
            return Some(id.clone());
        }
        None
    }

    /// Resolve a conversation_id to its currently-active connection id, if any.
    /// Used by the by-conversation snapshot endpoint and the LifecycleSubscriber.
    /// Per-session state is acquired via `read().await` to avoid the
    /// `try_read`-skip false negative that would intermittently return None
    /// while `emit_with_state` is mid-update — the wait is microseconds.
    pub async fn find_connection_by_conversation_id(&self, conversation_id: i32) -> Option<String> {
        self.find_connection_by_conversation_id_in(conversation_id, None, None)
            .await
    }

    /// The in-flight user prompt for `conversation_id` and the instant its turn
    /// started, if a turn is currently running on its live connection. `Some`
    /// exactly between `UserMessage` and `TurnComplete` (see
    /// `SessionState.pending_user_message` / `pending_user_message_started_at`);
    /// `None` when no connection is bound to the conversation or no turn is in
    /// flight.
    ///
    /// Used by the detail endpoint to stamp the persisted in-flight user turn
    /// with the broadcast `message_id`, so a cross-client viewer's synthesized
    /// turn (keyed by that same id) dedups against it instead of rendering a
    /// second copy. The start instant lets the matcher tell the in-flight prompt
    /// apart from a prior identical one. One lock pass over the connections map,
    /// mirroring `find_connection_by_conversation_id`.
    pub async fn pending_user_message_for_conversation(
        &self,
        conversation_id: i32,
    ) -> Option<(
        crate::acp::session_state::PendingUserMessage,
        Option<chrono::DateTime<chrono::Utc>>,
    )> {
        let connections = self.connections.lock().await;
        for conn in connections.values() {
            let state = conn.state.read().await;
            if state.conversation_id == Some(conversation_id) {
                return state
                    .pending_user_message
                    .clone()
                    .map(|pending| (pending, state.pending_user_message_started_at));
            }
        }
        None
    }

    /// Resolve an `(external_id, agent_type)` (agent session) to its
    /// currently-active connection id, if any. Sibling to
    /// `find_connection_by_conversation_id`, used as the discovery fallback for
    /// the cross-client viewer attach: a connection binds its `conversation_id`
    /// only on the first prompt, but its `external_id` is set as soon as the
    /// session starts — so for a historical conversation opened by a second
    /// client *before* anyone has sent a prompt, the by-conversation lookup
    /// misses while this one still finds the live owner, letting the second
    /// client attach as a viewer instead of reusing the connection as a
    /// (mis-tagged) owner and later tearing it down.
    ///
    /// `agent_type` is part of the match because `external_id` is unique only
    /// per agent and account, not globally — without it, a session id shared
    /// across two agents could attach a viewer to the wrong agent's connection.
    pub async fn find_connection_by_external_id(
        &self,
        external_id: &str,
        agent_type: AgentType,
    ) -> Option<String> {
        self.find_connection_by_external_id_in(external_id, agent_type, None, None)
            .await
    }
}

/// The question or plan approval a session waits on: its kind (`question`
/// or `plan`), the first question or the plan's first line, and since when.
fn ask_wait(
    s: &crate::acp::SessionState,
) -> Option<(&'static str, String, chrono::DateTime<chrono::Utc>)> {
    if let Some(q) = &s.pending_question {
        let text = q
            .questions
            .first()
            .map(|x| x.question.chars().take(200).collect())
            .unwrap_or_default();
        return Some(("question", text, q.created_at));
    }
    s.pending_plan_approval.as_ref().map(|p| {
        let text = p
            .plan_markdown
            .lines()
            .map(|l| l.trim().trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .chars()
            .take(200)
            .collect();
        ("plan", text, p.created_at)
    })
}

/// The command a permission request would run, as one line of at most 200
/// characters: `rawInput.command` as the agent sent it — a string, or an argv
/// (a `sh -c` / `bash -lc` wrapper unwrapped to its script). `None` when the
/// tool call runs no command.
fn permission_command_preview(tool_call: &serde_json::Value) -> Option<String> {
    let command = tool_call.get("rawInput")?.get("command")?;
    let text = match command {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(argv) => {
            let parts: Vec<&str> = argv.iter().filter_map(|a| a.as_str()).collect();
            match parts.as_slice() {
                [shell, flag, script]
                    if matches!(
                        shell.rsplit('/').next(),
                        Some("sh" | "bash" | "zsh")
                    ) && matches!(*flag, "-c" | "-lc") =>
                {
                    (*script).to_string()
                }
                _ => parts.join(" "),
            }
        }
        _ => return None,
    };
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    Some(line.chars().take(200).collect())
}

/// [`ask_wait`] as the pet panel shows it (18 #2).
fn pet_ask(s: &crate::acp::SessionState) -> Option<crate::models::pet::PetAsk> {
    ask_wait(s).map(|(kind, text, _)| crate::models::pet::PetAsk { kind, text })
}

/// Answer a command that waited at a connection its conversation
/// (`conversation_id`) left.
fn not_done(command: ConnectionCommand, conversation_id: i32) {
    let gone = AcpError::ConnectionReplaced { conversation_id };
    match command {
        ConnectionCommand::Fork { reply, .. } => {
            let _ = reply.send(Err(gone));
        }
        ConnectionCommand::Steer { reply, .. } => {
            let _ = reply.send(Err(gone));
        }
        ConnectionCommand::Rewind { reply, .. } => {
            let _ = reply.send(Err(gone));
        }
        ConnectionCommand::SetMode { reply, .. }
        | ConnectionCommand::SetConfigOption { reply, .. } => {
            if let Some(reply) = reply {
                let _ = reply.send(Err(gone.to_string()));
            }
        }
        // Nobody waits for a word on the others, or hears that they were
        // dropped.
        _ => {}
    }
}

/// [`check_launch_instance`] for the conversation a connection's first prompt
/// goes to. One made for a new conversation may say nothing of its source yet:
/// it begins on `instance`, which was `picked` as the connection was opened.
async fn begin_on_instance(
    conn: &DatabaseConnection,
    conversation_id: i32,
    instance: &AgentInstanceId,
    picked: Option<&PickReason>,
) -> Result<(), AcpError> {
    if let Some(reason) = picked {
        let begins = async {
            let row = conversation::Entity::find_by_id(conversation_id)
                .one(conn)
                .await?
                .filter(|row| row.agent_type == instance.kind().as_wire());
            let Some(row) = row else {
                return Ok(false);
            };
            if !before::undecided(conn, &row).await? {
                return Ok(false);
            }
            before::write_first_source(conn, conversation_id, instance, reason).await?;
            Ok::<_, DbError>(true)
        };
        let begun = begins
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
        if begun {
            return Ok(());
        }
    }
    check_launch_instance(conn, conversation_id, instance).await
}

/// Check that conversation `conversation_id`, a row somebody else created,
/// runs on `instance`, the source of the connection about to open it or
/// send its first prompt: the one the row was written with, NULL being the
/// kind's own settings. Read only: moving a conversation to another source is
/// not a connect (`sources::switch`). A row that is gone has nothing to
/// check (its bind finds no live row either).
pub(crate) async fn check_launch_instance(
    conn: &DatabaseConnection,
    conversation_id: i32,
    instance: &AgentInstanceId,
) -> Result<(), AcpError> {
    let row = conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await
        .map_err(|e| {
            AcpError::protocol(format!(
                "conversation {conversation_id}: its account could not be read: {e}"
            ))
        })?;
    let Some(row) = row else {
        return Ok(());
    };
    let kind = instance.kind();
    if row.agent_type != kind.as_wire() {
        return Err(AcpError::protocol(format!(
            "conversation {conversation_id} is not a {kind} conversation"
        )));
    }
    let recorded = crate::acp::delegation::instances::conversation_instance(
        kind,
        row.agent_instance.as_deref(),
    );
    if &recorded == instance {
        return Ok(());
    }
    Err(wrong_account(conversation_id, &recorded, instance))
}

/// A connection on `instance` refused by conversation `conversation_id`,
/// which runs on `recorded`.
pub(crate) fn wrong_account(
    conversation_id: i32,
    recorded: &AgentInstanceId,
    instance: &AgentInstanceId,
) -> AcpError {
    AcpError::protocol(format!(
        "conversation {conversation_id} runs on {recorded}, not on {instance}: reopen it to \
         continue there"
    ))
}

/// Production impl of `ParentSessionLookup` for the delegation listener.
/// Resolves the parent's current `conversation_id` by reading its
/// `SessionState`.
#[derive(Clone)]
pub struct ConnectionManagerParentLookup {
    pub manager: Arc<ConnectionManager>,
}

#[async_trait::async_trait]
impl crate::acp::delegation::listener::ParentSessionLookup for ConnectionManagerParentLookup {
    async fn current_conversation_id(&self, parent_connection_id: &str) -> Option<i32> {
        let state = self.manager.get_state(parent_connection_id).await?;
        let snapshot = state.read().await;
        snapshot.conversation_id
    }
}

/// Production impl of `SessionFeedbackAccess` for the delegation listener's
/// `check_user_feedback` arm. Resolves the parent connection's pending feedback
/// by delegating to `ConnectionManager::read_pending_feedback` /
/// `commit_feedback_delivered`. Mirrors
/// `ConnectionManagerParentLookup` so the listener stays unit-testable with an
/// in-memory stub.
#[derive(Clone)]
pub struct ConnectionManagerFeedbackLookup {
    pub manager: Arc<ConnectionManager>,
}

#[async_trait::async_trait]
impl SessionFeedbackAccess for ConnectionManagerFeedbackLookup {
    async fn read_pending_feedback(
        &self,
        parent_connection_id: &str,
    ) -> Vec<PendingFeedback> {
        self.manager
            .read_pending_feedback(parent_connection_id)
            .await
    }

    async fn commit_feedback_delivered(&self, parent_connection_id: &str, ids: Vec<String>) {
        self.manager
            .commit_feedback_delivered(parent_connection_id, ids)
            .await
    }
}

/// Production impl of `SessionQuestionAccess`, for the delegation listener's
/// `ask_user_question` arm and for the questions of agents themselves. Mirrors
/// `ConnectionManagerFeedbackLookup` so the listener stays unit-testable with an
/// in-memory stub.
#[derive(Clone)]
pub struct ConnectionManagerQuestionLookup {
    pub manager: Arc<ConnectionManager>,
}

#[async_trait::async_trait]
impl SessionQuestionAccess for ConnectionManagerQuestionLookup {
    async fn register_question(
        &self,
        parent_connection_id: &str,
        questions: Vec<QuestionSpec>,
    ) -> Option<RegisteredQuestion> {
        self.manager
            .register_question(parent_connection_id, questions)
            .await
    }

    async fn ask(
        &self,
        parent_connection_id: &str,
        questions: Vec<QuestionSpec>,
        for_input: Option<String>,
        within: Option<Duration>,
        gone: tokio_util::sync::CancellationToken,
    ) -> codeg_protocol::acp::delegation::transport::AskAnswer {
        self.manager
            .ask_user(parent_connection_id, questions, for_input, within, gone)
            .await
    }

    async fn cancel_question(&self, parent_connection_id: &str, question_id: &str) {
        self.manager
            .cancel_question(parent_connection_id, question_id)
            .await
    }

    async fn cancel_questions_by_parent(&self, parent_connection_id: &str) {
        self.manager
            .cancel_questions_by_parent(parent_connection_id)
            .await
    }

    async fn went_unanswered(&self, question_id: &str) -> bool {
        let settled = self.manager.resolution_of(question_id);
        settled.and_then(|settled| settled.origin)
            == Some(crate::acp::types::AnswerOrigin::Unattended)
    }

    async fn cancel_turn(&self, connection_id: &str) {
        // The database the lifecycle installed at bootstrap; there is no other
        // way to reach it from inside a connection.
        let Some(db) = self.manager.selection.db().cloned() else {
            tracing::warn!(target: "codeg_lib::acp::manager", 
                "[ACP] cannot stop the turn conn={connection_id}: no database installed"
            );
            return;
        };
        if let Err(e) = self.manager.cancel(&db, connection_id).await {
            tracing::warn!(target: "codeg_lib::acp::manager", "[ACP] stopping the turn failed conn={connection_id}: {e}");
        }
    }
}

/// Production impl of [`SessionPlanApprovalAccess`] for the Grok `exit_plan_mode`
/// ext bridge. Registers / cancels the parent connection's pending plan approval
/// by delegating to `ConnectionManager`. Mirrors `ConnectionManagerQuestionLookup`
/// so the connection handler stays unit-testable with an in-memory stub.
#[derive(Clone)]
pub struct ConnectionManagerPlanApprovalLookup {
    pub manager: Arc<ConnectionManager>,
}

#[async_trait::async_trait]
impl SessionPlanApprovalAccess for ConnectionManagerPlanApprovalLookup {
    async fn register_plan_approval(
        &self,
        parent_connection_id: &str,
        tool_call_id: String,
        plan_markdown: String,
    ) -> Option<RegisteredPlanApproval> {
        self.manager
            .register_plan_approval(parent_connection_id, tool_call_id, plan_markdown)
            .await
    }

    async fn cancel_plan_approvals_by_parent(&self, parent_connection_id: &str) {
        self.manager
            .cancel_plan_approvals_by_parent(parent_connection_id)
            .await
    }
}

/// Turn what the probe session holds into the snapshot an editor reads.
///
/// Three steps, in this order:
///   1. drop the options no launch replays a saved value for
///      ([`config_option_never_replayed`]) — an editor offering one would store
///      a pick that is never applied (cline's provider, owned by the agent's
///      settings panel; env-pinned ones never reach the snapshot at all);
///   2. record which requested options the session did not end up holding
///      (`unapplied_config_ids`) — off this same snapshot, so no later push
///      can make it disagree with the options returned. `asserted` is what the
///      establishment confirmed holding (`SessionState::asserted_config_values`):
///      a pick replayed under the spelling the agent lists now (as the Claude
///      driver does with a retired model id) took if the session holds THAT
///      spelling;
///   3. only then rewrite the applied options to the agent's own pick
///      ([`report_agent_chosen_values`]), after which a requested model the
///      session never switched to would be indistinguishable from one it did.
///
/// [`config_option_never_replayed`]: crate::acp::connection::config_option_never_replayed
fn finish_probe_snapshot(
    mut snapshot: AgentOptionsSnapshot,
    agent_type: AgentType,
    env_pinned: &[String],
    requested: &BTreeMap<String, String>,
    asserted: &BTreeMap<String, String>,
    agent_chosen: &BTreeMap<String, String>,
) -> AgentOptionsSnapshot {
    use crate::acp::connection::config_option_never_replayed;
    let never_replayed = |id: &str| config_option_never_replayed(agent_type, env_pinned, id);
    snapshot
        .config_options
        .retain(|option| !never_replayed(&option.id));
    snapshot.unapplied_config_ids = unapplied_config_ids(
        &snapshot.config_options,
        requested,
        asserted,
        never_replayed,
    );
    if !requested.is_empty() {
        let applied_ids: Vec<String> = requested.keys().cloned().collect();
        report_agent_chosen_values(&mut snapshot.config_options, &applied_ids, agent_chosen);
    }
    snapshot
}

/// The requested options the probe session does not hold the requested value
/// for: rejected, skipped as no longer offered, or not listed at all — in
/// request order. A value counts as held under its requested spelling or the
/// one the establishment replayed and confirmed (`asserted`, see
/// [`finish_probe_snapshot`]). Options codeg never replays (`never_replayed`)
/// are left out: they are not in the snapshot, and no request could have set
/// them.
fn unapplied_config_ids(
    options: &[crate::acp::types::SessionConfigOptionInfo],
    requested: &BTreeMap<String, String>,
    asserted: &BTreeMap<String, String>,
    never_replayed: impl Fn(&str) -> bool,
) -> Vec<String> {
    use crate::acp::types::SessionConfigKindInfo;
    let holds = |id: &str, value: &str| {
        options
            .iter()
            .find(|o| o.id == id)
            .is_some_and(|o| match &o.kind {
                SessionConfigKindInfo::Select(select) => select.current_value == value,
                SessionConfigKindInfo::Boolean(boolean) => {
                    boolean.current_value == (value == "true")
                }
            })
    };
    requested
        .iter()
        .filter(|(id, _)| !never_replayed(id))
        .filter(|(id, value)| {
            let replayed_as = asserted.get(*id).filter(|healed| healed != value);
            !(holds(id, value) || replayed_as.is_some_and(|healed| holds(id, healed)))
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Make every option the probe applied a caller's selection to report the value
/// the agent picked on its own, instead of that selection.
///
/// Every consumer of the probe's snapshot reads an option's current value as
/// what it runs when the caller leaves it unset: the delegation settings panel
/// names its "Default" choice after it, and the task and automation editors
/// show and pin it for an option nobody touched. For an applied option that is
/// the agent's own pick, which the session no longer holds once the selection
/// is in — reporting the selection would label the user's model as the agent's
/// default. The options the agent derived from the selection (opencode's
/// `effort`, re-listed per model) keep the value it answered, because that is
/// what they run when unset given the selection.
///
/// `agent_chosen` is the establishment's own answer
/// (`SessionState::agent_chosen_config_values`). An applied id the agent never
/// answered with, or the snapshot does not carry, is left alone.
fn report_agent_chosen_values(
    options: &mut [crate::acp::types::SessionConfigOptionInfo],
    applied_ids: &[String],
    agent_chosen: &BTreeMap<String, String>,
) {
    use crate::acp::types::SessionConfigKindInfo;
    for option in options
        .iter_mut()
        .filter(|option| applied_ids.contains(&option.id))
    {
        let Some(chosen) = agent_chosen.get(&option.id) else {
            continue;
        };
        match &mut option.kind {
            SessionConfigKindInfo::Select(select) => select.current_value = chosen.clone(),
            SessionConfigKindInfo::Boolean(boolean) => boolean.current_value = chosen == "true",
        }
    }
}

/// Connection-manager fixtures shared by this module's tests and, through
/// `test-utils`, by the root package's `commands::conversations_manager_tests`.
#[cfg(any(test, feature = "test-utils"))]
pub mod test_support {
    use std::path::PathBuf;
    use std::sync::Arc;

    use tokio::sync::{mpsc, RwLock};

    use super::ConnectionManager;
    use crate::acp::connection::{AgentConnection, ConnectionCommand};
    use crate::acp::session_state::SessionState;
    use crate::acp::types::ConnectionStatus;
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::EventEmitter;

    /// Insert a connection with a LIVE command receiver so `send_prompt_inner`'s
    /// enqueue SUCCEEDS (the UserMessage broadcast is deferred until after a
    /// successful enqueue). Returns the receiver — keep it in scope for the
    /// test, otherwise the channel closes and the send fails.
    pub async fn insert_live_connection(
        mgr: &ConnectionManager,
        conn_id: &str,
        agent_type: AgentType,
        working_dir: Option<PathBuf>,
    ) -> mpsc::Receiver<ConnectionCommand> {
        let (tx, rx) = mpsc::channel::<ConnectionCommand>(4);
        let mut state = SessionState::new(
            conn_id.to_string(),
            agent_type,
            working_dir,
            "test-window".to_string(),
            None,
        );
        state.status = ConnectionStatus::Connected;
        let conn = AgentConnection {
            id: conn_id.to_string(),
            agent_type,
            instance: codeg_protocol::agent::AgentInstanceId::default_for(agent_type),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(RwLock::new(state)),
            emitter: EventEmitter::Noop,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        };
        mgr.connections
            .lock()
            .await
            .insert(conn_id.to_string(), conn);
        rx
    }

    /// Build a connection whose cmd_rx is drained by a spawned task that
    /// fakes the protocol-level fork reply. Returns the manager so the test
    /// can call `fork_session`. The fake reply task lives until it processes
    /// one Fork command, then exits.
    pub async fn manager_with_fake_fork(
        conn_id: &str,
        conversation_id: i32,
        forked_session_id: &str,
        original_session_id: &str,
    ) -> (Arc<ConnectionManager>, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<ConnectionCommand>(4);
        let mut state = SessionState::new(
            conn_id.to_string(),
            AgentType::ClaudeCode,
            None,
            "test-window".to_string(),
            None,
        );
        state.conversation_id = Some(conversation_id);
        state.status = ConnectionStatus::Connected;
        let conn = AgentConnection {
            id: conn_id.to_string(),
            agent_type: AgentType::ClaudeCode,
            instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::ClaudeCode),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(RwLock::new(state)),
            emitter: EventEmitter::Noop,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        };
        let mgr = Arc::new(ConnectionManager::new());
        {
            let mut map = mgr.connections.lock().await;
            map.insert(conn_id.to_string(), conn);
        }

        let forked = forked_session_id.to_string();
        let original = original_session_id.to_string();
        let join = tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                if let ConnectionCommand::Fork { reply, .. } = cmd {
                    let _ = reply.send(Ok(crate::acp::types::ForkProtocolResult {
                        forked_session_id: forked.clone(),
                        original_session_id: original.clone(),
                        inherited_selection: Default::default(),
                    }));
                    return;
                }
            }
        });
        (mgr, join)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{insert_live_connection, manager_with_fake_fork};
    use super::*;
    use crate::acp::connection::AgentConnection;

    /// A rename goes to the connection the conversation is open in, when its
    /// agent keeps titles.
    #[tokio::test]
    async fn a_rename_is_handed_to_the_conversations_connection() {
        let mgr = ConnectionManager::new();
        let mut receivers = Vec::new();
        for (id, conversation_id) in [("c-renamed", 7), ("c-other", 8)] {
            let commands = insert_live_connection(&mgr, id, AgentType::OpenClaw, None).await;
            let (titles, renames) = tokio::sync::mpsc::unbounded_channel();
            let state = mgr.connections.lock().await[id].state.clone();
            {
                let mut s = state.write().await;
                s.conversation_id = Some(conversation_id);
                s.standard.titles = Some(titles);
            }
            receivers.push((commands, renames));
        }
        // Without the capability there is nowhere to hand it.
        let _untitled = insert_live_connection(&mgr, "c-untitled", AgentType::OpenClaw, None).await;
        let state = mgr.connections.lock().await["c-untitled"].state.clone();
        state.write().await.conversation_id = Some(7);

        mgr.rename_live_session(7, "New name").await;
        assert_eq!(receivers[0].1.try_recv().as_deref(), Ok("New name"));
        assert!(receivers[1].1.try_recv().is_err());
    }

    /// A select option holding `current`; its value list plays no part here.
    fn probe_option(id: &str, current: &str) -> crate::acp::types::SessionConfigOptionInfo {
        use crate::acp::types::{SessionConfigKindInfo, SessionConfigSelectInfo};
        crate::acp::types::SessionConfigOptionInfo {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            category: None,
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: current.to_string(),
                options: Vec::new(),
                groups: Vec::new(),
            }),
            recommended_value: None,
        }
    }

    fn probe_snapshot(
        options: Vec<crate::acp::types::SessionConfigOptionInfo>,
    ) -> AgentOptionsSnapshot {
        AgentOptionsSnapshot {
            modes: None,
            config_options: options,
            available_commands: Vec::new(),
            prompt_capabilities: None,
            unapplied_config_ids: Vec::new(),
        }
    }

    fn current_of(snapshot: &AgentOptionsSnapshot, id: &str) -> Option<String> {
        use crate::acp::types::SessionConfigKindInfo;
        snapshot
            .config_options
            .iter()
            .find(|o| o.id == id)
            .map(|o| match &o.kind {
                SessionConfigKindInfo::Select(select) => select.current_value.clone(),
                SessionConfigKindInfo::Boolean(boolean) => boolean.current_value.to_string(),
            })
    }

    /// Cline advertises `provider` whenever the launch did NOT pin it (no
    /// `CLINE_PROVIDER` — the env filter would otherwise have removed it before
    /// this, and the test would pass for the wrong reason). No launch replays a
    /// saved provider, so no editor may offer one. Another agent's option of
    /// the same id is untouched.
    #[test]
    fn the_probe_leaves_out_what_no_launch_replays() {
        let cline = finish_probe_snapshot(
            probe_snapshot(vec![
                probe_option("provider", "cline"),
                probe_option("model", "claude-sonnet"),
            ]),
            AgentType::Cline,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert_eq!(current_of(&cline, "provider"), None);
        assert_eq!(
            current_of(&cline, "model").as_deref(),
            Some("claude-sonnet")
        );

        let codex = finish_probe_snapshot(
            probe_snapshot(vec![probe_option("provider", "openai")]),
            AgentType::Codex,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert_eq!(current_of(&codex, "provider").as_deref(), Some("openai"));
    }

    /// The probe and the launch replay ask the SAME question.
    #[test]
    fn never_replayed_is_one_rule_for_the_probe_and_the_replay() {
        use crate::acp::connection::config_option_never_replayed as never;
        assert!(never(AgentType::Cline, &[], "provider"));
        assert!(!never(AgentType::Cline, &[], "model"));
        assert!(!never(AgentType::Codex, &[], "provider"));
        let pinned = vec!["sandbox".to_string()];
        assert!(never(AgentType::Codex, &pinned, "sandbox"));
    }

    /// The editor asked for model B. The session holding A — the switch was
    /// rejected or skipped — lists `model`; holding B lists nothing. Decided
    /// BEFORE the applied options are rewritten to the agent's own pick (A
    /// here, deliberately different from the request), or B-held and
    /// A-held would read the same.
    #[test]
    fn the_probe_says_whether_the_requested_model_took() {
        let requested = BTreeMap::from([("model".to_string(), "model-b".to_string())]);
        let agent_chosen = BTreeMap::from([("model".to_string(), "model-a".to_string())]);

        let switched = finish_probe_snapshot(
            probe_snapshot(vec![
                probe_option("model", "model-b"),
                probe_option("effort", "high"),
            ]),
            AgentType::OpenCode,
            &[],
            &requested,
            &BTreeMap::new(),
            &agent_chosen,
        );
        assert!(switched.unapplied_config_ids.is_empty());
        assert_eq!(
            current_of(&switched, "model").as_deref(),
            Some("model-a"),
            "the applied option still reports the agent's own pick"
        );

        let stuck = finish_probe_snapshot(
            probe_snapshot(vec![
                probe_option("model", "model-a"),
                probe_option("effort", "low"),
            ]),
            AgentType::OpenCode,
            &[],
            &requested,
            &BTreeMap::new(),
            &agent_chosen,
        );
        assert_eq!(stuck.unapplied_config_ids, vec!["model".to_string()]);

        // Not listed at all: not held either.
        let gone = finish_probe_snapshot(
            probe_snapshot(vec![probe_option("effort", "low")]),
            AgentType::Grok,
            &[],
            &requested,
            &BTreeMap::new(),
            &agent_chosen,
        );
        assert_eq!(gone.unapplied_config_ids, vec!["model".to_string()]);
    }

    /// A saved Claude Code pick under a retired spelling is replayed as the
    /// one the agent lists now (by the Claude driver), and the
    /// establishment records that spelling as confirmed. Holding it means the
    /// request took; holding anything else still means it did not.
    #[test]
    fn a_replayed_respelling_counts_as_the_requested_model() {
        let requested = BTreeMap::from([("model".to_string(), "opus[1m]".to_string())]);
        let asserted = BTreeMap::from([("model".to_string(), "opus".to_string())]);
        let probe = |held: &str| {
            finish_probe_snapshot(
                probe_snapshot(vec![probe_option("model", held)]),
                AgentType::ClaudeCode,
                &[],
                &requested,
                &asserted,
                &BTreeMap::new(),
            )
            .unapplied_config_ids
        };
        assert!(probe("opus").is_empty());
        assert!(probe("opus[1m]").is_empty());
        assert_eq!(probe("sonnet"), vec!["model".to_string()]);
    }

    /// A switch is held when its state matches the request's wire spelling
    /// (`"true"` / `"false"`). An option codeg never replays is not reported:
    /// no request could have set it, so its absence says nothing.
    #[test]
    fn the_unapplied_list_reads_switches_and_skips_what_is_never_replayed() {
        use crate::acp::types::{SessionConfigBooleanInfo, SessionConfigKindInfo};
        let switch = |on: bool| crate::acp::types::SessionConfigOptionInfo {
            kind: SessionConfigKindInfo::Boolean(SessionConfigBooleanInfo { current_value: on }),
            ..probe_option("fast", "")
        };
        let requested = BTreeMap::from([
            ("fast".to_string(), "false".to_string()),
            ("provider".to_string(), "anthropic".to_string()),
        ]);
        let probe = |on: bool| {
            finish_probe_snapshot(
                probe_snapshot(vec![switch(on), probe_option("provider", "cline")]),
                AgentType::Cline,
                &[],
                &requested,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .unapplied_config_ids
        };
        assert!(probe(false).is_empty());
        assert_eq!(probe(true), vec!["fast".to_string()]);
    }

    /// A snapshot written before the field existed reads back as confirming
    /// nothing was left unapplied, rather than failing to deserialize.
    #[test]
    fn a_snapshot_without_the_unapplied_list_still_reads() {
        let snapshot: AgentOptionsSnapshot = serde_json::from_value(serde_json::json!({
            "modes": null,
            "config_options": [],
            "available_commands": [],
        }))
        .expect("an older snapshot deserializes");
        assert!(snapshot.unapplied_config_ids.is_empty());
    }

    #[test]
    fn the_unapplied_list_is_always_on_the_wire() {
        let snapshot = finish_probe_snapshot(
            probe_snapshot(Vec::new()),
            AgentType::Codex,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let wire = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(wire["unapplied_config_ids"], serde_json::json!([]));
    }

    /// The probe applies the caller's model, so the session it reads holds that
    /// model; the delegation panel names its "Default" choice after the
    /// snapshot's current value. Model ids from a live opencode 2.0.24 probe:
    /// the agent opened on `exo-free` and the caller asked for
    /// `step-5-preview-free`. The agent's own effort differs from the one it
    /// answered after the switch, so the test can tell which one survives.
    #[test]
    fn the_probe_reports_the_agents_own_pick_for_the_options_it_applied() {
        use crate::acp::types::{
            SessionConfigBooleanInfo, SessionConfigKindInfo, SessionConfigOptionInfo,
            SessionConfigSelectInfo,
        };
        let option = |id: &str, kind: SessionConfigKindInfo| SessionConfigOptionInfo {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            category: None,
            kind,
            recommended_value: None,
        };
        let select = |current: &str| {
            SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: current.to_string(),
                options: Vec::new(),
                groups: Vec::new(),
            })
        };
        let current = |options: &[SessionConfigOptionInfo], id: &str| {
            let option = options.iter().find(|o| o.id == id).expect("present");
            match &option.kind {
                SessionConfigKindInfo::Select(select) => select.current_value.clone(),
                SessionConfigKindInfo::Boolean(boolean) => boolean.current_value.to_string(),
            }
        };
        let mut options = vec![
            option("model", select("opencode/step-5-preview-free")),
            option("effort", select("default")),
            option("mode", select("plan")),
            option(
                "auto_approve",
                SessionConfigKindInfo::Boolean(SessionConfigBooleanInfo {
                    current_value: true,
                }),
            ),
        ];
        let agent_chosen: BTreeMap<String, String> = [
            ("model", "opencode/exo-free"),
            ("effort", "high"),
            ("mode", "build"),
            ("auto_approve", "false"),
        ]
        .into_iter()
        .map(|(id, value)| (id.to_string(), value.to_string()))
        .collect();
        // `provider` was applied but neither answered nor in the snapshot.
        let applied = ["model", "auto_approve", "provider"].map(String::from);

        report_agent_chosen_values(&mut options, &applied, &agent_chosen);

        assert_eq!(current(&options, "model"), "opencode/exo-free");
        assert_eq!(current(&options, "auto_approve"), "false");
        // Not applied: what the agent answered GIVEN the selection stands — the
        // default effort of the selected model, and a mode nobody asked for.
        assert_eq!(current(&options, "effort"), "default");
        assert_eq!(current(&options, "mode"), "plan");
    }

    #[tokio::test]
    async fn list_connections_reports_live_session_status() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::Codex, None, EventEmitter::Noop)
            .await;

        // The connection driver advances the shared session state through its
        // status events; inventory must report that authoritative state.
        let state = {
            let connections = mgr.connections.lock().await;
            connections.get("c1").unwrap().state.clone()
        };
        state.write().await.status = ConnectionStatus::Prompting;

        let rows = mgr.list_connections().await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "c1");
        assert_eq!(rows[0].status, ConnectionStatus::Prompting);
    }

    /// The restore gate reads the same session status. A connection still in
    /// its handshake counts; one whose driver has already published a terminal
    /// status (it is unwinding, its map entry not yet removed) does not — the
    /// filter `restore::live_agent_names` documents, which the frozen spawn-time
    /// copy used to defeat by reporting every entry as `Connecting`.
    #[tokio::test]
    async fn live_or_draining_agent_names_follows_session_status() {
        let mgr = ConnectionManager::new();
        for (id, agent_type) in [
            ("handshake", AgentType::Codex),
            ("errored", AgentType::ClaudeCode),
            ("closed", AgentType::Gemini),
        ] {
            mgr.insert_test_connection(id, agent_type, None, EventEmitter::Noop)
                .await;
        }
        for (id, status) in [
            ("handshake", ConnectionStatus::Connecting),
            ("errored", ConnectionStatus::Error),
            ("closed", ConnectionStatus::Disconnected),
        ] {
            mgr.get_state(id).await.unwrap().write().await.status = status;
        }

        assert_eq!(
            mgr.live_or_draining_agent_names().await,
            vec!["Codex CLI".to_string()]
        );
    }

    /// An agent that has left the connection map but not yet exited can still
    /// be appending to the transcript a restore is about to unlink, so the
    /// gate has to see it. `disconnect` drops the map entry immediately, which
    /// is why the pid is parked separately rather than the entry being kept.
    #[tokio::test]
    async fn disconnect_keeps_a_live_child_visible_after_the_map_entry_is_gone() {
        use std::sync::atomic::Ordering::SeqCst;
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let pid = {
            let conns = mgr.connections.lock().await;
            conns.get("c1").unwrap().child_pid.clone()
        };
        pid.store(4242, SeqCst); // spawned

        mgr.disconnect("c1").await.unwrap();
        assert!(
            mgr.list_connections().await.is_empty(),
            "the map entry goes immediately — that is the whole problem"
        );
        assert_eq!(
            mgr.live_or_draining_agent_names().await,
            vec!["Claude Code".to_string()]
        );
    }

    /// Closing a window tears down its agents the same way, and leaves them
    /// exiting rather than exited.
    #[tokio::test]
    async fn closing_a_window_also_keeps_its_children_visible() {
        use std::sync::atomic::Ordering::SeqCst;
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        {
            let conns = mgr.connections.lock().await;
            conns.get("c1").unwrap().child_pid.store(777, SeqCst);
        }
        assert_eq!(mgr.disconnect_by_owner_window("test-window").await, 1);
        assert_eq!(
            mgr.live_or_draining_agent_names().await,
            vec!["Codex CLI".to_string()]
        );
    }

    /// A connect that waited for its session to open hears why it did not,
    /// a credential in it masked.
    #[test]
    fn a_spawn_whose_session_did_not_open_says_why() {
        let spawned = |failure| SpawnOutcome {
            connection_id: "c1".to_string(),
            reused: false,
            failure,
        };
        assert_eq!(spawned(None).opened().expect("opened"), "c1");
        let error = spawned(Some(crate::acp::session_state::SessionLastError {
            message: "listed no models".to_string(),
            code: Some("no_model_listed".to_string()),
            details: None,
        }))
        .opened()
        .expect_err("it ended first");
        assert_eq!(error.told_code(), Some("no_model_listed"));
        assert_eq!(error.to_string(), "listed no models");
    }

    /// The Antigravity sign-out ends that agent's connections and nobody
    /// else's. Precision is the point: their processes would write the cleared
    /// credential back on their next refresh, while an unrelated agent's
    /// session has nothing to do with it and must survive.
    #[tokio::test]
    async fn disconnecting_one_agent_type_leaves_the_others_running() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("agy1", AgentType::Antigravity, None, EventEmitter::Noop)
            .await;
        mgr.insert_test_connection("agy2", AgentType::Antigravity, None, EventEmitter::Noop)
            .await;
        mgr.insert_test_connection("cdx", AgentType::Codex, None, EventEmitter::Noop)
            .await;

        assert_eq!(
            mgr.disconnect_source(&AgentInstanceId::default_for(AgentType::Antigravity)).await,
            2
        );
        let left: Vec<String> = mgr
            .list_connections()
            .await
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(left, vec!["cdx".to_string()]);

        // And they leave exiting, not exited — the same handoff every other
        // teardown makes, so the shutdown backstop can still reach them. They
        // are out of the map yet still named here, alongside the live Codex.
        assert_eq!(
            mgr.live_or_draining_agent_names().await,
            vec!["Codex CLI".to_string(), "Google Antigravity".to_string()]
        );

        // Nothing of that type left: a second pass is a no-op rather than an
        // error, which is what makes the sign-out safe to retry.
        assert_eq!(
            mgr.disconnect_source(&AgentInstanceId::default_for(AgentType::Antigravity)).await,
            0
        );
    }

    /// A pid of zero means BOTH "reaped" and "not spawned yet", so a
    /// connection torn down mid-spawn — which can publish a live pid moments
    /// later — must not be dismissed. It ages out instead.
    #[tokio::test]
    async fn a_child_that_has_not_published_a_pid_is_still_assumed_live() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        mgr.disconnect("c1").await.unwrap();
        assert_eq!(
            mgr.live_or_draining_agent_names().await,
            vec!["Codex CLI".to_string()],
            "within the grace window an unpublished pid counts as running"
        );

        // Backdate past the grace: now zero can only mean finished.
        {
            let mut draining = mgr.draining.lock().await;
            for child in draining.iter_mut() {
                child.parked_at = std::time::Instant::now() - DRAIN_GRACE * 2;
            }
        }
        assert!(mgr.live_or_draining_agent_names().await.is_empty());
        assert_eq!(
            mgr.draining.lock().await.len(),
            0,
            "reading prunes, so the list cannot grow without bound"
        );
    }

    /// `spawn_agent` takes the read side of `external_restore_lock` as its
    /// very first statement, so holding the write side is what makes a backup
    /// restore's "are any agents running?" check a real gate rather than a
    /// check-then-use with a multi-minute gap.
    #[tokio::test]
    async fn lock_out_new_connections_blocks_connection_establishment() {
        let mgr = ConnectionManager::new();
        let guard = mgr.lock_out_new_connections().await;
        assert!(
            mgr.external_restore_lock.try_read().is_err(),
            "no connection may be established while the lockout is held"
        );
        drop(guard);
        assert!(mgr.external_restore_lock.try_read().is_ok());
    }
    // Test-only: the budget itself is enforced at the append in
    // `SessionState::apply_event`, so nothing in this module's production code
    // names it — only the tests that pin the bound do.
    use crate::acp::feedback::MAX_FEEDBACK_ATTACHMENT_BYTES_PER_TURN;
    use crate::acp::session_state::SessionState;
    use crate::acp::types::ConnectionStatus;
    use crate::web::event_bridge::{EventEmitter, WebEvent, WebEventBroadcaster};
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::{broadcast, mpsc, RwLock};

    #[test]
    fn only_a_message_between_agents_goes_by_a_deliverys_id() {
        assert!(!may_go_by("cd-1", &PromptSource::user()));
        assert!(!may_go_by("cd-1", &PromptSource::user().by_client()));
        assert!(may_go_by("cd-1", &PromptSource::between_agents(true)));
        assert!(may_go_by("cd-1", &PromptSource::between_agents(false).going_on()));
        assert!(may_go_by("optimistic-9f3c1a2b", &PromptSource::user()));
        assert!(!may_go_by("turn-0", &PromptSource::between_agents(true)));
    }

    #[test]
    fn is_reserved_turn_id_matches_only_the_parser_namespace() {
        // Rejected: the parsers' `turn-<digits>` ids (an untrusted client id of
        // this shape would collide with a persisted transcript turn).
        assert!(is_reserved_turn_id("turn-0"));
        assert!(is_reserved_turn_id("turn-42"));
        // Accepted: anything else, including the real UI sender id shape and the
        // connection-scoped fallback shape.
        assert!(!is_reserved_turn_id("optimistic-9f3c1a2b"));
        assert!(!is_reserved_turn_id("user-conn-7"));
        assert!(!is_reserved_turn_id("turn-")); // no number
        assert!(!is_reserved_turn_id("turn-1a")); // not all digits
        assert!(!is_reserved_turn_id("turnabout-1"));
        assert!(!is_reserved_turn_id(""));
    }

    fn fake_connection(id: &str, conv_id: Option<i32>) -> AgentConnection {
        let (tx, _rx) = mpsc::channel(1);
        let mut state = SessionState::new(
            id.to_string(),
            crate::models::agent::AgentType::ClaudeCode,
            None,
            "test-window".to_string(),
            None,
        );
        state.conversation_id = conv_id;
        state.status = ConnectionStatus::Connected;
        AgentConnection {
            id: id.to_string(),
            agent_type: crate::models::agent::AgentType::ClaudeCode,
            instance: codeg_protocol::agent::AgentInstanceId::default_for(
                crate::models::agent::AgentType::ClaudeCode,
            ),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(RwLock::new(state)),
            emitter: EventEmitter::Noop,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }

    /// Spawn a two-level process tree: `sh` (the stand-in for the agent CLI)
    /// backgrounds a `sleep` grandchild (the stand-in for the agent's own
    /// children — an MCP server, a forked `node`) and records its pid. The
    /// grandchild is what the backstop assertions are about: it is the process
    /// that gets reparented and lingers when only the direct child is killed.
    ///
    /// Returns the direct child — keep it alive, dropping a `Child` does NOT
    /// kill it — and the grandchild pid.
    #[cfg(unix)]
    async fn spawn_process_tree(pidfile: &std::path::Path) -> (std::process::Child, i32) {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("sleep 30 & echo $! > '{}'; wait", pidfile.display()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sh");
        for _ in 0..150 {
            if let Ok(raw) = std::fs::read_to_string(pidfile) {
                if let Ok(pid) = raw.trim().parse::<i32>() {
                    return (child, pid);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Bail-out path still reaps the tree, so a failing test can't leave a
        // `sleep` behind for 30s.
        let _ = crate::process_tree::blocking::kill_tree(child.id());
        let _ = child.wait();
        panic!("grandchild never recorded its pid");
    }

    /// True once `pid` is gone. `kill(pid, 0)` sends no signal, it only probes
    /// existence; polling keeps the assertion from racing kernel teardown.
    #[cfg(unix)]
    async fn wait_until_dead(pid: i32) -> bool {
        for _ in 0..150 {
            // SAFETY: signal 0 only probes for existence; it sends no signal.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[cfg(unix)]
    fn is_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only probes for existence; it sends no signal.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Quit has to kill the agent's whole process TREE. Killing just the direct
    /// child leaves its children reparented and lingering — that orphan window
    /// is the entire reason the backstop exists.
    ///
    /// The test connection's command receiver is dropped, so the graceful path
    /// is unavailable and the kill can only come from the backstop.
    /// Unix-only (relies on `sh` / `kill(2)`).
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_all_backstop_kills_the_whole_agent_process_tree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut child, gpid) = spawn_process_tree(&dir.path().join("g.pid")).await;

        let mgr = ConnectionManager::new();
        let conn = fake_connection("conn-tree", None);
        conn.child_pid
            .store(child.id(), std::sync::atomic::Ordering::SeqCst);
        mgr.connections
            .lock()
            .await
            .insert("conn-tree".to_string(), conn);

        assert_eq!(mgr.disconnect_all_with(Vec::new).await, 1);
        assert!(
            wait_until_dead(gpid).await,
            "grandchild {gpid} survived — the quit backstop did not kill the tree"
        );
        let _ = child.wait();
    }

    /// A connection still `Connecting` when quit begins publishes its pid AFTER
    /// the map is drained. Reading the pids up front would see `0` there and
    /// skip it, leaking exactly the orphan this exists to kill — so the load
    /// has to happen after the grace window, from the live cell.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_all_backstop_reaches_a_child_that_spawns_during_the_grace_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut child, gpid) = spawn_process_tree(&dir.path().join("g.pid")).await;

        let mgr = ConnectionManager::new();
        let conn = fake_connection("conn-late", None);
        // Still 0 at drain time, exactly like a connection whose agent process
        // hasn't launched yet.
        let cell = Arc::clone(&conn.child_pid);
        mgr.connections
            .lock()
            .await
            .insert("conn-late".to_string(), conn);

        let pid = child.id();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cell.store(pid, std::sync::atomic::Ordering::SeqCst);
        });

        assert_eq!(mgr.disconnect_all_with(Vec::new).await, 1);
        assert!(
            wait_until_dead(gpid).await,
            "grandchild {gpid} survived — a pid published during the grace window was missed"
        );
        let _ = child.wait();
    }

    /// The mirror image: once the agent process has been reaped, the `on_exit`
    /// callback zeroes the cell and the backstop must leave that pid alone.
    /// Without the clear, a quit fires `kill_tree` at a pid whose process is
    /// already dead and reaped — and if the OS recycled that number, the victim
    /// is an unrelated process tree.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_all_backstop_leaves_a_cleared_pid_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut child, gpid) = spawn_process_tree(&dir.path().join("g.pid")).await;

        let mgr = ConnectionManager::new();
        let conn = fake_connection("conn-cleared", None);
        conn.child_pid
            .store(child.id(), std::sync::atomic::Ordering::SeqCst);
        let cell = Arc::clone(&conn.child_pid);
        mgr.connections
            .lock()
            .await
            .insert("conn-cleared".to_string(), conn);

        // Stands in for the driver unwinding mid-window: the process is gone
        // and the guard has zeroed the cell.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cell.store(0, std::sync::atomic::Ordering::SeqCst);
        });

        assert_eq!(mgr.disconnect_all_with(Vec::new).await, 1);
        // Settle: a wrongly-issued SIGTERM would have landed by now.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            is_alive(gpid),
            "backstop killed a tree whose pid the driver had already cleared"
        );

        let _ = crate::process_tree::blocking::kill_tree(child.id());
        let _ = child.wait();
    }

    /// The Antigravity sign-out needs "no process of this agent is running",
    /// and a child an earlier `disconnect` left draining is exactly the one the
    /// map cannot see. It was asked to go — `disconnect` sends and returns —
    /// but nothing ever checked that it went, and while it lives it still holds
    /// the credential the sign-out is about to clear.
    ///
    /// The test connection's command receiver is dropped, so the graceful path
    /// is unavailable: this process can only die from the sweep.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_source_sweeps_a_child_left_draining_by_an_earlier_teardown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut child, gpid) = spawn_process_tree(&dir.path().join("g.pid")).await;

        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("agy-old", AgentType::Antigravity, None, EventEmitter::Noop)
            .await;
        mgr.connections
            .lock()
            .await
            .get("agy-old")
            .unwrap()
            .child_pid
            .store(child.id(), std::sync::atomic::Ordering::SeqCst);

        // Out of the map, into `draining` — a closed tab, say.
        mgr.disconnect("agy-old").await.unwrap();
        assert!(mgr.list_connections().await.is_empty());

        // Nothing live to end, so nothing to report — but its process is still
        // there, and that is what has to be gone.
        assert_eq!(
            mgr.disconnect_source(&AgentInstanceId::default_for(AgentType::Antigravity)).await,
            0
        );
        assert!(
            wait_until_dead(gpid).await,
            "grandchild {gpid} survived — a draining child of the same agent was never swept"
        );
        let _ = child.wait();
    }

    /// `kill_tree` sends `SIGTERM` and returns; `SIGTERM` can be caught or
    /// ignored. So "the kill call returned" is not "the agent is gone", and the
    /// sign-out's whole premise is that it IS gone before the credential goes.
    /// A process that ignores `SIGTERM` must still end up dead, via `SIGKILL`.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_source_escalates_to_sigkill_for_a_child_that_ignores_sigterm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut child, gpid) = spawn_sigterm_proof_tree(&dir.path().join("g.pid")).await;

        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("agy", AgentType::Antigravity, None, EventEmitter::Noop)
            .await;
        mgr.connections
            .lock()
            .await
            .get("agy")
            .unwrap()
            .child_pid
            .store(child.id(), std::sync::atomic::Ordering::SeqCst);

        assert_eq!(
            mgr.disconnect_source(&AgentInstanceId::default_for(AgentType::Antigravity)).await,
            1
        );

        // The target is this test's own child, so how it died is readable, and
        // signal 9 is the escalation: it ignores SIGTERM, so nothing softer did
        // this. `try_wait` rather than `wait` because it does not block — a
        // status from it means the process was dead by the time the sweep
        // returned, not merely that it died eventually. (Strictly it means
        // "dead a few microseconds after", which is as close to the ordering as
        // a caller outside the process can observe.)
        use std::os::unix::process::ExitStatusExt;
        let status = child
            .try_wait()
            .expect("read the target's status")
            .expect("target was still running when the sweep returned");
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "target survived SIGTERM and was never SIGKILLed"
        );
        assert!(
            wait_until_dead(gpid).await,
            "grandchild {gpid} survived — the escalation reached the target but not its tree"
        );
    }

    /// Every path that ends a connection also cancels its handshake. The
    /// `Disconnect` each sends goes unread until the session is established, so
    /// a path that skipped the cancel would leave a connection still starting
    /// up to finish its handshake — and its agent running — before it noticed.
    #[tokio::test]
    async fn every_disconnect_path_cancels_the_handshake() {
        let mgr = ConnectionManager::new();
        async fn connect(
            mgr: &ConnectionManager,
            id: &str,
            agent_type: AgentType,
        ) -> tokio_util::sync::CancellationToken {
            mgr.insert_test_connection(id, agent_type, None, EventEmitter::Noop)
                .await;
            mgr.connections.lock().await[id].handshake.clone()
        }

        let closed_tab = connect(&mgr, "closed-tab", AgentType::Codex).await;
        mgr.disconnect("closed-tab").await.unwrap();
        assert!(closed_tab.is_cancelled(), "disconnect");

        let closed_window = connect(&mgr, "closed-window", AgentType::Codex).await;
        mgr.disconnect_by_owner_window("test-window").await;
        assert!(closed_window.is_cancelled(), "disconnect_by_owner_window");

        let signed_out = connect(&mgr, "signed-out", AgentType::Antigravity).await;
        mgr.disconnect_source(&AgentInstanceId::default_for(AgentType::Antigravity)).await;
        assert!(signed_out.is_cancelled(), "disconnect_source");

        let quit = connect(&mgr, "quit", AgentType::Codex).await;
        mgr.disconnect_all_with(Vec::new).await;
        assert!(quit.is_cancelled(), "disconnect_all");
    }

    /// A native driver's CLI is on no connection's cell, and the app-server
    /// Codex connections share outlives them all: a quit still ends it, though
    /// its own shutdown would take far longer.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_all_ends_a_native_cli_no_connection_is_left_for() {
        use crate::driver::process::{self, LaunchSpec, ShutdownPolicy};
        use std::os::unix::process::ExitStatusExt;

        let spec = LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 30".into()],
            ..LaunchSpec::default()
        };
        let policy = ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(60));
        let child = process::spawn(&spec, policy).expect("spawn sh");
        let pid = child.id().expect("a running child");
        let own = move || -> Vec<u32> {
            let live = process::live_pids();
            live.into_iter().filter(|live| *live == pid).collect()
        };
        assert_eq!(own(), vec![pid]);

        let mgr = ConnectionManager::new();
        assert_eq!(mgr.disconnect_all_with(own).await, 0);
        let status = tokio::time::timeout(Duration::from_secs(10), child.exit_status())
            .await
            .expect("the backstop reached it")
            .expect("reaped");
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        assert!(own().is_empty(), "a reaped pid is nobody's to signal");
    }

    /// The case that made it matter: a draft switching agents disconnects the
    /// connection it is leaving, whose agent may not have answered Initialize
    /// yet. The `Disconnect` goes unread until the conversation loop starts,
    /// and Initialize waits up to 60 s, so the agent process outlived the
    /// disconnect by up to a minute.
    ///
    /// The agent is `sleep`, launched as a custom binary agent: it never
    /// answers. Unix-only (relies on `sleep` / `kill(2)`).
    #[cfg(unix)]
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_stops_an_agent_that_has_not_answered_initialize() {
        use crate::acp::custom_registry::{
            hydrate, hydrate_test_guard, BinaryPlatformSpec, CustomAgentDef, CustomAgentSpec,
            CustomDistributionKind,
        };

        // `hydrate` replaces a process-global map; hold its lock throughout.
        let _registry = hydrate_test_guard();
        let def = CustomAgentDef {
            registry_id: "never-answers".into(),
            name: "Never answers".into(),
            description: String::new(),
            version: "1.0.0".into(),
            distribution_kind: CustomDistributionKind::Binary,
            spec: CustomAgentSpec {
                binary: BTreeMap::from([(
                    crate::acp::registry::current_platform().to_string(),
                    BinaryPlatformSpec {
                        archive: "https://example.invalid/never-answers.tar.gz".into(),
                        // Nothing cached under this id, so the launch falls
                        // back to `sleep` on PATH.
                        cmd: "sleep".into(),
                        args: vec!["120".into()],
                        env: BTreeMap::new(),
                        sha256: None,
                    },
                )]),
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
        assert!(hydrate(std::slice::from_ref(&def)).is_empty());
        let agent_type = AgentType::custom("never-answers").unwrap();

        let mgr = ConnectionManager::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let launch = bare_launch(AgentInstanceId::default_for(agent_type));
        let id = mgr
            .spawn_agent(
                crate::acp::ext_launch::LaunchPurpose::Session,
                launch.instance.clone(),
                Some(dir.path().to_string_lossy().into_owned()),
                None,
                launch,
                "test-window".to_string(),
                EventEmitter::Noop,
                None,
                BTreeMap::new(),
            )
            .await
            .expect("the agent launches");
        let pid_cell = Arc::clone(&mgr.connections.lock().await[&id].child_pid);
        let mut pid = 0;
        for _ in 0..500 {
            pid = pid_cell.load(std::sync::atomic::Ordering::SeqCst);
            if pid != 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_ne!(pid, 0, "the agent process never started");
        // Up and still waiting to be answered, so whatever ends it below is
        // the disconnect and not the agent leaving on its own.
        assert!(is_alive(pid as i32), "the agent exited on its own");

        mgr.disconnect(&id).await.unwrap();

        // Longer than `wait_until_dead` allows, for a loaded CI machine; the
        // handshake used to hold on for up to 60 s.
        let mut gone = false;
        for _ in 0..500 {
            if !is_alive(pid as i32) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        hydrate(&[]);
        assert!(
            gone,
            "agent {pid} outlived its disconnect — the handshake kept it running"
        );
    }

    /// Like [`spawn_process_tree`], but both levels ignore `SIGTERM`: the shell
    /// sets it to `SIG_IGN`, which `sleep` then inherits across `exec`. Stands
    /// in for an agent that traps it and takes its time — or never leaves.
    #[cfg(unix)]
    async fn spawn_sigterm_proof_tree(pidfile: &std::path::Path) -> (std::process::Child, i32) {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "trap '' TERM; sleep 30 & echo $! > '{}'; wait",
                pidfile.display()
            ))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sh");
        for _ in 0..150 {
            if let Ok(raw) = std::fs::read_to_string(pidfile) {
                if let Ok(pid) = raw.trim().parse::<i32>() {
                    return (child, pid);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // SIGTERM would bounce off, so the bail-out path has to use SIGKILL.
        let config = kill_tree::Config {
            signal: "SIGKILL".to_string(),
            ..Default::default()
        };
        let _ = crate::process_tree::blocking::kill_tree_with_config(child.id(), &config);
        let _ = child.wait();
        panic!("grandchild never recorded its pid");
    }

    /// Build a broadcaster + subscribed receiver. Subscribing here (not lazily
    /// inside the test) ensures events emitted between construction and the
    /// first `recv` are buffered rather than dropped.
    fn make_test_broadcaster() -> (Arc<WebEventBroadcaster>, broadcast::Receiver<WebEvent>) {
        let bcast = Arc::new(WebEventBroadcaster::new());
        let rx = bcast.subscribe();
        (bcast, rx)
    }

    /// Thin wrapper around `ConnectionManager::insert_test_connection` so the
    /// existing in-crate tests keep their `insert_fake_connection(mgr, ...)`
    /// call shape after the public test helper landed.
    /// A launch of `instance` that sets and removes nothing.
    fn bare_launch(instance: AgentInstanceId) -> ResolvedLaunch {
        ResolvedLaunch {
            credential_binding: codeg_protocol::agent::CredentialBinding::new(
                instance.to_string(),
            ),
            instance,
            program: PathBuf::new(),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            provider_binding: None,
        }
    }

    async fn insert_fake_connection(
        mgr: &ConnectionManager,
        id: &str,
        agent_type: crate::models::agent::AgentType,
        working_dir: Option<PathBuf>,
        emitter: EventEmitter,
    ) {
        mgr.insert_test_connection(id, agent_type, working_dir, emitter)
            .await;
    }

    #[tokio::test]
    async fn refresh_connection_staleness_flags_only_drifted_running_sessions() {
        let mgr = ConnectionManager::new();
        // Test connections spawn with an empty fingerprint (insert_test_connection).
        insert_fake_connection(&mgr, "c1", AgentType::Codex, None, EventEmitter::Noop).await;
        // A different agent type that must stay untouched.
        insert_fake_connection(&mgr, "c2", AgentType::ClaudeCode, None, EventEmitter::Noop).await;

        // A real config change for Codex (fresh fp differs from the "" spawn fp).
        let mut fresh = HashMap::new();
        fresh.insert(AgentType::Codex, "codex-v2".to_string());
        let n = mgr
            .refresh_connection_staleness(&fresh, ConfigStaleKind::AgentConfig)
            .await;
        assert_eq!(n, 1, "only the Codex session is stale");
        assert!(
            mgr.get_state("c1").await.unwrap().read().await.config_stale,
            "Codex session flagged stale"
        );
        assert!(
            !mgr.get_state("c2").await.unwrap().read().await.config_stale,
            "ClaudeCode session untouched (agent not in the fresh set)"
        );

        // Re-running with the SAME fingerprint keeps it stale but is idempotent.
        let n2 = mgr
            .refresh_connection_staleness(&fresh, ConfigStaleKind::AgentConfig)
            .await;
        assert_eq!(n2, 1);

        // Reverting Codex back to its spawn fingerprint ("") clears staleness.
        let mut reverted = HashMap::new();
        reverted.insert(AgentType::Codex, String::new());
        let n3 = mgr
            .refresh_connection_staleness(&reverted, ConfigStaleKind::AgentConfig)
            .await;
        assert_eq!(n3, 0, "reverted config is no longer stale");
        assert!(
            !mgr.get_state("c1").await.unwrap().read().await.config_stale,
            "staleness cleared after revert"
        );
    }

    /// Subscribe directly to the per-connection event stream. Phase 4b
    /// removed the dual-broadcast through the global `WebEventBroadcaster`
    /// for ACP events; the per-connection stream is now the only delivery
    /// path tests can observe. Subscribe BEFORE triggering the producing
    /// call so events emitted between subscribe and recv buffer rather
    /// than drop.
    async fn subscribe_conn_stream(
        mgr: &ConnectionManager,
        conn_id: &str,
    ) -> broadcast::Receiver<std::sync::Arc<crate::acp::types::EventEnvelope>> {
        let state = mgr
            .get_state(conn_id)
            .await
            .expect("connection should be registered");
        let stream = state.read().await.in_process_stream();
        stream.subscribe()
    }

    /// Receive the first envelope from a per-connection stream. Times out
    /// after 200 ms to keep tests honest.
    async fn recv_first_acp_event(
        rx: &mut broadcast::Receiver<std::sync::Arc<crate::acp::types::EventEnvelope>>,
    ) -> crate::acp::types::EventEnvelope {
        let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("timed out waiting for acp event")
            .expect("per-connection stream closed");
        (*evt).clone()
    }

    /// Drain the connection's command receiver (non-blocking) and return one
    /// entry per enqueued `Prompt` command: its attached `user_message` payload
    /// (the cross-client broadcast the loop emits before the agent request),
    /// flattened to `(message_id, text blocks)`. The inner `Option` is `None`
    /// for a `Prompt` carrying no user message (delegation child / unbound).
    /// The vec length is the number of `Prompt` commands enqueued — useful for
    /// asserting the concurrency gate stopped a second one. Call after the
    /// producing await.
    fn drain_prompt_user_messages(
        cmd_rx: &mut mpsc::Receiver<crate::acp::connection::ConnectionCommand>,
    ) -> Vec<Option<(String, Vec<String>)>> {
        let mut out = Vec::new();
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let crate::acp::connection::ConnectionCommand::Prompt { user_message, .. } = cmd {
                out.push(user_message.map(|(id, blocks)| {
                    let texts = blocks
                        .iter()
                        .filter_map(|b| match b {
                            crate::acp::types::UserMessageBlock::Text { text } => {
                                Some(text.clone())
                            }
                            _ => None,
                        })
                        .collect::<Vec<String>>();
                    (id, texts)
                }));
            }
        }
        out
    }

    /// A minimal non-empty prompt for tests that exercise linking / status /
    /// caller-id behavior and don't care about the prompt content. (Empty
    /// prompts are now rejected before any side effects, so these tests must
    /// pass real content to reach the link path.)
    fn one_text_block() -> Vec<PromptInputBlock> {
        vec![PromptInputBlock::Text {
            text: "test prompt".into(),
        }]
    }

    /// Put a turn in flight on a connection inserted by
    /// [`insert_live_connection`] (which starts them `Connected`).
    async fn mark_prompting(mgr: &ConnectionManager, conn_id: &str) {
        let state = mgr.get_state(conn_id).await.expect("connection");
        state.write().await.status = ConnectionStatus::Prompting;
    }

    async fn state_of(mgr: &ConnectionManager, id: &str) -> Arc<tokio::sync::RwLock<SessionState>> {
        let conns = mgr.connections.lock().await;
        conns.get(id).expect("connection").state.clone()
    }

    /// The waiting setters hand back whatever the connection loop answered,
    /// and read a loop that went away without answering as the process gone.
    #[tokio::test]
    async fn waiting_setters_return_the_loops_answer() {
        use crate::acp::connection::SetterOutcome;
        let mgr = ConnectionManager::new();
        let mut rx = insert_live_connection(&mgr, "c-setter", AgentType::Codex, None).await;
        let loop_stub = tokio::spawn(async move {
            match rx.recv().await.expect("set mode enqueued") {
                ConnectionCommand::SetMode { mode_id, reply } => {
                    assert_eq!(mode_id, "plan");
                    let _ = reply.expect("a waiting caller attaches a reply").send(Ok(
                        SetterOutcome::Confirmed {
                            current: "plan".to_string(),
                        },
                    ));
                }
                _ => panic!("expected SetMode"),
            }
            match rx.recv().await.expect("set config option enqueued") {
                ConnectionCommand::SetConfigOption { reply, .. } => {
                    let _ = reply
                        .expect("a waiting caller attaches a reply")
                        .send(Err("agent says no".to_string()));
                }
                _ => panic!("expected SetConfigOption"),
            }
            match rx.recv().await.expect("set config option enqueued") {
                // Dropped unanswered, as a loop that ends mid-request does.
                ConnectionCommand::SetConfigOption { reply, .. } => drop(reply),
                _ => panic!("expected SetConfigOption"),
            }
            rx
        });

        assert_eq!(
            mgr.set_mode_and_wait("c-setter", "plan".to_string())
                .await
                .unwrap(),
            SetterOutcome::Confirmed {
                current: "plan".to_string()
            }
        );
        assert!(matches!(
            mgr.set_config_option_and_wait("c-setter", "model".into(), "x".into())
                .await,
            Err(AcpError::Protocol(message)) if message == "agent says no"
        ));
        assert!(matches!(
            mgr.set_config_option_and_wait("c-setter", "model".into(), "x".into())
                .await,
            Err(AcpError::ProcessExited)
        ));
        loop_stub.await.unwrap();
        assert!(matches!(
            mgr.set_mode_and_wait("missing", "plan".to_string()).await,
            Err(AcpError::ConnectionNotFound(_))
        ));
    }

    /// The agent stops what the goal drives itself, or not at all: the turn
    /// is left alone, whoever started it.
    #[tokio::test]
    async fn a_goal_control_only_reaches_the_goal() {
        let mgr = ConnectionManager::new();
        let mut rx = insert_live_connection(&mgr, "c-goal", AgentType::Grok, None).await;
        mark_prompting(&mgr, "c-goal").await;
        state_of(&mgr, "c-goal").await.write().await.goal_active = true;

        let controlling = mgr.goal_control("c-goal", GoalControlAction::Clear);
        tokio::pin!(controlling);
        let command = tokio::select! {
            biased;
            _ = &mut controlling => panic!("the agent hasn't answered"),
            command = rx.recv() => command,
        };
        let Some(ConnectionCommand::GoalControl {
            action: GoalControlAction::Clear,
            reply: Some(reply),
        }) = command
        else {
            panic!("another command");
        };
        reply.send(false).unwrap();
        controlling.await.expect("the refusal is told by an event");
        assert!(rx.try_recv().is_err(), "the turn goes on");
    }

    #[tokio::test]
    async fn send_prompt_linked_attaches_user_message_to_prompt_for_root() {
        // A root send attaches the projected user-message payload to the
        // enqueued Prompt command (the connection loop emits the UserMessage
        // event itself, ordered before the agent request). With a live receiver
        // the enqueue succeeds and the payload is observable on the command.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/um-root").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-um-root";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/um-root")),
        )
        .await;

        let result = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "hello viewers".into(),
                }],
                Some(folder_id),
                None,
            )
            .await;
        assert!(
            result.is_ok(),
            "enqueue should succeed with a live receiver"
        );

        let prompts = drain_prompt_user_messages(&mut cmd_rx);
        assert_eq!(prompts.len(), 1, "exactly one Prompt enqueued");
        let um = prompts[0]
            .as_ref()
            .expect("root Prompt carries a user_message");
        assert!(
            um.0.starts_with("user-"),
            "connection-scoped id fallback, got {:?}",
            um.0
        );
        assert!(
            um.1.iter().any(|t| t == "hello viewers"),
            "user_message must carry the prompt text, got {um:?}"
        );
    }

    #[tokio::test]
    async fn linked_ui_prompt_leaves_the_user_blocks_untouched() {
        use crate::db::test_helpers;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/agent-routes").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-agent-routes";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::Codex,
            Some(PathBuf::from("/tmp/agent-routes")),
        )
        .await;

        mgr.send_prompt_linked_with_message_id(
            &db,
            conn_id,
            vec![PromptInputBlock::Text {
                text: "ask [@Antigravity](codeg://agent/antigravity) to review".into(),
            }],
            Some(folder_id),
            None,
            Some("optimistic-route".into()),
            PromptSource::user(),
        )
        .await
        .unwrap();

        let command = cmd_rx.try_recv().expect("one prompt command");
        let ConnectionCommand::Prompt {
            blocks,
            user_message,
            ..
        } = command
        else {
            panic!("expected prompt command");
        };
        // The routing frame is appended at the agent boundary in the connection
        // loop, never here: what the manager enqueues, persists and broadcasts
        // is exactly what the user typed.
        assert!(matches!(
            blocks.as_slice(),
            [PromptInputBlock::Text { text }]
                if text == "ask [@Antigravity](codeg://agent/antigravity) to review"
        ));
        let (message_id, user_blocks) = user_message.expect("root prompt is broadcast");
        assert_eq!(message_id, "optimistic-route");
        assert!(matches!(
            user_blocks.as_slice(),
            [crate::acp::types::UserMessageBlock::Text { text }]
                if text == "ask [@Antigravity](codeg://agent/antigravity) to review"
        ));
    }

    /// What Codeg appends to a prompt rides ITS prompt command and nothing
    /// else: the separators it is framed with survive (ingress scrubs only the
    /// user's blocks), and the row's title, the stored prompt and any broadcast
    /// see the prompt alone.
    #[tokio::test]
    async fn an_internal_suffix_rides_its_own_prompt_command_only() {
        use crate::db::test_helpers;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/brief-suffix").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-brief-suffix";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::Codex,
            Some(PathBuf::from("/tmp/brief-suffix")),
        )
        .await;

        let brief = crate::acp::agent_mentions::render_assistant_brief("Reviewer", "Cite lines.")
            .expect("brief");
        let conversation_id = mgr
            .send_prompt_linked_with_suffix(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "Review the diff".into(),
                }],
                Some(folder_id),
                None,
                vec![PromptInputBlock::Text {
                    text: brief.clone(),
                }],
                PromptSource::cli(),
            )
            .await
            .and_then(PromptSendOutcome::into_result)
            .unwrap()
            .expect("row bound");

        let ConnectionCommand::Prompt {
            blocks,
            user_message,
            internal_suffix,
            ..
        } = cmd_rx.try_recv().expect("one prompt command")
        else {
            panic!("expected prompt command");
        };
        assert!(matches!(
            blocks.as_slice(),
            [PromptInputBlock::Text { text }] if text == "Review the diff"
        ));
        let (_, shown) = user_message.expect("the clients see the prompt");
        assert_eq!(shown.len(), 1, "without the suffix");
        assert!(matches!(
            internal_suffix.as_slice(),
            [PromptInputBlock::Text { text }] if text == &brief
        ));
        assert!(brief.contains('\u{1e}'), "the brief keeps its separators");

        let row = conversation_service::get_by_id(&db.conn, conversation_id).await.unwrap();
        assert_eq!(row.title.as_deref(), Some("Review the diff"));

        // The next prompt on the same connection carries none.
        mgr.get_state(conn_id)
            .await
            .expect("live connection")
            .write()
            .await
            .turn_in_flight = false;
        mgr.send_prompt_linked(
            &db,
            conn_id,
            vec![PromptInputBlock::Text {
                text: "and also this".into(),
            }],
            Some(folder_id),
            None,
        )
        .await
        .unwrap();
        let ConnectionCommand::Prompt {
            internal_suffix, ..
        } = cmd_rx.try_recv().expect("second prompt command")
        else {
            panic!("expected prompt command");
        };
        assert!(internal_suffix.is_empty());
    }

    #[tokio::test]
    async fn reserved_route_separator_is_scrubbed_not_rejected() {
        // The separator is invisible and usually arrives inside content the user
        // did not author — an attached file's bytes land in `Resource.text`.
        // Rejecting made such a message permanently unsendable; the prompt must
        // go through with the character removed from EVERY copy.
        use crate::db::test_helpers;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/route-separator").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-route-separator";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::Codex,
            Some(PathBuf::from("/tmp/route-separator")),
        )
        .await;

        mgr.send_prompt_linked_with_message_id(
            &db,
            conn_id,
            vec![
                PromptInputBlock::Text {
                    text: "user\u{001e}frame".into(),
                },
                PromptInputBlock::Resource {
                    uri: "file:///tmp/records.dat".into(),
                    mime_type: Some("text/plain".into()),
                    text: Some("row-a\u{001e}row-b".into()),
                    blob: None,
                },
            ],
            Some(folder_id),
            None,
            Some("optimistic-reserved".into()),
            PromptSource::user(),
        )
        .await
        .expect("an invisible control character must not block the send");

        let ConnectionCommand::Prompt {
            blocks,
            user_message,
            ..
        } = cmd_rx.try_recv().expect("the prompt still reaches the agent")
        else {
            panic!("expected prompt command");
        };
        assert!(matches!(
            blocks.as_slice(),
            [
                PromptInputBlock::Text { text },
                PromptInputBlock::Resource { text: Some(resource), .. },
            ] if text == "userframe" && resource == "row-arow-b"
        ));
        // The broadcast copy is projected from the SAME scrubbed blocks, so the
        // stored, displayed, and on-the-wire messages cannot drift apart.
        let (_, user_blocks) = user_message.expect("root prompt is broadcast");
        assert!(matches!(
            user_blocks.first(),
            Some(crate::acp::types::UserMessageBlock::Text { text }) if text == "userframe"
        ));
    }

    #[tokio::test]
    async fn send_prompt_linked_refuses_a_session_owned_by_another_conversation() {
        // The connection holds a session that ALREADY belongs to a different
        // row, so no bind can make this row own it.
        //
        // The retry is the whole point of the test. `ConversationLinked` is
        // applied to `SessionState`, and `already_linked` is read from exactly
        // that field — so announcing the link before the bind meant the first
        // call failed with the link latched, and the SECOND call skipped the
        // entire link/bind block and dispatched the turn into a session this
        // row does not own. Both calls must fail identically, and neither may
        // enqueue a prompt.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/conflict").await;

        let holder = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::Codex,
            Some("owns the session".into()),
            None,
        )
        .await
        .unwrap();
        conversation_service::bind_external_id(&db.conn, holder.id, "S_SHARED", &[])
            .await
            .unwrap();
        let target = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::Codex,
            Some("the row the user is looking at".into()),
            None,
        )
        .await
        .unwrap();

        let mgr = ConnectionManager::new();
        let conn_id = "conn-conflict";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::Codex,
            Some(PathBuf::from("/tmp/conflict")),
        )
        .await;
        mgr.get_state(conn_id)
            .await
            .unwrap()
            .write()
            .await
            .external_id = Some("S_SHARED".into());

        for attempt in 1..=2 {
            let err = mgr
                .send_prompt_linked(
                    &db,
                    conn_id,
                    vec![PromptInputBlock::Text {
                        text: "should never reach the agent".into(),
                    }],
                    Some(folder_id),
                    Some(target.id),
                )
                .await
                .expect_err("a session owned by another row must be refused");
            assert!(
                err.to_string().contains("already bound"),
                "attempt {attempt} must name the conflict, got {err}"
            );
            assert!(
                mgr.get_state(conn_id)
                    .await
                    .unwrap()
                    .read()
                    .await
                    .conversation_id
                    .is_none(),
                "attempt {attempt} must leave the connection UNLINKED, or the next \
                 prompt takes the already_linked fast path and skips the bind"
            );
            assert!(
                drain_prompt_user_messages(&mut cmd_rx).is_empty(),
                "attempt {attempt} must not enqueue a prompt"
            );
        }

        // Neither row moved, and no split row was manufactured.
        assert_eq!(
            conversation_service::get_by_id(&db.conn, target.id)
                .await
                .expect("target")
                .external_id,
            None
        );
        assert_eq!(
            conversation_service::get_by_id(&db.conn, holder.id)
                .await
                .expect("holder")
                .external_id
                .as_deref(),
            Some("S_SHARED")
        );
    }

    #[tokio::test]
    async fn send_prompt_linked_rejects_second_prompt_while_turn_in_flight() {
        // Two clients co-controlling one connection can send near-
        // simultaneously. The first accepted prompt marks the turn in flight;
        // the second must be REJECTED with TurnInProgress (not enqueued behind
        // the active turn and silently dropped by the loop) so the frontend can
        // re-queue it. Only one Prompt reaches the connection loop.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/um-gate").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-um-gate";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/um-gate")),
        )
        .await;

        let first = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "first".into(),
                }],
                Some(folder_id),
                None,
            )
            .await;
        assert!(first.is_ok(), "first prompt accepted");

        let second = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "second".into(),
                }],
                Some(folder_id),
                None,
            )
            .await;
        assert!(
            matches!(second, Err(AcpError::TurnInProgress)),
            "second concurrent prompt must be rejected with TurnInProgress, got {second:?}"
        );

        let prompts = drain_prompt_user_messages(&mut cmd_rx);
        assert_eq!(
            prompts.len(),
            1,
            "only the first prompt reaches the loop; the second is rejected, not queued"
        );
    }

    /// A conversation codeg went away in the middle of, open on `conn_id`
    /// again: its folder, its id, when it was cut off, and what the agent is
    /// sent.
    async fn cut_off_conversation(
        db: &AppDatabase,
        mgr: &ConnectionManager,
        conn_id: &str,
        emitter: EventEmitter,
    ) -> (
        i32,
        i32,
        chrono::DateTime<chrono::Utc>,
        mpsc::Receiver<ConnectionCommand>,
    ) {
        use crate::db::test_helpers::{seed_conversation, seed_folder};
        let folder_id = seed_folder(db, "/tmp/cut-off").await;
        let cid = seed_conversation(db, folder_id, AgentType::ClaudeCode).await;
        let at = chrono::Utc::now();
        assert!(conversation_service::mark_cut_off(&db.conn, cid, at)
            .await
            .expect("mark"));
        let dir = Some(PathBuf::from("/tmp/cut-off"));
        let commands = mgr
            .insert_test_connection_live(conn_id, AgentType::ClaudeCode, dir, emitter)
            .await;
        (folder_id, cid, at, commands)
    }

    /// The mark of `cid`, once the last send on `conn_id` has let go of the
    /// prompt lock: a mark that goes back does so under it.
    async fn mark_after_send(
        db: &AppDatabase,
        mgr: &ConnectionManager,
        conn_id: &str,
        cid: i32,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        let lock = mgr.clone_prompt_lock(conn_id).await.expect("connection");
        let _over = lock.lock().await;
        conversation_service::get_by_id(&db.conn, cid)
            .await
            .expect("row")
            .cut_off_at
    }

    #[tokio::test]
    async fn the_next_prompt_clears_the_mark() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        mgr.install_selection_db(db.conn.clone());
        let (broadcaster, mut told) = make_test_broadcaster();
        let emitter = EventEmitter::test_web_only(broadcaster);
        let conn_id = "conn-cut-off";
        let (folder_id, cid, at, mut commands) =
            cut_off_conversation(&db, &mgr, conn_id, emitter).await;

        // The composer's.
        mgr.send_prompt_linked(
            &db,
            conn_id,
            one_text_block(),
            Some(folder_id),
            Some(cid),
        )
        .await
        .expect("sent");
        assert_eq!(mark_after_send(&db, &mgr, conn_id, cid).await, None);

        // One that names no conversation: a chat channel's into the session
        // that is open.
        let state = mgr.get_state(conn_id).await.expect("connection");
        state.write().await.turn_in_flight = false;
        assert!(conversation_service::mark_cut_off(&db.conn, cid, at)
            .await
            .expect("mark"));
        while told.try_recv().is_ok() {}
        mgr.send_prompt(conn_id, one_text_block(), PromptSource::user())
            .await
            .expect("sent");
        assert_eq!(mark_after_send(&db, &mgr, conn_id, cid).await, None);
        let cleared = std::iter::from_fn(|| told.try_recv().ok()).any(|event| {
            event.channel == crate::web::event_bridge::CONVERSATION_CHANGED_EVENT
                && event.payload["summary"]["id"] == cid
                && event.payload["summary"]["cut_off_at"].is_null()
        });
        assert!(cleared, "every client is told");
        assert_eq!(drain_prompt_user_messages(&mut commands).len(), 2);
    }

    #[tokio::test]
    async fn continue_twice_sends_once() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-continue";
        let (folder_id, cid, _, mut commands) =
            cut_off_conversation(&db, &mgr, conn_id, EventEmitter::Noop).await;
        let go_on = || {
            mgr.send_prompt_continuing(
                &db,
                conn_id,
                one_text_block(),
                Some(folder_id),
                Some(cid),
                None,
                PromptSource::user(),
            )
        };

        let first = go_on().await.expect("sent");
        assert_eq!(first, PromptSendOutcome::admitted(Some(cid)));
        // While the first one's turn runs, and after it.
        let second = go_on().await.expect("answered");
        assert_eq!(second, PromptSendOutcome::AlreadyContinued);
        let state = mgr.get_state(conn_id).await.expect("connection");
        state.write().await.turn_in_flight = false;
        let third = go_on().await.expect("answered");
        assert_eq!(third, PromptSendOutcome::AlreadyContinued);
        assert_eq!(drain_prompt_user_messages(&mut commands).len(), 1);
        assert_eq!(mark_after_send(&db, &mgr, conn_id, cid).await, None);
    }

    /// Nothing went out, so the turn is still there to continue.
    #[tokio::test]
    async fn a_refused_send_puts_the_mark_back() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-refused";
        let (folder_id, cid, at, commands) =
            cut_off_conversation(&db, &mgr, conn_id, EventEmitter::Noop).await;

        // A turn the agent started takes the connection.
        let state = mgr.get_state(conn_id).await.expect("connection");
        state.write().await.turn_in_flight = true;
        let busy = mgr
            .send_prompt_continuing(
                &db,
                conn_id,
                one_text_block(),
                Some(folder_id),
                Some(cid),
                None,
                PromptSource::user(),
            )
            .await;
        assert!(matches!(busy, Err(AcpError::TurnInProgress)), "{busy:?}");
        assert_eq!(mark_after_send(&db, &mgr, conn_id, cid).await, Some(at));

        // The connection is gone.
        state.write().await.turn_in_flight = false;
        drop(commands);
        let gone = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                one_text_block(),
                Some(folder_id),
                Some(cid),
            )
            .await;
        assert!(matches!(gone, Err(AcpError::ProcessExited)), "{gone:?}");
        assert_eq!(mark_after_send(&db, &mgr, conn_id, cid).await, Some(at));
    }

    /// The mark is there before the connection hears of the quit: its teardown
    /// settles the open turn as cancelled, like a stopped one.
    #[tokio::test]
    async fn quit_marks_before_disconnect() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/cut-off-quit").await;
        let mgr = ConnectionManager::new();
        mgr.install_selection_db(db.conn.clone());
        let mut agents = Vec::new();
        for (conn_id, running) in [("conn-running", true), ("conn-idle", false)] {
            let cid = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
            let mut commands =
                insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
            {
                let state = mgr.get_state(conn_id).await.expect("connection");
                let mut state = state.write().await;
                state.conversation_id = Some(cid);
                state.turn_in_flight = running;
            }
            let conn = db.conn.clone();
            agents.push(tokio::spawn(async move {
                let told = commands.recv().await;
                assert!(matches!(told, Some(ConnectionCommand::Disconnect)));
                let row = conversation_service::get_by_id(&conn, cid).await;
                let marked = row.expect("row").cut_off_at;
                conversation_service::update_status_if(
                    &conn,
                    cid,
                    ConversationStatus::InProgress,
                    ConversationStatus::Cancelled,
                )
                .await
                .expect("the teardown settles the turn");
                let row = conversation_service::get_by_id(&conn, cid).await;
                assert_eq!(row.expect("row").cut_off_at, marked);
                marked
            }));
        }

        assert_eq!(mgr.disconnect_all_with(Vec::new).await, 2);
        let idle = agents.pop().expect("idle").await.expect("no panic");
        let running = agents.pop().expect("running").await.expect("no panic");
        assert!(running.is_some());
        assert_eq!(idle, None);
    }

    /// So is a conversation with nothing but background work left, named on
    /// its row for the message that goes on with it.
    #[tokio::test]
    async fn quit_marks_what_only_runs_behind_an_ended_turn() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/cut-off-behind").await;
        let mgr = ConnectionManager::new();
        mgr.install_selection_db(db.conn.clone());
        let conn_id = "conn-behind";
        let cid = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        let _commands = insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
        let state = mgr.get_state(conn_id).await.expect("connection");
        let task: AcpEvent = serde_json::from_value(serde_json::json!({
            "type": "async_task",
            "delta": {
                "task_id": "b1", "spawned": true, "name": "pnpm test",
                "task_type": "shell", "state": "running",
            },
        }))
        .expect("a task");
        {
            let mut state = state.write().await;
            state.conversation_id = Some(cid);
            state.apply_event(&task);
        }

        mgr.disconnect_all_with(Vec::new).await;
        let row = conversation_service::get_by_id(&db.conn, cid)
            .await
            .expect("row");
        assert!(row.cut_off_at.is_some());
        let lost: Vec<&str> = row
            .background_work
            .iter()
            .map(|work| work.name.as_str())
            .collect();
        assert_eq!(lost, ["pnpm test"]);
    }

    #[tokio::test]
    async fn a_quit_is_told_to_the_next_start() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        mgr.install_selection_db(db.conn.clone());
        let begin = || ThisRun::begin(&db.conn, chrono::Utc::now());
        mgr.install_this_run(begin().await.expect("this run"));
        mgr.disconnect_all_with(Vec::new).await;
        assert!(begin().await.expect("the next one").after_a_quit());
    }

    /// A conversation, and an agent it started that is at work.
    async fn with_an_agent(db: &AppDatabase, mgr: &ConnectionManager) -> (i32, i32) {
        use crate::acp::collab::testing::{hand_over, idle, start_under};
        use crate::db::test_helpers::{seed_conversation, seed_folder};
        let folder_id = seed_folder(db, "/tmp/with-an-agent").await;
        let root = seed_conversation(db, folder_id, AgentType::ClaudeCode).await;
        let agent = start_under(&db.conn, root, "ui").await;
        hand_over(&db.conn, agent).await;
        mgr.install_collab(idle(&db.conn));
        (root, agent)
    }

    /// Which of them ends the work of the agents a conversation started, which
    /// keeps their reports back until the user writes again, and which leaves the
    /// connection.
    #[tokio::test]
    async fn each_way_to_stop_reaches_as_far_as_it_says() {
        use crate::acp::collab::testing::works;
        use crate::db::service::collab_service as svc;
        use crate::db::test_helpers::fresh_in_memory_db;
        // (what is called, the agent works on, the root is paused, it is open)
        for (by, works_on, is_paused, is_open) in [
            ("cancel", true, false, true),
            ("user_cancels", true, true, true),
            ("stop_work", false, false, true),
            ("let_go", true, false, false),
            ("disconnect", false, false, false),
        ] {
            let db = fresh_in_memory_db().await;
            let mgr = ConnectionManager::new();
            let (root, agent) = with_an_agent(&db, &mgr).await;
            let mut commands =
                insert_live_connection(&mgr, "c", AgentType::ClaudeCode, None).await;
            let state = mgr.get_state("c").await.expect("connection");
            state.write().await.conversation_id = Some(root);

            let done = match by {
                "cancel" => mgr.cancel(&db.conn, "c").await,
                "user_cancels" => mgr.user_cancels(&db.conn, "c").await,
                "stop_work" => mgr.stop_work(&db.conn, "c").await,
                "let_go" => mgr.let_go("c").await,
                _ => mgr.disconnect("c").await,
            };
            done.expect(by);
            assert_eq!(works(&db.conn, agent).await, works_on, "{by}");
            let row = svc::session(&db.conn, root).await.expect("read").expect("row");
            assert_eq!(row.paused_at.is_some(), is_paused, "{by}");
            assert_eq!(mgr.get_state("c").await.is_some(), is_open, "{by}");
            let told = commands.try_recv().expect(by);
            let expected = match by {
                "cancel" | "user_cancels" => matches!(told, ConnectionCommand::Cancel),
                "stop_work" => matches!(told, ConnectionCommand::StopWork),
                _ => matches!(told, ConnectionCommand::Disconnect),
            };
            assert!(expected, "{by}");
        }
    }

    /// The user's stop of an agent ends its work, not only its turn; the one
    /// that started it isn't stopped.
    #[tokio::test]
    async fn the_users_stop_of_an_agent_ends_its_work() {
        use crate::acp::collab::testing::works;
        use crate::db::service::collab_service as svc;
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let (root, agent) = with_an_agent(&db, &mgr).await;
        let _commands = insert_live_connection(&mgr, "c", AgentType::Codex, None).await;
        let state = mgr.get_state("c").await.expect("connection");
        state.write().await.conversation_id = Some(agent);
        mgr.user_cancels(&db.conn, "c").await.expect("stopped");
        assert!(!works(&db.conn, agent).await);
        let row = svc::session(&db.conn, root).await.expect("read").expect("row");
        assert_eq!(row.paused_at, None);
    }

    #[tokio::test]
    async fn stop_is_not_cut_off() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/cut-off-stop").await;
        let mgr = ConnectionManager::new();
        mgr.install_selection_db(db.conn.clone());
        let conn_id = "conn-stopped";
        let cid = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        let _commands = insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
        let state = mgr.get_state(conn_id).await.expect("connection");
        state.write().await.conversation_id = Some(cid);
        state.write().await.turn_in_flight = true;

        // The agent has not answered the stop yet.
        mgr.cancel(&db.conn, conn_id).await.expect("stop");
        assert!(state.read().await.turn_in_flight);
        mgr.disconnect_all_with(Vec::new).await;
        // A kill at that point leaves the next start nothing either.
        conversation_service::cancel_left_running(&db.conn, chrono::Utc::now())
            .await
            .expect("repair");
        let row = conversation_service::get_by_id(&db.conn, cid).await;
        assert_eq!(row.expect("row").cut_off_at, None);
    }

    #[tokio::test]
    async fn send_prompt_linked_rejects_empty_prompt_without_wedging_gate() {
        // An empty prompt is rejected BEFORE any side effects: it must NOT
        // create/link a conversation row, must NOT set the concurrency gate
        // (which — with no TurnComplete to clear it — would 409 every future
        // send), and the connection must stay usable for a real prompt.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/um-empty").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-um-empty";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/um-empty")),
        )
        .await;

        let rows_before = count_conversation_rows(&db).await;
        let empty = mgr
            .send_prompt_linked(&db, conn_id, vec![], Some(folder_id), None)
            .await;
        assert!(empty.is_err(), "an empty prompt must be rejected");
        assert_eq!(
            count_conversation_rows(&db).await,
            rows_before,
            "a rejected empty prompt must NOT create/link a conversation row"
        );
        assert!(
            !mgr.get_state(conn_id)
                .await
                .unwrap()
                .read()
                .await
                .turn_in_flight,
            "a rejected empty prompt must NOT set the concurrency gate"
        );

        // The connection is not wedged: a real prompt afterwards is accepted.
        let ok = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                vec![PromptInputBlock::Text { text: "hi".into() }],
                Some(folder_id),
                None,
            )
            .await;
        assert!(
            ok.is_ok(),
            "a real prompt after an empty one must still be accepted"
        );
        assert_eq!(
            drain_prompt_user_messages(&mut cmd_rx).len(),
            1,
            "exactly the one real prompt reached the loop"
        );
    }

    #[tokio::test]
    async fn send_prompt_returns_turn_in_progress_when_busy() {
        // The non-linked `send_prompt` path (used by the chat channel) must
        // surface `TurnInProgress` — NOT a connection-loss error — when a turn
        // is already in flight, so the chat channel treats it as a transient
        // busy rejection instead of tearing down the session.
        let mgr = ConnectionManager::new();
        let conn_id = "conn-busy";
        let _rx = insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
        mgr.get_state(conn_id)
            .await
            .unwrap()
            .write()
            .await
            .turn_in_flight = true;

        let res = mgr
            .send_prompt(
                conn_id,
                vec![PromptInputBlock::Text { text: "hi".into() }],
                PromptSource::chat_channel(),
            )
            .await;
        assert!(
            matches!(res, Err(AcpError::TurnInProgress)),
            "send_prompt must return TurnInProgress when a turn is in flight, got {res:?}"
        );
    }

    #[tokio::test]
    async fn fork_session_rejects_when_turn_in_flight() {
        // A fork re-points the live session; it must not run while a turn is in
        // flight (a racing send would route to the wrong session, and the Fork
        // command would be dropped by the in-turn loop). It rejects with
        // TurnInProgress so the caller re-queues, WITHOUT enqueuing a Fork.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-fork-busy";
        let mut cmd_rx = insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
        {
            let state = mgr.get_state(conn_id).await.unwrap();
            let mut s = state.write().await;
            s.conversation_id = Some(7); // fork requires a linked row
            s.turn_in_flight = true; // a turn is already running
        }

        let res = mgr.fork_session(&db, conn_id, None, None, None).await;
        assert!(
            matches!(res, Err(AcpError::TurnInProgress)),
            "fork must reject with TurnInProgress while a turn is in flight, got {res:?}"
        );
        assert!(
            cmd_rx.try_recv().is_err(),
            "a rejected fork must NOT enqueue a Fork command"
        );
    }

    #[tokio::test]
    async fn fork_session_failure_leaves_gate_clear_and_lock_free() {
        // A fork holds `prompt_lock` for its whole critical section and never
        // SETS `turn_in_flight`, so even when the fork FAILS (here: a dead
        // command receiver makes the `Fork` send error) the connection isn't
        // wedged — the gate stays clear and the prompt lock is released on the
        // error path. (A fork emits no TurnComplete, so a gate it had set would
        // have had nothing to clear it.)
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-fork-fail";
        // insert_fake_connection drops the cmd receiver → the Fork send fails.
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        mgr.get_state(conn_id)
            .await
            .unwrap()
            .write()
            .await
            .conversation_id = Some(9);

        let res = mgr.fork_session(&db, conn_id, None, None, None).await;
        assert!(res.is_err(), "fork with a dead receiver must fail");
        assert!(
            !mgr.get_state(conn_id)
                .await
                .unwrap()
                .read()
                .await
                .turn_in_flight,
            "a failed fork must leave the gate clear"
        );
        let lock = mgr.clone_prompt_lock(conn_id).await.unwrap();
        assert!(
            lock.try_lock().is_ok(),
            "a failed fork must release prompt_lock so the connection stays usable"
        );
    }

    #[tokio::test]
    async fn fork_persists_despite_caller_cancellation() {
        // Cancellation-shield regression. Once `fork_session` enqueues the `Fork`
        // command, the connection loop re-points the live session to S2 and emits
        // `SessionStarted{S2}` REGARDLESS of caller liveness (it ignores a dead
        // reply channel). So the DB persistence that records the two-row layout
        // must NOT be tied to the caller's future — a dropped caller (HTTP client
        // disconnect) must not strand the live session on S2 with the pre-fork S1
        // history orphaned. We drop the caller mid-fork (reply withheld), then
        // release the reply and assert the detached task STILL persists the
        // current row (→ S2, `[Fork]` title) and the sibling (→ S1).
        use crate::acp::connection::ConnectionCommand;
        use crate::db::test_helpers;
        use sea_orm::EntityTrait;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-shield").await;
        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Topic".into()),
            None,
        )
        .await
        .unwrap();
        conversation_service::bind_external_id(&db.conn, pre.id, "session-S1", &[])
            .await
            .unwrap();

        // Connection with a GATED fake fork reply: withheld until `go_tx` fires,
        // so we can drop the caller before the reply (and thus the persistence).
        let (tx, mut rx) = mpsc::channel::<ConnectionCommand>(4);
        let mut state = SessionState::new(
            "c-shield".to_string(),
            AgentType::ClaudeCode,
            None,
            "test-window".to_string(),
            None,
        );
        state.conversation_id = Some(pre.id);
        state.status = ConnectionStatus::Connected;
        let conn = AgentConnection {
            id: "c-shield".to_string(),
            agent_type: AgentType::ClaudeCode,
            instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::ClaudeCode),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(RwLock::new(state)),
            emitter: EventEmitter::Noop,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        };
        let mgr = ConnectionManager::new();
        mgr.connections
            .lock()
            .await
            .insert("c-shield".to_string(), conn);

        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let fake_loop = tokio::spawn(async move {
            if let Some(ConnectionCommand::Fork { reply, .. }) = rx.recv().await {
                go_rx.await.ok(); // withhold the reply until the test releases it
                let _ = reply.send(Ok(crate::acp::types::ForkProtocolResult {
                    forked_session_id: "session-S2".into(),
                    original_session_id: "session-S1".into(),
                    inherited_selection: Default::default(),
                }));
            }
            rx // keep the receiver alive
        });

        // Drive fork under a short timeout: it spawns the shielded task (which
        // enqueues `Fork` and blocks on the withheld reply), then the timeout
        // DROPS this caller future. The detached persistence task must survive.
        let timed = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            mgr.fork_session(&db, "c-shield", None, None, None),
        )
        .await;
        assert!(
            timed.is_err(),
            "caller must be dropped before the withheld reply is delivered"
        );

        // Nothing persisted yet (reply still withheld) — the row is untouched.
        let mid = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(
            mid.external_id.as_deref(),
            Some("session-S1"),
            "fork must not persist before the protocol reply"
        );

        // Release the reply: the DETACHED task completes the persistence even
        // though the caller is long gone.
        go_tx.send(()).ok();
        let _ = fake_loop.await;

        // Poll (bounded) until the two-row layout appears.
        let mut persisted = false;
        for _ in 0..200 {
            let current = conversation_service::get_by_id(&db.conn, pre.id)
                .await
                .unwrap();
            let rows = conversation::Entity::find().all(&db.conn).await.unwrap();
            let has_sibling = rows
                .iter()
                .any(|r| r.id != pre.id && r.external_id.as_deref() == Some("session-S1"));
            if current.external_id.as_deref() == Some("session-S2")
                && current.title.as_deref() == Some("[Fork] Topic")
                && has_sibling
            {
                persisted = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            persisted,
            "fork persistence must complete despite caller cancellation"
        );
    }

    #[tokio::test]
    async fn send_prompt_inner_does_not_set_gate_while_blocked_on_capacity() {
        // Cancellation-safety: the gate is set only AFTER reserving channel
        // capacity, with no await between the set and the send. If the future is
        // dropped while awaiting capacity (channel full), `turn_in_flight` must
        // remain false — otherwise a cancelled send would wedge the connection.
        let mgr = ConnectionManager::new();
        let conn_id = "conn-cancel";
        let _rx = insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
        // Fill the command channel to capacity (4, per insert_live_connection)
        // by sending DIRECTLY on the cloned sender — bypassing the gate — so the
        // next reserve() blocks.
        let tx = mgr
            .connections
            .lock()
            .await
            .get(conn_id)
            .unwrap()
            .cmd_tx
            .clone();
        for _ in 0..4 {
            tx.send(crate::acp::connection::ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text {
                    text: "filler".into(),
                }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .unwrap();
        }

        // send_prompt_inner now blocks on reserve(); drop it via a short timeout.
        let fut = mgr.send_prompt_inner(
            conn_id,
            vec![PromptInputBlock::Text {
                text: "blocked".into(),
            }],
            None,
            Vec::new(),
            None,
            None,
            None,
            Default::default(),
        );
        let res = tokio::time::timeout(std::time::Duration::from_millis(50), fut).await;
        assert!(
            res.is_err(),
            "send_prompt_inner should still be blocked on channel capacity"
        );
        assert!(
            !mgr.get_state(conn_id)
                .await
                .unwrap()
                .read()
                .await
                .turn_in_flight,
            "the gate must NOT be set while blocked on channel capacity (cancellation-safe)"
        );
    }

    /// A session cut for an edited message takes that message and nothing
    /// else (`RewindHold`): another prompt is busy, the edited one is admitted
    /// and releases the hold.
    #[tokio::test]
    async fn a_rewind_hold_admits_only_the_edited_message() {
        let mgr = ConnectionManager::new();
        let conn_id = "conn-hold";
        let _rx = insert_live_connection(&mgr, conn_id, AgentType::ClaudeCode, None).await;
        let state = mgr.get_state(conn_id).await.unwrap();
        state.write().await.rewind_hold = Some(crate::acp::rewind::RewindHold::new(
            "optimistic-edit".into(),
        ));
        let prompt = |id: Option<&str>| {
            (
                vec![PromptInputBlock::Text { text: "x".into() }],
                id.map(|id| (id.to_string(), Vec::new())),
            )
        };

        let (blocks, user) = prompt(Some("optimistic-other"));
        let other = mgr
            .send_prompt_inner(
                conn_id,
                blocks,
                user,
                Vec::new(),
                None,
                None,
                None,
                Default::default(),
            )
            .await;
        assert!(matches!(other, Err(AcpError::TurnInProgress)));
        let (blocks, user) = prompt(None);
        let anonymous = mgr
            .send_prompt_inner(
                conn_id,
                blocks,
                user,
                Vec::new(),
                None,
                None,
                None,
                Default::default(),
            )
            .await;
        assert!(matches!(anonymous, Err(AcpError::TurnInProgress)));
        assert!(!state.read().await.turn_in_flight);

        let (blocks, user) = prompt(Some("optimistic-edit"));
        mgr.send_prompt_inner(
            conn_id,
            blocks,
            user,
            Vec::new(),
            None,
            None,
            None,
            Default::default(),
        )
        .await
        .expect("the edited message is admitted");
        let s = state.read().await;
        assert!(s.turn_in_flight);
        assert!(s.rewind_hold.is_none());
    }

    /// An edited message whose rewind cannot even be asked for (here: the
    /// agent does not offer it) fails before any side effect — no turn, no
    /// hold, no prompt on the wire.
    #[tokio::test]
    async fn an_edited_message_the_agent_cannot_rewind_sends_nothing() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/rw-none").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-rw-none";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/rw-none")),
        )
        .await;

        let err = mgr
            .send_prompt_linked_rewinding(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "edited".into(),
                }],
                Some(folder_id),
                None,
                Some("optimistic-edit".to_string()),
                crate::acp::rewind::RewindTarget {
                    item_id: "u2".into(),
                    text: "original".into(),
                    restore_files: false,
                },
            )
            .await
            .expect_err("no rewind, no send");
        assert!(!matches!(err, AcpError::RewindRefused(_)));
        let state = mgr.get_state(conn_id).await.unwrap();
        let s = state.read().await;
        assert!(!s.turn_in_flight);
        assert!(s.rewind_hold.is_none());
        drop(s);
        assert!(drain_prompt_user_messages(&mut cmd_rx).is_empty());
    }

    #[tokio::test]
    async fn send_prompt_linked_uses_client_message_id_for_user_message() {
        // The UI threads its optimistic turn id as `client_message_id`; the
        // broadcast UserMessage must carry it verbatim so the sender dedups its
        // own echo by exact id (not a heuristic).
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/um-cmid").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-um-cmid";
        let mut cmd_rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/um-cmid")),
        )
        .await;

        mgr.send_prompt_linked_with_message_id(
            &db,
            conn_id,
            vec![PromptInputBlock::Text { text: "hi".into() }],
            Some(folder_id),
            None,
            Some("optimistic-abc".to_string()),
            PromptSource::user(),
        )
        .await
        .expect("send");

        let prompts = drain_prompt_user_messages(&mut cmd_rx);
        assert_eq!(
            prompts
                .first()
                .and_then(|um| um.as_ref())
                .map(|(id, _)| id.as_str()),
            Some("optimistic-abc"),
            "Prompt's user_message must carry the client-supplied message_id verbatim"
        );
    }

    #[tokio::test]
    async fn send_prompt_linked_failed_reserve_leaves_gate_clear() {
        // A failed enqueue (dropped cmd receiver) fails at the channel
        // `reserve()` step — which is BEFORE the turn-in-flight gate is set — so
        // the gate is never set, not "rolled back". The connection must stay
        // usable (turn_in_flight false), and the row rolls back to Cancelled.
        // pending_user_message stays None (the loop, which never ran, owns it).
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/um-fail").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-um-fail";
        // insert_fake_connection drops the cmd receiver → send_prompt_inner fails.
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/um-fail")),
            EventEmitter::Noop,
        )
        .await;

        let result = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "never enqueued".into(),
                }],
                Some(folder_id),
                None,
            )
            .await;
        assert!(result.is_err(), "a dropped receiver must fail the enqueue");

        let state = mgr.get_state(conn_id).await.unwrap();
        let snap = state.read().await;
        assert!(
            !snap.turn_in_flight,
            "a failed enqueue must roll back turn_in_flight so the connection isn't wedged"
        );
        let pending = snap.pending_user_message.clone();
        assert!(
            pending.is_none(),
            "a failed enqueue must not strand pending_user_message"
        );
    }

    /// A message of another agent's is shown under its delivery's id, by which
    /// the clients know that nobody typed it. It names nothing, and no "user
    /// message" is told of.
    #[tokio::test]
    async fn a_delivery_goes_out_as_nobodys_prompt() {
        use crate::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        struct Unheard;
        #[async_trait::async_trait]
        impl PromptReceiptSink for Unheard {
            async fn attempted(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            async fn received(&self, _: &str, _: ReceiptVia) {}
        }

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/a-delivery").await;
        let conversation_id = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let mgr = ConnectionManager::new();
        let mut cmd_rx = insert_live_connection(&mgr, "c", AgentType::Codex, None).await;
        let message = Outgoing {
            conversation_id,
            delivery_id: "cd-1".into(),
            text: "<codeg-report session_id=\"7\" title=\"ui\">Built.</codeg-report>".into(),
            asks: false,
        };
        let receipt = PromptReceipt {
            op_id: message.delivery_id.clone(),
            sink: Arc::new(Unheard),
        };
        let suffix = vec![PromptInputBlock::Text { text: "the frame".into() }];
        let sent = mgr
            .send_delivery(&db, "c", folder_id, &message, suffix, receipt)
            .await
            .expect("sent");
        assert!(matches!(sent, PromptSendOutcome::Admitted { .. }), "{sent:?}");

        let ConnectionCommand::Prompt {
            user_message,
            internal_suffix,
            ..
        } = cmd_rx.try_recv().expect("one prompt command")
        else {
            panic!("expected prompt command");
        };
        assert_eq!(user_message.map(|(id, _)| id).as_deref(), Some("cd-1"));
        assert_eq!(internal_suffix.len(), 1);
        let row = conversation_service::get_by_id(&db.conn, conversation_id).await.unwrap();
        assert_eq!(row.title, None);
        let state = mgr.get_state("c").await.expect("connection");
        let state = state.read().await;
        assert_eq!(state.collab_delivery.as_deref(), Some("cd-1"));
        let told = state.in_process_events_retained_after(0);
        assert!(
            !told.iter().any(|event| matches!(event.payload, AcpEvent::UserPromptSent { .. })),
            "{told:?}"
        );
    }

    #[test]
    fn user_prompt_text_preview_joins_and_trims_text_blocks() {
        let blocks = vec![
            PromptInputBlock::Text {
                text: "  hello  ".into(),
            },
            PromptInputBlock::Text {
                text: "world".into(),
            },
        ];
        assert_eq!(
            user_prompt_text_preview(&blocks).as_deref(),
            Some("hello world")
        );
    }

    #[test]
    fn user_prompt_text_preview_is_none_for_empty_or_textless() {
        assert!(user_prompt_text_preview(&[]).is_none());
        assert!(
            user_prompt_text_preview(&[PromptInputBlock::Text { text: "   ".into() }]).is_none()
        );
        let img = vec![PromptInputBlock::Image {
            data: "x".into(),
            mime_type: "image/png".into(),
            uri: None,
        }];
        assert!(user_prompt_text_preview(&img).is_none());
    }

    /// The channels are told of what the user says, and of nothing Codeg sends.
    #[test]
    fn user_prompt_text_preview_is_none_for_what_codeg_sends_to_go_on() {
        use crate::sources::stops::{after_restart, CONTINUATION_MESSAGE, RESET_MESSAGE};
        let restarted = after_restart(true, &[]);
        for text in [CONTINUATION_MESSAGE, RESET_MESSAGE, restarted.as_str()] {
            let block = PromptInputBlock::Text { text: text.into() };
            assert!(user_prompt_text_preview(&[block]).is_none());
        }
    }

    #[test]
    fn user_prompt_text_preview_truncates_long_input() {
        let long = "a".repeat(USER_PROMPT_PREVIEW_MAX_CHARS + 50);
        let preview = user_prompt_text_preview(&[PromptInputBlock::Text { text: long }]).unwrap();
        // truncate_str keeps MAX chars then appends a 3-char "..." marker.
        assert_eq!(preview.chars().count(), USER_PROMPT_PREVIEW_MAX_CHARS + 3);
        assert!(preview.ends_with("..."));
    }

    /// The chat-channel handle is installed once at bootstrap on the ONE
    /// manager Tauri/axum owns, but every consumer (the web AppState at
    /// `web/mod.rs`, the lifecycle worker) holds a `clone_ref` of it. The
    /// handle therefore has to live behind the shared `Arc<OnceLock>` — if a
    /// clone ever got a fresh lock, live title writes would stop renaming
    /// bound Telegram topics on exactly the paths that do the writing, with
    /// no error anywhere.
    #[test]
    fn installed_chat_channel_survives_clone_ref() {
        let mgr = ConnectionManager::new();
        assert!(mgr.chat_channel().is_none(), "unset before bootstrap");

        // Install on a clone: the handle must become visible on the original
        // too (bootstrap order across `clone_ref` boundaries is not fixed).
        let clone = mgr.clone_ref();
        clone.install_chat_channel(crate::acp::chat_bridge::RecordingChatChannelBridge::default());

        assert!(mgr.chat_channel().is_some());
        assert!(mgr.clone_ref().chat_channel().is_some());
    }

    #[test]
    fn title_from_prompt_uses_parser_title_from_first_prompt() {
        // The delegating prompt is a single text block (the task) — the seed must
        // equal what the parser's `title_from_user_text` produces from it, so a
        // later `refresh_auto_title` over the same first turn is a no-op.
        let task = "Review the auth module for race conditions";
        let blocks = vec![PromptInputBlock::Text { text: task.into() }];
        assert_eq!(
            title_from_prompt(&blocks),
            Some(crate::parsers::title_from_user_text(task))
        );
    }

    #[test]
    fn title_from_prompt_is_none_for_textless_prompt() {
        // Empty / whitespace / image-only prompts seed no title (stays NULL,
        // backfilled on first detail load as before).
        assert!(title_from_prompt(&[]).is_none());
        assert!(
            title_from_prompt(&[PromptInputBlock::Text { text: "  \n ".into() }])
                .is_none()
        );
        let img = vec![PromptInputBlock::Image {
            data: "x".into(),
            mime_type: "image/png".into(),
            uri: None,
        }];
        assert!(title_from_prompt(&img).is_none());
    }

    /// A message that is one dropped-in file and no prose. The row would read
    /// "Untitled" forever otherwise — for an agent with no store parser, ACP
    /// has no title channel and the history parse honestly reports none. The
    /// value is a SEED: it reaches `seed_auto_title_if_empty` / a fresh row's
    /// `title`, never `refresh_auto_title`, so a name the agent publishes over
    /// `session_info_update` still wins.
    #[test]
    fn title_from_prompt_names_an_attachment_only_prompt() {
        let blocks = vec![
            PromptInputBlock::ResourceLink {
                uri: "file:///tmp/report.pdf".into(),
                name: "report.pdf".into(),
                mime_type: None,
                description: None,
            },
            PromptInputBlock::Resource {
                uri: "clipboard://my%20notes.txt-9f2".into(),
                mime_type: Some("text/plain".into()),
                text: Some("body".into()),
                blob: None,
            },
        ];
        assert_eq!(
            title_from_prompt(&blocks).as_deref(),
            Some("report.pdf, my notes.txt-9f2")
        );

        // Prose still wins outright, attachments and all — and matches what
        // `refresh_auto_title` will later compute, so the row doesn't churn.
        let mut with_prose = blocks.clone();
        with_prose.insert(
            0,
            PromptInputBlock::Text {
                text: "Review these".into(),
            },
        );
        assert_eq!(
            title_from_prompt(&with_prose),
            Some(crate::parsers::title_from_user_text("Review these"))
        );
    }

    #[test]
    fn title_from_prompt_caps_long_task_text() {
        // Mirrors the parser cap (100 chars) so an over-long task doesn't store a
        // runaway title; `title_from_user_text` keeps 100 then appends "...".
        let long = "x".repeat(250);
        let seed = title_from_prompt(&[PromptInputBlock::Text { text: long }]).unwrap();
        assert_eq!(seed.chars().count(), 103);
        assert!(seed.ends_with("..."));
    }

    /// A successful UI send (delegation = None, text present) emits
    /// `UserPromptSent` carrying the message preview, after the link + status
    /// events.
    #[tokio::test]
    async fn send_prompt_linked_emits_user_prompt_sent_on_success() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/ups").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-ups-1";
        let _rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/ups")),
        )
        .await;
        let mut stream = subscribe_conn_stream(&mgr, conn_id).await;

        mgr.send_prompt_linked(
            &db,
            conn_id,
            vec![PromptInputBlock::Text {
                text: "hello world".into(),
            }],
            Some(folder_id),
            None,
        )
        .await
        .expect("send should succeed with a live receiver");

        let mut found = None;
        for _ in 0..5 {
            let env = recv_first_acp_event(&mut stream).await;
            if let AcpEvent::UserPromptSent { text_preview, .. } = env.payload {
                found = Some(text_preview);
                break;
            }
        }
        assert_eq!(found.as_deref(), Some("hello world"));
    }

    #[tokio::test]
    async fn send_prompt_linked_seeds_first_prompt_title_when_untitled() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/title-seed").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-title-seed";
        let _rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/title-seed")),
        )
        .await;

        mgr.send_prompt_linked(
            &db,
            conn_id,
            vec![PromptInputBlock::Text {
                text: "hello world".into(),
            }],
            Some(folder_id),
            None,
        )
        .await
        .expect("send");

        let cid = mgr
            .get_state(conn_id)
            .await
            .unwrap()
            .read()
            .await
            .conversation_id
            .expect("row linked");
        let row = conversation_service::get_by_id(&db.conn, cid)
            .await
            .expect("get");
        assert_eq!(row.title.as_deref(), Some("hello world"));
        assert!(
            !row.title_locked,
            "first-prompt seed must stay unlocked so a later ACP title can replace it"
        );
    }

    /// A seeded first-prompt title goes on to the chat channels through the
    /// installed bridge, detached (the send never waits on a provider), for
    /// the row it linked. With no bridge installed (the test above) the seed
    /// is all that happens.
    #[tokio::test]
    async fn send_prompt_linked_hands_a_seeded_title_to_the_chat_channel_bridge() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/title-seed-bridge").await;
        let mgr = ConnectionManager::new();
        let bridge = crate::acp::chat_bridge::RecordingChatChannelBridge::default();
        mgr.install_chat_channel(bridge.clone());
        let conn_id = "conn-title-seed-bridge";
        let _rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/title-seed-bridge")),
        )
        .await;

        mgr.send_prompt_linked(
            &db,
            conn_id,
            vec![PromptInputBlock::Text {
                text: "hello world".into(),
            }],
            Some(folder_id),
            None,
        )
        .await
        .expect("send");

        let cid = mgr
            .get_state(conn_id)
            .await
            .unwrap()
            .read()
            .await
            .conversation_id
            .expect("row linked");
        assert_eq!(*bridge.spawned.lock().unwrap(), vec![cid]);
        assert!(
            bridge.synced.lock().unwrap().is_empty(),
            "the live title path only ever detaches the sync"
        );
    }

    /// A textless prompt (image-only) succeeds but emits NO `UserPromptSent` —
    /// the notification fires for text messages only.
    #[tokio::test]
    async fn send_prompt_linked_skips_user_prompt_sent_for_textless_prompt() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/ups2").await;
        let mgr = ConnectionManager::new();
        let conn_id = "conn-ups-2";
        let _rx = insert_live_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/ups2")),
        )
        .await;
        let mut stream = subscribe_conn_stream(&mgr, conn_id).await;

        mgr.send_prompt_linked(
            &db,
            conn_id,
            vec![PromptInputBlock::Image {
                data: "deadbeef".into(),
                mime_type: "image/png".into(),
                uri: None,
            }],
            Some(folder_id),
            None,
        )
        .await
        .expect("send should succeed with a live receiver");

        let mut saw_user_prompt = false;
        for _ in 0..4 {
            match tokio::time::timeout(std::time::Duration::from_millis(100), stream.recv()).await {
                Ok(Ok(env)) => {
                    if matches!(env.payload, AcpEvent::UserPromptSent { .. }) {
                        saw_user_prompt = true;
                    }
                }
                _ => break,
            }
        }
        assert!(
            !saw_user_prompt,
            "a textless (image-only) prompt must not emit UserPromptSent"
        );
    }

    #[tokio::test]
    async fn get_state_returns_arc_for_known_connection() {
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert("c1".to_string(), fake_connection("c1", None));
        }
        let state = mgr.get_state("c1").await.expect("state should be found");
        assert_eq!(state.read().await.connection_id, "c1");
    }

    #[tokio::test]
    async fn get_state_returns_none_for_unknown_connection() {
        let mgr = ConnectionManager::new();
        assert!(mgr.get_state("does-not-exist").await.is_none());
    }

    #[tokio::test]
    async fn find_connection_by_conversation_id_matches_when_bound() {
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert("c1".to_string(), fake_connection("c1", Some(42)));
            map.insert("c2".to_string(), fake_connection("c2", None));
        }
        let found = mgr
            .find_connection_by_conversation_id(42)
            .await
            .expect("should find c1");
        assert_eq!(found, "c1");
        assert!(mgr.find_connection_by_conversation_id(999).await.is_none());
    }

    #[tokio::test]
    async fn send_prompt_linked_creates_conversation_on_first_call_only() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test").await;

        let mgr = ConnectionManager::new();
        let conn_id = "c1";
        {
            let mut map = mgr.connections.lock().await;
            // Note: cmd_tx receiver is dropped, so send_prompt's mpsc.send will fail
            // with ProcessExited. That's fine — we only verify the linkage side
            // effect, not the actual prompt forwarding.
            map.insert(conn_id.into(), fake_connection(conn_id, None));
        }

        // First call: creates conversation row, sets state.conversation_id.
        // The mpsc send error after linking is expected and ignored here.
        let _ = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
            .await;
        let snap = mgr
            .get_state(conn_id)
            .await
            .unwrap()
            .read()
            .await
            .to_snapshot();
        assert!(
            snap.conversation_id.is_some(),
            "conversation_id should be set"
        );
        assert_eq!(snap.folder_id, Some(folder_id));
        let first_id = snap.conversation_id.unwrap();

        // Second call: ignores folder_id, does NOT create another row.
        let _ = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
            .await;
        let snap2 = mgr
            .get_state(conn_id)
            .await
            .unwrap()
            .read()
            .await
            .to_snapshot();
        assert_eq!(snap2.conversation_id, Some(first_id));
    }

    #[tokio::test]
    async fn send_prompt_linked_errors_when_no_folder_id() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let conn_id = "c1";
        {
            let mut map = mgr.connections.lock().await;
            map.insert(conn_id.into(), fake_connection(conn_id, None));
        }
        let result = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), None, None)
            .await;
        assert!(
            result.is_err(),
            "should error when folder_id is not provided for a new conversation row"
        );
        let err_str = result.unwrap_err().to_string();
        assert!(
            err_str.contains("folder_id"),
            "error should mention missing folder_id, got: {err_str}"
        );
    }

    /// Count of `conversation` rows (ignoring soft-delete) — used by the
    /// caller-supplied conversation_id tests to assert no new row was created.
    async fn count_conversation_rows(db: &crate::db::AppDatabase) -> usize {
        use crate::db::entities::conversation;
        use sea_orm::EntityTrait;
        conversation::Entity::find()
            .all(&db.conn)
            .await
            .unwrap()
            .len()
    }

    #[tokio::test]
    async fn send_prompt_linked_uses_caller_conversation_id_when_provided() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/caller-id").await;
        // Pre-create a conversation row the caller will reference.
        let pre_existing =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let conn_id = "conn-caller-id";
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/caller-id")),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        let mut rx = subscribe_conn_stream(&mgr, conn_id).await;

        // Count rows before
        let before = count_conversation_rows(&db).await;

        // Send with caller-supplied conversation_id + folder_id.
        let _ = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                one_text_block(),
                Some(folder_id),
                Some(pre_existing.id),
            )
            .await;

        // No new conversation row was created.
        let after = count_conversation_rows(&db).await;
        assert_eq!(after, before, "no new row should be created");

        // State now has the caller-supplied conversation_id.
        let state = mgr.get_state(conn_id).await.unwrap();
        assert_eq!(state.read().await.conversation_id, Some(pre_existing.id));

        // ConversationLinked event was emitted with the caller's id.
        let env = recv_first_acp_event(&mut rx).await;
        match env.payload {
            AcpEvent::ConversationLinked {
                conversation_id,
                folder_id: emitted_folder,
                ..
            } => {
                assert_eq!(conversation_id, pre_existing.id);
                assert_eq!(emitted_folder, folder_id);
            }
            other => panic!("expected ConversationLinked, got {other:?}"),
        }
    }

    /// Drain the global broadcaster and report whether a `conversation://changed`
    /// upsert for `id` carrying `external_id` was emitted.
    fn drain_has_upsert_with_external_id(
        rx: &mut broadcast::Receiver<WebEvent>,
        id: i32,
        external_id: &str,
    ) -> bool {
        while let Ok(evt) = rx.try_recv() {
            if evt.channel != crate::web::event_bridge::CONVERSATION_CHANGED_EVENT {
                continue;
            }
            let p = &*evt.payload;
            if p["kind"] == "upsert"
                && p["summary"]["id"] == id
                && p["summary"]["external_id"] == external_id
            {
                return true;
            }
        }
        false
    }

    #[tokio::test]
    async fn send_prompt_linked_session_started_before_link_broadcasts_external_id_branch_b() {
        // SessionStarted-before-link: external_id is already on the live state
        // but no conversation_id yet, so the lifecycle subscriber skipped its
        // broadcast. The synchronous external_id persist inside
        // send_prompt_linked (backend-create Branch B) must itself emit a
        // corrective `conversation://changed` upsert so other clients converge.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/sess-pre-b").await;
        let mgr = ConnectionManager::new();
        let (broadcaster, mut rx) = make_test_broadcaster();
        let conn_id = "conn-sess-pre-b";
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/sess-pre-b")),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        {
            let state = mgr.get_state(conn_id).await.unwrap();
            state.write().await.external_id = Some("ext-pre".to_string());
        }

        // cmd_tx receiver is dropped → the prompt send fails after linking, but
        // the link + external_id persist + broadcast already happened.
        let _ = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
            .await;

        let cid = mgr
            .get_state(conn_id)
            .await
            .unwrap()
            .read()
            .await
            .conversation_id
            .expect("conversation should be linked");
        let row = conversation_service::get_by_id(&db.conn, cid)
            .await
            .unwrap();
        assert_eq!(row.external_id.as_deref(), Some("ext-pre"));
        assert!(
            drain_has_upsert_with_external_id(&mut rx, cid, "ext-pre"),
            "Branch B must broadcast a conversation://changed upsert carrying external_id"
        );
    }

    #[tokio::test]
    async fn send_prompt_linked_session_started_before_link_broadcasts_external_id_branch_a() {
        // Same precondition, caller-supplied conversation_id (adopt Branch A).
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/sess-pre-a").await;
        let pre =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let mgr = ConnectionManager::new();
        let (broadcaster, mut rx) = make_test_broadcaster();
        let conn_id = "conn-sess-pre-a";
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/sess-pre-a")),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        {
            let state = mgr.get_state(conn_id).await.unwrap();
            state.write().await.external_id = Some("ext-pre-a".to_string());
        }

        let _ = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                one_text_block(),
                Some(folder_id),
                Some(pre.id),
            )
            .await;

        let row = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(row.external_id.as_deref(), Some("ext-pre-a"));
        assert!(
            drain_has_upsert_with_external_id(&mut rx, pre.id, "ext-pre-a"),
            "Branch A must broadcast a conversation://changed upsert carrying external_id"
        );
    }

    #[tokio::test]
    async fn send_prompt_linked_rejects_conversation_id_without_folder_id() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let conn_id = "conn-bad-args";
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/x")),
            EventEmitter::test_web_only(broadcaster),
        )
        .await;

        let err = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), None, Some(42))
            .await
            .expect_err("should reject conversation_id without folder_id");
        assert!(matches!(err, AcpError::Protocol(_)));
    }

    #[tokio::test]
    async fn send_prompt_linked_caller_id_is_noop_when_already_linked() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/already").await;
        let pre =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let conn_id = "conn-already";
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/already")),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        // Pre-link the connection state.
        {
            let state = mgr.get_state(conn_id).await.unwrap();
            state.write().await.conversation_id = Some(pre.id);
        }
        let mut rx = subscribe_conn_stream(&mgr, conn_id).await;

        let before = count_conversation_rows(&db).await;
        let _ = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                one_text_block(),
                Some(folder_id),
                Some(pre.id),
            )
            .await;
        let after = count_conversation_rows(&db).await;
        assert_eq!(after, before);

        // No ConversationLinked event was emitted (already linked). The
        // centralized status transition fires InProgress; then because the
        // dropped cmd_tx receiver makes `send_prompt_inner` return
        // ProcessExited, the rollback path fires Cancelled. Two events,
        // strictly ordered.
        let env_in_progress = recv_first_acp_event(&mut rx).await;
        match env_in_progress.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, pre.id);
                assert_eq!(status, ConversationStatus::InProgress);
            }
            other => {
                panic!("first event must be ConversationStatusChanged(InProgress), got {other:?}")
            }
        }
        let env_cancelled = recv_first_acp_event(&mut rx).await;
        match env_cancelled.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, pre.id);
                assert_eq!(status, ConversationStatus::Cancelled);
            }
            other => panic!(
                "second event must be ConversationStatusChanged(Cancelled) after send failure, got {other:?}"
            ),
        }
    }

    // ---------- Phase: status centralization ----------

    #[tokio::test]
    async fn send_prompt_linked_writes_in_progress_and_emits_event() {
        use crate::db::entities::conversation;
        use crate::db::test_helpers;
        use sea_orm::EntityTrait;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/status").await;

        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let conn_id = "conn-status-1";
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/status")),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        let mut rx = subscribe_conn_stream(&mgr, conn_id).await;

        // First call: backend creates the conversation row and links it.
        // The cmd_tx receiver in `insert_fake_connection` has been dropped,
        // so `send_prompt_inner` returns ProcessExited — exercising the new
        // Cancelled-rollback path. We expect THREE events in order:
        //   1. ConversationLinked
        //   2. ConversationStatusChanged(InProgress)  [pre-send write]
        //   3. ConversationStatusChanged(Cancelled)   [rollback after send failure]
        let _ = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
            .await;

        let env1 = recv_first_acp_event(&mut rx).await;
        let conv_id = match env1.payload {
            AcpEvent::ConversationLinked {
                conversation_id,
                folder_id: emitted_folder,
                ..
            } => {
                assert_eq!(emitted_folder, folder_id);
                conversation_id
            }
            other => panic!("first event must be ConversationLinked, got {other:?}"),
        };
        let env2 = recv_first_acp_event(&mut rx).await;
        match env2.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, conv_id);
                assert_eq!(status, ConversationStatus::InProgress);
            }
            other => {
                panic!("second event must be ConversationStatusChanged(InProgress), got {other:?}")
            }
        }
        let env3 = recv_first_acp_event(&mut rx).await;
        match env3.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, conv_id);
                assert_eq!(status, ConversationStatus::Cancelled);
            }
            other => panic!(
                "third event must be ConversationStatusChanged(Cancelled) on send failure, got {other:?}"
            ),
        }
        // Ordering invariant: ConversationLinked < InProgress < Cancelled.
        assert!(
            env2.seq > env1.seq && env3.seq > env2.seq,
            "event seqs must be strictly monotonic: linked={} in_progress={} cancelled={}",
            env1.seq,
            env2.seq,
            env3.seq
        );

        // DB row settles at Cancelled (the rollback after send failure). The
        // intermediate InProgress write is observable only via the event,
        // not by the time the test reads the row.
        let row = conversation::Entity::find_by_id(conv_id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("conversation row exists");
        assert_eq!(row.status, ConversationStatus::Cancelled);

        // Second send: already-linked path also writes + emits InProgress
        // and then Cancelled (same send-failure rollback). Pre-flip the row
        // to PendingReview to observe the transition flip forward — mirrors
        // the "follow-up turn after a TurnComplete" scenario.
        conversation_service::update_status(&db.conn, conv_id, ConversationStatus::PendingReview)
            .await
            .unwrap();

        let _ = mgr
            .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
            .await;

        let env4 = recv_first_acp_event(&mut rx).await;
        match env4.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, conv_id);
                assert_eq!(status, ConversationStatus::InProgress);
            }
            other => panic!(
                "second send must re-emit ConversationStatusChanged(InProgress) first, got {other:?}"
            ),
        }
        let env5 = recv_first_acp_event(&mut rx).await;
        match env5.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, conv_id);
                assert_eq!(status, ConversationStatus::Cancelled);
            }
            other => {
                panic!("second send must rollback to Cancelled after send failure, got {other:?}")
            }
        }
        let row2 = conversation::Entity::find_by_id(conv_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row2.status, ConversationStatus::Cancelled);
    }

    // ---------- Phase: connection dedup ----------

    #[tokio::test]
    async fn find_connection_for_reuse_returns_none_when_session_id_is_none() {
        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        // Insert a connection that *would* match if session_id were Some.
        let id = "c1";
        insert_fake_connection(
            &mgr,
            id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/reuse")),
            EventEmitter::test_web_only(broadcaster),
        )
        .await;
        {
            let state = mgr.get_state(id).await.unwrap();
            state.write().await.external_id = Some("ext-1".into());
        }
        let found = mgr
            .find_connection_for_reuse(
                &AgentInstanceId::default_for(AgentType::ClaudeCode),
                Some(&PathBuf::from("/tmp/reuse")),
                None,
            )
            .await;
        assert!(
            found.is_none(),
            "no session_id means we never dedup speculative connects"
        );
    }

    #[tokio::test]
    async fn spawn_agent_reuses_existing_connection_when_session_id_matches() {
        // Direct unit test for the lookup helper that spawn_agent calls
        // before its (process-spawning) block. We test the helper directly so
        // the test never tries to launch an agent process.
        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let existing_id = "preexisting-conn";
        let working_dir = PathBuf::from("/tmp/reuse-match");
        insert_fake_connection(
            &mgr,
            existing_id,
            AgentType::ClaudeCode,
            Some(working_dir.clone()),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        {
            let state = mgr.get_state(existing_id).await.unwrap();
            let mut s = state.write().await;
            s.external_id = Some("ext-1".into());
            s.status = ConnectionStatus::Connected;
        }

        let claude = AgentInstanceId::default_for(AgentType::ClaudeCode);
        // Same session_id + same agent + same working_dir -> reuse.
        let found = mgr
            .find_connection_for_reuse(&claude, Some(&working_dir), Some("ext-1"))
            .await;
        assert_eq!(found.as_deref(), Some(existing_id));

        // Different session_id -> no reuse.
        assert!(mgr
            .find_connection_for_reuse(&claude, Some(&working_dir), Some("other-ext"))
            .await
            .is_none());

        // Different working_dir -> no reuse.
        assert!(mgr
            .find_connection_for_reuse(
                &AgentInstanceId::default_for(AgentType::ClaudeCode),
                Some(&PathBuf::from("/tmp/different")),
                Some("ext-1")
            )
            .await
            .is_none());

        // Different agent_type -> no reuse.
        let codex = AgentInstanceId::default_for(AgentType::Codex);
        assert!(mgr
            .find_connection_for_reuse(&codex, Some(&working_dir), Some("ext-1"))
            .await
            .is_none());
    }

    /// The same session in the same folder, on another account of the same
    /// agent, is another process: a resume on `claude_code@work` never takes
    /// the default instance's connection, nor the other way round.
    #[tokio::test]
    async fn reuse_refuses_a_connection_on_another_instance() {
        let mgr = ConnectionManager::new();
        let working_dir = PathBuf::from("/tmp/reuse-instance");
        insert_fake_connection(
            &mgr,
            "on-default",
            AgentType::ClaudeCode,
            Some(working_dir.clone()),
            EventEmitter::Noop,
        )
        .await;
        {
            let state = mgr.get_state("on-default").await.unwrap();
            let mut s = state.write().await;
            s.external_id = Some("ext-1".into());
            s.status = ConnectionStatus::Connected;
        }
        let default = AgentInstanceId::default_for(AgentType::ClaudeCode);
        let work: AgentInstanceId = "claude_code@work".parse().unwrap();
        assert!(mgr
            .find_connection_for_reuse(&work, Some(&working_dir), Some("ext-1"))
            .await
            .is_none());
        assert_eq!(
            mgr.find_connection_for_reuse(&default, Some(&working_dir), Some("ext-1"))
                .await
                .as_deref(),
            Some("on-default")
        );

        // Moved onto the added account, only that account's resume takes it.
        mgr.connections
            .lock()
            .await
            .get_mut("on-default")
            .unwrap()
            .instance = work.clone();
        assert!(mgr
            .find_connection_for_reuse(&default, Some(&working_dir), Some("ext-1"))
            .await
            .is_none());
        assert_eq!(
            mgr.find_connection_for_reuse(&work, Some(&working_dir), Some("ext-1"))
                .await
                .as_deref(),
            Some("on-default")
        );
        assert_eq!(
            mgr.connections.lock().await["on-default"].instance(),
            &work
        );
    }

    /// A launch resolved for one account never starts another's connection:
    /// the spawn is refused before anything is launched.
    #[tokio::test]
    async fn a_launch_resolved_for_another_instance_is_refused() {
        let mgr = ConnectionManager::new();
        let launch = bare_launch(AgentInstanceId::default_for(AgentType::Codex));
        let refused = mgr
            .spawn_agent(
                crate::acp::ext_launch::LaunchPurpose::Probe,
                "codex@work".parse().unwrap(),
                None,
                None,
                launch,
                "test-window".to_string(),
                EventEmitter::Noop,
                None,
                BTreeMap::new(),
            )
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("codex@work"), "{refused}");
        assert!(mgr.connections.lock().await.is_empty());
    }

    /// Settings saves recompute each kind's default instance only, so a
    /// connection on an added account is never compared against it.
    #[tokio::test]
    async fn staleness_leaves_a_connection_on_an_added_instance_alone() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(&mgr, "work", AgentType::Codex, None, EventEmitter::Noop).await;
        mgr.connections.lock().await.get_mut("work").unwrap().instance =
            "codex@work".parse().unwrap();
        let fresh = HashMap::from([(AgentType::Codex, "codex-v2".to_string())]);
        let n = mgr
            .refresh_connection_staleness(&fresh, ConfigStaleKind::AgentConfig)
            .await;
        assert_eq!(n, 0);
        assert!(!mgr.get_state("work").await.unwrap().read().await.config_stale);
    }

    #[tokio::test]
    async fn find_connection_for_reuse_skips_disconnected_or_errored() {
        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let working_dir = PathBuf::from("/tmp/torn-down");
        insert_fake_connection(
            &mgr,
            "torn",
            AgentType::ClaudeCode,
            Some(working_dir.clone()),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        {
            let state = mgr.get_state("torn").await.unwrap();
            let mut s = state.write().await;
            s.external_id = Some("ext-1".into());
            s.status = ConnectionStatus::Disconnected;
        }
        assert!(
            mgr.find_connection_for_reuse(
                &AgentInstanceId::default_for(AgentType::ClaudeCode),
                Some(&working_dir),
                Some("ext-1"),
            )
            .await
            .is_none(),
            "Disconnected connection must not be reused"
        );

        // Flip to Error — also excluded.
        {
            let state = mgr.get_state("torn").await.unwrap();
            state.write().await.status = ConnectionStatus::Error;
        }
        assert!(
            mgr.find_connection_for_reuse(
                &AgentInstanceId::default_for(AgentType::ClaudeCode),
                Some(&working_dir),
                Some("ext-1"),
            )
            .await
            .is_none(),
            "Errored connection must not be reused"
        );
    }

    /// Helper that backdates a connection's `last_activity_at` so the
    /// idle sweep sees it as having crossed its threshold.
    async fn backdate_last_activity(mgr: &ConnectionManager, conn_id: &str, secs_ago: i64) {
        let state = mgr.get_state(conn_id).await.expect("connection exists");
        let mut s = state.write().await;
        s.last_activity_at = chrono::Utc::now() - chrono::Duration::seconds(secs_ago);
    }

    #[tokio::test]
    async fn sweep_idle_disconnects_idle_connected_connections() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "stale",
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/stale")),
            EventEmitter::Noop,
        )
        .await;
        backdate_last_activity(&mgr, "stale", 600).await;

        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 1);
        assert!(
            mgr.connections.lock().await.get("stale").is_none(),
            "Idle connection must be removed after sweep"
        );
    }

    #[tokio::test]
    async fn sweep_idle_skips_recently_active_connection() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "fresh",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        // last_activity_at defaults to "now" inside SessionState::new — no
        // backdating, so it should NOT be swept.
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 0);
        assert!(mgr.connections.lock().await.contains_key("fresh"));
    }

    #[tokio::test]
    async fn sweep_idle_skips_prompting_connection() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "prompting",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        backdate_last_activity(&mgr, "prompting", 600).await;
        // Override status to Prompting — a turn is in flight; never sweep.
        {
            let state = mgr.get_state("prompting").await.unwrap();
            state.write().await.status = ConnectionStatus::Prompting;
        }
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 0);
        assert!(mgr.connections.lock().await.contains_key("prompting"));
    }

    #[tokio::test]
    async fn sweep_idle_skips_pending_permission() {
        use crate::acp::session_state::PendingPermissionState;
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "permission",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        backdate_last_activity(&mgr, "permission", 600).await;
        {
            let state = mgr.get_state("permission").await.unwrap();
            state.write().await.pending_permission = Some(PendingPermissionState {
                request_id: "req-1".into(),
                tool_call_id: "tc-1".into(),
                tool_call: serde_json::json!({ "toolCallId": "tc-1", "title": "test" }),
                options: vec![],
                created_at: chrono::Utc::now(),
                queued: 0,
            });
        }
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(
            n, 0,
            "Connection with pending permission must not be swept (user is mid-decision)"
        );
        assert!(mgr.connections.lock().await.contains_key("permission"));
    }

    #[tokio::test]
    async fn passive_release_rechecks_an_antigravity_task_while_explicit_disconnect_still_stops_it()
    {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "agy",
            AgentType::Antigravity,
            None,
            EventEmitter::Noop,
        )
        .await;
        let state = mgr.get_state("agy").await.unwrap();
        backdate_last_activity(&mgr, "agy", 600).await;
        state.write().await.antigravity_reconcile_at = Some(chrono::Utc::now());
        assert!(!mgr.release_idle("agy", chrono::Utc::now()).await.unwrap());
        assert_eq!(mgr.sweep_idle(Duration::from_secs(180)).await, 0);
        {
            let mut state = state.write().await;
            state.antigravity_reconcile_at = None;
            state.background_outstanding = 1;
            state.background_activity_at = Some(chrono::Utc::now());
        }
        assert!(!mgr.release_idle("agy", chrono::Utc::now()).await.unwrap());
        mgr.disconnect("agy").await.unwrap();
        assert!(mgr.get_state("agy").await.is_none());

        insert_fake_connection(
            &mgr, "opening", AgentType::Antigravity, None, EventEmitter::Noop,
        )
        .await;
        let opening = mgr.get_state("opening").await.unwrap();
        opening.write().await.status = ConnectionStatus::Connecting;
        assert!(mgr.release_idle("opening", chrono::Utc::now()).await.unwrap());
    }

    #[tokio::test]
    async fn sweep_idle_skips_active_background_work() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "background",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        backdate_last_activity(&mgr, "background", 600).await;
        {
            let state = mgr.get_state("background").await.unwrap();
            let mut state = state.write().await;
            // Mirror what apply_event(BackgroundActivity) records: pending
            // work plus a recent watcher heartbeat.
            state.background_outstanding = 1;
            state.background_activity_at = Some(chrono::Utc::now());
        }
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(
            n, 0,
            "Connection with unresolved background work must not be swept \
             (disconnecting kills the agent CLI and the background task with it)"
        );
        assert!(mgr.connections.lock().await.contains_key("background"));

        // Once the watcher settles the work (outstanding back to 0), the same
        // connection becomes sweepable again.
        {
            let state = mgr.get_state("background").await.unwrap();
            let mut state = state.write().await;
            state.background_outstanding = 0;
            state.last_activity_at = chrono::Utc::now() - chrono::Duration::seconds(600);
        }
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 1, "settled background work no longer exempts the sweep");
    }

    #[tokio::test]
    async fn sweep_idle_skips_remote_control() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "remote",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        {
            let state = mgr.get_state("remote").await.unwrap();
            state
                .write()
                .await
                .apply_event(&crate::acp::types::AcpEvent::RemoteControl {
                    remote_control: Some(crate::acp::types::RemoteControlInfo {
                        session_url: Some("https://claude.ai/code/session_01".into()),
                        at_startup: false,
                    }),
                });
        }
        // After the event, which counts as activity itself.
        backdate_last_activity(&mgr, "remote", 600).await;
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(
            n, 0,
            "a connection with Remote Control on must not be swept \
             (disconnecting kills the CLI and ends the remote session)"
        );
        assert!(mgr.connections.lock().await.contains_key("remote"));

        // Turned off, the same connection is sweepable again.
        {
            let state = mgr.get_state("remote").await.unwrap();
            state
                .write()
                .await
                .apply_event(&crate::acp::types::AcpEvent::RemoteControl {
                    remote_control: None,
                });
        }
        backdate_last_activity(&mgr, "remote", 600).await;
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 1, "Remote Control off no longer exempts the sweep");
    }

    /// Remote Control that started with the session on its own
    /// (claude-agent-acp 0.113.0, `remoteControlAtStartup` or a rollout) was
    /// not handed over by the user, so it does not keep the connection up.
    #[tokio::test]
    async fn sweep_idle_reaps_remote_control_started_with_the_session() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "startup",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        {
            let state = mgr.get_state("startup").await.unwrap();
            let mut state = state.write().await;
            state.apply_event(&crate::acp::types::AcpEvent::RemoteControl {
                remote_control: Some(crate::acp::types::RemoteControlInfo {
                    session_url: Some("https://claude.ai/code/session_01".into()),
                    at_startup: true,
                }),
            });
            assert!(
                teardown_blocker(&state, chrono::Utc::now()).is_none(),
                "nor does it block a move"
            );
        }
        backdate_last_activity(&mgr, "startup", 600).await;
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 1, "Remote Control started with the session is swept");
    }

    /// A job Claude scheduled (a check in 20 minutes, `/loop`) runs in its
    /// process only: with the last tab closed the connection stays until no job
    /// waits.
    #[tokio::test]
    async fn sweep_idle_skips_a_session_whose_scheduled_job_waits() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "scheduled",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        backdate_last_activity(&mgr, "scheduled", 600).await;
        let state = mgr.get_state("scheduled").await.unwrap();
        let now = chrono::Utc::now();
        state.write().await.waits_until = Some(now + chrono::Duration::minutes(20));
        assert_eq!(mgr.sweep_idle(Duration::from_secs(300)).await, 0);
        assert!(!mgr.release_idle("scheduled", now).await.unwrap());

        // Its time has passed: nothing waits any more.
        state.write().await.waits_until = Some(now - chrono::Duration::minutes(1));
        assert_eq!(mgr.sweep_idle(Duration::from_secs(300)).await, 1);
    }

    /// A removed login is not used until the last job on it has run, but what
    /// works on it now may finish.
    #[tokio::test]
    async fn a_removed_source_waits_for_work_and_not_for_a_scheduled_job() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(
            &mgr,
            "scheduled",
            AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        let state = mgr.get_state("scheduled").await.unwrap();
        {
            let mut state = state.write().await;
            state.waits_until = Some(chrono::DateTime::<chrono::Utc>::MAX_UTC);
            state.background_outstanding = 1;
            state.background_activity_at = Some(chrono::Utc::now());
        }
        assert!(!mgr.release_removed("scheduled").await.unwrap());
        state.write().await.background_outstanding = 0;
        assert!(mgr.release_removed("scheduled").await.unwrap());
        assert!(mgr.get_state("scheduled").await.is_none());
    }

    /// Agents outlive the turn that started them, so what started them sits
    /// idle while they work. With its tab closed the sweep alone decides
    /// whether it is there for their reports.
    #[tokio::test]
    async fn sweep_idle_skips_a_conversation_whose_agents_work() {
        let mgr = ConnectionManager::new();
        insert_fake_connection(&mgr, "parent", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let state = mgr.get_state("parent").await.unwrap();
        let left = |agents: &[&str], mail| AcpEvent::AgentsAtWork {
            agents: agents
                .iter()
                .map(|name| crate::acp::types::AgentAtWork {
                    conversation_id: 7,
                    title: (*name).to_owned(),
                })
                .collect(),
            mail,
            asks: false,
        };
        for (left, swept) in [(left(&["ui"], false), 0), (left(&[], true), 0), (left(&[], false), 1)]
        {
            state.write().await.apply_event(&left);
            backdate_last_activity(&mgr, "parent", 600).await;
            assert_eq!(mgr.sweep_idle(Duration::from_secs(300)).await, swept, "{left:?}");
        }
    }

    #[tokio::test]
    async fn sweep_idle_picks_only_qualifying_subset() {
        let mgr = ConnectionManager::new();
        for id in ["a", "b", "c"] {
            insert_fake_connection(&mgr, id, AgentType::ClaudeCode, None, EventEmitter::Noop).await;
        }
        // a: idle (sweep target), b: fresh (not idle), c: idle but Prompting (skipped).
        backdate_last_activity(&mgr, "a", 600).await;
        backdate_last_activity(&mgr, "c", 600).await;
        {
            let state = mgr.get_state("c").await.unwrap();
            state.write().await.status = ConnectionStatus::Prompting;
        }
        let n = mgr.sweep_idle(Duration::from_secs(300)).await;
        assert_eq!(n, 1);
        let map = mgr.connections.lock().await;
        assert!(!map.contains_key("a"));
        assert!(map.contains_key("b"));
        assert!(map.contains_key("c"));
    }

    /// When two `spawn_agent` calls race for the same logical session id,
    /// the per-key dedup mutex makes the second one observe the first's
    /// freshly-spawned connection and reuse it. Without the mutex, both
    /// would have missed dedup during the connecting window.
    ///
    /// Simulates the race by pre-inserting a "first call's connection" with
    /// `external_id` set; what's tested is that two concurrent
    /// `find_connection_for_reuse` calls under the same lock see consistent
    /// state. The `spawn_locks` map being shared via `clone_ref` is the
    /// invariant we need.
    #[tokio::test]
    async fn spawn_locks_are_shared_across_clone_ref() {
        let mgr = ConnectionManager::new();
        let cloned = mgr.clone_ref();
        // Both clones must reference the same map. Insert via one,
        // observe via the other.
        let key = SpawnDedupKey {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            working_dir: Some(PathBuf::from("/tmp/dedup-test")),
            session_id: "ext-shared".into(),
        };
        {
            let mut locks = mgr.spawn_locks.lock().await;
            locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())));
        }
        let cloned_locks = cloned.spawn_locks.lock().await;
        assert!(
            cloned_locks.contains_key(&key),
            "spawn_locks must be shared between original and clone_ref"
        );
    }

    /// Two concurrent `send_prompt_linked` calls on the SAME connection
    /// must serialize through the per-connection `prompt_lock` so the
    /// backend-creates branch can't fire twice and produce duplicate
    /// conversation rows. The second call observes `already_linked == true`
    /// (set by the first under the lock) and skips creation.
    #[tokio::test]
    async fn send_prompt_linked_serializes_concurrent_callers() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/race").await;

        let mgr = Arc::new(ConnectionManager::new());
        let conn_id = "race-conn";
        {
            let mut map = mgr.connections.lock().await;
            map.insert(conn_id.into(), fake_connection(conn_id, None));
        }

        let before = count_conversation_rows(&db).await;
        // tokio::join! polls the two futures concurrently in the SAME
        // task — they can borrow `&db` and `mgr` without the 'static
        // requirement that `tokio::spawn` would impose.
        let mgr_ref = mgr.as_ref();
        tokio::join!(
            async {
                let _ = mgr_ref
                    .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
                    .await;
            },
            async {
                let _ = mgr_ref
                    .send_prompt_linked(&db, conn_id, one_text_block(), Some(folder_id), None)
                    .await;
            },
        );

        let after = count_conversation_rows(&db).await;
        assert_eq!(
            after - before,
            1,
            "exactly one new conversation row across two concurrent send_prompt_linked"
        );
    }

    // ---------- Phase: spawn handshake wait helper ----------

    #[tokio::test]
    async fn wait_for_session_started_returns_ready_when_sender_fires() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        // Fire immediately on a separate task so the wait future actually
        // gets to register.
        tokio::spawn(async move {
            let _ = tx.send(());
        });
        let (outcome, elapsed) = wait_for_session_started(rx, Duration::from_millis(500)).await;
        assert_eq!(outcome, HandshakeWaitOutcome::Ready);
        assert!(
            elapsed < Duration::from_millis(500),
            "Ready outcome must resolve well before timeout, got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn wait_for_session_started_returns_aborted_when_sender_drops() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        // Drop the sender — emulates "connection died before SessionStarted",
        // i.e. SessionState's tx was dropped during cleanup.
        drop(tx);
        let (outcome, elapsed) = wait_for_session_started(rx, Duration::from_millis(500)).await;
        assert_eq!(outcome, HandshakeWaitOutcome::Aborted);
        assert!(
            elapsed < Duration::from_millis(500),
            "Aborted outcome must resolve well before timeout, got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn wait_for_session_started_returns_timed_out_when_neither_happens() {
        let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
        // Hold the sender alive but never fire and never drop. Tight
        // timeout so the test stays fast; production timeout is 60s.
        let (outcome, elapsed) = wait_for_session_started(rx, Duration::from_millis(40)).await;
        assert_eq!(outcome, HandshakeWaitOutcome::TimedOut);
        assert!(
            elapsed >= Duration::from_millis(40),
            "TimedOut must wait at least the full timeout, got {elapsed:?}"
        );
    }

    #[test]
    fn spawn_handshake_timeout_from_env_uses_default_when_unset() {
        // Snapshot env, mutate, restore. Single test owns this var to avoid
        // cross-test contention.
        let prev = std::env::var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS").ok();
        std::env::remove_var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS");
        let default = spawn_handshake_timeout_from_env();
        assert_eq!(default, Duration::from_secs(SPAWN_HANDSHAKE_TIMEOUT_SECS));

        std::env::set_var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS", "5");
        assert_eq!(spawn_handshake_timeout_from_env(), Duration::from_secs(5));

        std::env::set_var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS", "garbage");
        assert_eq!(
            spawn_handshake_timeout_from_env(),
            Duration::from_secs(SPAWN_HANDSHAKE_TIMEOUT_SECS),
            "invalid value falls back to default"
        );

        // Restore.
        match prev {
            Some(v) => std::env::set_var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS", v),
            None => std::env::remove_var("CODEG_ACP_SPAWN_HANDSHAKE_TIMEOUT_SECS"),
        }
    }

    #[test]
    fn with_spawn_handshake_timeout_overrides_default_for_tests() {
        let mgr = ConnectionManager::with_spawn_handshake_timeout(Duration::from_secs(7));
        assert_eq!(mgr.spawn_handshake_timeout, Duration::from_secs(7));
    }

    /// When `send_prompt_inner` fails (process gone, channel closed) the row
    /// must end up `Cancelled`, NOT stuck on `in_progress`. Without this
    /// rollback the lifecycle subscriber's TurnComplete write never fires
    /// (no turn ever started), so the only thing that could later un-stick
    /// the row is a follow-up prompt happening to succeed — fragile, and on
    /// the server-side / chat-channel paths there may be no follow-up at all.
    #[tokio::test]
    async fn send_prompt_linked_rolls_back_to_cancelled_on_send_failure() {
        use crate::db::entities::conversation;
        use crate::db::test_helpers;
        use sea_orm::EntityTrait;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/cancel-rollback").await;

        let mgr = ConnectionManager::new();
        let (broadcaster, _rx) = make_test_broadcaster();
        let conn_id = "conn-cancel";
        // insert_fake_connection drops the cmd_tx receiver, so send_prompt_inner
        // returns ProcessExited — exactly the failure mode this test targets.
        insert_fake_connection(
            &mgr,
            conn_id,
            AgentType::ClaudeCode,
            Some(PathBuf::from("/tmp/cancel-rollback")),
            EventEmitter::test_web_only(broadcaster.clone()),
        )
        .await;
        let mut rx = subscribe_conn_stream(&mgr, conn_id).await;

        // Non-empty blocks so the send reaches `reserve()` (which fails on the
        // dropped receiver → ProcessExited); an empty prompt would be rejected
        // earlier, before the gate, and never exercise this rollback path.
        let result = mgr
            .send_prompt_linked(
                &db,
                conn_id,
                vec![PromptInputBlock::Text {
                    text: "trigger send failure".into(),
                }],
                Some(folder_id),
                None,
            )
            .await;
        assert!(
            matches!(result, Err(AcpError::ProcessExited)),
            "send_prompt_inner must propagate ProcessExited up to the caller; got {result:?}"
        );

        // Drain events: ConversationLinked → InProgress → Cancelled, in order.
        let env_linked = recv_first_acp_event(&mut rx).await;
        let conv_id = match env_linked.payload {
            AcpEvent::ConversationLinked {
                conversation_id, ..
            } => conversation_id,
            other => panic!("expected ConversationLinked first, got {other:?}"),
        };
        let env_in_progress = recv_first_acp_event(&mut rx).await;
        match env_in_progress.payload {
            AcpEvent::ConversationStatusChanged { status, .. } => {
                assert_eq!(status, ConversationStatus::InProgress);
            }
            other => {
                panic!("expected ConversationStatusChanged(InProgress) before send, got {other:?}")
            }
        }
        let env_cancelled = recv_first_acp_event(&mut rx).await;
        match env_cancelled.payload {
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => {
                assert_eq!(conversation_id, conv_id);
                assert_eq!(
                    status,
                    ConversationStatus::Cancelled,
                    "send_prompt failure must roll the row forward to Cancelled, not leave InProgress"
                );
            }
            other => panic!(
                "expected ConversationStatusChanged(Cancelled) on send failure, got {other:?}"
            ),
        }

        // Strict ordering: linked < in_progress < cancelled. The lifecycle
        // contract says the Cancelled emit cannot precede the InProgress one
        // — UIs that animate based on "previous → current" depend on this.
        assert!(
            env_in_progress.seq > env_linked.seq && env_cancelled.seq > env_in_progress.seq,
            "event seq must be strictly monotonic: linked={} in_progress={} cancelled={}",
            env_linked.seq,
            env_in_progress.seq,
            env_cancelled.seq,
        );

        // DB row settles at Cancelled — final ground truth read.
        let row = conversation::Entity::find_by_id(conv_id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("conversation row exists");
        assert_eq!(row.status, ConversationStatus::Cancelled);
        assert!(row.turn_failed, "nobody stopped it");
    }

    // ---------- fork_session ----------

    #[tokio::test]
    async fn fork_session_writes_atomic_two_row_layout() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-happy").await;

        // Pre-existing row: stands in for the conversation about to be forked.
        // Title gets a `[Fork] ` prefix; sibling row inherits the clean title.
        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Original Topic".into()),
            Some("feature/x".into()),
        )
        .await
        .unwrap();
        // External_id starts as S1 — manager.fork_session will swap to S2.
        conversation_service::bind_external_id(&db.conn, pre.id, "session-S1", &[])
            .await
            .unwrap();
        let cut_off_at = chrono::Utc::now();
        assert!(
            conversation_service::mark_cut_off(&db.conn, pre.id, cut_off_at)
                .await
                .unwrap()
        );

        let (mgr, join) =
            manager_with_fake_fork("c-fork", pre.id, "session-S2", "session-S1").await;
        let result = mgr
            .fork_session(&db, "c-fork", None, None, None)
            .await
            .expect("fork_session should succeed");
        let _ = join.await;

        assert_eq!(result.forked_session_id, "session-S2");
        assert_eq!(result.original_session_id, "session-S1");
        let sibling_id = result.sibling_conversation_id;
        assert_ne!(sibling_id, pre.id, "sibling row must be a fresh row");

        // Current row: external_id=S2, title prefixed.
        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(current.external_id.as_deref(), Some("session-S2"));
        assert_eq!(current.title.as_deref(), Some("[Fork] Original Topic"));

        // A turn that was cut off is one of S1's.
        assert_eq!(current.cut_off_at, None);

        // Sibling row: external_id=S1, clean title, PendingReview, same folder/git_branch.
        let sibling = conversation_service::get_by_id(&db.conn, sibling_id)
            .await
            .unwrap();
        assert_eq!(sibling.external_id.as_deref(), Some("session-S1"));
        assert_eq!(sibling.title.as_deref(), Some("Original Topic"));
        assert_eq!(sibling.status, "pending_review");
        assert_eq!(sibling.folder_id, folder_id);
        assert_eq!(sibling.git_branch.as_deref(), Some("feature/x"));
        assert_eq!(sibling.cut_off_at, Some(cut_off_at));
    }

    #[tokio::test]
    async fn fork_session_sibling_keeps_the_conversations_tags() {
        use crate::db::service::conversation_tag_service;
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-tags").await;
        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Tagged".into()),
            None,
        )
        .await
        .unwrap();
        conversation_service::bind_external_id(&db.conn, pre.id, "session-S1", &[])
            .await
            .unwrap();
        let global = conversation_tag_service::create_tag(&db.conn, None, "bug", "#d73a4a")
            .await
            .unwrap();
        let owned = conversation_tag_service::create_tag(&db.conn, Some(folder_id), "ui", "#0e8a16")
            .await
            .unwrap();
        conversation_tag_service::update_conversation_tags(
            &db.conn,
            pre.id,
            &[global.id, owned.id],
            &[],
        )
        .await
        .unwrap();

        let (mgr, join) =
            manager_with_fake_fork("c-fork-tags", pre.id, "session-S2", "session-S1").await;
        let result = mgr
            .fork_session(&db, "c-fork-tags", None, None, None)
            .await
            .expect("fork_session should succeed");
        let _ = join.await;

        let mut expected = vec![global.id, owned.id];
        expected.sort_unstable();
        let sibling = conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
            .await
            .unwrap();
        assert_eq!(sibling.tag_ids, expected, "the pre-fork history keeps its tags");
        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(current.tag_ids, expected, "the forked row keeps them too");
    }

    #[tokio::test]
    async fn fork_session_strips_existing_fork_prefix_without_stacking() {
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-restack").await;

        // Title already has `[Fork] ` — re-fork must not produce `[Fork] [Fork] ...`.
        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("[Fork] Topic".into()),
            None,
        )
        .await
        .unwrap();
        let (mgr, join) =
            manager_with_fake_fork("c-restack", pre.id, "session-S2", "session-S1").await;
        let result = mgr.fork_session(&db, "c-restack", None, None, None).await.unwrap();
        let _ = join.await;

        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(
            current.title.as_deref(),
            Some("[Fork] Topic"),
            "should re-stack as single [Fork] prefix, not [Fork] [Fork] ..."
        );
        let sibling = conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
            .await
            .unwrap();
        assert_eq!(sibling.title.as_deref(), Some("Topic"));
    }

    #[tokio::test]
    async fn fork_session_strips_no_space_fork_prefix() {
        // Defensive: a title produced outside the normal flow could lack the
        // space (e.g. external import). The frontend regex `/^\[Fork]\s*/g`
        // tolerated this; the backend strip must too, otherwise re-fork would
        // produce `[Fork] [Fork]xxx`.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-no-space").await;

        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("[Fork]NoSpaceTitle".into()),
            None,
        )
        .await
        .unwrap();
        let (mgr, join) =
            manager_with_fake_fork("c-nosp", pre.id, "session-S2", "session-S1").await;
        mgr.fork_session(&db, "c-nosp", None, None, None).await.unwrap();
        let _ = join.await;

        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(
            current.title.as_deref(),
            Some("[Fork] NoSpaceTitle"),
            "no-space prefix must be tolerantly stripped before re-stacking"
        );
    }

    #[tokio::test]
    async fn fork_session_reads_latest_committed_row_not_a_cached_snapshot() {
        // Regression guard for the write-first ordering in `persist_fork_outcome`.
        // The fork must derive its `[Fork] …` title and the sibling's preserved
        // title from the row's LATEST committed state, read under the write lock
        // the transaction takes with its opening statement — not from a value
        // captured earlier. If a future change reintroduces an early/cached read
        // (e.g. reading before the transaction, or threading a stale title in as
        // a param), a rename committed just before the fork would be clobbered.
        // Here we commit the rename first, then fork, and assert the fork
        // reflects the renamed title on both rows.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-latest").await;

        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Stale Original".into()),
            None,
        )
        .await
        .unwrap();
        // Commit a manual rename AFTER creation but BEFORE the fork runs. A
        // correct fork observes this; a stale-snapshot fork would emit
        // "[Fork] Stale Original" / "Stale Original" instead.
        conversation_service::update_title(&db.conn, pre.id, "Renamed By User".into())
            .await
            .unwrap();

        let (mgr, join) =
            manager_with_fake_fork("c-latest", pre.id, "session-S2", "session-S1").await;
        let result = mgr.fork_session(&db, "c-latest", None, None, None).await.unwrap();
        let _ = join.await;

        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(
            current.title.as_deref(),
            Some("[Fork] Renamed By User"),
            "fork must prefix the LATEST committed title, not a stale snapshot"
        );
        let sibling = conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
            .await
            .unwrap();
        assert_eq!(
            sibling.title.as_deref(),
            Some("Renamed By User"),
            "sibling must preserve the LATEST committed title, not a stale snapshot"
        );
    }

    #[tokio::test]
    async fn fork_session_sibling_inherits_the_manual_title_lock() {
        // A rename locks the row (`update_title` sets `title_locked`) precisely
        // so the per-turn auto-title backfill can never overwrite the user's
        // name. The sibling the fork inserts IS that conversation's pre-fork
        // history, so it must inherit the lock: without it the user's name
        // survives only until the sibling's first detail load, which re-parses
        // S1 and adopts the session-file title (rename → fork → the original
        // conversation silently reverts to its pre-rename name).
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-lock").await;

        // "XXX" stands in for the session-file (parser-derived) title.
        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("XXX".into()),
            None,
        )
        .await
        .unwrap();
        conversation_service::update_title(&db.conn, pre.id, "YYY".into())
            .await
            .unwrap();

        let (mgr, join) =
            manager_with_fake_fork("c-fork-lock", pre.id, "session-S2", "session-S1").await;
        let result = mgr.fork_session(&db, "c-fork-lock", None, None, None).await.unwrap();
        let _ = join.await;

        let sibling_id = result.sibling_conversation_id;
        let sibling = conversation_service::get_by_id(&db.conn, sibling_id)
            .await
            .unwrap();
        assert_eq!(sibling.title.as_deref(), Some("YYY"));
        assert!(
            sibling.title_locked,
            "the sibling carries the renamed conversation's history, so it must \
             inherit the manual title lock"
        );
        // The forked row keeps the lock it already had (it is the same row).
        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(current.title.as_deref(), Some("[Fork] YYY"));
        assert!(current.title_locked);

        // End-to-end guard: this is exactly what the next detail load does
        // (`get_folder_conversation_with_live_core` → `refresh_auto_title` with
        // the title parsed out of the S1 transcript). It must be a no-op on
        // both rows.
        assert!(
            !conversation_service::refresh_auto_title(&db.conn, sibling_id, "XXX".into())
                .await
                .unwrap(),
            "the auto-title backfill must not revert the sibling's user-set name"
        );
        assert!(
            !conversation_service::refresh_auto_title(&db.conn, pre.id, "XXX".into())
                .await
                .unwrap()
        );
        assert_eq!(
            conversation_service::get_by_id(&db.conn, sibling_id)
                .await
                .unwrap()
                .title
                .as_deref(),
            Some("YYY")
        );
    }

    #[tokio::test]
    async fn fork_session_locks_the_prefixed_title_it_writes() {
        // The `[Fork] ` marker exists nowhere in the transcript, so on an
        // unlocked row the very next detail load erases it: the auto-title
        // backfill adopts the parsed session-file title, leaving the forked row
        // and its sibling wearing the same name with nothing to tell them
        // apart. The fork therefore locks the title it writes.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-prefix-lock").await;

        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Auto Title".into()),
            None,
        )
        .await
        .unwrap();
        assert!(!pre.title_locked, "an auto-titled row starts unlocked");

        let (mgr, join) =
            manager_with_fake_fork("c-fork-prefix", pre.id, "session-S2", "session-S1").await;
        let result = mgr
            .fork_session(&db, "c-fork-prefix", None, None, None)
            .await
            .unwrap();
        let _ = join.await;

        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(current.title.as_deref(), Some("[Fork] Auto Title"));
        assert!(
            current.title_locked,
            "the fork's own title must be protected from the auto-title backfill"
        );
        // The backfill the next detail load runs, with the title parsed out of
        // the forked transcript (a copy of S1, so the pre-fork title).
        assert!(
            !conversation_service::refresh_auto_title(&db.conn, pre.id, "Auto Title".into())
                .await
                .unwrap(),
            "the backfill must not strip the `[Fork] ` marker"
        );
        assert_eq!(
            conversation_service::get_by_id(&db.conn, pre.id)
                .await
                .unwrap()
                .title
                .as_deref(),
            Some("[Fork] Auto Title")
        );
        // The sibling wears the parsed title itself, so it needs no such
        // protection — see `fork_session_sibling_stays_unlocked_for_an_auto_title`.
        assert!(
            !conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
                .await
                .unwrap()
                .title_locked
        );
    }

    #[tokio::test]
    async fn fork_session_leaves_a_titleless_row_unlocked() {
        // Nothing to prefix means nothing to protect: a row forked before it
        // ever got a title must stay unlocked, or the auto-title backfill could
        // never give it its first name and it would read "Untitled" forever.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-untitled").await;

        let pre =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let (mgr, join) =
            manager_with_fake_fork("c-fork-untitled", pre.id, "session-S2", "session-S1").await;
        let result = mgr
            .fork_session(&db, "c-fork-untitled", None, None, None)
            .await
            .unwrap();
        let _ = join.await;

        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(current.title, None, "no title to prefix");
        assert!(!current.title_locked, "an unwritten title must stay unlocked");
        let sibling = conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
            .await
            .unwrap();
        assert_eq!(sibling.title, None);
        assert!(!sibling.title_locked);
        // Both rows can still be named by the backfill.
        assert!(
            conversation_service::refresh_auto_title(&db.conn, pre.id, "First Name".into())
                .await
                .unwrap()
        );
        assert!(
            conversation_service::refresh_auto_title(&db.conn, sibling.id, "First Name".into())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn fork_session_sibling_stays_unlocked_for_an_auto_title() {
        // Inheriting the lock must mean INHERITING it, not always setting it:
        // an auto-titled conversation's sibling stays eligible for the
        // auto-title backfill, so a title the agent regenerates later still
        // lands on the preserved history.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-unlocked").await;

        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Auto Title".into()),
            None,
        )
        .await
        .unwrap();
        assert!(!pre.title_locked, "a fresh row starts unlocked");

        let (mgr, join) =
            manager_with_fake_fork("c-fork-unlocked", pre.id, "session-S2", "session-S1").await;
        let result = mgr
            .fork_session(&db, "c-fork-unlocked", None, None, None)
            .await
            .unwrap();
        let _ = join.await;

        let sibling_id = result.sibling_conversation_id;
        assert!(
            !conversation_service::get_by_id(&db.conn, sibling_id)
                .await
                .unwrap()
                .title_locked,
            "an auto-derived title must not become locked by forking"
        );
        assert!(
            conversation_service::refresh_auto_title(&db.conn, sibling_id, "Newer Title".into())
                .await
                .unwrap(),
            "the backfill must still be able to update an unlocked sibling"
        );
    }

    #[tokio::test]
    async fn fork_session_errors_without_orphan_when_row_missing() {
        // The current-row write is the transaction's first statement and its
        // `rows_affected == 0` is the not-found signal. If the linked row has
        // vanished (hard-deleted out from under a live connection), the fork
        // must error and, because the sibling INSERT shares the transaction,
        // leave NO orphan sibling behind.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        // Seed a folder but NO conversation row; the connection points at an id
        // that does not exist in the DB.
        let _folder_id = test_helpers::seed_folder(&db, "/tmp/fork-missing").await;
        let missing_conversation_id = 99_999;

        let (mgr, join) = manager_with_fake_fork(
            "c-missing",
            missing_conversation_id,
            "session-S2",
            "session-S1",
        )
        .await;
        let err = mgr
            .fork_session(&db, "c-missing", None, None, None)
            .await
            .expect_err("fork against a missing row must error");
        let _ = join.await;
        assert!(
            err.to_string().contains("not found"),
            "error should mention the missing row, got: {err}"
        );

        // No orphan: the failed transaction rolled back, so the DB holds zero
        // conversation rows (the sibling INSERT must not have committed).
        let all = conversation::Entity::find().all(&db.conn).await.unwrap();
        assert!(
            all.is_empty(),
            "a failed fork must not leave an orphan sibling row, found: {}",
            all.len()
        );
    }

    #[tokio::test]
    async fn fork_session_errors_without_orphan_when_row_soft_deleted() {
        // Forking a soft-deleted conversation must NOT resurrect it: the sibling
        // insert would set `deleted_at = None`, creating a fresh visible row from
        // deleted data. The write-first claim filters `deleted_at IS NULL`, so a
        // deleted row matches nothing → the fork aborts with a not-found error,
        // writes nothing, and leaves the original row soft-deleted and unchanged.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-deleted").await;

        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("Doomed Topic".into()),
            None,
        )
        .await
        .unwrap();
        conversation_service::bind_external_id(&db.conn, pre.id, "session-S1", &[])
            .await
            .unwrap();
        conversation_service::soft_delete(&db.conn, pre.id)
            .await
            .unwrap();

        let (mgr, join) =
            manager_with_fake_fork("c-deleted", pre.id, "session-S2", "session-S1").await;
        let err = mgr
            .fork_session(&db, "c-deleted", None, None, None)
            .await
            .expect_err("fork against a soft-deleted row must error");
        let _ = join.await;
        assert!(
            err.to_string().contains("not found") || err.to_string().contains("deleted"),
            "error should mention the missing/deleted row, got: {err}"
        );

        // No resurrection: exactly the original row remains, still soft-deleted,
        // still bound to S1 — no visible sibling was inserted, and the current
        // row was neither re-pointed at S2 nor `[Fork]`-prefixed.
        let all = conversation::Entity::find().all(&db.conn).await.unwrap();
        assert_eq!(all.len(), 1, "no sibling row should have been inserted");
        let only = &all[0];
        assert_eq!(only.id, pre.id);
        assert!(
            only.deleted_at.is_some(),
            "the original row must stay soft-deleted"
        );
        assert_eq!(
            only.external_id.as_deref(),
            Some("session-S1"),
            "the deleted row must not be re-pointed at the forked session"
        );
        assert_eq!(
            only.title.as_deref(),
            Some("Doomed Topic"),
            "the deleted row must not gain a [Fork] prefix"
        );
    }

    #[tokio::test]
    async fn fork_session_rejects_unbound_connection() {
        // Without a linked conversation_id the sibling row would orphan S1
        // history (no row to point at it). fork_session must refuse early —
        // BEFORE sending the Fork command to the agent, so we don't burn an
        // ACP round-trip on a request we can't persist.
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert("c-unbound".into(), fake_connection("c-unbound", None));
        }
        let err = mgr
            .fork_session(&db, "c-unbound", None, None, None)
            .await
            .expect_err("unbound fork must error");
        assert!(
            err.to_string().contains("linked conversation row"),
            "error should mention missing linkage, got: {err}"
        );
    }

    #[tokio::test]
    async fn fork_session_links_unbound_row_from_caller_ids() {
        // Bug #2: a conversation opened from history resumes via `session_id`
        // but its row isn't bound to the connection until the first prompt
        // fires `ConversationLinked`. A fork-send forks BEFORE that prompt, so
        // fork_session must adopt the caller-supplied (conversation_id,
        // folder_id) and succeed — instead of rejecting as unlinked (which is
        // exactly what the user hit forking a conversation opened from history).
        use crate::acp::connection::ConnectionCommand;
        use crate::db::test_helpers;
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-relink").await;
        let pre = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("History".into()),
            None,
        )
        .await
        .unwrap();
        conversation_service::bind_external_id(&db.conn, pre.id, "session-S1", &[])
            .await
            .unwrap();

        // A connection with NO linked conversation_id — mirrors a fresh resume
        // of a historical conversation that hasn't sent a prompt yet.
        let (tx, mut rx) = mpsc::channel::<ConnectionCommand>(4);
        let mut state = SessionState::new(
            "c-relink".to_string(),
            AgentType::ClaudeCode,
            None,
            "test-window".to_string(),
            None,
        );
        state.conversation_id = None;
        state.status = ConnectionStatus::Connected;
        let conn = AgentConnection {
            id: "c-relink".to_string(),
            agent_type: AgentType::ClaudeCode,
            instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::ClaudeCode),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(RwLock::new(state)),
            emitter: EventEmitter::Noop,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        };
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert("c-relink".to_string(), conn);
        }
        let join = tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                if let ConnectionCommand::Fork { reply, .. } = cmd {
                    let _ = reply.send(Ok(crate::acp::types::ForkProtocolResult {
                        forked_session_id: "session-S2".to_string(),
                        original_session_id: "session-S1".to_string(),
                        inherited_selection: Default::default(),
                    }));
                    return;
                }
            }
        });

        let result = mgr
            .fork_session(&db, "c-relink", Some(pre.id), Some(folder_id), None)
            .await
            .expect("fork must link the unbound row from caller ids and succeed");
        let _ = join.await;

        assert_eq!(result.forked_session_id, "session-S2");
        // The connection is now linked to the row...
        let linked = mgr.get_state("c-relink").await.expect("connection exists");
        assert_eq!(linked.read().await.conversation_id, Some(pre.id));
        // ...the current row is re-pointed to S2 with a `[Fork]` title...
        let current = conversation_service::get_by_id(&db.conn, pre.id)
            .await
            .unwrap();
        assert_eq!(current.external_id.as_deref(), Some("session-S2"));
        assert_eq!(current.title.as_deref(), Some("[Fork] History"));
        // ...and a sibling preserves the pre-fork S1 history.
        let sibling = conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
            .await
            .unwrap();
        assert_eq!(sibling.external_id.as_deref(), Some("session-S1"));
    }

    // --- wait_for_session_options polling ----------------------------------
    //
    // These tests exercise the probe's wait loop directly by hand-seeding
    // `SessionState` on an injected connection. They avoid spawning a real
    // agent (which is what `probe_agent_options` itself would do) — the goal
    // is to lock in the three behaviors the public API depends on:
    //   1. ready+grace → Ok(snapshot) reflecting current state
    //   2. never-ready within timeout → Err(ProbeTimedOut), not Ok(empty)
    //   3. selectors_ready=true with empty options → Ok(empty snapshot)

    use crate::acp::types::{
        SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectInfo, SessionModeInfo,
        SessionModeStateInfo,
    };

    fn sample_modes() -> SessionModeStateInfo {
        SessionModeStateInfo {
            current_mode_id: "default".into(),
            available_modes: vec![
                SessionModeInfo {
                    id: "default".into(),
                    name: "Default".into(),
                    description: None,
                },
                SessionModeInfo {
                    id: "yolo".into(),
                    name: "YOLO".into(),
                    description: None,
                },
            ],
        }
    }

    fn sample_config_options() -> Vec<SessionConfigOptionInfo> {
        vec![SessionConfigOptionInfo {
            id: "model".into(),
            name: "Model".into(),
            description: None,
            category: None,
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: "sonnet".into(),
                options: vec![],
                groups: vec![],
            }),
            recommended_value: None,
        }]
    }

    #[tokio::test]
    async fn wait_for_session_options_returns_snapshot_after_ready_plus_grace() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection(
            "probe-1",
            crate::models::agent::AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        // Seed the state the probe is waiting on. Done BEFORE the wait
        // starts so the very first poll already sees ready=true and only
        // the 500 ms grace period gates the return.
        {
            let state = mgr.get_state("probe-1").await.expect("state");
            let mut s = state.write().await;
            s.modes = Some(sample_modes());
            s.config_options = Some(sample_config_options());
            s.selectors_ready = true;
        }

        let start = std::time::Instant::now();
        let snapshot = mgr
            .wait_for_session_options("probe-1", Duration::from_secs(2))
            .await
            .expect("ready+grace path must return Ok");
        let elapsed = start.elapsed();

        assert!(
            elapsed >= Duration::from_millis(450),
            "expected ~500ms grace, observed {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "should NOT wait the full 2s timeout, observed {elapsed:?}"
        );
        assert_eq!(snapshot.config_options.len(), 1);
        assert!(snapshot.modes.is_some());
    }

    #[tokio::test]
    async fn wait_for_session_options_times_out_when_selectors_never_ready() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection(
            "probe-2",
            crate::models::agent::AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        // Critical guarantee: even though `config_options` is `Some(...)`,
        // because `selectors_ready` is still false, the wait MUST timeout
        // and return Err — never Ok(empty) which would mislead the UI.
        {
            let state = mgr.get_state("probe-2").await.expect("state");
            let mut s = state.write().await;
            s.config_options = Some(vec![]);
            s.selectors_ready = false;
        }

        let err = mgr
            .wait_for_session_options("probe-2", Duration::from_millis(300))
            .await
            .expect_err("timeout path must return Err");
        assert!(
            matches!(err, AcpError::ProbeTimedOut),
            "expected ProbeTimedOut, got {err:?}"
        );
        assert_eq!(err.code(), Some("probe_timed_out"));
    }

    #[tokio::test]
    async fn wait_for_session_options_returns_empty_when_ready_with_no_options() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection(
            "probe-3",
            crate::models::agent::AgentType::ClaudeCode,
            None,
            EventEmitter::Noop,
        )
        .await;
        // Real outcome the UI renders as "agent has nothing to configure":
        // selectors_ready=true, modes=None, config_options=None. Must
        // succeed, not error — this is the path that distinguishes a
        // legitimately empty agent from an unresponsive one.
        {
            let state = mgr.get_state("probe-3").await.expect("state");
            let mut s = state.write().await;
            s.modes = None;
            s.config_options = None;
            s.selectors_ready = true;
        }

        let snapshot = mgr
            .wait_for_session_options("probe-3", Duration::from_secs(2))
            .await
            .expect("ready-empty path must return Ok, not Err");
        assert!(snapshot.modes.is_none());
        assert!(snapshot.config_options.is_empty());
    }

    #[tokio::test]
    async fn wait_for_session_options_unknown_connection_errors_immediately() {
        let mgr = ConnectionManager::new();
        let err = mgr
            .wait_for_session_options("does-not-exist", Duration::from_secs(5))
            .await
            .expect_err("missing connection must error");
        assert!(
            matches!(err, AcpError::ConnectionNotFound(_)),
            "expected ConnectionNotFound, got {err:?}"
        );
    }

    #[tokio::test]
    async fn apply_event_error_populates_last_error_snapshot() {
        // Directly drives SessionState::apply_event to assert the Error
        // arm now writes `last_error` (rather than being a no-op as it
        // was before). The probe path reads this to surface the
        // agent's own error message after cleanup runs.
        use crate::acp::session_state::SessionState;
        let mut s = SessionState::new(
            "c1".into(),
            crate::models::agent::AgentType::ClaudeCode,
            None,
            "test-window".into(),
            None,
        );
        assert!(s.last_error.is_none(), "fresh state has no error");

        s.apply_event(&AcpEvent::Error {
            message: "agent exploded".into(),
            agent_type: "claude_code".into(),
            code: Some("sdk_not_installed".into()),
            details: None,
            terminal: true,
        });
        let captured = s.last_error.as_ref().expect("error must be captured");
        assert_eq!(captured.message, "agent exploded");
        assert_eq!(captured.code.as_deref(), Some("sdk_not_installed"));

        // A second Error event overwrites — `last_error` is "latest",
        // not "first". Keeps post-mortem reads aligned with what the
        // user most recently observed on the event channel.
        s.apply_event(&AcpEvent::Error {
            message: "second failure".into(),
            agent_type: "claude_code".into(),
            code: None,
            details: None,
            terminal: true,
        });
        let captured = s.last_error.as_ref().unwrap();
        assert_eq!(captured.message, "second failure");
        assert!(captured.code.is_none());
    }

    // --- live feedback: submit gate + consume drain --------------------

    /// Make a test connection feedback-capable AND mid-turn (the happy state).
    async fn mark_feedback_ready(mgr: &ConnectionManager, conn_id: &str) {
        let state = mgr.get_state(conn_id).await.unwrap();
        let mut s = state.write().await;
        s.feedback_tool_available = true;
        s.turn_in_flight = true;
    }

    async fn set_feedback_tool_available(mgr: &ConnectionManager, conn_id: &str) {
        let state = mgr.get_state(conn_id).await.unwrap();
        state.write().await.feedback_tool_available = true;
    }

    #[tokio::test]
    async fn submit_feedback_rejected_when_tool_unavailable() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        // feedback_tool_available defaults false: the agent never got the tool
        // (e.g. its session started before the feature was enabled), even mid-turn.
        let state = mgr.get_state("c1").await.unwrap();
        state.write().await.turn_in_flight = true;
        let err = mgr
            .submit_feedback("c1", "note".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::FeedbackDisabled));
        assert!(state.read().await.feedback.is_empty());
    }

    #[tokio::test]
    async fn submit_feedback_rejected_when_no_turn_in_flight() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        // Tool available but no turn in flight → nothing to steer.
        set_feedback_tool_available(&mgr, "c1").await;
        let err = mgr
            .submit_feedback("c1", "note".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::NoActiveTurn));
        // And nothing was appended.
        let state = mgr.get_state("c1").await.unwrap();
        assert!(state.read().await.feedback.is_empty());
    }

    #[tokio::test]
    async fn submit_feedback_missing_connection_errors() {
        let mgr = ConnectionManager::new();
        let err = mgr
            .submit_feedback("nope", "note".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::ConnectionNotFound(_)));
    }

    #[tokio::test]
    async fn submit_feedback_appends_when_turn_in_flight() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_feedback_ready(&mgr, "c1").await;
        let item = mgr
            .submit_feedback("c1", "  use UserService  ".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(item.status, FeedbackStatus::Pending);
        // Stored text is trimmed.
        assert_eq!(item.text, "use UserService");
        let state = mgr.get_state("c1").await.unwrap();
        let s = state.read().await;
        assert_eq!(s.feedback.len(), 1);
        assert_eq!(s.feedback[0].text, "use UserService");
    }

    #[tokio::test]
    async fn submit_feedback_rejects_empty_and_oversized() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_feedback_ready(&mgr, "c1").await;
        // Empty / whitespace-only → rejected, nothing appended.
        for empty in ["", "   ", "\n\t "] {
            let err = mgr
                .submit_feedback("c1", empty.into(), None)
                .await
                .and_then(FeedbackSubmitOutcome::into_item)
                .unwrap_err();
            assert!(matches!(err, AcpError::InvalidFeedback(_)));
        }
        // Oversized → rejected.
        let huge = "x".repeat(MAX_FEEDBACK_CHARS + 1);
        let err = mgr
            .submit_feedback("c1", huge, None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::InvalidFeedback(_)));
        // Exactly at the bound is accepted.
        let at_bound = "y".repeat(MAX_FEEDBACK_CHARS);
        assert!(mgr
            .submit_feedback("c1", at_bound, None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .is_ok());
        let state = mgr.get_state("c1").await.unwrap();
        assert_eq!(state.read().await.feedback.len(), 1, "only the valid note stuck");
    }

    // --- native steering (push channel) ----------------------------------

    async fn mark_native_steering_ready(mgr: &ConnectionManager, conn_id: &str) {
        let state = mgr.get_state(conn_id).await.unwrap();
        let mut s = state.write().await;
        s.native_steering = Some(crate::acp::feedback::NativeSteering::SessionSteering);
        s.turn_in_flight = true;
    }

    /// Play the connection loop's role: receive one `Steer` command and reply
    /// the given outcome. Returns the blocks the command carried.
    fn answer_steer(
        mut rx: tokio::sync::mpsc::Receiver<ConnectionCommand>,
        outcome: Result<SteerOutcome, AcpError>,
    ) -> tokio::task::JoinHandle<Vec<PromptInputBlock>> {
        tokio::spawn(async move {
            match rx.recv().await {
                Some(ConnectionCommand::Steer { blocks, reply, .. }) => {
                    let _ = reply.send(outcome);
                    blocks
                }
                _ => panic!("expected a Steer command"),
            }
        })
    }

    /// A steer aimed at a turn that is over by the time it is admitted —
    /// the next is running — is refused before anything goes to the loop,
    /// and carries the turn it is aimed at to the loop when admitted.
    #[tokio::test]
    async fn a_steer_for_a_turn_that_ended_is_refused_at_admission() {
        let mgr = ConnectionManager::new();
        let mut rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        mgr.get_state("c1").await.unwrap().write().await.turns_completed = 4;
        let err = mgr
            .submit_feedback_for_turn(
                "c1",
                "for the turn before".into(),
                None,
                Some(3),
                PromptSource::user(),
            )
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::NoActiveTurn));
        assert!(rx.try_recv().is_err(), "nothing went to the loop");
        let taken = tokio::spawn(async move {
            match rx.recv().await {
                Some(ConnectionCommand::Steer {
                    expect_turns_completed,
                    reply,
                    ..
                }) => {
                    let _ = reply.send(Ok(SteerOutcome::Injected));
                    expect_turns_completed
                }
                _ => panic!("expected a Steer command"),
            }
        });
        mgr.submit_feedback_for_turn(
            "c1",
            "for this turn".into(),
            None,
            Some(4),
            PromptSource::user(),
        )
        .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(taken.await.unwrap(), Some(4), "the loop checks it again");
    }

    /// An agent that gives no receipt has the message it doesn't refuse at
    /// once. After a refusal nothing more goes into that turn.
    #[tokio::test(start_paused = true)]
    async fn a_delivery_without_a_receipt_has_arrived_unless_it_is_refused() {
        use crate::acp::feedback::{MidTurnAdapter, NativeSteering};

        let mgr = ConnectionManager::new();
        let mut rx = mgr
            .insert_test_connection_live("c1", AgentType::Antigravity, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let state = mgr.get_state("c1").await.unwrap();
        state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(
            MidTurnAdapter::AntigravityCli,
        ));
        let agent = Arc::clone(&state);
        tokio::spawn(async move {
            while let Some(command) = rx.recv().await {
                let ConnectionCommand::Steer {
                    reply, recorded, ..
                } = command
                else {
                    panic!("expected a Steer command");
                };
                let _ = reply.send(Ok(SteerOutcome::Submitted));
                let id = recorded.await.expect("it is on record first");
                if id == "cd-2" {
                    let message = "busy".to_owned();
                    let mut agent = agent.write().await;
                    agent.apply_event(&AcpEvent::FeedbackFailed { id, message });
                    // The next prompt is there before the sender looks.
                    agent.apply_event(&AcpEvent::UserMessage {
                        message_id: "next".to_owned(),
                        blocks: Vec::new(),
                        origin: None,
                    });
                }
            }
        });
        for (id, arrives) in [("cd-1", true), ("cd-2", false)] {
            assert!(mgr.steers(&*state.read().await), "{id}");
            let message = Outgoing {
                conversation_id: 1,
                delivery_id: id.to_owned(),
                text: "All done.".to_owned(),
                asks: false,
            };
            let frame = PromptInputBlock::Text {
                text: id.to_owned(),
            };
            let steered = mgr.steer_delivery("c1", 0, frame, &message).await;
            let as_expected = match arrives {
                true => matches!(steered, Ok(SteerOutcome::Injected)),
                false => matches!(steered, Err(AcpError::NoActiveTurn)),
            };
            assert!(as_expected, "{id}: {steered:?}");
        }
        let mut state = state.write().await;
        assert!(state.steer_refusals.is_empty());
        assert!(!mgr.steers(&state), "not in this turn");
        state.turns_completed += 1;
        assert!(mgr.steers(&state), "in the next");
    }

    /// [`answer_steer`] for a test that submits more than once: answers `n`
    /// Steer commands with the same outcome. The loop is what makes concurrent
    /// submits resolvable — each waits on its own reply channel, so a
    /// single-shot answerer would leave the second one hanging.
    /// Takes a bare [`SteerOutcome`] (which is `Copy`) rather than the
    /// `Result` [`answer_steer`] accepts, because `AcpError` is not `Clone` and
    /// a repeated answerer has to hand out the same value more than once. No
    /// caller needs a repeated FAILURE.
    fn answer_steer_n(
        mut rx: tokio::sync::mpsc::Receiver<ConnectionCommand>,
        outcome: SteerOutcome,
        n: usize,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            for _ in 0..n {
                match rx.recv().await {
                    Some(ConnectionCommand::Steer { reply, .. }) => {
                        let _ = reply.send(Ok(outcome));
                    }
                    _ => panic!("expected a Steer command"),
                }
            }
        })
    }

    /// The note's instant must precede the injection reaching the agent. The
    /// adapter hands the text to the agent BEFORE it answers `injected`, so the
    /// agent can write its own transcript copy of the message while this call
    /// is still awaiting that answer. A note stamped on the way back would
    /// postdate the copy it caused, and the frontend — which folds a persisted
    /// copy away only when it postdates the injection, so that the same words
    /// sent in an earlier round are never hidden — would show the message both
    /// as a transcript turn and as a live one.
    #[tokio::test]
    async fn native_submit_stamps_the_note_before_the_agent_can_see_it() {
        let mgr = ConnectionManager::new();
        let mut rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        // Stand in for the adapter: note when the injection reached it (the
        // earliest instant the agent could record the message), then dawdle
        // before answering, as a real round-trip does.
        let fake_loop = tokio::spawn(async move {
            match rx.recv().await {
                Some(ConnectionCommand::Steer { reply, .. }) => {
                    let seen_by_agent = chrono::Utc::now();
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    let _ = reply.send(Ok(SteerOutcome::Injected));
                    seen_by_agent
                }
                _ => panic!("expected a Steer command"),
            }
        });

        let item = mgr
            .submit_feedback("c1", "use the other API".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        let seen_by_agent = fake_loop.await.unwrap();
        assert!(
            item.created_at <= seen_by_agent,
            "created_at ({}) must precede the injection reaching the agent ({})",
            item.created_at,
            seen_by_agent
        );
    }

    #[tokio::test]
    async fn native_submit_injected_records_delivered_and_pull_stays_empty() {
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        // The pull tool coexists by design — and must see NOTHING (the
        // no-double-delivery invariant: native notes are Delivered from birth,
        // `read_pending_feedback` only returns Pending).
        set_feedback_tool_available(&mgr, "c1").await;
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::Injected));

        let item = mgr
            .submit_feedback("c1", "  ship it  ".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(item.status, FeedbackStatus::Delivered);
        assert!(item.delivered_at.is_some());
        assert_eq!(item.text, "ship it");
        // The wire carried the trimmed text as a single block (a blocks-less
        // submit stays byte-identical to the historical text-only steer).
        assert_eq!(
            fake_loop.await.unwrap(),
            vec![PromptInputBlock::Text {
                text: "ship it".into()
            }]
        );
        // ...and so does the NOTE: a text-only steer records no block list, so
        // every consumer keeps rendering it from `text` alone. This is the
        // half that keeps the attachment support below from changing the
        // historical path.
        assert_eq!(item.blocks, None);

        let state = mgr.get_state("c1").await.unwrap();
        {
            let s = state.read().await;
            assert_eq!(s.feedback.len(), 1);
            assert_eq!(s.feedback[0].status, FeedbackStatus::Delivered);
            assert!(s.native_steering.is_some(), "injected must not downgrade");
        }
        assert!(
            mgr.read_pending_feedback("c1").await.is_empty(),
            "a check_user_feedback pull must never re-deliver a natively-injected note"
        );
    }

    #[tokio::test]
    async fn native_submit_with_blocks_carries_the_draft_and_records_the_text() {
        // A draft with an image attachment steers as its full block list (the
        // wire payload) while the recorded note's `text` stays the display
        // form. The note ALSO carries the projected blocks, because `text` is
        // what the composer collapsed the attachment into: without them the
        // live transcript renders a sentence about an image where the image
        // should be, and only a reload (which reads the agent's own copy) puts
        // it back. Projection matches an ordinary prompt's `user_message`.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::Injected));

        let draft = vec![
            PromptInputBlock::Text {
                text: "make it match this mock".into(),
            },
            PromptInputBlock::Image {
                data: "aGk=".into(),
                mime_type: "image/png".into(),
                uri: None,
            },
        ];
        let item = mgr
            .submit_feedback("c1", "make it match this mock".into(), Some(draft.clone()))
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(item.status, FeedbackStatus::Delivered);
        assert_eq!(item.text, "make it match this mock");
        // The note carries the image, so the live transcript can render it at
        // the point the user sent it rather than waiting for a reload.
        assert_eq!(
            item.blocks,
            Some(vec![
                crate::acp::types::UserMessageBlock::Text {
                    text: "make it match this mock".into()
                },
                crate::acp::types::UserMessageBlock::Image {
                    data: "aGk=".into(),
                    mime_type: "image/png".into(),
                },
            ])
        );
        // The wire carried the caller's blocks verbatim, attachment included.
        assert_eq!(fake_loop.await.unwrap(), draft);
    }

    #[tokio::test]
    async fn a_draft_that_projects_to_text_alone_records_no_block_list() {
        // `blocks` means "this note carried more than its text". A draft whose
        // projection is text-only says nothing `text` does not, so recording a
        // list for it would put one on a note the field's contract calls
        // text-only — and the frontend would key its dedup on that list.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::Injected));

        let item = mgr
            .submit_feedback(
                "c1",
                "just words".into(),
                Some(vec![PromptInputBlock::Text {
                    text: "just words".into(),
                }]),
            )
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();

        assert_eq!(item.blocks, None);
        // The wire still carried what the caller sent — only the RECORD is
        // trimmed, so the agent's input is untouched.
        assert_eq!(
            fake_loop.await.unwrap(),
            vec![PromptInputBlock::Text {
                text: "just words".into()
            }]
        );
    }

    #[tokio::test]
    async fn steer_attachments_past_the_per_turn_budget_are_not_retained() {
        // The budget guards what OUTLIVES the event: `SessionState.feedback`,
        // which every snapshot is rebuilt from. So it is enforced at the append
        // — the single authorized writer, where the check and the push share
        // one critical section — not at the submit site, where a read, an agent
        // round-trip and a write would let two concurrent steers both pass it.
        //
        // Past the budget the note still DELIVERS and the event still carries
        // its blocks to whoever is attached right now; only the retained copy
        // drops them, so a reconnect renders it from `text` like any text-only
        // steer.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::Injected));

        let huge = "A".repeat(MAX_FEEDBACK_ATTACHMENT_BYTES_PER_TURN + 1);
        let item = mgr
            .submit_feedback(
                "c1",
                "one enormous screenshot".into(),
                Some(vec![PromptInputBlock::Image {
                    data: huge,
                    mime_type: "image/png".into(),
                    uri: None,
                }]),
            )
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();

        assert_eq!(
            item.status,
            FeedbackStatus::Delivered,
            "over budget is not a rejection — the agent already has the content"
        );

        // The RETAINED note is the one that had to shed the attachment.
        let state = mgr.get_state("c1").await.unwrap();
        {
            let s = state.read().await;
            assert_eq!(s.feedback.len(), 1);
            assert_eq!(
                s.feedback[0].blocks, None,
                "an over-budget attachment must not be kept for the turn"
            );
            assert_eq!(s.feedback[0].text, "one enormous screenshot");
        }

        // And the wire was never trimmed: the budget governs what codeg KEEPS,
        // not what the agent receives.
        let sent = fake_loop.await.unwrap();
        assert!(matches!(
            sent.as_slice(),
            [PromptInputBlock::Image { data, .. }]
                if data.len() == MAX_FEEDBACK_ATTACHMENT_BYTES_PER_TURN + 1
        ));
    }

    #[tokio::test]
    async fn concurrent_over_budget_steers_cannot_both_be_retained() {
        // The interleaving a submit-site check could not stop: two steers whose
        // attachments each fit the budget alone but not together. The append is
        // serialized by the state write lock, so the second one sees the first
        // already retained and sheds its own blocks.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let fake_loop = answer_steer_n(rx, SteerOutcome::Injected, 2);

        // Two thirds of the budget each: either alone is admissible, the pair
        // is not.
        let half = "A".repeat((MAX_FEEDBACK_ATTACHMENT_BYTES_PER_TURN / 3) * 2);
        let shot = |text: &str| {
            let data = half.clone();
            let text = text.to_string();
            let mgr = &mgr;
            async move {
                mgr.submit_feedback(
                    "c1",
                    text,
                    Some(vec![PromptInputBlock::Image {
                        data,
                        mime_type: "image/png".into(),
                        uri: None,
                    }]),
                )
                .await
                .and_then(FeedbackSubmitOutcome::into_item)
                .unwrap()
            }
        };
        let (a, b) = tokio::join!(shot("first"), shot("second"));
        assert_eq!(a.status, FeedbackStatus::Delivered);
        assert_eq!(b.status, FeedbackStatus::Delivered);
        fake_loop.await.unwrap();

        let state = mgr.get_state("c1").await.unwrap();
        let s = state.read().await;
        assert_eq!(s.feedback.len(), 2, "both notes are still recorded");
        let retained: usize = s
            .feedback
            .iter()
            .filter_map(|f| f.blocks.as_deref())
            .map(crate::acp::feedback::attachment_bytes)
            .sum();
        assert!(
            retained <= MAX_FEEDBACK_ATTACHMENT_BYTES_PER_TURN,
            "the aggregate bound holds across concurrent steers: retained={retained}"
        );
        assert_eq!(
            s.feedback.iter().filter(|f| f.blocks.is_some()).count(),
            1,
            "exactly one of the pair keeps its attachment"
        );
    }

    #[test]
    fn a_steer_admitted_against_one_turn_does_not_ride_the_next_one() {
        // The guard `submit_feedback_native` applies across attachment
        // hydration — the one await between admission and the enqueue. The
        // loop's idle arm covers "the turn ended"; only this covers "the next
        // turn started", which would otherwise have the loop inject the note
        // into a turn the user never aimed at.
        //
        // Same turn throughout — the overwhelmingly common case.
        assert!(!steered_turn_changed(3, true, 3));
        // The turn ended and a NEW one started: still in flight, so the flag
        // alone says nothing. This is the case nothing else catches.
        assert!(steered_turn_changed(3, true, 4));
        // The turn simply ended (the loop's idle arm would also catch this).
        assert!(steered_turn_changed(3, false, 4));
        // A repeat `TurnComplete` double-counts; only inequality is read, so
        // the verdict is the same.
        assert!(steered_turn_changed(3, true, 5));
        // First turn of a connection: the counter starts at zero and carries
        // identity from the very first turn, with no "unknown" window.
        assert!(!steered_turn_changed(0, true, 0));
        assert!(steered_turn_changed(0, true, 1));
    }

    #[tokio::test]
    async fn turn_complete_moves_the_turn_identity_the_steer_guard_reads() {
        // The guard above is only as good as the counter under it: prove
        // `TurnComplete` — the single production clear of `turn_in_flight` —
        // is what moves it, so "the turn I was admitted against is over" is
        // observable even once a NEXT turn has set the flag again.
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let state = mgr.get_state("c1").await.unwrap();
        let admitted = {
            let mut s = state.write().await;
            s.turn_in_flight = true;
            s.turns_completed
        };
        state.write().await.apply_event(&AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "ext".into(),
            stop_reason: "end_turn".into(),
            agent_type: "claude_code".into(),
        });
        // A next turn re-sets the flag, exactly as `send_prompt_inner` does.
        state.write().await.turn_in_flight = true;

        let s = state.read().await;
        assert!(
            steered_turn_changed(admitted, s.turn_in_flight, s.turns_completed),
            "an in-flight flag that belongs to the NEXT turn must not read as the admitted one"
        );
    }

    #[tokio::test]
    async fn pull_submit_with_blocks_rejects_instead_of_dropping_attachments() {
        // The pull tool delivers plain text, so a blocks-bearing note on a
        // pull-only session (native downgraded mid-race) must reject with
        // NoActiveTurn — the caller's queue fallback re-routes the whole
        // draft — rather than deliver the text and silently drop the image.
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_feedback_ready(&mgr, "c1").await;
        let draft = vec![PromptInputBlock::Image {
            data: "aGk=".into(),
            mime_type: "image/png".into(),
            uri: None,
        }];
        let err = mgr
            .submit_feedback("c1", "1 attachment".into(), Some(draft))
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::NoActiveTurn));
        // Nothing recorded: the content is still draft-owned.
        let state = mgr.get_state("c1").await.unwrap();
        assert!(state.read().await.feedback.is_empty());
        assert!(mgr.read_pending_feedback("c1").await.is_empty());
    }

    #[tokio::test]
    async fn native_submit_prompt_required_maps_to_no_active_turn_and_records_nothing() {
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::PromptRequired));

        let err = mgr
            .submit_feedback("c1", "note".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap_err();
        assert!(matches!(err, AcpError::NoActiveTurn));
        let _ = fake_loop.await;

        let state = mgr.get_state("c1").await.unwrap();
        let s = state.read().await;
        // Content was NOT consumed (honored opt-in): nothing recorded, and the
        // channel stays native — the caller resubmits as a normal prompt.
        assert!(s.feedback.is_empty());
        assert!(s.native_steering.is_some());
    }

    #[tokio::test]
    async fn native_submit_started_new_turn_records_delivered_and_downgrades_to_pull() {
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        set_feedback_tool_available(&mgr, "c1").await;
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::StartedNewTurn));

        // The adapter ignored the opt-in: content consumed → recorded
        // Delivered (never resent), and the session downgrades to pull.
        let item = mgr
            .submit_feedback("c1", "note one".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(item.status, FeedbackStatus::Delivered);
        let _ = fake_loop.await;
        let state = mgr.get_state("c1").await.unwrap();
        assert!(
            state.read().await.native_steering.is_none(),
            "startedNewTurn must downgrade native steering for the session"
        );

        // The NEXT note rides the pull path: lands Pending, no Steer command
        // (the loop receiver was consumed above — a native attempt would fail
        // on the dead channel, so an Ok(Pending) proves the pull branch ran).
        let second = mgr
            .submit_feedback("c1", "note two".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(second.status, FeedbackStatus::Pending);
        let pending = mgr.read_pending_feedback("c1").await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].text, "note two");
    }

    #[tokio::test]
    async fn native_submit_records_even_when_turn_settles_before_the_reply() {
        // The ungated-emit invariant: the adapter's `injected` reply is
        // authoritative even if `TurnComplete` lands first. A gated emit here
        // would misreport NoActiveTurn → the frontend would resend the same
        // text as a prompt → duplicate.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        let state = mgr.get_state("c1").await.unwrap();

        let state_for_loop = state.clone();
        let mut rx = rx;
        let fake_loop = tokio::spawn(async move {
            match rx.recv().await {
                Some(ConnectionCommand::Steer { reply, .. }) => {
                    // The turn settles BETWEEN the injection and the reply.
                    state_for_loop.write().await.turn_in_flight = false;
                    let _ = reply.send(Ok(SteerOutcome::Injected));
                }
                _ => panic!("expected a Steer command"),
            }
        });

        let item = mgr
            .submit_feedback("c1", "late note".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(item.status, FeedbackStatus::Delivered);
        let _ = fake_loop.await;
        assert_eq!(state.read().await.feedback.len(), 1);

        // The next turn's UserMessage clears the (turn-scoped) note — the
        // post-turn residue is bounded and harmless.
        state.write().await.apply_event(&AcpEvent::UserMessage {
            message_id: "m-next".into(),
            blocks: Vec::new(),
            origin: None,
        });
        assert!(state.read().await.feedback.is_empty());
    }

    #[tokio::test]
    async fn native_submit_records_despite_caller_cancellation() {
        // Cancellation-shield regression, mirroring
        // `fork_persists_despite_caller_cancellation`: once `Steer` is
        // enqueued the adapter may consume the text regardless of caller
        // liveness, so the Delivered record + broadcast must not be tied to
        // the caller's future.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;

        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let mut rx = rx;
        let fake_loop = tokio::spawn(async move {
            if let Some(ConnectionCommand::Steer { reply, .. }) = rx.recv().await {
                go_rx.await.ok(); // withhold the outcome until the caller is gone
                let _ = reply.send(Ok(SteerOutcome::Injected));
            }
            rx // keep the receiver alive
        });

        // Drive the submit under a short timeout: the shielded task enqueues
        // `Steer` and blocks on the withheld reply; the timeout DROPS this
        // caller future.
        let timed = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            mgr.submit_feedback("c1", "shielded note".into(), None),
        )
        .await;
        assert!(
            timed.is_err(),
            "caller must be dropped before the withheld outcome is delivered"
        );

        // Release the outcome: the DETACHED task records the note anyway.
        go_tx.send(()).ok();
        let _ = fake_loop.await;
        let state = mgr.get_state("c1").await.unwrap();
        let mut recorded = false;
        for _ in 0..200 {
            {
                let s = state.read().await;
                if s.feedback.len() == 1 && s.feedback[0].status == FeedbackStatus::Delivered {
                    recorded = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            recorded,
            "native delivery must be recorded despite caller cancellation"
        );
    }

    #[tokio::test]
    async fn native_only_session_accepts_notes_without_the_pull_tool() {
        // The native channel needs no MCP companion (that's the point):
        // eligibility is channel-aware, not tool-only.
        let mgr = ConnectionManager::new();
        let rx = mgr
            .insert_test_connection_live("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_native_steering_ready(&mgr, "c1").await;
        // feedback_tool_available stays false.
        let fake_loop = answer_steer(rx, Ok(SteerOutcome::Injected));
        let item = mgr
            .submit_feedback("c1", "no tool needed".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        assert_eq!(item.status, FeedbackStatus::Delivered);
        let _ = fake_loop.await;
    }

    // --- ask_user_question: register / answer / cancel -------------------

    fn q_spec() -> Vec<QuestionSpec> {
        vec![crate::acp::question::QuestionSpec {
            id: "qa".into(),
            question: "Which approach?".into(),
            header: "Approach".into(),
            multi_select: false,
            options: vec![
                crate::acp::question::QuestionOption {
                    label: "A".into(),
                    description: String::new(),
                },
                crate::acp::question::QuestionOption {
                    label: "B".into(),
                    description: String::new(),
                },
            ],
            is_secret: false,
            allow_other: true,
        }]
    }

    #[tokio::test]
    async fn register_then_answer_question_resolves_and_clears() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("cq", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let reg = mgr
            .register_question("cq", q_spec())
            .await
            .expect("registered");
        // SessionState reflects the pending question for snapshot recovery.
        assert!(mgr
            .get_state("cq")
            .await
            .unwrap()
            .read()
            .await
            .pending_question
            .is_some());

        let answer = crate::acp::question::QuestionAnswer {
            answers: vec![crate::acp::question::QuestionAnswerItem {
                question_id: "qa".into(),
                labels: vec!["A".into()],
            }],
            declined: false,
        };
        mgr.answer_question("cq", &reg.question_id, answer)
            .await
            .unwrap();

        // The blocked listener's receiver resolves with the self-describing
        // outcome (question text joined in).
        let outcome = reg.answer_rx.await.expect("answer delivered");
        assert!(!outcome.declined);
        assert_eq!(outcome.answers.len(), 1);
        assert_eq!(outcome.answers[0].question, "Which approach?");
        assert_eq!(outcome.answers[0].selected, vec!["A".to_string()]);
        // pending_question cleared after resolve.
        assert!(mgr
            .get_state("cq")
            .await
            .unwrap()
            .read()
            .await
            .pending_question
            .is_none());

        // Idempotent: answering an already-resolved id is a no-op success.
        mgr.answer_question("cq", &reg.question_id, Default::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn cancel_question_clears_and_drops_sender() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("cqx", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let reg = mgr.register_question("cqx", q_spec()).await.unwrap();
        mgr.cancel_question("cqx", &reg.question_id).await;
        // Dropping the sender surfaces to the parked listener as a recv error
        // (which it renders as a declined outcome).
        assert!(reg.answer_rx.await.is_err());
        assert!(mgr
            .get_state("cqx")
            .await
            .unwrap()
            .read()
            .await
            .pending_question
            .is_none());
    }

    #[tokio::test]
    async fn cancel_questions_by_parent_drops_only_matching_connection() {
        // The run_connection teardown guard sweeps a tearing-down connection's
        // parked ask without touching other connections' pending questions.
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("ca", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mgr.insert_test_connection("cb", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let reg_a = mgr.register_question("ca", q_spec()).await.unwrap();
        let reg_b = mgr.register_question("cb", q_spec()).await.unwrap();

        // Tear down only connection "ca".
        mgr.cancel_questions_by_parent("ca").await;

        // ca's parked listener is unblocked (sender dropped → recv error) and its
        // card cleared; cb is untouched.
        assert!(reg_a.answer_rx.await.is_err());
        assert!(mgr
            .get_state("ca")
            .await
            .unwrap()
            .read()
            .await
            .pending_question
            .is_none());
        assert!(mgr
            .get_state("cb")
            .await
            .unwrap()
            .read()
            .await
            .pending_question
            .is_some());

        // cb still resolves normally afterwards.
        mgr.answer_question("cb", &reg_b.question_id, Default::default())
            .await
            .unwrap();
        assert!(reg_b.answer_rx.await.is_ok());
    }

    #[tokio::test]
    async fn register_then_answer_plan_approval_resolves_and_clears() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("pa", AgentType::Grok, None, EventEmitter::Noop)
            .await;
        let reg = mgr
            .register_plan_approval("pa", "call-1".into(), "# Plan\n- step".into())
            .await
            .expect("registered");
        // SessionState reflects the pending approval for snapshot recovery.
        {
            let state = mgr.get_state("pa").await.unwrap();
            let guard = state.read().await;
            let pending = guard.pending_plan_approval.as_ref().expect("pending set");
            assert_eq!(pending.plan_markdown, "# Plan\n- step");
            assert_eq!(pending.tool_call_id, "call-1");
        }

        mgr.answer_plan_approval(
            "pa",
            &reg.approval_id,
            crate::acp::plan_approval::PlanApprovalAnswer {
                decision: crate::acp::plan_approval::PlanApprovalDecision::RequestChanges,
                feedback: Some("use SSE".into()),
            },
        )
        .await
        .unwrap();

        // The blocked ext handler's receiver resolves with the user's decision.
        let got = reg.answer_rx.await.expect("answer delivered");
        assert_eq!(
            got.decision,
            crate::acp::plan_approval::PlanApprovalDecision::RequestChanges
        );
        assert_eq!(got.feedback.as_deref(), Some("use SSE"));
        // pending_plan_approval cleared after resolve.
        assert!(mgr
            .get_state("pa")
            .await
            .unwrap()
            .read()
            .await
            .pending_plan_approval
            .is_none());

        // Idempotent: answering an already-resolved id is a no-op success.
        mgr.answer_plan_approval(
            "pa",
            &reg.approval_id,
            crate::acp::plan_approval::PlanApprovalAnswer {
                decision: crate::acp::plan_approval::PlanApprovalDecision::Approve,
                feedback: None,
            },
        )
        .await
        .unwrap();
    }

    /// What an agent another one started asks, over ACP: nobody answers it.
    #[tokio::test(start_paused = true)]
    async fn an_agents_agents_questions_and_plans_are_taken_back_in_time() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("own", AgentType::Grok, None, EventEmitter::Noop)
            .await;
        mgr.insert_test_connection("child", AgentType::Grok, None, EventEmitter::Noop)
            .await;
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let notes = Arc::clone(&noted);
        let stand_in = stand_in::StandIn::new(move |what| {
            let notes = Arc::clone(&notes);
            async move { notes.lock().unwrap().push(what) }
        });
        let state = mgr.get_state("child").await.unwrap();
        state.write().await.stand_in = Some(Arc::new(stand_in));

        let mut own = mgr.register_question("own", q_spec()).await.unwrap();
        // Answered in the tenth minute.
        let first = mgr.register_question("child", q_spec()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(599)).await;
        mgr.answer_question("child", &first.question_id, Default::default())
            .await
            .unwrap();
        assert!(!first.answer_rx.await.unwrap().declined);
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        assert!(noted.lock().unwrap().is_empty());

        let second = mgr.register_question("child", q_spec()).await.unwrap();
        let plan = mgr
            .register_plan_approval("child", "call-1".into(), "# Plan".into())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(601)).await;
        assert!(second.answer_rx.await.unwrap().declined);
        let sent_back = plan.answer_rx.await.unwrap();
        assert_eq!(sent_back.decision, PlanApprovalDecision::RequestChanges);
        assert_eq!(sent_back.feedback.as_deref(), Some(stand_in::REFUSED));
        let mut said = noted.lock().unwrap().clone();
        said.sort();
        assert_eq!(
            said,
            ["Going ahead with its plan", "Its question: Which approach?"]
        );
        let nobody = Some(crate::acp::types::AnswerOrigin::Unattended);
        for id in [&second.question_id, &plan.approval_id] {
            assert_eq!(mgr.resolution_of(id).unwrap().origin, nobody);
        }
        assert!(state.read().await.pending_question.is_none());
        // The user's own waits for as long as it takes.
        assert!(own.answer_rx.try_recv().is_err());
        assert!(mgr.resolution_of(&own.question_id).is_none());
    }

    #[tokio::test]
    async fn register_plan_approval_refuses_second_pending_on_same_connection() {
        // At most one approval per connection (the agent is blocked in exit_plan_mode).
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("pa2", AgentType::Grok, None, EventEmitter::Noop)
            .await;
        let _reg = mgr
            .register_plan_approval("pa2", "c1".into(), "plan".into())
            .await
            .expect("first registers");
        assert!(mgr
            .register_plan_approval("pa2", "c2".into(), "plan2".into())
            .await
            .is_none());
    }

    #[tokio::test]
    async fn cancel_plan_approvals_by_parent_drops_sender_and_clears() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("pax", AgentType::Grok, None, EventEmitter::Noop)
            .await;
        let reg = mgr
            .register_plan_approval("pax", "c".into(), "plan".into())
            .await
            .unwrap();
        mgr.cancel_plan_approvals_by_parent("pax").await;
        // Dropping the sender surfaces to the parked handler as a recv error
        // (which it renders as a disconnect reply — plan mode stays active).
        assert!(reg.answer_rx.await.is_err());
        assert!(mgr
            .get_state("pax")
            .await
            .unwrap()
            .read()
            .await
            .pending_plan_approval
            .is_none());
    }

    #[tokio::test]
    async fn compensate_clears_card_when_entry_drained_before_request_emit() {
        // Regression for the teardown event-ordering race: register inserts, the
        // sweep drains the entry, THEN register's QuestionRequest emit lands. The
        // post-emit presence check must emit a compensating QuestionResolved so no
        // client keeps a card with no live backend waiter, and signal decline.
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("cc", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let (state, emitter) = mgr.get_state_and_emitter("cc").await.unwrap();

        // Simulate register's QuestionRequest emit for an entry that has already
        // been drained (never inserted here): the card shows, nothing is parked.
        emit_with_state(
            &state,
            &emitter,
            AcpEvent::QuestionRequest {
                question_id: "q1".into(),
                questions: q_spec(),
            },
        )
        .await;
        assert!(state.read().await.pending_question.is_some(), "card shown");

        // Missing entry → compensate clears the card and reports decline.
        assert!(
            mgr.compensate_if_question_drained("q1", &state, &emitter)
                .await,
            "missing entry is compensated"
        );
        assert!(
            state.read().await.pending_question.is_none(),
            "compensating QuestionResolved cleared the card"
        );

        // A genuinely-parked entry is left alone (no false compensation).
        let reg = mgr.register_question("cc", q_spec()).await.unwrap();
        assert!(
            !mgr.compensate_if_question_drained(&reg.question_id, &state, &emitter)
                .await,
            "present entry is not compensated"
        );
        assert!(state.read().await.pending_question.is_some());
    }

    #[tokio::test]
    async fn register_question_unknown_connection_is_none() {
        let mgr = ConnectionManager::new();
        assert!(mgr.register_question("nope", q_spec()).await.is_none());
    }

    #[tokio::test]
    async fn second_concurrent_ask_is_refused_and_first_stays_answerable() {
        // A parallel/misbehaving client could fire two asks on one connection
        // before the first resolves. The single-slot card/snapshot can't hold
        // two, so the second is refused (None → declined) and the FIRST stays
        // intact and answerable — never orphaned.
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("cc2", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let first = mgr
            .register_question("cc2", q_spec())
            .await
            .expect("first registers");
        // Second concurrent ask on the same connection is refused.
        assert!(
            mgr.register_question("cc2", q_spec()).await.is_none(),
            "second concurrent ask must be refused"
        );
        // The first is still the pending one and still answerable.
        let state = mgr.get_state("cc2").await.unwrap();
        assert_eq!(
            state.read().await.pending_question.as_ref().map(|p| p.question_id.clone()),
            Some(first.question_id.clone())
        );
        mgr.answer_question(
            "cc2",
            &first.question_id,
            crate::acp::question::QuestionAnswer {
                answers: vec![crate::acp::question::QuestionAnswerItem {
                    question_id: "qa".into(),
                    labels: vec!["A".into()],
                }],
                declined: false,
            },
        )
        .await
        .unwrap();
        assert!(first.answer_rx.await.is_ok(), "first ask resolves");
        // After resolve, a new ask is accepted again.
        assert!(mgr.register_question("cc2", q_spec()).await.is_some());
    }

    #[tokio::test]
    async fn read_pending_is_readonly_commit_marks_delivered() {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        mark_feedback_ready(&mgr, "c1").await;
        let a = mgr
            .submit_feedback("c1", "a".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();
        let b = mgr
            .submit_feedback("c1", "b".into(), None)
            .await
            .and_then(FeedbackSubmitOutcome::into_item)
            .unwrap();

        // READ returns both pending notes (insert order) WITHOUT mutating state.
        let pending = mgr.read_pending_feedback("c1").await;
        let texts: Vec<&str> = pending.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts, vec!["a", "b"]);
        // A second read still returns them — read is non-destructive, so an
        // abandoned (peer-closed) call leaves the notes retryable.
        assert_eq!(
            mgr.read_pending_feedback("c1")
                .await
                .len(),
            2
        );
        {
            let state = mgr.get_state("c1").await.unwrap();
            assert!(state
                .read()
                .await
                .feedback
                .iter()
                .all(|f| f.status == FeedbackStatus::Pending));
        }

        // COMMIT marks the named notes delivered.
        mgr.commit_feedback_delivered("c1", vec![a.id.clone(), b.id.clone()])
            .await;
        // Now READ returns nothing (delivered notes are filtered out).
        assert!(mgr
            .read_pending_feedback("c1")
            .await
            .is_empty());
        let state = mgr.get_state("c1").await.unwrap();
        assert!(state
            .read()
            .await
            .feedback
            .iter()
            .all(|f| f.status == FeedbackStatus::Delivered));

        // COMMIT is idempotent — re-committing already-delivered ids is a no-op.
        mgr.commit_feedback_delivered("c1", vec![a.id, b.id]).await;
    }

    #[tokio::test]
    async fn read_pending_missing_connection_returns_empty() {
        let mgr = ConnectionManager::new();
        assert!(mgr
            .read_pending_feedback("nope")
            .await
            .is_empty());
        // Commit on a missing connection is a safe no-op.
        mgr.commit_feedback_delivered("nope", vec!["x".into()]).await;
    }

    #[test]
    fn a_permission_preview_is_the_command_it_would_run() {
        use serde_json::json;
        let preview = |tc| permission_command_preview(&tc);
        assert_eq!(
            preview(json!({"title": "Run", "rawInput": {"command": "cargo  test\n -p x"}})),
            Some("cargo test -p x".into())
        );
        assert_eq!(
            preview(json!({"rawInput": {"command": ["/bin/bash", "-lc", "ls -la"]}})),
            Some("ls -la".into())
        );
        assert_eq!(
            preview(json!({"rawInput": {"command": ["git", "status"]}})),
            Some("git status".into())
        );
        assert_eq!(preview(json!({"rawInput": {"path": "/a"}})), None);
        assert_eq!(preview(json!({"rawInput": {"command": "  "}})), None);
        assert_eq!(preview(json!({"title": "Edit"})), None);
        let long = "x".repeat(300);
        assert_eq!(
            preview(json!({"rawInput": {"command": long}}))
                .map(|p| p.chars().count()),
            Some(200)
        );
    }

    #[tokio::test]
    async fn recycle_parks_pristine_draft_and_claim_restores_it() {
        let mgr = ConnectionManager::new();
        mgr.set_standby_config_for_test(StandbyPoolConfig {
            max_entries: 2,
            ttl: Duration::from_secs(60),
        })
        .await;
        let dir = PathBuf::from("/tmp/codeg-standby-test");
        let _rx = mgr
            .insert_test_connection_live(
                "standby-1",
                AgentType::Antigravity,
                Some(dir.clone()),
                EventEmitter::Noop,
            )
            .await;

        let fp = crate::commands::acp::fingerprint_config(AgentType::Antigravity, &BTreeMap::new());
        {
            let mut conns = mgr.connections.lock().await;
            let conn = conns.get_mut("standby-1").unwrap();
            conn.config_fingerprint = fp.clone();
            conn.last_observed_fingerprint = fp.clone();
            conn.state.write().await.selectors_ready = true;
        }

        // Recycling parks the pristine connection instead of disconnecting it.
        assert!(mgr.recycle_or_release("standby-1", true).await.unwrap());
        assert_eq!(mgr.standby_count().await, 1);
        assert!(
            mgr.list_connections().await.is_empty(),
            "parked standby connections are hidden from list_connections"
        );
        assert!(
            mgr.session_glances().await.is_empty(),
            "parked standby connections are hidden from session_glances"
        );
        assert!(
            !mgr.touch("standby-1").await,
            "touch on a parked standby id returns false"
        );
        assert_eq!(
            mgr.sweep_idle(Duration::from_secs(0)).await,
            0,
            "normal idle sweep must skip standby connections"
        );

        // Claiming via spawn_agent_seeded hands back the exact parked connection.
        let instance = AgentInstanceId::default_for(AgentType::Antigravity);
        let outcome = mgr
            .spawn_agent_with_outcome(
                crate::acp::ext_launch::LaunchPurpose::Session,
                instance.clone(),
                Some(dir.to_string_lossy().to_string()),
                None,
                bare_launch(instance),
                "window-2".to_string(),
                EventEmitter::Noop,
                None,
                BTreeMap::new(),
            )
            .await
            .unwrap();
        assert!(outcome.reused);
        assert_eq!(outcome.connection_id, "standby-1");
        assert_eq!(mgr.standby_count().await, 0);
        assert_eq!(mgr.list_connections().await.len(), 1);
        let state = mgr.get_state("standby-1").await.unwrap();
        assert!(!state.read().await.standby);
        assert_eq!(state.read().await.owner_window_label, "window-2");
    }

    #[tokio::test]
    async fn recycle_disconnects_instead_of_parking_when_conversation_used() {
        let mgr = ConnectionManager::new();
        mgr.set_standby_config_for_test(StandbyPoolConfig {
            max_entries: 2,
            ttl: Duration::from_secs(60),
        })
        .await;
        let mut rx = mgr
            .insert_test_connection_live(
                "used-1",
                AgentType::Antigravity,
                Some(PathBuf::from("/tmp/used")),
                EventEmitter::Noop,
            )
            .await;
        {
            let state = mgr.get_state("used-1").await.unwrap();
            let mut s = state.write().await;
            s.selectors_ready = true;
            s.turns_completed = 1;
        }

        assert!(mgr.recycle_or_release("used-1", true).await.unwrap());
        assert_eq!(mgr.standby_count().await, 0);
        assert!(mgr.get_state("used-1").await.is_none());
        assert!(matches!(rx.try_recv(), Ok(ConnectionCommand::Disconnect)));
    }

    #[tokio::test]
    async fn standby_heartbeat_slides_ttl_and_staleness_evicts_drifted_entries() {
        let mgr = ConnectionManager::new();
        mgr.set_standby_config_for_test(StandbyPoolConfig {
            max_entries: 2,
            ttl: Duration::from_secs(60),
        })
        .await;
        let dir = PathBuf::from("/tmp/heartbeat-proj");
        let _rx_active = mgr
            .insert_test_connection_live(
                "active-1",
                AgentType::Antigravity,
                Some(dir.clone()),
                EventEmitter::Noop,
            )
            .await;
        let mut rx_standby = mgr
            .insert_test_connection_live(
                "standby-hb",
                AgentType::Antigravity,
                Some(dir.clone()),
                EventEmitter::Noop,
            )
            .await;
        {
            let mut conns = mgr.connections.lock().await;
            let conn = conns.get_mut("standby-hb").unwrap();
            conn.config_fingerprint = "fp-v1".to_string();
            conn.last_observed_fingerprint = "fp-v1".to_string();
            conn.state.write().await.selectors_ready = true;
        }

        assert!(mgr.recycle_or_release("standby-hb", true).await.unwrap());
        assert_eq!(mgr.standby_count().await, 1);

        // Touching the active tab in the same folder slides the standby TTL.
        assert!(mgr.touch("active-1").await);
        assert_eq!(mgr.maintain_standby_pool().await, 0);
        assert_eq!(mgr.standby_count().await, 1);

        // Config fingerprint drift evicts the standby entry immediately and
        // does not count it as a stale running session banner.
        let fresh = HashMap::from([(AgentType::Antigravity, "fp-v2".to_string())]);
        let stale_running = mgr
            .refresh_connection_staleness(&fresh, ConfigStaleKind::AgentConfig)
            .await;
        assert_eq!(stale_running, 1, "only active-1 should count as stale running");
        assert_eq!(mgr.standby_count().await, 0);
        assert!(mgr.get_state("standby-hb").await.is_none());
        assert!(matches!(
            rx_standby.try_recv(),
            Ok(ConnectionCommand::Disconnect)
        ));
    }

    #[tokio::test]
    async fn maintain_standby_pool_evicts_dead_and_expired_entries() {
        let mgr = ConnectionManager::new();
        mgr.set_standby_config_for_test(StandbyPoolConfig {
            max_entries: 2,
            ttl: Duration::from_secs(60),
        })
        .await;
        let rx_dead = mgr
            .insert_test_connection_live(
                "standby-dead",
                AgentType::Antigravity,
                Some(PathBuf::from("/tmp/dead")),
                EventEmitter::Noop,
            )
            .await;
        {
            let state = mgr.get_state("standby-dead").await.unwrap();
            state.write().await.selectors_ready = true;
        }
        assert!(mgr.recycle_or_release("standby-dead", true).await.unwrap());
        assert_eq!(mgr.standby_count().await, 1);

        // Drop the command receiver to simulate the agent process dying.
        drop(rx_dead);
        assert_eq!(mgr.maintain_standby_pool().await, 1);
        assert_eq!(mgr.standby_count().await, 0);
        assert!(mgr.get_state("standby-dead").await.is_none());
    }

    #[tokio::test]
    async fn recycle_and_claim_reset_draft_composer_mode() {
        let mgr = ConnectionManager::new();
        mgr.set_standby_config_for_test(StandbyPoolConfig {
            max_entries: 2,
            ttl: Duration::from_secs(60),
        })
        .await;
        let dir = PathBuf::from("/tmp/composer-mode-reset");
        let _rx = mgr
            .insert_test_connection_live(
                "standby-cm",
                AgentType::Antigravity,
                Some(dir.clone()),
                EventEmitter::Noop,
            )
            .await;
        let fp = crate::commands::acp::fingerprint_config(AgentType::Antigravity, &BTreeMap::new());
        {
            let mut conns = mgr.connections.lock().await;
            let conn = conns.get_mut("standby-cm").unwrap();
            conn.config_fingerprint = fp.clone();
            conn.last_observed_fingerprint = fp;
            let mut s = conn.state.write().await;
            s.selectors_ready = true;
            s.composer_mode_id = Some("plan".to_string());
            s.composer_mode_touched = true;
        }

        assert!(mgr.recycle_or_release("standby-cm", false).await.unwrap());
        let instance = AgentInstanceId::default_for(AgentType::Antigravity);
        let outcome = mgr
            .spawn_agent_with_outcome(
                crate::acp::ext_launch::LaunchPurpose::Session,
                instance.clone(),
                Some(dir.to_string_lossy().to_string()),
                None,
                bare_launch(instance),
                "window-1".to_string(),
                EventEmitter::Noop,
                None,
                BTreeMap::new(),
            )
            .await
            .unwrap();
        assert_eq!(outcome.connection_id, "standby-cm");
        let state = mgr.get_state("standby-cm").await.unwrap();
        let s = state.read().await;
        assert_eq!(s.composer_mode_id, None);
        assert!(!s.composer_mode_touched);
    }

    #[tokio::test]
    async fn bulk_disconnect_and_self_exit_clean_empty_antigravity_standby_db() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions_dir = tmp.path().join("antigravity-cli").join("conversations");
        std::fs::create_dir_all(&sessions_dir).unwrap();

        // 1. disconnect_source cleans 0-step Antigravity standby db.
        let mgr = ConnectionManager::new();
        mgr.set_standby_config_for_test(StandbyPoolConfig {
            max_entries: 2,
            ttl: Duration::from_secs(60),
        })
        .await;
        let _rx1 = mgr
            .insert_test_connection_live(
                "agy-sb-1",
                AgentType::Antigravity,
                Some(PathBuf::from("/tmp/agy-clean-1")),
                EventEmitter::Noop,
            )
            .await;
        std::fs::write(sessions_dir.join("sid-bulk.db"), b"").unwrap();
        {
            let state = mgr.get_state("agy-sb-1").await.unwrap();
            let mut s = state.write().await;
            s.selectors_ready = true;
            s.antigravity_sessions_dir = Some(sessions_dir.clone());
            s.external_id = Some("sid-bulk".to_string());
        }
        assert!(mgr.recycle_or_release("agy-sb-1", true).await.unwrap());
        mgr.disconnect_source(&AgentInstanceId::default_for(AgentType::Antigravity))
            .await;
        assert!(!sessions_dir.join("sid-bulk.db").exists());

        // 2. Self-exited standby connection (removed from `connections` before
        //    `maintain_standby_pool`) still cleans its 0-step db via cached id.
        let _rx2 = mgr
            .insert_test_connection_live(
                "agy-sb-2",
                AgentType::Antigravity,
                Some(PathBuf::from("/tmp/agy-clean-2")),
                EventEmitter::Noop,
            )
            .await;
        std::fs::write(sessions_dir.join("sid-exited.db"), b"").unwrap();
        {
            let state = mgr.get_state("agy-sb-2").await.unwrap();
            let mut s = state.write().await;
            s.selectors_ready = true;
            s.antigravity_sessions_dir = Some(sessions_dir.clone());
            s.external_id = Some("sid-exited".to_string());
        }
        assert!(mgr.recycle_or_release("agy-sb-2", true).await.unwrap());
        // Simulate ConnectionCleanupGuard removing the exited connection.
        mgr.connections.lock().await.remove("agy-sb-2");
        assert_eq!(mgr.maintain_standby_pool().await, 1);
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(!sessions_dir.join("sid-exited.db").exists());
    }

    // --- session capabilities: static ∩ negotiated -------------------------

    /// A fixture kind's static capabilities, everything on, so each case
    /// turns off only what it is about.
    fn declared_caps() -> SessionCapabilities {
        use codeg_protocol::agent::{ApprovalEnforcement, ContextUsageSupport, McpDelivery};
        SessionCapabilities {
            fork: ForkSupport::Checkpoint,
            rewind: RewindSupport::Files,
            compact: true,
            steering: SteeringMode::Inject,
            steering_accepts_attachments: true,
            goal: true,
            async_tasks: true,
            prompt: PromptCapabilities {
                image: true,
                audio: true,
                embedded_context: true,
            },
            mcp_delivery: McpDelivery::Wire,
            reads_own_mcp_config: true,
            own_titles: true,
            approval_enforcement: ApprovalEnforcement::Agent,
            reports_rate_limits: true,
            context_usage: ContextUsageSupport::Report,
            resumes_after_background_work: true,
            out_of_turn_activity: true,
        }
    }

    /// A session of a fixture kind that negotiated everything the connection
    /// negotiates.
    fn negotiated_state() -> crate::acp::session_state::SessionState {
        let mut s = crate::acp::session_state::SessionState::new(
            "conn-caps".to_string(),
            AgentType::Custom("caps-fixture"),
            None,
            "test-window".to_string(),
            None,
        );
        s.fork_supported = true;
        s.rewind_supported = true;
        s.native_steering = Some(crate::acp::feedback::NativeSteering::SessionSteering);
        s.prompt_capabilities = Some(PromptCapabilitiesInfo {
            image: true,
            audio: true,
            embedded_context: true,
        });
        s
    }

    /// The session can do what both its kind and its handshake allow; a flag
    /// the connection doesn't negotiate is the kind's alone.
    #[test]
    fn session_capabilities_are_static_and_negotiated() {
        let state = negotiated_state();
        assert_eq!(
            negotiated_capabilities(&declared_caps(), &state),
            declared_caps()
        );

        let narrow = SessionCapabilities {
            fork: ForkSupport::Tip,
            rewind: RewindSupport::Conversation,
            steering: SteeringMode::Queue,
            own_titles: false,
            ..declared_caps()
        };
        assert_eq!(negotiated_capabilities(&narrow, &state), narrow);

        let mut refused = negotiated_state();
        refused.fork_supported = false;
        refused.rewind_supported = false;
        refused.native_steering = None;
        refused.prompt_capabilities = Some(PromptCapabilitiesInfo {
            image: false,
            audio: false,
            embedded_context: false,
        });
        let met = negotiated_capabilities(&declared_caps(), &refused);
        assert_eq!(met.fork, ForkSupport::None);
        assert_eq!(met.rewind, RewindSupport::None);
        assert_eq!(met.steering, SteeringMode::Queue);
        assert_eq!(met.prompt, PromptCapabilities::default());
        assert!(met.own_titles && met.compact && met.resumes_after_background_work);

        // Prompt content the agent hasn't published yet narrows nothing.
        let mut unpublished = negotiated_state();
        unpublished.prompt_capabilities = None;
        assert_eq!(
            negotiated_capabilities(&declared_caps(), &unpublished).prompt,
            declared_caps().prompt
        );
    }

    /// Edit-and-resend follows `rewind`: refused for a kind that can't rewind
    /// even when the session offers `_session/rewind`, and for a session that
    /// doesn't offer it whatever the kind declares.
    #[test]
    fn the_rewind_gate_follows_the_rewind_capability() {
        use crate::acp::session_state::SessionState;
        let allows = |declared: SessionCapabilities, state: &SessionState, files: bool| {
            check_rewind_capability(&negotiated_capabilities(&declared, state), files).is_ok()
        };
        let allowed = |declared, state: &SessionState| allows(declared, state, false);
        let state = negotiated_state();
        for rewind in [RewindSupport::Conversation, RewindSupport::Files] {
            let declared = SessionCapabilities {
                rewind,
                ..declared_caps()
            };
            assert!(allowed(declared, &state), "{rewind:?}");
            let files = rewind == RewindSupport::Files;
            assert_eq!(allows(declared, &state, true), files, "{rewind:?}");
        }
        let cannot = SessionCapabilities {
            rewind: RewindSupport::None,
            ..declared_caps()
        };
        assert!(!allowed(cannot, &state));

        let mut unoffered = negotiated_state();
        unoffered.rewind_supported = false;
        assert!(!allowed(declared_caps(), &unoffered));
    }

    /// A note is steered into the running turn only when the kind injects
    /// (`steering = inject`) and the session negotiated native steering;
    /// otherwise it goes to the pull tool.
    #[test]
    fn native_steering_follows_the_steering_capability() {
        use crate::acp::session_state::SessionState;
        let native = |declared: SessionCapabilities, state: &SessionState| {
            steers_natively(&negotiated_capabilities(&declared, state))
        };
        let state = negotiated_state();
        assert!(native(declared_caps(), &state));
        let queues = SessionCapabilities {
            steering: SteeringMode::Queue,
            ..declared_caps()
        };
        assert!(!native(queues, &state));

        let mut downgraded = negotiated_state();
        downgraded.native_steering = None;
        assert!(!native(declared_caps(), &downgraded));
    }

    /// What a prompt may carry is what the kind can carry and the agent
    /// published, flag by flag.
    #[test]
    fn prompt_content_follows_the_prompt_capability() {
        let no_images = SessionCapabilities {
            prompt: PromptCapabilities {
                image: false,
                audio: true,
                embedded_context: true,
            },
            ..declared_caps()
        };
        assert_eq!(
            prompt_capabilities_info(&negotiated_capabilities(&no_images, &negotiated_state())),
            PromptCapabilitiesInfo {
                image: false,
                audio: true,
                embedded_context: true,
            }
        );

        let mut text_and_files = negotiated_state();
        text_and_files.prompt_capabilities = Some(PromptCapabilitiesInfo {
            image: false,
            audio: false,
            embedded_context: true,
        });
        assert_eq!(
            prompt_capabilities_info(&negotiated_capabilities(&declared_caps(), &text_and_files)),
            PromptCapabilitiesInfo {
                image: false,
                audio: false,
                embedded_context: true,
            }
        );
    }

    // ---------- Instances: the account a launch runs under ----------

    async fn conversation_instance_column(db: &AppDatabase, id: i32) -> Option<String> {
        conversation::Entity::find_by_id(id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .agent_instance
    }

    /// A row is checked against the account it was written with: NULL is the
    /// default one, a recorded one is that one; any other, or a connection of
    /// another agent, is refused and nothing is written. A row that is gone
    /// has nothing to check.
    #[tokio::test]
    async fn a_conversation_admits_only_the_account_it_was_written_with() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let folder_id = crate::db::test_helpers::seed_folder(&db, "/tmp/instance-row").await;
        let work: AgentInstanceId = "claude_code@work".parse().unwrap();
        let other: AgentInstanceId = "claude_code@other".parse().unwrap();
        let default = AgentInstanceId::default_for(AgentType::ClaudeCode);

        let on_work = conversation_service::create_on_instance(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some(&work),
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .id;
        check_launch_instance(&db.conn, on_work, &work).await.unwrap();
        let refused = check_launch_instance(&db.conn, on_work, &default)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("claude_code@work"), "{refused}");
        assert!(check_launch_instance(&db.conn, on_work, &other).await.is_err());

        // Written without one: the default account, never claimed by another.
        let on_default =
            crate::db::test_helpers::seed_conversation(&db, folder_id, AgentType::ClaudeCode)
                .await;
        check_launch_instance(&db.conn, on_default, &default)
            .await
            .unwrap();
        assert!(check_launch_instance(&db.conn, on_default, &work).await.is_err());
        assert_eq!(conversation_instance_column(&db, on_default).await, None);

        let codex: AgentInstanceId = "codex@work".parse().unwrap();
        assert!(check_launch_instance(&db.conn, on_default, &codex)
            .await
            .is_err());
        check_launch_instance(&db.conn, 9_999, &work).await.unwrap();
    }

    /// The UI's first send: the row is created first (with the draft
    /// connection's account, or none), then the prompt goes out on the
    /// draft's connection. Only a connection on the row's account sends it;
    /// another is refused before anything reaches the agent, and the row
    /// keeps its account.
    #[tokio::test]
    async fn a_first_prompt_goes_out_only_on_the_rows_account() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let folder_id = crate::db::test_helpers::seed_folder(&db, "/tmp/instance-first").await;
        let work: AgentInstanceId = "codex@work".parse().unwrap();
        let prompt = || {
            vec![PromptInputBlock::Text {
                text: "first".into(),
            }]
        };

        // Written without an account: the default connection's prompt goes
        // through; one on an added account is refused.
        let plain = conversation_service::create(&db.conn, folder_id, AgentType::Codex, None, None)
            .await
            .unwrap();
        let mgr = ConnectionManager::new();
        let mut on_work_rx = insert_live_connection(
            &mgr,
            "on-work",
            AgentType::Codex,
            Some(PathBuf::from("/tmp/instance-first")),
        )
        .await;
        mgr.connections
            .lock()
            .await
            .get_mut("on-work")
            .unwrap()
            .instance = work.clone();
        let refused = mgr
            .send_prompt_linked(
                &db,
                "on-work",
                prompt(),
                Some(folder_id),
                Some(plain.id),
            )
            .await
            .expect_err("an added account on a default row");
        assert!(refused.to_string().contains("not on codex@work"), "{refused}");
        assert!(drain_prompt_user_messages(&mut on_work_rx).is_empty());
        assert_eq!(conversation_instance_column(&db, plain.id).await, None);

        let mut on_default_rx = insert_live_connection(
            &mgr,
            "on-default",
            AgentType::Codex,
            Some(PathBuf::from("/tmp/instance-first")),
        )
        .await;
        mgr.send_prompt_linked(
            &db,
            "on-default",
            prompt(),
            Some(folder_id),
            Some(plain.id),
        )
        .await
        .expect("the default account's first prompt");
        assert_eq!(drain_prompt_user_messages(&mut on_default_rx).len(), 1);

        // Written with an added account: the default connection is refused,
        // the account's own one sends.
        let on_work_row = conversation_service::create_on_instance(
            &db.conn,
            folder_id,
            AgentType::Codex,
            Some(&work),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let mut second_default_rx = insert_live_connection(
            &mgr,
            "second-default",
            AgentType::Codex,
            Some(PathBuf::from("/tmp/instance-first")),
        )
        .await;
        assert!(mgr
            .send_prompt_linked(
                &db,
                "second-default",
                prompt(),
                Some(folder_id),
                Some(on_work_row.id),
            )
            .await
            .is_err());
        assert!(drain_prompt_user_messages(&mut second_default_rx).is_empty());
        mgr.send_prompt_linked(
            &db,
            "on-work",
            prompt(),
            Some(folder_id),
            Some(on_work_row.id),
        )
        .await
        .expect("the row's own account");
        assert_eq!(drain_prompt_user_messages(&mut on_work_rx).len(), 1);
    }

    /// A prompt that creates its own row (Branch B) writes the account of
    /// its connection with it.
    #[tokio::test]
    async fn a_prompt_without_a_row_creates_one_on_its_account() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let folder_id = crate::db::test_helpers::seed_folder(&db, "/tmp/instance-branch-b").await;
        let mgr = ConnectionManager::new();
        let mut rx = insert_live_connection(
            &mgr,
            "on-work",
            AgentType::Codex,
            Some(PathBuf::from("/tmp/instance-branch-b")),
        )
        .await;
        mgr.connections
            .lock()
            .await
            .get_mut("on-work")
            .unwrap()
            .instance = "codex@work".parse().unwrap();
        mgr.send_prompt_linked(
            &db,
            "on-work",
            vec![PromptInputBlock::Text {
                text: "hello".into(),
            }],
            Some(folder_id),
            None,
        )
        .await
        .expect("sent");
        assert_eq!(drain_prompt_user_messages(&mut rx).len(), 1);
        let row = mgr
            .get_state("on-work")
            .await
            .unwrap()
            .read()
            .await
            .conversation_id
            .expect("linked");
        assert_eq!(
            conversation_instance_column(&db, row).await.as_deref(),
            Some("codex@work")
        );
    }
}
