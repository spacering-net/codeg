//! `DelegationBroker` — the coordination unit for multi-agent delegation.
//!
//! Delegation is **asynchronous**: `delegate_to_agent` returns a `task_id`
//! ack as soon as setup finishes; the LLM collects the result later with
//! `get_delegation_status` (optionally long-polling) or stops it with
//! `cancel_delegation`. There is no blocking `oneshot` — a running task is just
//! an entry in the `running` map, and a terminal event migrates it into the
//! `completed` cache (atomically, under one lock) and wakes any long-poll via
//! `result_notify`.
//!
//! Lifecycle of a single task:
//!
//! 1. [`DelegationBroker::start_delegation`] is the broker's entry point. The
//!    MCP listener feeds it the LLM-issued `delegate_to_agent` payload.
//! 2. Pre-checks: feature enabled? depth limit ok? Both failures return a
//!    terminal report immediately, no child session created.
//! 3. Spawn the child via [`ConnectionSpawner::spawn`].
//! 4. Send the delegation task as the first prompt via
//!    [`ConnectionSpawner::send_prompt_linked_for_delegation`]. The trailing
//!    [`DelegationLink`] carries the parent's `tool_use_id` and a
//!    broker-internal `call_id` (UUID = `task_id`) — persisted onto the new
//!    conversation row so the lifecycle resolver can find it.
//! 5. Register a [`RunningTask`] keyed by `call_id` and return a `Running` ack
//!    [`DelegationTaskReport`] (or a terminal report when the child finished
//!    during setup / a cancel reached it mid-setup / setup itself failed).
//! 6. Later, a terminal event resolves the task — migrating it `running` →
//!    `completed` and tearing the child down:
//!       - the lifecycle calling [`DelegationBroker::complete_call`] on
//!         `TurnComplete` (happy path) — later, when that turn left work
//!         running ([`super::held`]) — or
//!       - a cancel — MCP-side (`notifications/cancelled` →
//!         [`DelegationBroker::cancel_by_external_handle`]), child-side
//!         ([`DelegationBroker::cancel_by_child_connection`]), parent-side
//!         connection teardown ([`DelegationBroker::cancel_by_parent`]) or
//!         an explicit stop of the parent's work
//!         ([`DelegationBroker::cancel_children_of_parent`]), or the LLM's own
//!         [`DelegationBroker::cancel_task_by_id`]. A parent TURN ending
//!         (cleanly or not) cancels no running task — it detaches
//!         ([`DelegationBroker::detach_parent_turn`]) and the children keep
//!         running.
//!
//! v1 is explicitly one-shot — no session reuse. The one exception is
//! [`DelegationBroker::resume_delegation`]: an INTERRUPTED task (canceled, or
//! stranded `in_progress` by a crash) can be brought back under its original
//! `task_id` by reloading the child's recorded agent session — a continuation
//! of the original task, never a new iteration on it.
//!
//! Result durability: child output is NOT stored in codeg's DB, so the broker
//! caches the completed text in `completed` (parent-scoped, FIFO-capped). Once
//! evicted, [`DelegationBroker::get_task_status`] falls back to the DB for the
//! task's terminal STATUS (via [`ChildStatusLookup`]); the full output is always
//! viewable in the child's own session.
//!
//! Cancellation cascade: when a parent connection goes away (disconnect,
//! session deleted), the lifecycle calls [`DelegationBroker::cancel_by_parent`]
//! which fans out cancel + disconnect to every running child of that parent;
//! an explicit stop of the parent's work does the same through
//! [`DelegationBroker::cancel_children_of_parent`]. A parent TURN ending —
//! `end_turn`, a user interrupt, or any other reason — does NOT cancel
//! children whose task_id was handed out: they keep running in the background
//! (the whole point of async). Only setups still in flight are torn down
//! ([`DelegationBroker::detach_parent_turn`]).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentInstanceId, OutReason, PickReason, Picked};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::acp::delegation::event_emitter::{DelegationEventEmitter, NoopEventEmitter};
use crate::acp::delegation::live_reply::{ChildLiveReplyLookup, NoopChildLiveReplyLookup};
use crate::acp::delegation::meta_writer::{
    build_delegation_meta, is_synthetic_parent_tool_use_id, DelegationMetaWriter, NoopMetaWriter,
};
use crate::acp::delegation::spawner::{ConnectionSpawner, DelegationLink, SpawnerError};
use crate::acp::agent_mentions::render_assistant_brief;
use crate::acp::delegation::assistants::{AssistantLookup, AssistantRosterEntry, NoAssistants};
use crate::acp::delegation::types::{
    AgentDelegationDefaults, AssistantRef, BlockedKind, BlockedOn, DelegationAgentDefaults,
    DelegationAssistant, DelegationError, DelegationOutcome, DelegationProgress,
    DelegationRequest, DelegationSuccess, DelegationTaskReport, ResumeDelegationRequest,
    TaskStatus,
};
use crate::acp::turn_end_hold::{HoldResult, LaterTurns};
use crate::acp::types::DelegationResultSummary;
use crate::models::{AgentPick, AgentType};
use crate::sources::{before, start};

/// Default per-parent byte budget for cached completed-task result text. The
/// completed-cache lets `get_delegation_status` / `cancel_delegation` return a
/// finished task's result after the lifecycle resolved it; once a parent's
/// retained result text exceeds this budget the OLDEST results are FIFO-evicted
/// (evicted tasks fall back to the DB status lookup, which carries status only).
/// This is the seed value baked into `DelegationConfig::default()`; the live
/// value is user-configurable from the settings page (in MB) and `0` disables
/// eviction entirely. See `PendingInner::completed_cap_bytes`.
const DEFAULT_COMPLETED_CACHE_CAP_BYTES: usize = 512 * 1024 * 1024;

/// Per-result cap on cached completed text. The full child output always lives
/// in the child's own session (viewable via the frontend's child-session
/// sheet); this only bounds the broker's in-memory copy of a SINGLE result.
/// Because it is far below the per-parent byte budget
/// (`DEFAULT_COMPLETED_CACHE_CAP_BYTES`), the newest result always fits and is
/// never the eviction victim in `insert_completed`.
const COMPLETED_TEXT_CAP: usize = 256 * 1024;

/// Cap on the `task_preview` carried by the `DelegationStarted` event and the
/// parent-card meta writes. The full task text lives in the MCP call (and, on
/// most hosts, in the parent tool call's own `raw_input`); the preview only
/// has to label the delegation card, so it shares the status-preview budget
/// rather than the multi-KiB result cap.
const TASK_PREVIEW_CAP: usize = 2 * 1024;

/// Cap on the inline `text_preview` carried by the `DelegationCompleted` event
/// and the terminal meta, so the parent card can render the result inline
/// without re-fetching the child session.
const STATUS_PREVIEW_CAP: usize = 2 * 1024;

/// Lookup the `parent_id` for a conversation. Abstracted so the broker can be
/// unit-tested against an in-memory chain without touching SeaORM.
#[async_trait]
pub trait ConversationDepthLookup: Send + Sync {
    async fn parent_of(&self, conversation_id: i32) -> Result<Option<i32>, DelegationError>;
}

/// Status-level facts the broker recovers from a child conversation row when a
/// task's in-memory completed-cache entry was evicted. Carries NO result text —
/// child output isn't stored in codeg's DB; the full result lives in the
/// child's own session (viewable via the frontend's child-session sheet).
#[derive(Debug, Clone)]
pub struct ChildStatusRecord {
    pub child_conversation_id: i32,
    pub status: TaskStatus,
    pub agent_type: AgentType,
    /// The parent conversation id this child was spawned under. Used to scope
    /// the DB fallback to the calling parent so one parent can't read another's
    /// task by guessing a UUID.
    pub parent_id: Option<i32>,
    /// The assistant the child ran as, off its row; `None` for an agent
    /// delegation.
    pub assistant: Option<AssistantRef>,
}

/// What a stopped child waits for before it goes on by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildWait {
    /// What is the matter with the source it runs on.
    pub reason: OutReason,
    pub until: DateTime<Utc>,
}

/// Everything `resume_delegation` needs to know about an interrupted child
/// before it can bring the session back: where it ran, which agent, which
/// agent-side session to load, and how it is currently recorded.
///
/// Superset of [`ChildStatusRecord`] — kept separate so the hot status path
/// keeps its lean shape while resume (rare) pays for the extra fields.
#[derive(Debug, Clone)]
pub struct ChildResumeContext {
    pub child_conversation_id: i32,
    pub status: TaskStatus,
    pub agent_type: AgentType,
    /// The added instance of `agent_type` the child ran on (its row's
    /// `agent_instance`); `None` for the kind's default instance. The resume
    /// runs on it again: a conversation stays bound to its instance.
    pub agent_instance: Option<AgentInstanceId>,
    /// Parent conversation scope — same ownership rule as
    /// [`ChildStatusRecord::parent_id`].
    pub parent_id: Option<i32>,
    /// The ORIGINAL delegation's parent-side tool_use_id persisted on the row.
    /// Reused for the resumed run's meta writes / started event so the parent's
    /// original delegation card re-binds to the resumed child. `None` maps to a
    /// synthetic id (meta/events safely skipped).
    pub parent_tool_use_id: Option<String>,
    /// The agent-assigned session id to resume (`conversation.external_id`).
    /// `None` means the child died before its session id was ever recorded —
    /// nothing to load, so the task is not resumable.
    pub external_id: Option<String>,
    /// The child row's folder — the resumed prompt is sent back into the same
    /// row, which requires its folder id (send-adopt contract).
    pub folder_id: i32,
    /// Absolute path of `folder_id`, used as the resumed connection's
    /// working_dir. `None` when the folder row is gone (refuse, don't guess).
    pub working_dir: Option<String>,
    /// The child row's title (originally seeded from the delegated task text) —
    /// bounded and reused as the resumed task's `task_preview` label.
    pub title: Option<String>,
    /// The assistant the child ran as, AS IT WAS when the delegation started
    /// (the row's `assistant_snapshot`), never the assistant's current row: it
    /// may since have moved to another agent, while the session being resumed
    /// is still the original agent's.
    pub assistant: ResumeAssistant,
}

impl ChildResumeContext {
    /// The instance the child resumes on: its recorded added instance when
    /// that is one of `agent_type`, else `agent_type`'s default.
    pub fn instance(&self) -> AgentInstanceId {
        self.agent_instance
            .as_ref()
            .filter(|id| id.kind() == self.agent_type)
            .cloned()
            .unwrap_or_else(|| AgentInstanceId::default_for(self.agent_type))
    }
}

/// What a resume knows of the assistant a child ran as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeAssistant {
    /// Not an assistant child: resume as the agent it is.
    None,
    /// The snapshot the child row was written with.
    Snapshot(DelegationAssistant),
    /// An assistant child whose snapshot cannot be read back — missing,
    /// unparsable, or the read itself failed. Refused rather than resumed:
    /// relaunching on anything else (the per-agent defaults, or nothing) would
    /// run it on settings that were never the assistant's, and without its
    /// instructions.
    Unrecoverable {
        id: i32,
        bot_uid: Option<String>,
        name: Option<String>,
    },
}

impl ResumeAssistant {
    /// Who the resumed task runs as, for its reports and events.
    pub fn identity(&self) -> Option<AssistantRef> {
        match self {
            ResumeAssistant::None => None,
            ResumeAssistant::Snapshot(a) => Some(a.identity()),
            ResumeAssistant::Unrecoverable { id, bot_uid, name } => Some(AssistantRef {
                id: *id,
                name: name.clone().unwrap_or_default(),
                bot_uid: bot_uid.clone(),
            }),
        }
    }
}

/// DB fallback for `get_delegation_status` / `cancel_delegation` once a task's
/// result has aged out of the broker's in-memory completed-cache. Abstracted
/// so broker unit tests can run without SeaORM; production wires
/// [`DbChildStatusLookup`] via [`DelegationBroker::with_status_lookup`].
#[async_trait]
pub trait ChildStatusLookup: Send + Sync {
    async fn find_by_call_id(&self, call_id: &str) -> Option<ChildStatusRecord>;

    /// Resolve the full resume context for `resume_delegation`. Default `None`
    /// ("cannot resume") so status-only lookups and existing test doubles stay
    /// unchanged; production and resume-focused tests override it.
    async fn find_resume_context_by_call_id(&self, _call_id: &str) -> Option<ChildResumeContext> {
        None
    }

    /// What a child waits for because its source can't be used now; `None`
    /// when it doesn't wait.
    async fn wait_of(&self, _child_conversation_id: i32) -> Option<ChildWait> {
        None
    }

    /// End the wait of a child for good: it doesn't go on by itself any more,
    /// and its row says canceled. Nothing changes for one that doesn't wait, or
    /// that somebody is having go on already.
    async fn end_wait(&self, _child_conversation_id: i32) {}

    // The source a child runs on. On this trait because it is the broker's
    // database access for its children (the child row itself is written on its
    // source through its `DelegationLink`); the defaults (nothing refused, none
    // offered by name) keep test doubles that don't exercise sources unchanged.

    /// The source a new child of `parent_conversation_id` that works in
    /// `working_dir` starts on, or why there is none.
    async fn source_of_child(
        &self,
        pick: &AgentPick,
        _parent_conversation_id: i32,
        _working_dir: Option<&str>,
    ) -> Result<Picked, String> {
        let instance = match &pick.fixed {
            Some(fixed) => fixed.clone(),
            None => AgentInstanceId::default_for(pick.agent),
        };
        match self.instance_refusal(&instance).await {
            Some(reason) => Err(reason),
            None => Ok(Picked {
                instance,
                model: None,
                reason: PickReason::Unknown,
            }),
        }
    }

    /// Keep why a child is on the source it started on.
    async fn keep_reason(&self, _child_conversation_id: i32, _reason: &PickReason) {}

    /// Why `instance` cannot run a child right now (an added instance that is
    /// disabled, deleted or unknown); `None` when it can. A default instance
    /// is its kind, refused at spawn when the agent is disabled.
    async fn instance_refusal(&self, _instance: &AgentInstanceId) -> Option<String> {
        None
    }

    /// Why the delegating agent may not name `instance` itself: the user keeps
    /// it for themselves. `None` when it may.
    async fn naming_refusal(&self, _instance: &AgentInstanceId) -> Option<String> {
        None
    }

    /// The added instances (`kind@slug`, `METERED_TARGET` after one that is
    /// paid by use) `delegate_to_agent` may name now, given the agents disabled
    /// in settings (wire slugs).
    async fn delegate_instance_targets(&self, _disabled_wire_slugs: &[String]) -> Vec<String> {
        Vec::new()
    }
}

/// Default lookup — always "unknown". Used by `DelegationBroker::new` /
/// `with_writers` (tests that don't exercise the DB-fallback path); production
/// replaces it via `with_status_lookup`.
#[derive(Default, Clone)]
pub struct NoopChildStatusLookup;

#[async_trait]
impl ChildStatusLookup for NoopChildStatusLookup {
    async fn find_by_call_id(&self, _call_id: &str) -> Option<ChildStatusRecord> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct DelegationConfig {
    pub enabled: bool,
    /// Max chain depth a *new* delegation may exist at. With `depth_limit = 2`
    /// the chain root → child → grandchild is allowed; the grandchild trying
    /// to spawn a great-grandchild is rejected. See spec §5.
    pub depth_limit: u32,
    /// Per-agent overrides applied when spawning a delegation child. Keyed by
    /// the target `agent_type`; missing entries mean "no override." Forwarded
    /// to `ConnectionSpawner::spawn` as `preferred_mode_id` /
    /// `preferred_config_values`; an entry may also name the account a call
    /// for that agent alone runs on.
    pub agent_defaults: BTreeMap<AgentType, DelegationAgentDefaults>,
    /// Per-parent byte budget for cached completed-task result text. `0`
    /// disables eviction (unlimited). Surfaced from the settings page in MB and
    /// converted to bytes in `into_broker_config`. Pushed into the pending-calls
    /// bucket by `set_config` so `insert_completed` reads it lock-free.
    pub completed_cache_cap_bytes: usize,
}

impl Default for DelegationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            depth_limit: 1,
            agent_defaults: BTreeMap::new(),
            completed_cache_cap_bytes: DEFAULT_COMPLETED_CACHE_CAP_BYTES,
        }
    }
}

/// A delegation task running in the background after `start_delegation`
/// returned its `Running` ack. The async redesign drops the parked
/// `oneshot::Sender` the old `PendingCall` carried: the parent's
/// `delegate_to_agent` no longer blocks on a channel, so there is nothing to
/// signal. A terminal event instead migrates the entry into `completed` (same
/// lock) and wakes any `get_delegation_status` long-poll via the broker's
/// `result_notify`.
struct RunningTask {
    child_connection_id: String,
    child_conversation_id: i32,
    parent_connection_id: String,
    parent_tool_use_id: String,
    /// Target agent — surfaced in status reports.
    agent_type: AgentType,
    /// The assistant the task runs as, beside `agent_type`.
    assistant: Option<AssistantRef>,
    /// Bounded preview of the delegated task text ([`TASK_PREVIEW_CAP`]).
    /// Carried so TERMINAL meta writes can keep labeling the parent card —
    /// meta is replace-wholesale on the ToolCallState, so a terminal write
    /// that dropped the task text would erase what the running write supplied.
    task_preview: String,
    /// The broker-minted task id — duplicates this entry's key in `running`
    /// because the cancel/teardown paths hand around the drained
    /// `RunningTask` by value without its map key.
    task_id: String,
    /// MCP-side opaque handle minted by the companion per `tools/call`. The
    /// listener forwards it through `DelegationRequest`; we keep it here so
    /// `cancel_by_external_handle` can find the entry. `None` for delegations
    /// that didn't come through MCP (tests, future internal callers).
    external_handle: Option<String>,
    /// When the child started running (after `send_prompt` succeeded). Used to
    /// compute a real `duration_ms` at terminal time.
    started_at: Instant,
    /// The last blocking prompt a status query reported to the parent, and when.
    /// Makes "the block I told you about" distinguishable from "a NEW block",
    /// which is what stops a `wait_ms: 0` poll from returning instantly forever
    /// once a child parks on a permission (#447): the first observation
    /// returns, a re-poll on the same prompt goes back to waiting, and a second
    /// prompt returns again.
    ///
    /// The timestamp is the safety valve. Marking a block reported is not proof
    /// the parent RECEIVED it — the report still has to cross the listener, the
    /// companion's stdout and the agent CLI, and an MCP `notifications/cancelled`
    /// or a client-side call abort discards it silently. Without the valve that
    /// lost report would be the only one ever offered, re-creating the exact
    /// stall this fixes. So the same unanswered prompt becomes reportable again
    /// after [`BLOCK_RESURFACE_INTERVAL`].
    last_surfaced_block: Option<SurfacedBlock>,
    /// Set once the child's turn has ended with work of it still running: the
    /// task waits for that ([`super::held`]).
    held: Option<HeldTurn>,
}

/// See [`RunningTask::last_surfaced_block`].
struct SurfacedBlock {
    request_id: String,
    at: Instant,
}

/// See [`RunningTask::held`].
struct HeldTurn {
    /// What the child replied in the turn that ended, and when that was.
    reply: String,
    since: DateTime<Utc>,
    later: LaterTurns,
    /// The claim ([`DelegationBroker::claim_early_replies`]) of the answer the
    /// delegating agent has had the reply in. It gets it once, ahead of the
    /// result, and once more after it wrote to the child.
    told: Option<u64>,
    /// A message of the delegating agent went out and its turn hasn't ended.
    steered: bool,
    /// That message is on its way to the child.
    sending: bool,
    /// One went out since the wait last ended, which then says nothing about
    /// the turn it started.
    wait_anew: bool,
    /// Ends the wait with the task, whichever way that ends.
    _wait: DropGuard,
}

impl HeldTurn {
    /// All of the child's reply so far.
    fn reply_so_far(&self) -> String {
        let latest = self.later.reply.as_ref().map(|(_, text)| text.as_str());
        joined_reply(&self.reply, latest)
    }

    /// All of it now that the wait ended as `settled` says, with what is ended
    /// together with the child.
    fn final_reply(&self, settled: &HoldResult) -> String {
        let latest = settled.latest_reply(self.since, &self.later);
        let mut text = joined_reply(&self.reply, latest.as_deref());
        let leftover = settled.leftover();
        if !leftover.is_empty() {
            let note = format!(
                "\n\n(Stopped with the sub-agent, after a long time without a sign of it: {}.)",
                names_line(leftover)
            );
            // Over what is kept of a result, it would cost the last answer.
            if text.len() + note.len() <= COMPLETED_TEXT_CAP {
                text.push_str(&note);
            }
        }
        text
    }
}

/// A child's reply with what it added once its work was through. When both are
/// more than is kept of a result, the first one is what gets shorter.
fn joined_reply(reply: &str, added: Option<&str>) -> String {
    let reply = reply.trim_end();
    let added = added.map(str::trim).unwrap_or_default();
    // A turn that said nothing leaves the words of the one before.
    if added.is_empty() || added == reply.trim_start() {
        return reply.to_string();
    }
    let room = COMPLETED_TEXT_CAP.saturating_sub(added.len() + "\n\n".len());
    if reply.is_empty() || room <= "…".len() {
        return added.to_string();
    }
    format!("{}\n\n{added}", truncate_on_char_boundary(reply, room))
}

/// A task that is over, before anybody was told so.
pub(super) struct EndedCall {
    task: RunningTask,
    duration_ms: u64,
    outcome: DelegationOutcome,
}

/// A terminal delegation result retained so `get_delegation_status` /
/// `cancel_delegation` can answer after the lifecycle resolved the task.
/// Parent-scoped, FIFO-evicted once the parent's retained result text exceeds
/// `PendingInner::completed_cap_bytes`, and dropped wholesale when the parent
/// connection tears down.
#[derive(Clone)]
struct CompletedTask {
    parent_connection_id: String,
    child_conversation_id: i32,
    agent_type: AgentType,
    assistant: Option<AssistantRef>,
    status: TaskStatus,
    /// Result text for `Completed` (capped at [`COMPLETED_TEXT_CAP`]). `None`
    /// for failures/cancels.
    text: Option<String>,
    error_code: Option<String>,
    message: Option<String>,
    duration_ms: u64,
    /// The child's tool-call progress when it finished (bounded: at most
    /// `MAX_STEP_MARKS` marks and a one-line title, so it stays outside the
    /// byte valve like `message`). `None` when the child called no tool or
    /// finished on a path that never saw its session.
    progress: Option<DelegationProgress>,
}

#[derive(Default)]
struct PendingCalls {
    inner: Mutex<PendingInner>,
}

/// Everything guarded by the single pending-calls mutex. Co-locating the parked
/// calls with the early-terminal bookkeeping under ONE lock is what makes the
/// terminal-vs-registration race safe: a terminal event for a delegation that
/// is still mid-setup (its `handle_request` hasn't parked the [`PendingCall`]
/// yet) and the matching registration are serialized on this lock, so the
/// terminal event either finds the parked entry (resolves via `tx`) or buffers
/// its outcome (and `handle_request` drains it the instant it parks) — never
/// both, never neither. Without this, a terminal that fires in the spawn→park
/// window would no-op the resolver and then strand the parked `rx.await`.
///
/// Both CHILD-terminal pre-park resolvers are covered, because either can win
/// the race against the parent `write_meta` await between `send_prompt` and the
/// park:
///   * `complete_call` — a fast/empty turn's `TurnComplete` (the prompt is only
///     *enqueued* by `send_prompt`; the child loop emits `TurnComplete`
///     independently). Keyed by `call_id`.
///   * `cancel_by_child_connection` — a freshly-spawned child connection dying
///     before its first prompt is answered. Keyed by `child_connection_id`.
///
/// Parent-side cancels (`cancel_by_parent` / `cancel_children_of_parent`, and
/// the setup-only flagging of `detach_parent_turn`) are
/// covered symmetrically by the `inflight` registry: `handle_request` registers
/// each setup at entry, and `mark_inflight_canceled_for_parent` runs in the SAME
/// lock acquisition that drains the parked `calls`. A parent cancel landing
/// while a child is still mid-setup therefore flags the in-flight record, and
/// `handle_request` observes the flag at its next checkpoint (or atomically at
/// park) and tears the child down itself — it is no longer left to the child's
/// own terminal / connection-teardown cascade.
///
/// The reservation records the `child_connection_id` each resolver gates on;
/// `handle_request` drains both buffers at park.
#[derive(Default)]
struct PendingInner {
    /// Tasks running in the background after their `Running` ack, keyed by
    /// broker `call_id` (= `task_id`). A terminal event migrates an entry from
    /// here into `completed` under THIS lock (atomic `running` → `completed`
    /// transition), so a concurrent `get_delegation_status` never observes a
    /// task as neither running nor completed.
    running: HashMap<String, RunningTask>,
    /// Terminal results retained for `get_delegation_status` / `cancel_delegation`,
    /// keyed by `task_id`. Bounded by the per-parent byte valve
    /// (`completed_cap_bytes` over `completed_bytes`, FIFO-evicted via
    /// `completed_order`) and dropped per-parent on connection teardown.
    /// Evicted/unknown tasks fall back to the DB status lookup.
    completed: HashMap<String, CompletedTask>,
    /// Per-parent FIFO index over `completed` for byte-valve eviction and
    /// per-parent teardown. Keyed by `parent_connection_id`; each deque holds
    /// that parent's completed `task_id`s oldest-first.
    completed_order: HashMap<String, VecDeque<String>>,
    /// Per-parent running total of retained completed result-text bytes (the
    /// `CompletedTask::text` lengths). Drives the `completed_cap_bytes` valve in
    /// `insert_completed`; kept in sync on insert/evict and cleared per-parent
    /// on teardown.
    completed_bytes: HashMap<String, usize>,
    /// Per-parent byte budget for retained completed result text. `0` =
    /// unlimited (no eviction). Seeded by `set_config` from the live
    /// `DelegationConfig` (default until then: `0`, but `set_config` always runs
    /// at startup via `apply_persisted_config`). Read lock-free by
    /// `insert_completed`, which already holds THIS mutex — so the cap is
    /// consulted WITHOUT nesting the `config` lock under the pending lock.
    completed_cap_bytes: usize,
    /// In-setup delegations (spawned + id minted, not yet parked), keyed by
    /// `call_id`. Gating the early buffers on membership here distinguishes a
    /// genuine pre-registration race (still reserved → buffer) from the normal
    /// post-resolution teardown that fires on every completion (no longer
    /// reserved → ignore). Removed at park / on the send-failure path.
    setups: HashMap<String, Setup>,
    /// Completion outcomes captured by a `TurnComplete` that beat registration
    /// (gated by `setups`), keyed by `call_id`. Each carries the `seq` arrival
    /// stamp taken when it buffered, so the park can order it against a racing
    /// parent cancel (first-terminal-wins). Drained at park.
    early_completes: HashMap<String, (u64, DelegationOutcome)>,
    /// Cancel reasons captured by a child failure that beat registration (gated
    /// by `setups`), keyed by `child_connection_id`. The value pairs the `seq`
    /// arrival stamp (for the park's first-terminal-wins ordering against a
    /// racing parent cancel) with the pre-computed `Canceled { reason }` text
    /// (same wording the parked `cancel_by_child_connection` path produces);
    /// `handle_request` rebuilds the full outcome at park with the real
    /// `child_conversation_id` (which the resolver, finding no entry, lacked).
    early_cancels: HashMap<String, (u64, String)>,
    /// In-flight `handle_request` setups, keyed by a unique per-call id and
    /// registered at entry (BEFORE the claim poll, so the whole claim→park
    /// window is covered). This is the parent-cancel counterpart to `setups`:
    /// `setups` lets a *child* terminal reach a not-yet-parked delegation,
    /// while `inflight` lets a *parent* cancel reach one. `cancel_by_parent*`
    /// flags every entry it owns (`mark_inflight_canceled_for_parent`);
    /// `handle_request` consults the flag after claim, after spawn, and
    /// atomically at park, tearing the spawned child down itself when set.
    /// Removed at park and on every early-return (no Drop guard — see
    /// `register_inflight`).
    inflight: HashMap<u64, InflightSetup>,
    /// Monotonic arrival clock (see `tick`). Hands out the unique `inflight`
    /// keys, the claims of early replies ([`HeldTurn::told`]) AND the arrival
    /// stamps on buffered child terminals / parent cancels, so the park can
    /// resolve a setup-window race by true first-terminal-wins order. They share
    /// this sequence but are never cross-compared (keys and claims match by
    /// identity, stamps only by `<` against other stamps).
    seq: u64,
    /// Task ids with a `resume_delegation` currently mid-setup (claimed in the
    /// same lock pass as its memory gate, released when the resume settles).
    /// Two concurrent resumes of the SAME id would otherwise both pass the
    /// gate — the id is in neither `running` nor (post-crash) `completed` —
    /// spawn two children onto one agent session, and the second registration
    /// would silently stomp the first's `RunningTask`. Unlike `setups` this is
    /// a plain claim with no early-terminal gating semantics.
    resuming: HashSet<String>,
}

/// See [`PendingInner::setups`].
struct Setup {
    child_connection_id: String,
    /// [`RunningTask::held`] of the task to be, when the child's turn ended
    /// before that was registered.
    held: Option<HeldTurn>,
}

/// One in-flight `handle_request` setup tracked for parent-cancel coverage.
struct InflightSetup {
    parent_connection_id: String,
    /// `Some(stamp)` once a parent cancel lands while this delegation is
    /// mid-setup (spawned / sending, not yet parked), where `stamp` is the `seq`
    /// arrival-clock value at that moment. First-write-wins and never cleared,
    /// so a cancel can't be lost between `handle_request`'s checkpoints, and its
    /// stamp lets the park order it against a racing child terminal.
    canceled_at: Option<u64>,
}

impl PendingInner {
    /// Mark a delegation as setting-up (spawned + id minted, not yet parked) so
    /// a terminal event racing the park is buffered rather than dropped.
    ///
    /// No cap: a reservation lives only for the brief spawn→park window and is
    /// always released by `unreserve` on every `handle_request` exit (park, or
    /// the send-failure path), so `setups` is bounded by the count of
    /// concurrently-in-setup delegations — it never accumulates stale entries.
    /// A cap here would be actively unsafe: every reservation is live, so
    /// evicting one to make room would drop a real in-flight delegation's race
    /// guard and reopen the very hang this machinery exists to prevent.
    fn reserve(&mut self, call_id: &str, child_connection_id: &str) {
        let setup = Setup {
            child_connection_id: child_connection_id.to_string(),
            held: None,
        };
        self.setups.insert(call_id.to_string(), setup);
    }

    /// Release a delegation's reservation and discard any un-drained buffered
    /// terminal — called once the entry is parked (the buffers were already
    /// drained, so the removals are no-ops then) or when setup errors out
    /// (discarding a buffer no `handle_request` will pick up). Returns the hold
    /// the task starts with; dropped, it ends the wait it stands for.
    fn unreserve(&mut self, call_id: &str, child_connection_id: &str) -> Option<HeldTurn> {
        self.early_completes.remove(call_id);
        self.early_cancels.remove(child_connection_id);
        self.setups.remove(call_id)?.held
    }

    /// Where the hold of `call_id` on this connection is kept: with its task,
    /// or with its reservation ahead of that. `None`: there is neither.
    fn hold_slot(
        &mut self,
        call_id: &str,
        child_connection_id: &str,
    ) -> Option<&mut Option<HeldTurn>> {
        let (child, held) = match self.running.get_mut(call_id) {
            Some(task) => (&task.child_connection_id, &mut task.held),
            None => {
                let setup = self.setups.get_mut(call_id)?;
                (&setup.child_connection_id, &mut setup.held)
            }
        };
        (child == child_connection_id).then_some(held)
    }

    /// The hold of whatever call is held on this connection.
    fn held_on(&mut self, child_connection_id: &str) -> Option<&mut HeldTurn> {
        let running = self
            .running
            .values_mut()
            .filter(|task| task.child_connection_id == child_connection_id)
            .find_map(|task| task.held.as_mut());
        match running {
            Some(held) => Some(held),
            None => self
                .setups
                .values_mut()
                .filter(|setup| setup.child_connection_id == child_connection_id)
                .find_map(|setup| setup.held.as_mut()),
        }
    }

    /// Move a running task to the completed ones in one step, so that a status
    /// query never finds it in neither. `None`: it doesn't run.
    fn end_running(
        &mut self,
        call_id: &str,
        outcome: DelegationOutcome,
        progress: Option<DelegationProgress>,
    ) -> Option<EndedCall> {
        let task = self.running.remove(call_id)?;
        let duration_ms = task.started_at.elapsed().as_millis() as u64;
        let mut completed = build_completed(
            &task.parent_connection_id,
            task.child_conversation_id,
            task.agent_type,
            task.assistant.as_ref(),
            duration_ms,
            &outcome,
        );
        completed.progress = progress;
        self.insert_completed(call_id, completed);
        Some(EndedCall {
            task,
            duration_ms,
            outcome,
        })
    }

    /// Whether a child connection belongs to a still-in-setup delegation. O(n)
    /// over `setups`, but n is the (tiny) count of concurrently-in-setup
    /// delegations.
    fn is_child_reserved(&self, child_connection_id: &str) -> bool {
        self.setups
            .values()
            .any(|setup| setup.child_connection_id == child_connection_id)
    }

    /// Buffer a completion for a still-reserved delegation, stamped with the
    /// current arrival clock so the park can order it against a racing parent
    /// cancel. No-op when the `call_id` isn't reserved (already resolved by
    /// another terminal path), so the buffer only ever holds genuine
    /// pre-registration races.
    fn buffer_early_complete(&mut self, call_id: &str, outcome: DelegationOutcome) {
        if self.setups.contains_key(call_id) {
            let stamp = self.tick();
            self.early_completes
                .insert(call_id.to_string(), (stamp, outcome));
        }
    }

    /// Buffer a child failure for a still-reserved delegation, stamped with the
    /// current arrival clock so the park can order it against a racing parent
    /// cancel. No-op when the child isn't reserved (normal post-resolution
    /// teardown). Stores the pre-computed cancel reason so the park rebuilds the
    /// same wording the parked `cancel_by_child_connection` path produces.
    fn buffer_child_failure(&mut self, child_connection_id: &str, detail: Option<String>) {
        if self.is_child_reserved(child_connection_id) {
            let stamp = self.tick();
            self.early_cancels.insert(
                child_connection_id.to_string(),
                (stamp, child_canceled_reason(detail.as_deref())),
            );
        }
    }

    /// Drain a buffered completion with its arrival stamp (by `call_id`) — used
    /// by `handle_request` at park.
    fn take_early_complete(&mut self, call_id: &str) -> Option<(u64, DelegationOutcome)> {
        self.early_completes.remove(call_id)
    }

    /// Drain a buffered cancel reason with its arrival stamp (by
    /// `child_connection_id`) — used by `handle_request` at park.
    fn take_early_cancel(&mut self, child_connection_id: &str) -> Option<(u64, String)> {
        self.early_cancels.remove(child_connection_id)
    }

    /// Advance the monotonic arrival clock, returning the pre-increment value.
    /// Strictly increasing (wraps only after 2^64 calls — unreachable), so two
    /// events stamped under this lock always compare in their true arrival
    /// order. See [`Self::seq`] for what it backs.
    fn tick(&mut self) -> u64 {
        let v = self.seq;
        self.seq = self.seq.wrapping_add(1);
        v
    }

    /// Register an in-flight setup at `handle_request` entry, returning its
    /// unique id. The caller MUST `deregister_inflight` on every exit path
    /// (each early-return, and at park). There is deliberately NO Drop guard:
    /// the park hand-off — `calls.insert` followed by `deregister_inflight` —
    /// has to be atomic under this lock so a concurrent parent cancel sees the
    /// entry in exactly one of `inflight` or `calls`, and a guard firing after
    /// the lock releases would reopen that window.
    fn register_inflight(&mut self, parent_connection_id: &str) -> u64 {
        let id = self.tick();
        self.inflight.insert(
            id,
            InflightSetup {
                parent_connection_id: parent_connection_id.to_string(),
                canceled_at: None,
            },
        );
        id
    }

    /// Drop an in-flight setup record (idempotent).
    fn deregister_inflight(&mut self, id: u64) {
        self.inflight.remove(&id);
    }

    /// Whether a parent cancel flagged this in-flight setup. False once the
    /// record is gone (already parked / deregistered). Used by the pre-spawn /
    /// post-spawn checkpoints, which only need the boolean.
    fn inflight_canceled(&self, id: u64) -> bool {
        self.inflight
            .get(&id)
            .map(|s| s.canceled_at.is_some())
            .unwrap_or(false)
    }

    /// Arrival stamp of the parent cancel that flagged this in-flight setup, if
    /// any (`None` when not canceled, or the record is already gone). Used at
    /// park to order the cancel against a buffered child terminal.
    fn inflight_canceled_at(&self, id: u64) -> Option<u64> {
        self.inflight.get(&id).and_then(|s| s.canceled_at)
    }

    /// Flag every in-flight setup owned by `parent_connection_id` as canceled,
    /// stamping each with one shared arrival-clock value (this cancel is a
    /// single event). First-write-wins per setup, so a later cancel can't push
    /// an earlier one's stamp forward. Called from `drain_for_parent_cancel` in
    /// the SAME lock acquisition that drains the parked `calls`, so each of the
    /// parent's delegations is caught either here (still in-flight → flagged;
    /// `handle_request` tears its child down at the next checkpoint) or by the
    /// parked-call drain (already parked) — never neither.
    fn mark_inflight_canceled_for_parent(&mut self, parent_connection_id: &str) {
        let stamp = self.tick();
        for setup in self.inflight.values_mut() {
            if setup.parent_connection_id == parent_connection_id && setup.canceled_at.is_none() {
                setup.canceled_at = Some(stamp);
            }
        }
    }

    /// Insert a terminal result into the completed-cache, then FIFO-evict this
    /// parent's OLDEST results until its retained result-text bytes fit
    /// `completed_cap_bytes` (`0` = unlimited). Evicted tasks fall back to the
    /// DB status lookup (status only — child text lives in the child session).
    /// The just-inserted entry is never the victim: a single result is capped
    /// at [`COMPLETED_TEXT_CAP`] (256 KiB), far below any MB-scale budget, so
    /// the newest result always survives for the LLM's immediate
    /// `get_delegation_status`. The caller does the atomic `running.remove` +
    /// this insert under one lock, then notifies long-poll waiters AFTER
    /// releasing the lock.
    fn insert_completed(&mut self, call_id: &str, task: CompletedTask) {
        let parent = task.parent_connection_id.clone();
        let task_bytes = task.text.as_ref().map_or(0, |t| t.len());
        self.completed.insert(call_id.to_string(), task);
        *self.completed_bytes.entry(parent.clone()).or_insert(0) += task_bytes;
        self.completed_order
            .entry(parent.clone())
            .or_default()
            .push_back(call_id.to_string());
        self.evict_completed_over_cap(&parent);
    }

    /// Evict `parent`'s OLDEST completed results until its retained result-text
    /// bytes fit `completed_cap_bytes` (`0` = unlimited). Evicted tasks fall
    /// back to the DB status lookup (status only — child text lives in the child
    /// session). The newest entry is never evicted: a single result is capped at
    /// [`COMPLETED_TEXT_CAP`] (256 KiB), far below any MB-scale budget, so the
    /// LLM's immediate `get_delegation_status` always hits.
    fn evict_completed_over_cap(&mut self, parent: &str) {
        let cap = self.completed_cap_bytes;
        if cap == 0 {
            return;
        }
        loop {
            if self.completed_bytes.get(parent).copied().unwrap_or(0) <= cap {
                break;
            }
            let evicted = match self.completed_order.get_mut(parent) {
                Some(order) if order.len() > 1 => order.pop_front(),
                _ => None,
            };
            let Some(evicted) = evicted else {
                break;
            };
            if let Some(removed) = self.completed.remove(&evicted) {
                let freed = removed.text.as_ref().map_or(0, |t| t.len());
                if let Some(slot) = self.completed_bytes.get_mut(parent) {
                    *slot = slot.saturating_sub(freed);
                }
            }
        }
    }

    /// Remove one completed entry WITH its byte / FIFO-order bookkeeping.
    /// Used by `resume_delegation` when it re-registers a canceled task as
    /// running again: a plain `completed.remove` would leave the id in
    /// `completed_order` (a later re-terminal would then double-push it) and
    /// leave its bytes counted against the parent's cap forever.
    fn remove_completed(&mut self, call_id: &str) -> Option<CompletedTask> {
        let removed = self.completed.remove(call_id)?;
        let freed = removed.text.as_ref().map_or(0, |t| t.len());
        if let Some(slot) = self.completed_bytes.get_mut(&removed.parent_connection_id) {
            *slot = slot.saturating_sub(freed);
        }
        if let Some(order) = self.completed_order.get_mut(&removed.parent_connection_id) {
            order.retain(|id| id != call_id);
        }
        Some(removed)
    }

    /// Re-apply the current `completed_cap_bytes` to EVERY parent. Called by
    /// `set_config` when the cap may have been LOWERED at runtime, so
    /// already-retained results are pruned promptly — insert-time eviction alone
    /// would otherwise strand them until a parent's next completion (which may
    /// never arrive).
    fn enforce_completed_cap_all_parents(&mut self) {
        if self.completed_cap_bytes == 0 {
            return;
        }
        let parents: Vec<String> = self.completed_bytes.keys().cloned().collect();
        for parent in parents {
            self.evict_completed_over_cap(&parent);
        }
    }

    /// Forget every completed result for a parent. Called on connection
    /// teardown (the parent is gone — nothing left to query). A turn cancel
    /// deliberately does NOT call this: the connection stays alive and the LLM
    /// may still query its just-canceled tasks.
    fn drop_completed_for_parent(&mut self, parent_connection_id: &str) {
        self.completed_bytes.remove(parent_connection_id);
        if let Some(ids) = self.completed_order.remove(parent_connection_id) {
            for id in ids {
                self.completed.remove(&id);
            }
        }
    }
}

/// Cap result text retained in the completed-cache. The full output always
/// lives in the child session; this only bounds the broker's copy.
fn cap_completed_text(text: &str) -> String {
    truncate_on_char_boundary(text, COMPLETED_TEXT_CAP)
}

/// Build the bounded inline preview carried by the `DelegationCompleted` event
/// and terminal meta. `None` for empty text.
fn build_text_preview(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    Some(truncate_on_char_boundary(text, STATUS_PREVIEW_CAP))
}

/// Truncate `s` so the RESULT (including the appended ellipsis) is at most `cap`
/// bytes, cut on a UTF-8 char boundary. Reserving the ellipsis bytes keeps the
/// output within the advertised cap rather than `cap + 3`.
fn truncate_on_char_boundary(s: &str, cap: usize) -> String {
    if s.len() <= cap {
        return s.to_string();
    }
    const ELLIPSIS: &str = "…";
    // Leave room for the ellipsis; clamp at 0 for pathologically small caps.
    let budget = cap.saturating_sub(ELLIPSIS.len());
    let mut end = budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ELLIPSIS}", &s[..end])
}

/// Derive the completed-cache fields (status / text / error_code / message)
/// from a resolved [`DelegationOutcome`]. `Canceled`-coded errors map to
/// [`TaskStatus::Canceled`]; every other error maps to [`TaskStatus::Failed`].
fn terminal_fields(
    outcome: &DelegationOutcome,
) -> (TaskStatus, Option<String>, Option<String>, Option<String>) {
    match outcome {
        DelegationOutcome::Ok(ok) => (
            TaskStatus::Completed,
            Some(cap_completed_text(&ok.text)),
            None,
            None,
        ),
        DelegationOutcome::Err { code, message, .. } => {
            let status = if code == "canceled" {
                TaskStatus::Canceled
            } else {
                TaskStatus::Failed
            };
            (status, None, Some(code.clone()), Some(message.clone()))
        }
    }
}

/// Build a [`CompletedTask`] from a resolved outcome for the completed-cache.
fn build_completed(
    parent_connection_id: &str,
    child_conversation_id: i32,
    agent_type: AgentType,
    assistant: Option<&AssistantRef>,
    duration_ms: u64,
    outcome: &DelegationOutcome,
) -> CompletedTask {
    let (status, text, error_code, message) = terminal_fields(outcome);
    CompletedTask {
        parent_connection_id: parent_connection_id.to_string(),
        child_conversation_id,
        agent_type,
        assistant: assistant.cloned(),
        status,
        text,
        error_code,
        message,
        duration_ms,
        progress: None,
    }
}

/// A `canceled`-coded [`DelegationOutcome`] carrying the child conversation id.
fn canceled_outcome(child_conversation_id: i32, reason: &str) -> DelegationOutcome {
    DelegationOutcome::from_err(
        DelegationError::Canceled {
            reason: reason.to_string(),
        },
        Some(child_conversation_id),
    )
}

/// Remove `keys` from `running`, recording each as a `Canceled` completed entry
/// (so a `get_delegation_status` still answers) and returning the drained tasks
/// — each paired with the `duration_ms` captured at this drain point — for I/O
/// teardown. MUST be called with the pending lock held so the running →
/// completed migration is atomic.
///
/// The duration is captured ONCE here and returned so the slow teardown
/// (parent-card meta, report) reuses the exact value recorded into the
/// completed-cache, rather than recomputing `started_at.elapsed()` later — which
/// would inflate it for the backgrounded teardown and disagree with the
/// `get_delegation_status` / `cancel_delegation` cards.
fn drain_and_record_canceled(
    inner: &mut PendingInner,
    keys: Vec<String>,
    reason: &str,
) -> Vec<(RunningTask, u64)> {
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let task = inner.running.remove(&k).expect("key just observed");
        let outcome = canceled_outcome(task.child_conversation_id, reason);
        let duration_ms = task.started_at.elapsed().as_millis() as u64;
        inner.insert_completed(
            &k,
            build_completed(
                &task.parent_connection_id,
                task.child_conversation_id,
                task.agent_type,
                task.assistant.as_ref(),
                duration_ms,
                &outcome,
            ),
        );
        out.push((task, duration_ms));
    }
    out
}

/// Project a `DelegationOutcome` + broker-measured `duration_ms` onto the
/// wire-stable `DelegationResultSummary` carried by `DelegationCompleted`.
/// Keeps the mapping (and the bounded `text_preview`) in one place.
fn outcome_to_summary(outcome: &DelegationOutcome, duration_ms: u64) -> DelegationResultSummary {
    match outcome {
        DelegationOutcome::Ok(ok) => DelegationResultSummary::Ok {
            duration_ms,
            text_preview: build_text_preview(&ok.text),
        },
        DelegationOutcome::Err { code, .. } => DelegationResultSummary::Err {
            error_code: code.clone(),
        },
    }
}

/// Project a resolved outcome onto a terminal [`DelegationTaskReport`] (used by
/// the setup-window terminal dispositions and the test shim).
fn report_from_outcome(
    task_id: Option<String>,
    agent_type: Option<AgentType>,
    outcome: &DelegationOutcome,
    duration_ms: Option<u64>,
) -> DelegationTaskReport {
    let (status, text, error_code, message) = terminal_fields(outcome);
    let child_conversation_id = match outcome {
        DelegationOutcome::Ok(ok) => Some(ok.child_conversation_id),
        DelegationOutcome::Err {
            child_conversation_id,
            ..
        } => *child_conversation_id,
    };
    DelegationTaskReport {
        task_id,
        status,
        child_conversation_id,
        agent_type,
        text,
        error_code,
        message,
        duration_ms,
        // Terminal by construction — nothing is waiting on the user anymore.
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
}

/// Build a `Failed`/`Canceled` report for a setup error (no task id — setup
/// failed before/around registration, so the LLM has no task to track).
fn report_err(
    agent_type: AgentType,
    err: DelegationError,
    child_conversation_id: Option<i32>,
) -> DelegationTaskReport {
    let outcome = DelegationOutcome::from_err(err, child_conversation_id);
    report_from_outcome(None, Some(agent_type), &outcome, None)
}

/// The `Running` ack returned by `start_delegation` for a backgrounded task.
fn running_ack(
    call_id: String,
    child_conversation_id: i32,
    agent_type: AgentType,
) -> DelegationTaskReport {
    // Embed the literal task_id in the message so it survives clients that only
    // surface the MCP `content` text (not `structuredContent`) — without it the
    // LLM couldn't call get_delegation_status / cancel_delegation.
    let message = format!(
        "Delegation successful. task_id={call_id}. Call get_delegation_status \
         with this id in the task_ids array (optionally wait_ms) to collect the \
         result, or cancel_delegation to stop it."
    );
    DelegationTaskReport {
        task_id: Some(call_id),
        status: TaskStatus::Running,
        child_conversation_id: Some(child_conversation_id),
        agent_type: Some(agent_type),
        text: None,
        error_code: None,
        message: Some(message),
        duration_ms: None,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
}

/// The mode and config values a delegation child launches with.
///
/// An assistant child runs on the assistant's own complete selection and
/// nothing else: the per-agent `defaults` never fill in around it, not even
/// for an option the agent added after the selection was saved — that one
/// keeps the agent's own value. Any other child takes the per-agent defaults.
fn launch_preferences(
    assistant: Option<&DelegationAssistant>,
    defaults: Option<&AgentDelegationDefaults>,
) -> (Option<String>, BTreeMap<String, String>) {
    match assistant {
        Some(a) => (
            a.agent_options.mode_id.clone(),
            a.agent_options.config_values.clone(),
        ),
        None => defaults
            .map(|d| (d.mode_id.clone(), d.config_values.clone()))
            .unwrap_or((None, BTreeMap::new())),
    }
}

/// What a delegation child runs on: the source the call named, else the one
/// fixed in the agent's delegation defaults, else by the rules. An assistant
/// goes by what its own work is set to, never by the defaults.
fn child_pick(req: &DelegationRequest, defaults: Option<&DelegationAgentDefaults>) -> AgentPick {
    let fixed = match (&req.agent_instance, defaults) {
        (None, Some(defaults)) if req.assistant.is_none() => defaults.agent_instance.clone(),
        (named, _) => named.clone(),
    };
    AgentPick::new(req.agent_type, fixed)
}

/// Cap on the free-form `reason` a `resume_delegation` call may carry into the
/// child's continuation prompt. The reason is interruption CONTEXT, not new
/// instructions — the cap (shared with `TASK_PREVIEW_CAP`'s budget) keeps it
/// from smuggling a task-sized payload past the "no new iterations" contract.
const RESUME_REASON_CAP: usize = 2 * 1024;

/// The wire-stable `error_code` on every refused `resume_delegation` report.
/// Distinct from the task's own status so the caller can tell "this task is
/// completed" (status) from "and that is why it was not resumed" (code).
pub const NOT_RESUMABLE_CODE: &str = "not_resumable";

/// Build the fixed continuation prompt a resumed child receives. Deliberately
/// NOT caller-controlled beyond the bounded `reason`: `resume_delegation`
/// continues the ORIGINAL task and must not be usable as a second
/// `delegate_to_agent` (see the tool schema's contract).
pub fn build_resume_prompt(reason: Option<&str>) -> String {
    let mut prompt = String::from(
        "This delegated task was interrupted before completion and is now being \
         resumed. Re-read the original task from the earlier messages in this \
         session, assess what has already been done (partial work may exist on \
         disk), continue from where it stopped, and finish the ORIGINAL task. \
         Do not take on any new work beyond that original scope.",
    );
    if let Some(reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        prompt.push_str("\nContext on why the run was interrupted / resumed: ");
        prompt.push_str(&truncate_on_char_boundary(reason, RESUME_REASON_CAP));
    }
    prompt
}

/// The `Running` ack returned by `resume_delegation` once the child is back up.
/// Same shape as [`running_ack`], resume-flavored first sentence — which must
/// NOT start with `"Delegation successful. task_id="`: Cursor's completion-time
/// result sniff (`cursor_companion_title_from_content`) anchors on that exact
/// prefix to re-title identity-less calls as `delegate_to_agent`.
/// A confirmed resume.
///
/// The opening "Delegation resumed" is load-bearing, like the "Not resumed" of
/// [`not_resumable_report`]: `companion::render_task_report` renders only
/// `message` as content text and keeps the rest in `structuredContent`, which
/// some hosts drop wholesale (OpenCode — see `acp::connection`). There the
/// words are all that separates this from a refusal or an
/// [`unknown_report`], so the card can still tell a real resume from the
/// model naming somebody else's task. `isAffirmedResume` in
/// `src/lib/delegation-card.ts` reads it; keep the two spellings in step.
fn resume_ack(
    call_id: String,
    child_conversation_id: i32,
    agent_type: AgentType,
) -> DelegationTaskReport {
    let message = format!(
        "Delegation resumed. task_id={call_id} (unchanged). Call \
         get_delegation_status with this id in the task_ids array (optionally \
         wait_ms) to collect the result, or cancel_delegation to stop it."
    );
    DelegationTaskReport {
        task_id: Some(call_id),
        status: TaskStatus::Running,
        child_conversation_id: Some(child_conversation_id),
        agent_type: Some(agent_type),
        text: None,
        error_code: None,
        message: Some(message),
        duration_ms: None,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
}

/// A refused resume: reports the task's ACTUAL current status (so the caller
/// learns where the task really stands) with `error_code: "not_resumable"` and
/// a message that opens with "Not resumed" — unambiguous against the ack even
/// on hosts that only surface the content text.
///
/// That prefix is load-bearing, not decorative: `isRefusedResume` in
/// `src/lib/delegation-card.ts` falls back to it wherever `error_code` did not
/// survive, and without it a refusal renders as a resumed sub-agent card. Keep
/// the two spellings in step.
fn not_resumable_report(
    task_id: &str,
    status: TaskStatus,
    child_conversation_id: Option<i32>,
    agent_type: Option<AgentType>,
    why: &str,
) -> DelegationTaskReport {
    DelegationTaskReport {
        task_id: Some(task_id.to_string()),
        status,
        child_conversation_id,
        agent_type,
        text: None,
        error_code: Some(NOT_RESUMABLE_CODE.to_string()),
        message: Some(format!("Not resumed: {why}")),
        duration_ms: None,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
}

/// `error_code` of a `steer_delegation` whose message did not reach the child.
pub const NOT_STEERED_CODE: &str = "not_steered";

/// Opens every message a delegating agent steers into its child, on the
/// message's first line. The child reads it where it reads a person's live feedback — pushed
/// into its turn as a user message, or listed by `check_user_feedback` — so
/// without it the agent that delegated would speak in the user's voice.
pub const PARENT_STEER_HEAD: &str = "[Message from the agent that delegated this task to you]";

/// Where a `steer_delegation` message goes, as [`DelegationBroker::steer_target`]
/// finds it.
pub enum SteerTarget {
    /// The task is running: its child's connection, and the task's running
    /// report to answer with.
    Running {
        child_connection_id: String,
        report: DelegationTaskReport,
    },
    /// The task is not running (or not the caller's): the answer as it stands.
    Refused(DelegationTaskReport),
}

/// A steer that did not reach the child: the task's report with
/// `error_code: "not_steered"` and a message opening "Not delivered:". Its
/// result text is dropped — the caller asked to send, not to read, and
/// `get_delegation_status` is where a finished task's result is read.
pub fn not_steered_report(mut report: DelegationTaskReport, why: &str) -> DelegationTaskReport {
    report.text = None;
    report.error_code = Some(NOT_STEERED_CODE.to_string());
    report.message = Some(format!("Not delivered: {why}"));
    report.blocked_on = None;
    report
}

/// Why a task that is not running cannot be steered, by its status.
fn not_running_steer_reason(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Completed => {
            "the task has already finished; read its result with get_delegation_status. \
             Follow-up work is a new delegate_to_agent call."
        }
        TaskStatus::Failed => {
            "the task has already failed; see get_delegation_status. Follow-up work is a \
             new delegate_to_agent call."
        }
        TaskStatus::Canceled => "the task was canceled, so nothing is running to take the message.",
        // A running row nothing drives: a crash left it mid-run.
        TaskStatus::Running | TaskStatus::Unknown => {
            "the task was interrupted and nothing is running it, so nothing can take the message."
        }
    }
}

/// How long [`DelegationBroker::get_task_status`] may block before returning the
/// current (possibly still-running) snapshot. Derived by the listener from the
/// MCP tool's `wait_ms`: omitted → [`Immediate`], an explicit `0` → [`Infinite`],
/// any positive value → [`Bounded`] (clamped to the listener's hard ceiling).
///
/// [`Immediate`]: StatusWait::Immediate
/// [`Bounded`]: StatusWait::Bounded
/// [`Infinite`]: StatusWait::Infinite
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusWait {
    /// Return the current snapshot right away — the default poll.
    Immediate,
    /// Block up to this many milliseconds, then return whatever snapshot we have
    /// (the child keeps running past the deadline; the caller re-issues to wait
    /// more).
    Bounded(u64),
    /// Block until the task reaches a terminal state — never time out. Lets a
    /// long-running child be awaited in a single call. A parent disconnect or
    /// cancel also drives the task terminal (and fires the completion signal),
    /// so this never outlives the task itself.
    Infinite,
}

/// How long an already-reported blocking prompt stays suppressed before a
/// status long-poll will surface it again. Two jobs: it keeps a `wait_ms: 0`
/// caller from spinning on a block it has already been told about, and it
/// bounds the damage when a report is generated but never delivered (see
/// [`RunningTask::last_surfaced_block`]) — a lost report costs a delayed notice
/// instead of a permanent stall. Long relative to a human noticing a prompt,
/// short relative to walking away from the machine.
const BLOCK_RESURFACE_INTERVAL: Duration = Duration::from_secs(300);

/// Second line of a blocked running report's message. The frontend anchors on
/// this exact prefix to keep recognizing the poll as "running" on hosts that
/// persist only the `CallToolResult` content text — see `textRunningStatus` in
/// `src/lib/delegation-status.ts`. Backend protocol string, never localized.
const BLOCKED_LINE_PREFIX: &str = "Awaiting your decision:";

/// Mark a running report as parked on a user decision: set the structured
/// `blocked_on` and replace the bare `"Running."` message with a two-line
/// version naming what needs answering.
///
/// The note goes on its OWN line, for the same reason the live-reply hint does:
/// content-only hosts recognize a still-running poll by the standalone first
/// line `"Running."`, so a *completed* result whose text happens to start with
/// "Running. …" can never be misread as running.
fn attach_blocked(report: &mut DelegationTaskReport, blocked: BlockedOn) {
    let what = match (&blocked.kind, blocked.title.as_deref()) {
        (_, Some(title)) => title.to_string(),
        (BlockedKind::Permission, None) => "a tool permission".to_string(),
        (BlockedKind::Question, None) => "a question".to_string(),
        (BlockedKind::PlanApproval, None) => "a plan approval".to_string(),
    };
    // The third line is guidance for the orchestrating LLM, in the same spirit
    // as `running_ack`'s "call get_delegation_status with this id". Keep it in
    // step with the tool description in `tool_schema.json`.
    report.message = Some(format!(
        "Running.\n{BLOCKED_LINE_PREFIX} {what}\nThe sub-agent is parked until \
         a human answers in Codeg — it is not making progress. Tell the user, \
         then wait again."
    ));
    report.blocked_on = Some(blocked);
}

/// Second line of the message about a child that waits for its source. The
/// frontend anchors on it as on [`BLOCKED_LINE_PREFIX`].
const WAITING_LINE_PREFIX: &str = "Waiting until";

/// What the delegating agent does about a waiting child whose end it can wait
/// for, and about one it can only ask for again.
const WAIT_ON: &str = "then wait with wait_ms 0";
const ASK_LATER: &str = "then ask again after that time";

/// Say in a report that the child waits for its source: why, until when, and
/// what to do meanwhile. It isn't finished, so it stays a running one.
fn attach_waiting(report: &mut DelegationTaskReport, wait: &ChildWait, meanwhile: &str) {
    let until = start::clock(wait.until, Utc::now());
    let because = before::gone(&wait.reason);
    report.status = TaskStatus::Running;
    report.error_code = None;
    report.message = Some(format!(
        "Running.\n{WAITING_LINE_PREFIX} {until}: the connection it runs on {because}.\nThe \
         sub-agent goes on by itself then, so don't start its work again. Tell the user, \
         {meanwhile}."
    ));
}

/// Second line of the message about a child whose turn has ended while
/// something it started still runs. The frontend anchors on it as on
/// [`BLOCKED_LINE_PREFIX`].
const HELD_LINE_PREFIX: &str = "Still running behind its reply:";

/// The names of what runs, which may be commands of several lines, on one.
fn names_line(names: &[String]) -> String {
    let names: Vec<String> = names
        .iter()
        .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    names.join(", ")
}

/// The message about such a child: what still runs, by name, and `reply`, all
/// it has said so far, when the delegating agent hasn't had that yet.
fn held_message(running: &[String], reply: Option<&str>) -> String {
    let what = match running.is_empty() {
        true => "work it started".to_string(),
        false => names_line(running),
    };
    let state = format!("Running.\n{HELD_LINE_PREFIX} {what}");
    let Some(reply) = reply else {
        return state;
    };
    let reply = match reply.is_empty() {
        true => "It has said nothing so far.".to_string(),
        false => format!("Its reply so far:\n\n{}", cap_completed_text(reply)),
    };
    format!(
        "{state}\nThe sub-agent's turn is over, but the task is not: the final result comes \
         once that has ended and the sub-agent has read how. Wait again for it, go on with \
         what is here, or end both with cancel_delegation.\n{reply}"
    )
}

/// Status report for a still-running task.
fn running_report(task_id: &str, task: &RunningTask) -> DelegationTaskReport {
    DelegationTaskReport {
        task_id: Some(task_id.to_string()),
        status: TaskStatus::Running,
        child_conversation_id: Some(task.child_conversation_id),
        agent_type: Some(task.agent_type),
        text: None,
        error_code: None,
        // Bare baseline; `get_task_status` upgrades this to a two-line
        // "Running.\nLatest sub-agent reply: …" when the child has live output.
        message: Some("Running.".to_string()),
        duration_ms: None,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
    .with_assistant(task.assistant.as_ref())
}

/// Appended to the status message of a task that was interrupted rather than
/// finished. A status read is where the delegating agent learns its work was
/// cut off; without the pointer it re-delegates from scratch instead of
/// resuming the child's session with everything it had already done.
const RESUME_HINT: &str = "Interrupted, not finished: resume_delegation with this task_id \
continues it in its own session, prior work intact.";

/// `message` with [`RESUME_HINT`] on its own line.
fn with_resume_hint(message: Option<&str>) -> String {
    match message.filter(|m| !m.is_empty()) {
        Some(m) => format!("{m}\n{RESUME_HINT}"),
        None => RESUME_HINT.to_string(),
    }
}

/// Status report from a cached completed result.
fn completed_report(task_id: &str, c: &CompletedTask) -> DelegationTaskReport {
    let message = if c.status == TaskStatus::Canceled {
        Some(with_resume_hint(c.message.as_deref()))
    } else {
        c.message.clone()
    };
    DelegationTaskReport {
        task_id: Some(task_id.to_string()),
        status: c.status,
        child_conversation_id: Some(c.child_conversation_id),
        agent_type: Some(c.agent_type),
        text: c.text.clone(),
        error_code: c.error_code.clone(),
        message,
        duration_ms: Some(c.duration_ms),
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: c.progress.clone(),
    }
    .with_assistant(c.assistant.as_ref())
}

/// Status report when a task id isn't known to the caller (never existed,
/// owned by a different parent, or evicted with no DB record).
fn unknown_report(task_id: &str) -> DelegationTaskReport {
    DelegationTaskReport {
        task_id: Some(task_id.to_string()),
        status: TaskStatus::Unknown,
        child_conversation_id: None,
        agent_type: None,
        text: None,
        error_code: None,
        message: Some(
            "Unknown task id — it never existed, isn't owned by this session, \
             or its result was evicted with no stored record."
                .to_string(),
        ),
        duration_ms: None,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
}

/// Said of a task that failed by its row alone, which doesn't tell a turn that
/// ended badly from one that was cut off.
const FAILED_HINT: &str = "It failed or was cut off before it was done: resume_delegation with \
this task_id continues it in its own session, prior work intact.";

/// Status report recovered from the DB after the in-memory result was evicted.
/// Carries status only — the full output lives in the child session.
///
/// `stranded`: the row says running but no connection drives the child — a
/// crash left it mid-run, so it is reported as the interruption it is.
fn db_report(task_id: &str, rec: &ChildStatusRecord, stranded: bool) -> DelegationTaskReport {
    let message = if stranded {
        with_resume_hint(None)
    } else {
        let cached = format!(
            "Result no longer cached; open child session {} for the full output.",
            rec.child_conversation_id
        );
        match rec.status {
            TaskStatus::Canceled => with_resume_hint(Some(&cached)),
            TaskStatus::Failed => format!("{cached}\n{FAILED_HINT}"),
            _ => cached,
        }
    };
    DelegationTaskReport {
        task_id: Some(task_id.to_string()),
        status: rec.status,
        child_conversation_id: Some(rec.child_conversation_id),
        agent_type: Some(rec.agent_type),
        text: None,
        error_code: (rec.status == TaskStatus::Canceled).then(|| "canceled".to_string()),
        message: Some(message),
        duration_ms: None,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: None,
    }
    .with_assistant(rec.assistant.as_ref())
}

/// What [`DelegationBroker::claim_new_blocks`] decided for one status pass.
#[derive(Default)]
struct ClaimedBlocks {
    /// At least one blocking prompt is reportable now — the wait should return.
    any_claimed: bool,
    /// Earliest moment a currently-suppressed prompt becomes reportable again.
    /// Bounds how long an otherwise-unbounded park may sleep, so the
    /// resurface valve actually fires instead of waiting on a notify that will
    /// never come (a blocked child emits nothing further on its own).
    retry_at: Option<Instant>,
}

/// Per-id classification captured under the pending lock during a (possibly
/// batched) status query. The async resolution that can't run under the lock —
/// `attach_live_reply` (a different lock) for a running task, `status_from_db`
/// (a DB round-trip) for one not in memory — is deferred to `assemble_reports`
/// AFTER the lock is released, so a status query never nests the pending lock
/// inside another await. This is the same lock-ordering the single-task path
/// has always used; batching just captures it per id.
enum StatusClass {
    /// Terminal/owned-cached, or a cross-parent `unknown` — the report is final.
    Settled(DelegationTaskReport),
    /// Running and owned — the bare running snapshot plus its child connection
    /// id, so `assemble_reports` can attach the latest live reply out of lock.
    Running {
        report: DelegationTaskReport,
        child_connection_id: String,
        /// Its turn has ended ([`RunningTask::held`]).
        held: bool,
        /// Its reply so far, while the delegating agent hasn't had that.
        early_reply: Option<String>,
    },
    /// Neither running nor completed in memory — resolve via the DB fallback in
    /// `assemble_reports`. A not-in-memory id is, for wait purposes, already
    /// settled: it can never transition back to running, so a batch wait need
    /// not park on it (and must not hit the DB on every wake).
    NotInMemory,
}

/// Classify one task id against the in-memory maps while the pending lock is
/// held. Mirrors the single-task resolution order — completed cache (parent
/// scoped) → running set (parent scoped) → not-in-memory — and yields a
/// cross-parent hit as `unknown` so a task owned by another parent never leaks.
fn classify_locked(inner: &PendingInner, parent_connection_id: &str, task_id: &str) -> StatusClass {
    if let Some(c) = inner.completed.get(task_id) {
        if c.parent_connection_id == parent_connection_id {
            return StatusClass::Settled(completed_report(task_id, c));
        }
        return StatusClass::Settled(unknown_report(task_id));
    }
    match inner.running.get(task_id) {
        Some(r) if r.parent_connection_id == parent_connection_id => StatusClass::Running {
            report: running_report(task_id, r),
            child_connection_id: r.child_connection_id.clone(),
            held: r.held.is_some(),
            early_reply: r
                .held
                .as_ref()
                .filter(|held| held.told.is_none())
                .map(HeldTurn::reply_so_far),
        },
        Some(_) => StatusClass::Settled(unknown_report(task_id)),
        None => StatusClass::NotInMemory,
    }
}

/// The early replies the reports on `classes` tell, each with its task. A child
/// that is parked on the user is reported as that, and keeps its reply.
fn early_replies(
    task_ids: &[String],
    classes: &[StatusClass],
    blocked: &[Option<BlockedOn>],
) -> Vec<(String, String)> {
    task_ids
        .iter()
        .zip(classes)
        .zip(blocked)
        .filter_map(|((id, class), blocked)| match class {
            StatusClass::Running {
                early_reply: Some(reply),
                ..
            } if blocked.is_none() => Some((id.clone(), reply.clone())),
            _ => None,
        })
        .collect()
}

/// Map a terminal [`DelegationTaskReport`] back to a [`DelegationOutcome`] for
/// the test-only `handle_request` shim (so pre-async tests keep asserting on
/// the old outcome shape).
#[cfg(any(test, feature = "test-utils"))]
fn report_to_outcome(report: &DelegationTaskReport) -> DelegationOutcome {
    match report.status {
        TaskStatus::Completed => DelegationOutcome::Ok(DelegationSuccess {
            text: report.text.clone().unwrap_or_default(),
            child_conversation_id: report.child_conversation_id.unwrap_or(0),
            child_agent_type: report.agent_type.unwrap_or(AgentType::ClaudeCode),
            turn_count: 1,
            duration_ms: report.duration_ms.unwrap_or(0),
            token_usage: None,
        }),
        // Running never reaches here (the shim loops until terminal); the other
        // states all project onto Err.
        _ => DelegationOutcome::Err {
            code: report
                .error_code
                .clone()
                .unwrap_or_else(|| "canceled".to_string()),
            // The resume pointer is for the delegating agent, not part of
            // the outcome this shim stands in for.
            message: report
                .message
                .as_deref()
                .map(|m| m.strip_suffix(RESUME_HINT).map_or(m, |m| m.trim_end_matches('\n')))
                .unwrap_or_default()
                .to_string(),
            child_conversation_id: report.child_conversation_id,
        },
    }
}

/// Build the `Canceled { reason }` string for a child that ended without a
/// clean `TurnComplete`, optionally stitching in the terminal `Error` detail.
/// Shared by `cancel_by_child_connection` and `handle_request`'s early-terminal
/// pickup so both surface the same wording.
fn child_canceled_reason(terminal_error: Option<&str>) -> String {
    match terminal_error {
        Some(detail) if !detail.trim().is_empty() => {
            format!("child session ended without TurnComplete: {detail}")
        }
        _ => "child session ended without TurnComplete".to_string(),
    }
}

/// Set of MCP-side `external_handle` tokens for which the companion
/// already received `notifications/cancelled` BEFORE the matching
/// `handle_request` reached the pending-registration phase. Without
/// this pre-cancel buffer, a fast cancel that lands during the
/// pre-check / spawn window would find no entry in `pending`, drop
/// silently, and let the broker proceed to spawn a child the caller
/// no longer wants. `handle_request` consults this set both at entry
/// (so we never even spawn) and immediately after parking the pending
/// entry (so a cancel landing mid-spawn still wins).
///
/// Capped at [`PRE_CANCELED_CAP`] so a misbehaving MCP client (or a
/// pathological cancel-for-unknown-id storm) can't grow the set
/// without bound. Eviction is FIFO via the parallel `order` deque,
/// which is fine because pre-cancels only matter for the short window
/// between the cancel and the late-arriving `handle_request`.
#[derive(Default)]
struct PreCanceledHandles {
    inner: Mutex<PreCanceledState>,
}

#[derive(Default)]
struct PreCanceledState {
    set: HashSet<String>,
    order: VecDeque<String>,
}

const PRE_CANCELED_CAP: usize = 256;

/// Per-parent tracking of `tool_call_id`s that the ACP lifecycle
/// observed firing `delegate_to_agent`. MCP clients (Codex, Claude
/// Code) generally do NOT populate `_meta.tool_use_id` when invoking
/// an MCP tool, so the broker can't read the LLM-issued
/// `tool_use_id` from the wire — we capture it from the parallel ACP
/// `tool_call` event stream instead.
///
/// Each bucket holds two FIFOs under the SAME mutex:
///
/// * `pending` — ids the lifecycle has registered but the matching
///   broker round-trip has not yet claimed. UNKEYED entries are subject
///   to [`PENDING_TOOL_CALL_TTL`] eviction so an anonymous ACP id whose
///   MCP round-trip never arrives can't linger and FIFO-mis-bind a later
///   delegation. KEYED entries carry no count cap: they are drained only
///   by their exact-match claim, by terminal tombstoning
///   (`tombstone_pending_tool_call`), or by per-parent teardown — because
///   the host may serialize a delegation's round-trip arbitrarily far
///   behind earlier long-running ones, so a count cap would drop a
///   still-pending keyed id and orphan its card.
/// * `consumed` — ids that were already claimed by a prior
///   round-trip, or terminal-tombstoned (`tombstone_pending_tool_call`).
///   NEITHER subject to TTL eviction NOR to a per-bucket
///   cap: a delegated child agent may run for minutes to hours, and
///   the host can re-emit the same `tool_call` (e.g. as a `completed`
///   status flip) at the end of that run, so the consumed memory
///   must outlast the entire parent-side tool call lifetime. It is
///   scoped to the parent connection's lifetime instead, cleared by
///   `drop_pending_tool_calls_for_parent` on disconnect. The growth
///   is bounded by how many entries ever register for the parent:
///   `delegate_to_agent` calls (typically tens at most) plus, on
///   Cursor connections, one identity-less "MCP: tool" candidate per
///   MCP call the session makes (see `acp::lifecycle`'s
///   `CURSOR_IDENTITYLESS_MCP_TITLE` registration) — with each
///   `(String, Instant)` entry costing well under 100 bytes, an
///   unbounded set stays comfortable for realistic sessions without
///   OOM risk in the typical operating envelope.
///
/// Co-locating the two halves under one lock makes the
/// claim → mark-consumed pair atomic. A host re-emit racing with the
/// claim cannot observe an empty pending queue AND a consumed memory
/// that does not yet remember the id; consequently it cannot inject
/// a stale duplicate that would mis-bind the next delegation.
#[derive(Default)]
struct ToolCallTracker {
    inner: Mutex<HashMap<String, ToolCallTrackerBucket>>,
}

/// The arguments that uniquely identify a `delegate_to_agent` invocation,
/// used to correlate a parent-side ACP `tool_call` to the matching MCP
/// `tools/call` round-trip. All three fields are values the LLM passed
/// identically to both wire paths, so the triple is the deterministic key
/// when a parent fires several `delegate_to_agent` calls in parallel —
/// matching on `task` alone would swap two calls targeting different agents
/// with the same task, and adding `agent_type` alone would still swap two
/// same-agent/same-task calls aimed at different directories (e.g. "run
/// tests" against `/repo-a` vs `/repo-b`).
///
/// `working_dir` here is the value the LLM EXPLICITLY passed (`None` when
/// omitted), NOT the listener-defaulted spawn directory: the listener
/// defaults a missing MCP `working_dir` to the parent's launch dir, but the
/// ACP `raw_input` omits it then too, so keying on the explicit value keeps
/// both sides symmetric (`None == None`) for the common omitted case while
/// still distinguishing two calls that name different directories.
///
/// The first part is the call's TARGET as its arguments name it — an agent, or
/// an assistant by id (see [`delegation_target_from_args`]). For an assistant
/// call the `agent_type` argument means nothing (the assistant picks the agent)
/// and a host may fill it with anything, so it must not take part in the key.
///
/// [`delegation_target_from_args`]: crate::acp::delegation::types::delegation_target_from_args
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationMatchKey {
    pub target: crate::acp::delegation::types::DelegationTarget,
    pub task: String,
    pub working_dir: Option<String>,
}

/// One captured parent-side `delegate_to_agent` tool_call awaiting its
/// matching MCP round-trip.
struct PendingToolCall {
    tool_call_id: String,
    /// The `(agent_type, task, working_dir)` correlation key parsed from the ACP
    /// tool_call's `raw_input`. Matched against the MCP round-trip's own
    /// key so parallel `delegate_to_agent` calls each bind to their own
    /// `tool_call_id` regardless of arrival order — pure arrival-order FIFO
    /// can mis-assign them (or, when one MCP round-trip out-races the
    /// matching ACP event, orphan to a synthetic id). `None` when the host
    /// shipped no parseable `raw_input` at ToolCall time; such entries are
    /// claimable ONLY via the post-budget FIFO fallback
    /// (`take_pending_tool_call`), never the in-loop key-match path.
    match_key: Option<DelegationMatchKey>,
    /// True when the entry came from an identity-less MCP announcement
    /// (Cursor's `"MCP: tool"` + empty input — see
    /// `lifecycle::CURSOR_IDENTITYLESS_MCP_TITLE`). Such an id belongs to
    /// *some* codeg-mcp call whose identity only the companion round-trip can
    /// reveal, so it is additionally claimable by
    /// [`DelegationBroker::rewrite_identityless_tool_call`] (the
    /// `get_delegation_status` / `cancel_delegation` call-time rename), and a
    /// `delegate_to_agent` claim that lands on one triggers the identity
    /// write. Plain unkeyed entries (a delegation invocation whose args were
    /// unparseable) keep `false` and are never renamed.
    identityless: bool,
    registered_at: Instant,
}

#[derive(Default)]
struct ToolCallTrackerBucket {
    pending: VecDeque<PendingToolCall>,
    consumed: VecDeque<(String, Instant)>,
    /// Sticky "this parent has EVER announced an identity-less MCP call" flag.
    /// Gates [`DelegationBroker::rewrite_identityless_tool_call`]'s poll: on
    /// hosts that ship real identities (Claude/Codex/…) no identity-less
    /// entry ever registers, the flag stays `false`, and every status/cancel
    /// round-trip skips the rename at zero cost instead of burning the poll
    /// budget. Never cleared on claim — only with the bucket on teardown.
    identityless_seen: bool,
}

/// Maximum age before a `pending` entry is discarded as stale — but ONLY for
/// UNKEYED entries (anonymous, arrival-order correlated). KEYED entries are
/// retained regardless of age: each is claimed solely by an exact key match,
/// so it can't mis-bind a later delegation, and its MCP round-trip may be
/// serialized arbitrarily far behind earlier long-running delegations (Claude
/// Code runs parallel `delegate_to_agent` calls one-at-a-time — observed gap
/// 77 s). See the retain block in `take_matching_tool_call_at`.
/// 60 s comfortably covers the ACP→MCP race for the unkeyed case (<5 ms
/// typical) while still GC'ing a forgotten anonymous id before it can
/// FIFO-mis-bind a subsequent unkeyed delegation.
///
/// The `consumed` side has no TTL — see [`ToolCallTrackerBucket`] — because
/// long-running delegations can re-emit the parent-side `tool_call` well past
/// this window.
const PENDING_TOOL_CALL_TTL: Duration = Duration::from_secs(60);

/// Poll cadence and budget used by `claim_pending_tool_call_with_brief_wait`
/// to correlate an MCP `delegate_to_agent` round-trip to its parent-side
/// ACP `tool_call_id`. The exact-match path returns instantly; this budget is
/// spent while waiting for THIS delegation's own `tool_call` to register (or to
/// backfill its key onto an already-registered entry) so we bind by exact match
/// instead of stealing a parallel sibling's id, or while no claimable id has
/// arrived yet. Unkeyed entries are never claimed in-loop — arrival-order FIFO
/// is deferred to the post-budget last resort, which runs only after the caller
/// has waited the full budget (the correct clock for "this delegation has no
/// key coming"), so a round-trip can't grab a sibling's not-yet-keyed id
/// mid-race.
///
/// 200 × 10 ms = 2 s. This budget only matters when the MCP round-trip
/// out-races its own ACP `tool_call` registration — i.e. the `tools/call`
/// reaches the broker before the in-process `session/update(tool_call)` (and
/// any slightly-later `ToolCallUpdate` carrying the `agent_type`/`task` args)
/// has registered the key. That race is sub-5ms locally; the headroom covers
/// busier hosts and split arg streaming. The wait is invisible in the happy
/// path (it returns the instant the key matches) and negligible against the
/// multi-second-to-minutes child run it precedes.
///
/// NOTE: the budget is NOT what protects a *serialized* second delegation
/// whose round-trip lands many seconds after its tool_call registered (Claude
/// Code runs parallel `delegate_to_agent` calls one-at-a-time, so the 2nd may
/// arrive minutes later). That id is already registered and waiting — the
/// thing that used to orphan it was age-eviction, now fixed by retaining keyed
/// entries indefinitely (see `take_matching_tool_call_at`'s retain
/// block). A host that emits no observable ACP `tool_call` at all still falls
/// through to the synthetic id after the budget, exactly as before.
const CLAIM_POLL_INTERVAL: Duration = Duration::from_millis(10);
const CLAIM_POLL_ATTEMPTS: usize = 200;

/// Poll budget for the status/cancel call-time rename
/// ([`DelegationBroker::rewrite_identityless_tool_call`]): 30 × 10 ms = 300 ms.
/// Much shorter than the delegate claim budget because the rename is
/// best-effort (a miss falls back to the completion-time result sniff) and the
/// poll delays the status snapshot the LLM is waiting on. It only has to
/// absorb the in-process ordering race between the ACP announcement landing in
/// the lifecycle dispatcher and the companion's UDS round-trip reaching the
/// listener — sub-5 ms in practice; the sticky `identityless_seen` gate keeps
/// hosts that never announce identity-less calls at zero cost.
const IDENTITYLESS_RENAME_POLL_ATTEMPTS: usize = 30;

/// The broker is intentionally `Clone` (cheap — only `Arc`s inside) so
/// listener/handler code can hand copies to spawned tasks without lifetime
/// gymnastics.
#[derive(Clone)]
pub struct DelegationBroker {
    spawner: Arc<dyn ConnectionSpawner>,
    depth_lookup: Arc<dyn ConversationDepthLookup>,
    /// Writer for `meta["codeg.delegation"]` on the parent's active
    /// `delegate_to_agent` ToolCallState. Defaults to a no-op so tests
    /// that aren't exercising the meta lifecycle don't need to wire
    /// anything; production constructs the broker with the
    /// `ConnectionManagerMetaWriter` via `with_writers`.
    meta_writer: Arc<dyn DelegationMetaWriter>,
    /// Emitter for `AcpEvent::DelegationCompleted` against the parent
    /// connection's event stream. Same Noop/Mock/Production scheme as
    /// the meta writer — production wires `ConnectionManagerEventEmitter`
    /// via `with_writers`; tests that don't observe the event lifecycle
    /// take the default Noop.
    event_emitter: Arc<dyn DelegationEventEmitter>,
    /// DB fallback for `get_delegation_status` / `cancel_delegation` once a
    /// task's result aged out of the in-memory completed-cache. Defaults to a
    /// no-op ("unknown"); production wires `DbChildStatusLookup` via
    /// `with_status_lookup`.
    status_lookup: Arc<dyn ChildStatusLookup>,
    /// Peeks a still-running child's live session for a one-line progress hint,
    /// used to enrich `get_delegation_status`'s running report. Defaults to a
    /// no-op ("no hint"); production wires `ConnectionManagerLiveReplyLookup` via
    /// `with_live_reply_lookup`.
    live_reply_lookup: Arc<dyn ChildLiveReplyLookup>,
    /// Resolves the assistant a call names, at call time. Defaults to "no
    /// assistants"; production wires `DbAssistantLookup` via
    /// `with_assistants`.
    assistants: Arc<dyn AssistantLookup>,
    pending: Arc<PendingCalls>,
    tool_calls: Arc<ToolCallTracker>,
    pre_canceled_handles: Arc<PreCanceledHandles>,
    config: Arc<Mutex<DelegationConfig>>,
    /// Woken after every terminal `record_completed` so a `get_delegation_status`
    /// long-poll wakes the instant its task finishes instead of busy-polling.
    result_notify: Arc<Notify>,
    /// How long an already-reported blocking prompt stays suppressed —
    /// [`BLOCK_RESURFACE_INTERVAL`] in production. A field only so tests can
    /// shrink it; nothing outside tests ever sets it.
    block_resurface: Duration,
}

impl DelegationBroker {
    pub fn new(
        spawner: Arc<dyn ConnectionSpawner>,
        depth_lookup: Arc<dyn ConversationDepthLookup>,
    ) -> Self {
        Self::with_writers(
            spawner,
            depth_lookup,
            Arc::new(NoopMetaWriter) as Arc<dyn DelegationMetaWriter>,
            Arc::new(NoopEventEmitter) as Arc<dyn DelegationEventEmitter>,
        )
    }

    /// Test-only constructor that injects a meta writer but keeps the
    /// default Noop event emitter. Retained so existing meta-focused
    /// tests don't have to mention the emitter parameter. New callsites
    /// (and production wiring) should prefer `with_writers`.
    pub fn with_meta_writer(
        spawner: Arc<dyn ConnectionSpawner>,
        depth_lookup: Arc<dyn ConversationDepthLookup>,
        meta_writer: Arc<dyn DelegationMetaWriter>,
    ) -> Self {
        Self::with_writers(
            spawner,
            depth_lookup,
            meta_writer,
            Arc::new(NoopEventEmitter) as Arc<dyn DelegationEventEmitter>,
        )
    }

    /// Production-grade constructor wiring the broker to both a real
    /// meta writer (`ConnectionManagerMetaWriter`) AND an event emitter
    /// (`ConnectionManagerEventEmitter`). Tests that observe the full
    /// lifecycle (meta writes + DelegationCompleted emits) should use
    /// this with `MockMetaWriter` + `MockEventEmitter`.
    pub fn with_writers(
        spawner: Arc<dyn ConnectionSpawner>,
        depth_lookup: Arc<dyn ConversationDepthLookup>,
        meta_writer: Arc<dyn DelegationMetaWriter>,
        event_emitter: Arc<dyn DelegationEventEmitter>,
    ) -> Self {
        Self {
            spawner,
            depth_lookup,
            meta_writer,
            event_emitter,
            status_lookup: Arc::new(NoopChildStatusLookup),
            live_reply_lookup: Arc::new(NoopChildLiveReplyLookup),
            assistants: Arc::new(NoAssistants),
            pending: Arc::new(PendingCalls::default()),
            tool_calls: Arc::new(ToolCallTracker::default()),
            pre_canceled_handles: Arc::new(PreCanceledHandles::default()),
            config: Arc::new(Mutex::new(DelegationConfig::default())),
            result_notify: Arc::new(Notify::new()),
            block_resurface: BLOCK_RESURFACE_INTERVAL,
        }
    }

    /// Replace the DB status fallback used by `get_delegation_status` /
    /// `cancel_delegation` for tasks evicted from the in-memory completed-cache.
    /// Builder-style so the production wiring can layer it onto `with_writers`
    /// without growing that constructor's arity, and tests can opt in.
    pub fn with_status_lookup(mut self, status_lookup: Arc<dyn ChildStatusLookup>) -> Self {
        self.status_lookup = status_lookup;
        self
    }

    /// Replace the live-reply lookup used to enrich `get_delegation_status`'s
    /// running report with the child's latest one-line progress. Builder-style,
    /// layered onto `with_writers` by the production wiring; tests opt in with a
    /// `MockChildLiveReplyLookup`.
    pub fn with_live_reply_lookup(
        mut self,
        live_reply_lookup: Arc<dyn ChildLiveReplyLookup>,
    ) -> Self {
        self.live_reply_lookup = live_reply_lookup;
        self
    }

    /// Replace the assistant lookup (default: no assistants). Builder-style,
    /// like `with_status_lookup`.
    pub fn with_assistants(mut self, assistants: Arc<dyn AssistantLookup>) -> Self {
        self.assistants = assistants;
        self
    }

    /// The added instances (`kind@slug`) a session's `delegate_to_agent` may
    /// name, read at its launch: enabled, used automatically, not deleted, of a
    /// kind that is not in `disabled_wire_slugs` (see
    /// `instances::delegate_instance_targets`).
    pub async fn delegate_instance_targets(&self, disabled_wire_slugs: &[String]) -> Vec<String> {
        self.status_lookup
            .delegate_instance_targets(disabled_wire_slugs)
            .await
    }

    /// The assistant a `delegate_to_agent` call may run as — with what its
    /// work runs on — read now, never frozen at session launch:
    /// by its uid (`bot`), or by the collaboration settings' assistant an old
    /// link names (`assistant_id`).
    pub async fn resolve_bot(&self, uid: &str) -> Option<(AgentPick, DelegationAssistant)> {
        self.assistants
            .by_uid(uid)
            .await
            .map(|a| (a.pick(), a.into()))
    }

    pub async fn resolve_legacy_assistant(
        &self,
        legacy_id: i32,
    ) -> Option<(AgentPick, DelegationAssistant)> {
        self.assistants
            .by_legacy_id(legacy_id)
            .await
            .map(|a| (a.pick(), a.into()))
    }

    /// Every assistant a delegation may run as right now, for the companion's
    /// schema roster and the not-found refusal.
    pub async fn assistant_roster(&self) -> Vec<AssistantRosterEntry> {
        self.assistants
            .roster()
            .await
            .iter()
            .map(AssistantRosterEntry::from)
            .collect()
    }

    /// Shrink [`BLOCK_RESURFACE_INTERVAL`] so a test can observe the
    /// delivery-failure valve without waiting minutes. Test-only by
    /// construction — production always keeps the constant.
    #[cfg(test)]
    fn with_block_resurface(mut self, interval: Duration) -> Self {
        self.block_resurface = interval;
        self
    }

    /// Record a parent ACP `tool_call_id` whose title indicates the LLM is
    /// invoking `delegate_to_agent`. The next broker round-trip from the
    /// same `parent_connection_id` will claim this id as its
    /// `parent_tool_use_id`. Bounded FIFO per connection.
    ///
    /// Two-tier dedupe against host re-emits of `sessionUpdate(tool_call)`
    /// (some hosts use the non-update variant to ship status flips and
    /// late-arriving `raw_input` chunks):
    ///
    /// 1. **In-queue**: if the id is still waiting to be claimed, drop
    ///    the re-emit — the first push will be consumed by the matching
    ///    MCP round-trip.
    /// 2. **Recently consumed**: if the id was already claimed for an
    ///    earlier delegation on the same parent, drop the re-emit —
    ///    otherwise it would sit in the queue as a stale id and mis-
    ///    bind the **next** delegation's MCP round-trip. The consumed
    ///    memory persists for the parent connection's lifetime (no
    ///    TTL, no cap) so a host re-emit at terminal status flip is
    ///    still rejected even if the delegation ran for hours.
    pub async fn register_pending_tool_call(
        &self,
        parent_connection_id: &str,
        tool_call_id: String,
    ) {
        self.register_pending_tool_call_with_key_at(
            parent_connection_id,
            tool_call_id,
            None,
            false,
            Instant::now(),
        )
        .await;
    }

    /// Register an id announced with NO identity at all — Cursor's
    /// `"MCP: tool"` + empty-input shape, where the wire never reveals which
    /// MCP tool the call is. The entry is unkeyed (claimable by the
    /// post-budget FIFO fallback, exactly like a keyless delegation
    /// invocation) and additionally marked `identityless`, which (a) makes it
    /// claimable by the status/cancel call-time rename
    /// ([`Self::rewrite_identityless_tool_call`]) and (b) triggers the
    /// identity write when a `delegate_to_agent` claim lands on it.
    pub async fn register_identityless_tool_call(
        &self,
        parent_connection_id: &str,
        tool_call_id: String,
    ) {
        self.register_pending_tool_call_with_key_at(
            parent_connection_id,
            tool_call_id,
            None,
            true,
            Instant::now(),
        )
        .await;
    }

    /// `register_pending_tool_call` that also records the
    /// `(agent_type, task, working_dir)` correlation key parsed from the
    /// tool_call's `raw_input`. The key lets
    /// the broker bind this id to its matching MCP round-trip deterministically
    /// for parallel `delegate_to_agent` calls that pure arrival-order FIFO can
    /// mis-assign. Production registration (from the ACP lifecycle dispatcher)
    /// goes through here.
    pub async fn register_pending_tool_call_with_key(
        &self,
        parent_connection_id: &str,
        tool_call_id: String,
        match_key: Option<DelegationMatchKey>,
    ) {
        self.register_pending_tool_call_with_key_at(
            parent_connection_id,
            tool_call_id,
            match_key,
            false,
            Instant::now(),
        )
        .await;
    }

    /// Core registration. Holds the [`ToolCallTracker`] mutex across both
    /// dedupe tiers AND the push so no concurrent `take` can split the
    /// "queue empty + not yet recorded as consumed" window where a host
    /// re-emit could otherwise inject a stale duplicate.
    ///
    /// Two-tier dedupe against host re-emits of `sessionUpdate(tool_call)`
    /// (some hosts use the non-update variant to ship status flips and
    /// late-arriving `raw_input` chunks):
    ///
    /// 1. **Recently consumed**: if the id was already claimed for an
    ///    earlier delegation on the same parent, drop the re-emit —
    ///    otherwise it would sit in the queue as a stale id and mis-bind
    ///    the **next** delegation's MCP round-trip. The consumed memory
    ///    persists for the parent connection's lifetime (no TTL, no cap)
    ///    so a host re-emit at terminal status flip is still rejected
    ///    even if the delegation ran for hours.
    /// 2. **In-queue**: if the id is still waiting to be claimed, drop the
    ///    re-emit rather than push a duplicate — EXCEPT we backfill the
    ///    `match_key` onto an entry registered without one. This is the common
    ///    case for hosts that emit an arg-less initial `ToolCall` and ship the
    ///    `agent_type`/`task` arguments on a following `ToolCallUpdate`: the
    ///    lifecycle dispatcher registers BOTH variants (see
    ///    `register_delegation_tool_call_from_event`), so the first call lands
    ///    here unkeyed and the later update re-enters and back-fills the key.
    ///    Keying the entry this way is what lets it survive past the unkeyed
    ///    GC TTL (see `take_matching_tool_call_at`'s retain block).
    async fn register_pending_tool_call_with_key_at(
        &self,
        parent_connection_id: &str,
        tool_call_id: String,
        match_key: Option<DelegationMatchKey>,
        identityless: bool,
        now: Instant,
    ) {
        let mut map = self.tool_calls.inner.lock().await;
        let bucket = map.entry(parent_connection_id.to_string()).or_default();
        if identityless {
            bucket.identityless_seen = true;
        }
        // Tier 1: recently consumed. No TTL — the consumed memory must
        // outlast the entire parent-side tool call lifetime (minutes
        // to hours) so a host re-emit at terminal status flip is
        // still rejected. See `ToolCallTrackerBucket` docs.
        if bucket.consumed.iter().any(|(id, _)| id == &tool_call_id) {
            tracing::info!(target: "codeg_lib::acp::delegation::broker", 
                "[delegation] dropping ACP tool_call_id={tool_call_id} on conn={parent_connection_id} (already consumed by an earlier delegation)"
            );
            return;
        }
        // Tier 2: in-queue. A re-emit of an already-queued id: adopt the
        // LATEST parseable key rather than only back-filling a missing one.
        // Hosts stream `raw_input` incrementally and the MCP side keys on the
        // FINAL arguments, so a later `ToolCallUpdate` that completes the key
        // (e.g. adds an explicit `working_dir` the first parse lacked) must
        // REPLACE the earlier `(agent, task, None)` key — otherwise the MCP
        // claim keys on `(agent, task, Some(dir))`, fails to match the stale
        // `None`, refuses the keyed fallback, and orphans to a synthetic id
        // (the very dead-card failure this whole change fixes). An arg-less or
        // identical re-emit changes nothing and is dropped as a duplicate.
        if let Some(existing) = bucket
            .pending
            .iter_mut()
            .find(|p| p.tool_call_id == tool_call_id)
        {
            match match_key {
                Some(key) if existing.match_key.as_ref() != Some(&key) => {
                    existing.match_key = Some(key);
                }
                _ => {
                    tracing::info!(target: "codeg_lib::acp::delegation::broker", 
                        "[delegation] dropping duplicate ACP tool_call_id={tool_call_id} on conn={parent_connection_id}"
                    );
                }
            }
            return;
        }
        bucket.pending.push_back(PendingToolCall {
            tool_call_id,
            match_key,
            identityless,
            registered_at: now,
        });
    }

    /// Pop the oldest pending `tool_call_id` for the given parent, if any.
    /// Skips entries older than [`PENDING_TOOL_CALL_TTL`] so an ACP id whose
    /// matching MCP round-trip never arrived cannot mis-bind a later
    /// delegation. Mutates the queue in-place; the bucket is removed once
    /// drained.
    pub async fn take_pending_tool_call(&self, parent_connection_id: &str) -> Option<String> {
        self.take_pending_tool_call_at(parent_connection_id, Instant::now())
            .await
            .map(|(id, _)| id)
    }

    /// `take_pending_tool_call` with an injected "as of" instant. The
    /// public entry point pins it to `Instant::now()`; tests can supply
    /// a future instant to exercise TTL eviction without sleeping past
    /// [`PENDING_TOOL_CALL_TTL`].
    ///
    /// Anonymous claim: returns the oldest *unkeyed* pending id (plus its
    /// `identityless` mark, so the delegate-claim path knows to restore the
    /// call's identity), GC'ing stale unkeyed entries along the way. KEYED
    /// entries are stepped over and left in place — they're reserved for
    /// their exact-key-match round-trip and must never be handed out by this
    /// arrival-order path (doing so would steal an in-flight delegation's
    /// id). Returns `None` when no unkeyed entry is claimable, even if keyed
    /// entries remain.
    async fn take_pending_tool_call_at(
        &self,
        parent_connection_id: &str,
        now: Instant,
    ) -> Option<(String, bool)> {
        self.take_unkeyed_tool_call_at(parent_connection_id, now, false)
            .await
    }

    /// Claim the oldest pending entry that was registered as IDENTITY-LESS
    /// (Cursor's `"MCP: tool"` announcements) — used by the status/cancel
    /// call-time rename. Unlike `take_pending_tool_call_at` this NEVER hands
    /// out a plain unkeyed entry: that one is a delegation invocation whose
    /// args merely didn't parse, and renaming it to a status tool would
    /// mislabel a real delegate card.
    async fn take_identityless_tool_call(&self, parent_connection_id: &str) -> Option<String> {
        self.take_unkeyed_tool_call_at(parent_connection_id, Instant::now(), true)
            .await
            .map(|(id, _)| id)
    }

    /// Shared FIFO claim over unkeyed entries. `identityless_only` restricts
    /// eligibility to entries carrying the identity-less mark; keyed entries
    /// are always stepped over (reserved for their exact-key-match
    /// round-trip), and stale unkeyed entries are GC'd along the way
    /// regardless of the filter so the queue stays bounded from either
    /// caller.
    async fn take_unkeyed_tool_call_at(
        &self,
        parent_connection_id: &str,
        now: Instant,
        identityless_only: bool,
    ) -> Option<(String, bool)> {
        let mut map = self.tool_calls.inner.lock().await;
        let bucket = map.get_mut(parent_connection_id)?;
        // Anonymous claim (post-budget last resort + legacy single-delegation
        // path): only UNKEYED entries are eligible. A keyed entry identifies a
        // specific in-flight delegation and is claimable ONLY by its
        // exact-key-match round-trip; grabbing it here would steal that
        // delegation's id and make IT the dead card. Walk oldest→newest,
        // GC'ing stale unkeyed entries and stepping over keyed ones, until we
        // find the oldest fresh eligible id. When only keyed siblings remain we
        // return `None` — the delegate caller then mints a synthetic id rather
        // than mis-binding a sibling.
        let mut claimed: Option<(String, bool)> = None;
        let mut idx = 0;
        while idx < bucket.pending.len() {
            if bucket.pending[idx].match_key.is_some() {
                idx += 1; // keyed: leave it for its exact-match round-trip
                continue;
            }
            if now.duration_since(bucket.pending[idx].registered_at) > PENDING_TOOL_CALL_TTL {
                if let Some(stale) = bucket.pending.remove(idx) {
                    let age_secs = now.duration_since(stale.registered_at).as_secs();
                    tracing::info!(target: "codeg_lib::acp::delegation::broker", 
                        "[delegation] evicting stale UNKEYED ACP tool_call_id={} (age={age_secs}s) on conn={parent_connection_id}",
                        stale.tool_call_id
                    );
                }
                // `remove` shifted later entries left into `idx`; re-check it.
                continue;
            }
            if identityless_only && !bucket.pending[idx].identityless {
                idx += 1; // plain unkeyed: reserved for the delegate FIFO path
                continue;
            }
            claimed = bucket
                .pending
                .remove(idx)
                .map(|p| (p.tool_call_id, p.identityless));
            break;
        }
        // Same mutex span: record the claim into the consumed memory so
        // a concurrent re-register cannot observe "pending empty AND
        // consumed missing" and inject a stale duplicate. Consumed
        // entries persist for the whole parent connection lifetime
        // (no TTL, no cap — see `ToolCallTrackerBucket`) and are only
        // released when the parent disconnects.
        if let Some((id, _)) = &claimed {
            bucket.consumed.push_back((id.clone(), now));
        }
        if bucket.pending.is_empty() && bucket.consumed.is_empty() && !bucket.identityless_seen {
            map.remove(parent_connection_id);
        }
        claimed
    }

    /// Whether this parent has EVER registered an identity-less candidate —
    /// the zero-cost gate for [`Self::rewrite_identityless_tool_call`]'s poll.
    async fn has_seen_identityless_tool_calls(&self, parent_connection_id: &str) -> bool {
        self.tool_calls
            .inner
            .lock()
            .await
            .get(parent_connection_id)
            .is_some_and(|b| b.identityless_seen)
    }

    /// Restore the identity of a pending identity-less MCP tool call at
    /// companion round-trip time: claim the oldest such candidate for this
    /// parent and rewrite its live `title` + `raw_input` to the actual
    /// codeg-mcp tool (`get_delegation_status` / `cancel_delegation`) with
    /// its real arguments — flipping the card from the generic "MCP: tool"
    /// WHILE the call runs, instead of only at the completion-time result
    /// sniff (which, for a `wait_ms`-blocked status long-poll, can be minutes
    /// away).
    ///
    /// Best-effort by design: on hosts that ship real identities the sticky
    /// `identityless_seen` gate skips everything at zero cost; on an
    /// identity-less host whose announcement hasn't registered yet, a short
    /// bounded poll (well under the ACP-vs-companion race in practice)
    /// absorbs the ordering, and a miss simply leaves the rename to the
    /// completion sniff. Mis-pairing under PARALLEL identity-less calls in
    /// one burst is the same accepted arrival-order residual as the delegate
    /// FIFO fallback — Cursor executes tool calls sequentially, so announce
    /// order matches round-trip order in practice.
    pub async fn rewrite_identityless_tool_call(
        &self,
        parent_connection_id: &str,
        title: &str,
        raw_input: serde_json::Value,
    ) -> Option<String> {
        if !self
            .has_seen_identityless_tool_calls(parent_connection_id)
            .await
        {
            return None;
        }
        for attempt in 0..IDENTITYLESS_RENAME_POLL_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(CLAIM_POLL_INTERVAL).await;
            }
            if let Some(id) = self.take_identityless_tool_call(parent_connection_id).await {
                tracing::info!(target: "codeg_lib::acp::delegation::broker", 
                    "[delegation] renaming identity-less tool_call_id={id} on conn={parent_connection_id} to {title}"
                );
                self.meta_writer
                    .write_tool_call_identity(parent_connection_id, &id, title, raw_input)
                    .await;
                return Some(id);
            }
        }
        None
    }

    /// Claim the pending `tool_call_id` for `parent_connection_id` whose
    /// recorded key matches `key` (exact `(agent_type, task, working_dir)`
    /// match). This is the ONLY claim this method makes — it never hands out an
    /// unkeyed entry, because an unkeyed entry may belong to a *different*
    /// parallel delegation whose round-trip simply hasn't registered (or keyed)
    /// its `tool_call` yet, and claiming it by arrival order would steal that
    /// sibling's id. Returns `None` (so the caller keeps polling) whenever no
    /// entry's key matches — whether keyed siblings or only unkeyed entries are
    /// present.
    ///
    /// Arrival-order FIFO for genuinely keyless hosts is deferred to the
    /// post-budget last resort `take_pending_tool_call`, which runs only after
    /// the caller has waited its full budget (see
    /// `claim_pending_tool_call_with_brief_wait`) — the correct clock for "no
    /// key is coming", since a host can serialize a round-trip arbitrarily far
    /// behind its `tool_call` registration, so the entry's own age can never
    /// prove a key won't still arrive. Evicts stale *unkeyed* entries along the
    /// way; keyed entries are retained regardless of age (their round-trip may
    /// be serialized far behind earlier delegations — see the retain block) and
    /// an exact key match claims them at any age.
    pub async fn take_matching_tool_call(
        &self,
        parent_connection_id: &str,
        key: &DelegationMatchKey,
    ) -> Option<String> {
        self.take_matching_tool_call_at(parent_connection_id, key, Instant::now())
            .await
    }

    /// `take_matching_tool_call` with an injected "as of"
    /// instant for TTL tests.
    async fn take_matching_tool_call_at(
        &self,
        parent_connection_id: &str,
        key: &DelegationMatchKey,
        now: Instant,
    ) -> Option<String> {
        let mut map = self.tool_calls.inner.lock().await;
        let bucket = map.get_mut(parent_connection_id)?;

        // Evict every stale UNKEYED entry up front. The key-match scan below
        // ignores unkeyed entries anyway (they carry no key to match), but
        // GC'ing here keeps the queue bounded during the poll loop and
        // consistent with `take_pending_tool_call_at`'s view, so the
        // post-budget last resort never hands out an aged-out id. Mirrors that
        // TTL skip but covers entries at any position (not just the front).
        bucket.pending.retain(|p| {
            // Keyed entries are NEVER aged out. Each identifies one specific
            // `delegate_to_agent` invocation and is claimable ONLY by an exact
            // key match (never by FIFO — see below), so it cannot mis-bind a
            // different delegation no matter how old it gets. And it MUST
            // survive until its MCP round-trip arrives, which the host may
            // serialize arbitrarily far behind earlier long-running
            // delegations: Claude Code runs parallel `delegate_to_agent` calls
            // SEQUENTIALLY, so the 2nd call's round-trip only fires after the
            // 1st child finishes. Observed in the wild — a 2nd delegation whose
            // tool_call registered, then waited 77s (past the old 60s TTL) for
            // its round-trip while the 1st ran; age-evicting it here orphaned
            // it to a synthetic id and left the parent card stuck on
            // "sub-agent running…". Only UNKEYED (anonymous, arrival-order
            // correlated) entries keep the age-based GC, since a stale one
            // could be mis-claimed via the FIFO path. Keyed memory stays bounded
            // by exact-match claim, terminal tombstoning, and
            // `drop_pending_tool_calls_for_parent` on connection teardown — not
            // by this TTL.
            if p.match_key.is_some() {
                return true;
            }
            let fresh = now.duration_since(p.registered_at) <= PENDING_TOOL_CALL_TTL;
            if !fresh {
                let age_secs = now.duration_since(p.registered_at).as_secs();
                tracing::info!(target: "codeg_lib::acp::delegation::broker", 
                    "[delegation] evicting stale UNKEYED ACP tool_call_id={} (age={age_secs}s) on conn={parent_connection_id}",
                    p.tool_call_id
                );
            }
            fresh
        });

        let claimed = if let Some(pos) = bucket
            .pending
            .iter()
            .position(|p| p.match_key.as_ref() == Some(key))
        {
            // Exact (agent_type, task) match: deterministic correlation
            // regardless of ACP-vs-MCP arrival order or how many delegations
            // are in flight.
            bucket.pending.remove(pos).map(|p| p.tool_call_id)
        } else {
            // No exact key match. We deliberately do NOT claim an unkeyed entry
            // here — not even the oldest, not even the only one. An unkeyed
            // pending entry may belong to a DIFFERENT parallel delegation whose
            // own round-trip hasn't yet registered (or keyed) its `tool_call`,
            // and claiming it by arrival order would steal that sibling's id —
            // the mis-bind this machinery exists to prevent.
            //
            // Crucially, the ENTRY's age is the wrong clock for "no key is
            // coming": a host can serialize a round-trip arbitrarily far behind
            // its `tool_call` registration (see the retain block / the
            // `keyed_entry_survives_past_ttl` case), so even an old lone unkeyed
            // entry can still be a sibling's. The CALLER's own wait is the right
            // clock. So return `None` and let
            // `claim_pending_tool_call_with_brief_wait` poll: if this
            // delegation's key lands (initial register or a later backfill) we
            // bind by the exact match above; only after the caller has spent the
            // FULL budget does its post-budget last resort
            // (`take_pending_tool_call`) claim the oldest unkeyed id in arrival
            // order — the best a genuinely keyless host allows, and the point at
            // which waiting longer cannot improve correlation.
            None
        };

        if let Some(id) = &claimed {
            bucket.consumed.push_back((id.clone(), now));
        }
        if bucket.pending.is_empty() && bucket.consumed.is_empty() {
            map.remove(parent_connection_id);
        }
        claimed
    }

    /// Consume an explicit `parent_tool_use_id` that the MCP client supplied
    /// directly via `_meta.tool_use_id` (the precise-binding path; most clients
    /// omit it). In that case `handle_request` does NOT run the claim path, so
    /// the matching pending entry the lifecycle dispatcher registered off the
    /// parent's ACP stream would otherwise never be consumed — and because
    /// keyed entries are now retained indefinitely, it would linger and could
    /// be mis-claimed by a *later* delegation sharing the same
    /// `(agent_type, task, working_dir)` key, retargeting that delegation's
    /// writes/events at the wrong (already-handled) card.
    ///
    /// Remove the entry from the pending queue AND record the id as consumed.
    /// Recording consumed also covers the MCP-before-ACP race: a later ACP
    /// registration for the same id is dropped by the Tier-1 consumed check in
    /// `register_pending_tool_call_with_key_at`, so the entry can't reappear
    /// regardless of arrival order.
    async fn consume_explicit_tool_call(&self, parent_connection_id: &str, tool_call_id: &str) {
        let mut map = self.tool_calls.inner.lock().await;
        let bucket = map.entry(parent_connection_id.to_string()).or_default();
        bucket.pending.retain(|p| p.tool_call_id != tool_call_id);
        if !bucket.consumed.iter().any(|(id, _)| id == tool_call_id) {
            bucket
                .consumed
                .push_back((tool_call_id.to_string(), Instant::now()));
        }
    }

    /// Tombstone a parent `tool_call_id` whose `delegate_to_agent` reached a
    /// TERMINAL ACP status (`completed`/`failed`) so a stale keyed pending entry
    /// can't mis-bind a later delegation. The lifecycle dispatcher calls this
    /// from its terminal-`ToolCallUpdate` branch, keyed on `tool_call_id`
    /// (a bare terminal update carries no parseable key).
    ///
    /// The hazard: keyed pending entries are retained regardless of age (see the
    /// retain block in `take_matching_tool_call_at`), so if a `delegate_to_agent`
    /// tool call goes terminal without its MCP round-trip ever reaching the
    /// broker (the call failed, the turn was interrupted, the companion never
    /// dispatched), its entry would linger forever and a LATER delegation sharing
    /// the same `(agent_type, task, working_dir)` key would claim this dead id,
    /// retargeting its writes/events at the wrong card. Same hazard
    /// `consume_explicit_tool_call` guards on the explicit-id path; this is its
    /// terminal-status sibling.
    ///
    /// Safe synchronously, no grace window: a terminal `completed` can only
    /// arrive AFTER the round-trip's claim already removed the entry (the ack
    /// that claim produces is what lets the parent's tool call return), and a
    /// serialized sibling still awaiting its (observed 77s-late) round-trip is
    /// NON-terminal while it waits — so this never evicts a live entry.
    ///
    /// Records `consumed` ONLY when an entry was actually removed: this runs for
    /// EVERY terminal tool-call update (the vast majority are non-delegations),
    /// and `consumed` has no TTL/cap, so recording unconditionally would grow it
    /// with every completed tool call. Recording on a real removal still drops an
    /// out-of-order re-registration of the same id via the Tier-1 consumed check
    /// in `register_pending_tool_call_with_key_at`. Returns whether an entry was
    /// removed (for the dispatcher's gated log).
    pub async fn tombstone_pending_tool_call(
        &self,
        parent_connection_id: &str,
        tool_call_id: &str,
    ) -> bool {
        let mut map = self.tool_calls.inner.lock().await;
        // No bucket → nothing registered for this parent; nothing to tombstone
        // and nothing to record (unlike `consume_explicit_tool_call`, no
        // MCP-before-ACP race can land a terminal status before registration on
        // the single ordered ACP stream, so we never pre-create a bucket here).
        let Some(bucket) = map.get_mut(parent_connection_id) else {
            return false;
        };
        let before = bucket.pending.len();
        bucket.pending.retain(|p| p.tool_call_id != tool_call_id);
        let removed = bucket.pending.len() != before;
        if removed && !bucket.consumed.iter().any(|(id, _)| id == tool_call_id) {
            bucket
                .consumed
                .push_back((tool_call_id.to_string(), Instant::now()));
        }
        removed
    }

    /// Correlate an MCP `delegate_to_agent` round-trip to the parent's
    /// real ACP `tool_call_id`, polling briefly to absorb the race between
    /// two independent arrival paths for the same invocation:
    ///
    ///   * ACP `session/update(tool_call)` → in-process bus → lifecycle
    ///     dispatcher → `register_pending_tool_call_with_key`
    ///   * MCP `tools/call` → stdio round-trip → companion → `handle_request`
    ///
    /// Correlation is by the `(agent_type, task, working_dir)` key (carried in
    /// both the ACP `raw_input` and the MCP call), so several `delegate_to_agent`
    /// calls firing in parallel each bind to their own `tool_call_id`
    /// regardless of arrival order — pure FIFO mis-assigned them (swapping
    /// the child shown under each card) or, when one MCP round-trip out-raced
    /// its ACP event, orphaned the loser to a synthetic `delegation-<uuid>`
    /// (the parent UI then never paints "view session" and the card hangs on
    /// "sub-agent running…", because the frontend keys its binding map by
    /// the agent's real `tool_call_id`).
    ///
    /// As a last resort after the budget — and the ONLY place arrival-order
    /// FIFO is applied — claim the oldest unkeyed id, so a sibling whose
    /// registration was unusually delayed, or a genuinely keyless host, still
    /// yields a *real* id rather than a synthetic one. Deferring FIFO until the
    /// full budget has elapsed is what makes it safe: in-loop we bind ONLY by
    /// exact key match, so a round-trip can't FIFO-steal a sibling's
    /// not-yet-keyed id while that sibling's own registration is still in
    /// flight (the entry's age is no proof a key won't still arrive). A
    /// synthetic id only results when no unkeyed id is claimable for the whole
    /// budget — only keyed siblings remain, or the queue stays genuinely empty.
    /// Returns the claimed id plus its `identityless` mark — `true` only for
    /// the post-budget FIFO claim of an identity-less announcement (Cursor),
    /// which tells `start_delegation` to restore the call's identity on the
    /// live tool call. Exact-key claims are by definition NOT identity-less
    /// (the key was parsed from the wire's own `raw_input`).
    async fn claim_pending_tool_call_with_brief_wait(
        &self,
        parent_connection_id: &str,
        key: &DelegationMatchKey,
    ) -> Option<(String, bool)> {
        if let Some(id) = self
            .take_matching_tool_call(parent_connection_id, key)
            .await
        {
            return Some((id, false));
        }
        for _ in 0..CLAIM_POLL_ATTEMPTS {
            tokio::time::sleep(CLAIM_POLL_INTERVAL).await;
            if let Some(id) = self
                .take_matching_tool_call(parent_connection_id, key)
                .await
            {
                return Some((id, false));
            }
        }
        // Budget exhausted with no key match. As a last resort claim the
        // oldest UNKEYED pending id (a host that shipped no parseable
        // `raw_input`, or a mixed-shape race) — a real id beats a synthetic
        // placeholder that orphans the parent UI binding. Crucially this
        // never claims a KEYED entry: those belong to specific in-flight
        // delegations and are reserved for their own exact-key-match
        // round-trip, so when only keyed siblings remain the caller falls
        // through to a synthetic id rather than stealing a sibling's binding
        // (which would just move the dead card from one delegation to another).
        self.take_pending_tool_call_at(parent_connection_id, Instant::now())
            .await
    }

    /// One-line summaries of the keyed pending entries still unclaimed on
    /// this parent, for the synthetic-fallback WARN: a budget expiry with
    /// keyed entries present means their keys disagree with the request's key
    /// (an ACP-side parse that doesn't match what the MCP call actually
    /// carries), and the summaries make that mismatch visible in the log
    /// without a reproducer. Keyed entries are never FIFO-claimed, so they
    /// persist here until their own round-trip, a terminal tombstone, or
    /// teardown.
    pub async fn unmatched_pending_key_summaries(
        &self,
        parent_connection_id: &str,
    ) -> Vec<String> {
        let map = self.tool_calls.inner.lock().await;
        let Some(bucket) = map.get(parent_connection_id) else {
            return Vec::new();
        };
        bucket
            .pending
            .iter()
            .filter_map(|p| {
                let key = p.match_key.as_ref()?;
                let task_preview: String = key.task.chars().take(80).collect();
                let dir_preview: String = key
                    .working_dir
                    .as_deref()
                    .unwrap_or("-")
                    .chars()
                    .take(120)
                    .collect();
                Some(format!(
                    "id={} target={target:?} task={task_preview:?} dir={dir_preview}",
                    p.tool_call_id,
                    target = key.target,
                ))
            })
            .collect()
    }

    /// Remove `handle` from the pre-cancel set, returning whether it was
    /// present. Used by `handle_request` at two checkpoints (entry + just
    /// after pending registration) so a cancel that lost the race with the
    /// MCP round-trip still wins. The set is single-shot per handle —
    /// taking it here means a subsequent `cancel_by_external_handle` will
    /// have to find the pending entry on its own.
    async fn take_pre_canceled_handle(&self, handle: &str) -> bool {
        let mut state = self.pre_canceled_handles.inner.lock().await;
        if state.set.remove(handle) {
            // Best-effort companion-side cleanup of `order` so a later
            // FIFO eviction doesn't burn a slot. Linear scan is fine —
            // PRE_CANCELED_CAP is small.
            if let Some(pos) = state.order.iter().position(|h| h == handle) {
                state.order.remove(pos);
            }
            true
        } else {
            false
        }
    }

    /// Insert `handle` into the pre-cancel set with FIFO eviction at
    /// [`PRE_CANCELED_CAP`]. Idempotent — re-inserting an existing handle
    /// is a no-op.
    async fn buffer_pre_canceled_handle(&self, handle: String) {
        let mut state = self.pre_canceled_handles.inner.lock().await;
        if !state.set.insert(handle.clone()) {
            return;
        }
        state.order.push_back(handle);
        while state.order.len() > PRE_CANCELED_CAP {
            if let Some(evicted) = state.order.pop_front() {
                state.set.remove(&evicted);
            }
        }
    }

    /// Forget every pending and recently-consumed tool_call id for the
    /// given parent. Called when the parent connection tears down so
    /// stale ids don't bind to a future reuse of the same connection_id
    /// (UUIDs make that unlikely but cheap to defend against), and so a
    /// fresh connection on the reused id is not blocked by the
    /// consumed memory of the previous one.
    pub async fn drop_pending_tool_calls_for_parent(&self, parent_connection_id: &str) {
        self.drop_tool_calls_for_parent(parent_connection_id, false)
            .await;
    }

    /// Core of the tool_call-tracker drop, shared by the two cancel scopes.
    ///
    /// * `keep_consumed == false` — genuine connection teardown: remove the
    ///   whole bucket (`pending` + `consumed`). The connection is going away,
    ///   so nothing it remembered can mis-bind a future delegation, and a
    ///   reused connection_id must start clean.
    /// * `keep_consumed == true` — turn/prompt cancel with the parent
    ///   connection STILL ALIVE: TOMBSTONE the cancelled turn's unclaimed
    ///   `pending` ids into `consumed` and RETAIN the existing `consumed`. Both
    ///   the already-claimed ids AND the just-cancelled turn's unclaimed ids
    ///   must keep rejecting a host re-emit (e.g. a terminal status-flip): the
    ///   Tier-1 consumed check in `register_pending_tool_call_with_key_at` drops
    ///   the re-emit, so a stale id can't re-register as fresh `pending` and
    ///   mis-bind the next same-key delegation on this live connection. Merely
    ///   CLEARING the unclaimed ids would leave them re-registerable, reopening
    ///   that hole for the unclaimed half (the claimed half was already safe via
    ///   `consumed`). Retention is connection-scoped and released on teardown —
    ///   the same unbounded-but-bounded-by-delegation-count envelope `consumed`
    ///   already lives in for normal end_turn delegations (see
    ///   [`ToolCallTrackerBucket`]).
    ///
    /// Tombstoning ALL of `pending` here is safe (no turn/generation tag
    /// needed): `run_conversation_loop` drives at most ONE `session/prompt`
    /// future per connection at a time (see `acp/connection.rs`), and a
    /// parent-side `tool_call` only streams while its prompt future is in
    /// flight, so every `pending` id belongs to the single active turn — the one
    /// being cancelled — or is a stale leftover from an earlier turn that should
    /// be tombstoned regardless. (The per-connection `prompt_lock` only
    /// serializes the prompt-SEND handshake, not the turn, so it is NOT the
    /// source of this invariant.) The cancelled turn's serialized MCP round-trip
    /// won't arrive after cancel, so nothing legitimate is lost.
    async fn drop_tool_calls_for_parent(&self, parent_connection_id: &str, keep_consumed: bool) {
        let mut map = self.tool_calls.inner.lock().await;
        if !keep_consumed {
            map.remove(parent_connection_id);
            return;
        }
        if let Some(bucket) = map.get_mut(parent_connection_id) {
            // Tombstone the cancelled turn's unclaimed pending ids into
            // `consumed` rather than just dropping them, so a later host re-emit
            // of one is rejected by the Tier-1 consumed check instead of
            // re-registering as a claimable stale entry. `drain` empties
            // `pending` first so the subsequent `consumed` borrow is disjoint.
            let now = Instant::now();
            let cleared: Vec<String> = bucket.pending.drain(..).map(|p| p.tool_call_id).collect();
            for id in cleared {
                if !bucket.consumed.iter().any(|(c, _)| c == &id) {
                    bucket.consumed.push_back((id, now));
                }
            }
            // Drop the now-empty bucket only when nothing consumed remains —
            // otherwise keep it so the retained `consumed` ids keep rejecting
            // re-emits for the rest of this connection's lifetime.
            if bucket.consumed.is_empty() {
                map.remove(parent_connection_id);
            }
        }
    }

    #[codeg_macros::boxed_async]
    pub async fn set_config(&self, cfg: DelegationConfig) {
        let cap_bytes = cfg.completed_cache_cap_bytes;
        *self.config.lock().await = cfg;
        // Seed the byte cap into the pending-calls bucket so `insert_completed`
        // reads it lock-free (it already holds the pending lock). Acquired AFTER
        // the config guard above is dropped — sequential, never nested — so no
        // path locks `config` under `pending` or vice-versa (deadlock-free).
        // Then prune existing per-parent caches: a LOWERED cap must free memory
        // now, not lazily on each parent's next completion (which may never
        // arrive for an idle parent).
        let mut inner = self.pending.inner.lock().await;
        inner.completed_cap_bytes = cap_bytes;
        inner.enforce_completed_cap_all_parents();
    }

    pub async fn config_snapshot(&self) -> DelegationConfig {
        self.config.lock().await.clone()
    }

    /// A source was removed: delegations fixed to it go by the rules, as the
    /// stored setting now says.
    pub(crate) async fn source_removed(&self, id: &AgentInstanceId) {
        let mut config = self.config.lock().await;
        if let Some(defaults) = config.agent_defaults.get_mut(&id.kind()) {
            defaults.agent_instance.take_if(|fixed| fixed == id);
        }
    }

    /// If this in-flight setup has been flagged canceled by a parent cancel,
    /// deregister it and return true. One lock acquisition; used at the
    /// pre-spawn / post-spawn checkpoints in `handle_request`.
    async fn take_inflight_cancel(&self, inflight_id: u64) -> bool {
        let mut inner = self.pending.inner.lock().await;
        if inner.inflight_canceled(inflight_id) {
            inner.deregister_inflight(inflight_id);
            true
        } else {
            false
        }
    }

    /// Drop this setup's in-flight record. Called on each `handle_request`
    /// early-return that isn't a park hand-off (the park region deregisters
    /// inline, atomically with `calls.insert`).
    async fn drop_inflight(&self, inflight_id: u64) {
        self.pending
            .inner
            .lock()
            .await
            .deregister_inflight(inflight_id);
    }

    /// Async entry point for `delegate_to_agent`. Does the bounded setup
    /// (claim/depth checks → spawn → send first prompt), registers the task in
    /// `running`, and returns a `Running` ack [`DelegationTaskReport`] WITHOUT
    /// waiting for the child to finish. The child resolves later via the
    /// lifecycle → [`complete_call`] (or a cancel path), which migrates the task
    /// into `completed` and wakes any `get_delegation_status` long-poll.
    ///
    /// Returns a terminal report instead of a `Running` ack in three cases: the
    /// child finished during setup (fast/empty turn), a parent cancel reached it
    /// mid-setup, or setup itself failed (disabled / depth / spawn / send).
    ///
    /// All the setup-window race machinery (`setups` / `early_*` / `inflight`)
    /// is unchanged — it governs terminals that beat registration, which is
    /// orthogonal to whether the caller then blocks. The only change vs. the old
    /// `handle_request` is that "park a `oneshot` and await it" becomes "insert a
    /// [`RunningTask`] and return the ack."
    #[tracing::instrument(target = "codeg_lib::acp::delegation::broker", 
        name = "delegation_task",
        skip_all,
        fields(
            parent_connection_id = %req.parent_connection_id,
            parent_tool_use_id = %req.parent_tool_use_id,
            agent_type = ?req.agent_type,
            working_dir = ?req.working_dir,
            child_connection_id = tracing::field::Empty,
            task_id = tracing::field::Empty,
        )
    )]
    pub async fn start_delegation(&self, req: DelegationRequest) -> DelegationTaskReport {
        // Every report this call returns — the ack, a setup failure, a
        // setup-window terminal — names the assistant the task runs as.
        let identity = req.assistant.as_ref().map(DelegationAssistant::identity);
        self.start_delegation_inner(req)
            .await
            .with_assistant(identity.as_ref())
    }

    async fn start_delegation_inner(&self, mut req: DelegationRequest) -> DelegationTaskReport {
        let identity = req.assistant.as_ref().map(DelegationAssistant::identity);
        // Register this setup as the VERY FIRST thing — before the pre-cancel
        // check's `.await` and the (possibly multi-second) claim poll — so a
        // parent cancel landing ANYWHERE from here to park reaches it, not just
        // after park (which is all the `cancel_by_parent*` parked-call drain
        // covers on its own). The only residual gap is a cancel firing before
        // the broker is even invoked for this request, which no
        // in-`handle_request` mechanism can observe. Deregistered on every exit
        // path below: each early-return via `drop_inflight` /
        // `take_inflight_cancel`, or inline at park (atomically with
        // `calls.insert`).
        let inflight_id = self
            .pending
            .inner
            .lock()
            .await
            .register_inflight(&req.parent_connection_id);
        // Pre-cancel short-circuit. If the MCP companion already received
        // `notifications/cancelled` for this `tools/call` before we even
        // started processing (cancel ran ahead of the UDS round-trip), we
        // claim the handle from the pre-cancel set and bail without
        // spawning anything — the caller will not be receiving our
        // response either way (the companion suppresses it per MCP spec).
        if let Some(handle) = req.external_handle.as_deref() {
            if self.take_pre_canceled_handle(handle).await {
                self.drop_inflight(inflight_id).await;
                // Bailing here BEFORE the claim path means this delegation never
                // consumes the ACP `tool_call_id` the lifecycle keyed for it. As
                // keyed entries are retained indefinitely, a leftover would let a
                // *later* same-`(agent_type, task, working_dir)` delegation claim
                // this canceled call's id and bind its writes/events to the wrong
                // card. Drain it now (idempotent; the turn-end tombstone is the
                // backstop if the ACP event hasn't registered yet).
                if req.parent_tool_use_id.is_empty() {
                    let key = DelegationMatchKey {
                        target: req.target(),
                        task: req.task.clone(),
                        working_dir: req.requested_working_dir.clone(),
                    };
                    let _ = self
                        .take_matching_tool_call(&req.parent_connection_id, &key)
                        .await;
                } else {
                    self.consume_explicit_tool_call(
                        &req.parent_connection_id,
                        &req.parent_tool_use_id,
                    )
                    .await;
                }
                return report_err(
                    req.agent_type,
                    DelegationError::Canceled {
                        reason: "canceled before spawn".into(),
                    },
                    None,
                );
            }
        }
        // MCP clients usually don't populate `_meta.tool_use_id`, so the
        // listener will pass through an empty string. Claim the matching
        // ACP-side `tool_call_id` for this parent by task text — with a brief
        // poll loop so an MCP round-trip that out-races the in-process ACP
        // `session/update` doesn't fall back to a synthetic id (which breaks
        // the parent UI's `parent_tool_use_id` binding). Falls back to a UUID
        // placeholder only when no id arrives within the wait budget.
        if req.parent_tool_use_id.is_empty() {
            let match_key = DelegationMatchKey {
                target: req.target(),
                task: req.task.clone(),
                working_dir: req.requested_working_dir.clone(),
            };
            let claimed = self
                .claim_pending_tool_call_with_brief_wait(&req.parent_connection_id, &match_key)
                .await;
            let claimed_identityless = matches!(claimed, Some((_, true)));
            req.parent_tool_use_id = match claimed {
                Some((id, _)) => id,
                None => {
                    let unmatched = self
                        .unmatched_pending_key_summaries(&req.parent_connection_id)
                        .await;
                    if unmatched.is_empty() {
                        tracing::warn!(target: "codeg_lib::acp::delegation::broker", 
                            "[delegation] synthetic fallback for parent_tool_use_id on conn={} (no ACP tool_call_id arrived within claim budget)",
                            req.parent_connection_id
                        );
                    } else {
                        tracing::warn!(target: "codeg_lib::acp::delegation::broker", 
                            "[delegation] synthetic fallback for parent_tool_use_id on conn={} (no ACP tool_call_id arrived within claim budget); unmatched keyed pending entries remain: {}",
                            req.parent_connection_id,
                            unmatched.join(" | ")
                        );
                    }
                    format!("delegation-{}", uuid::Uuid::new_v4())
                }
            };
            // The claimed announcement never carried an identity (Cursor's
            // "MCP: tool" + "{}" — the wire will not re-send title/arguments):
            // restore it NOW, before the multi-second spawn, so the live card
            // shows the canonical delegate tool with its real arguments while
            // the child is still starting. Hosts whose wire carried the
            // identity (keyed or explicit-id claims) are left untouched — a
            // reconstructed `raw_input` would clobber host-specific fields.
            if claimed_identityless {
                let mut raw_input = serde_json::Map::new();
                raw_input.insert("task".into(), serde_json::Value::String(req.task.clone()));
                // The target as the call named it: an assistant call's
                // arguments carry its uid (or an old link's id), not the
                // agent it resolved to.
                match req.target() {
                    crate::acp::delegation::types::DelegationTarget::Bot(uid) => {
                        raw_input.insert("bot".into(), serde_json::Value::String(uid));
                    }
                    crate::acp::delegation::types::DelegationTarget::Assistant(id) => {
                        raw_input.insert("assistant_id".into(), serde_json::Value::from(id));
                    }
                    crate::acp::delegation::types::DelegationTarget::Agent(id) => {
                        raw_input.insert(
                            "agent_type".into(),
                            serde_json::Value::String(id.to_string()),
                        );
                    }
                }
                if let Some(dir) = req.requested_working_dir.as_deref() {
                    raw_input.insert("working_dir".into(), serde_json::Value::String(dir.into()));
                }
                self.meta_writer
                    .write_tool_call_identity(
                        &req.parent_connection_id,
                        &req.parent_tool_use_id,
                        crate::acp::delegation::DELEGATE_TOOL_REWRITE_TITLE,
                        serde_json::Value::Object(raw_input),
                    )
                    .await;
            }
        } else {
            // The client gave us the real ACP tool_call_id directly
            // (`_meta.tool_use_id`), so we skip the claim path — but the
            // lifecycle dispatcher may already have registered that same id as
            // a (now indefinitely-retained) keyed pending entry. Consume it so
            // it can't linger and be mis-claimed by a later same-key
            // delegation. Idempotent and order-independent (see the method).
            self.consume_explicit_tool_call(&req.parent_connection_id, &req.parent_tool_use_id)
                .await;
        }
        let cfg = self.config_snapshot().await;
        if !cfg.enabled {
            self.drop_inflight(inflight_id).await;
            return report_err(
                req.agent_type,
                DelegationError::Canceled {
                    reason: "delegation disabled".into(),
                },
                None,
            );
        }

        // --- Depth pre-check ----------------------------------------------------
        // We walk up to `limit + 1` so we know whether the *new* child would
        // sit at >= limit. Cycles/dead chains saturate at the cap.
        let lookup = self.depth_lookup.clone();
        let parent_depth = match crate::acp::delegation::depth::compute_depth(
            req.parent_conversation_id,
            |id| {
                let lookup = lookup.clone();
                async move { lookup.parent_of(id).await }
            },
            cfg.depth_limit + 1,
        )
        .await
        {
            Ok(d) => d,
            Err(e) => {
                self.drop_inflight(inflight_id).await;
                return report_err(req.agent_type, e, None);
            }
        };
        // The child the broker is about to create would sit at `parent_depth + 1`.
        // Reject only when the *child* depth would strictly exceed the limit;
        // a child sitting exactly at `depth_limit` is allowed.
        if parent_depth + 1 > cfg.depth_limit {
            self.drop_inflight(inflight_id).await;
            return report_err(
                req.agent_type,
                DelegationError::DepthLimitExceeded {
                    current_depth: parent_depth,
                    limit: cfg.depth_limit,
                },
                None,
            );
        }

        // --- Source ------------------------------------------------------------
        // A fixed source that can't be used is refused here, as a disabled
        // agent is at spawn — one the delegation defaults fix included: never
        // quietly another one. So is one the agent named that is the user's to
        // choose, which the defaults may have done.
        let agent_defaults = cfg.agent_defaults.get(&req.agent_type);
        let chosen = agent_defaults.and_then(|defaults| defaults.agent_instance.as_ref());
        let named = req
            .agent_instance
            .as_ref()
            .filter(|named| req.assistant.is_none() && chosen != Some(*named));
        let refused = match named {
            Some(named) => self.status_lookup.naming_refusal(named).await,
            None => None,
        };
        let pick = child_pick(&req, agent_defaults);
        let picked = match refused {
            Some(why) => Err(why),
            None => {
                self.status_lookup
                    .source_of_child(
                        &pick,
                        req.parent_conversation_id,
                        req.working_dir.as_deref(),
                    )
                    .await
            }
        };
        let Picked {
            instance, reason, ..
        } = match picked {
            Ok(picked) => picked,
            Err(why) => {
                self.drop_inflight(inflight_id).await;
                return report_err(req.agent_type, DelegationError::SpawnFailed(why), None);
            }
        };

        // --- Spawn child connection --------------------------------------------
        // An assistant runs on ITS OWN selection, whole: the per-agent
        // `agent_defaults` are not consulted at all, not even for an option the
        // assistant's agent added after it was saved (that one keeps the
        // agent's own value). Otherwise pull the per-agent overrides from the
        // broker config (defaults to empty). Cloning is cheap — at most one
        // Option<String> and a small BTreeMap, consumed by value.
        let (preferred_mode_id, preferred_config_values) =
            launch_preferences(req.assistant.as_ref(), agent_defaults.map(|d| &d.options));
        // Checkpoint #1 (opportunistic): if a parent cancel already landed
        // during the claim/depth phase, bail before spawning a child the parent
        // has abandoned. No child exists yet, so there's nothing to tear down.
        if self.take_inflight_cancel(inflight_id).await {
            return report_err(
                req.agent_type,
                DelegationError::Canceled {
                    reason: "parent canceled".into(),
                },
                None,
            );
        }
        let child_connection_id = match self
            .spawner
            .spawn_instance(
                &req.parent_connection_id,
                &instance,
                req.working_dir.clone(),
                preferred_mode_id,
                preferred_config_values,
            )
            .await
        {
            Ok(id) => id,
            Err(e) => {
                self.drop_inflight(inflight_id).await;
                return report_err(
                    req.agent_type,
                    DelegationError::SpawnFailed(e.to_string()),
                    None,
                );
            }
        };

        // Checkpoint #2: a parent cancel that landed during spawn() — the child
        // now exists but no prompt has been sent, so disconnect it (mirroring
        // the send-failure path's disconnect-only teardown) and bail. This is
        // the primary guard for the spawn window, which can block while the
        // agent process starts up.
        if self.take_inflight_cancel(inflight_id).await {
            let _ = self.spawner.disconnect(&child_connection_id).await;
            return report_err(
                req.agent_type,
                DelegationError::Canceled {
                    reason: "parent canceled".into(),
                },
                None,
            );
        }

        // --- Send linked prompt ------------------------------------------------
        let call_id = uuid::Uuid::new_v4().to_string();
        // Bounded task label used by the started event and every meta write —
        // the frontend card's fallback when the parent tool call's `raw_input`
        // never carried the arguments (Cursor's identity-less announcements).
        let task_preview = truncate_on_char_boundary(&req.task, TASK_PREVIEW_CAP);
        // Now that the child connection and task id exist, fill the span's empty
        // fields so every subsequent log line in this delegation carries the
        // parent→child linkage (see the `delegation_task` span on this fn).
        tracing::Span::current().record("child_connection_id", child_connection_id.as_str());
        tracing::Span::current().record("task_id", call_id.as_str());
        let link = DelegationLink {
            parent_conversation_id: req.parent_conversation_id,
            parent_tool_use_id: req.parent_tool_use_id.clone(),
            delegation_call_id: call_id.clone(),
            assistant: req
                .assistant
                .as_ref()
                .map(|a| crate::acp::delegation::spawner::AssistantLink {
                    // One of the owner's assistants is named by its uid;
                    // `assistant_id` stays for children from before them.
                    id: if a.bot_uid.is_some() { None } else { Some(a.id) },
                    bot_uid: a.bot_uid.clone(),
                    snapshot: a.run_snapshot(),
                }),
            // Written onto the child row with the link, before its first
            // prompt runs: a resume finds the account it ran on there.
            agent_instance: (!instance.is_default()).then(|| instance.clone()),
        };
        // The assistant's standing instructions ride the child's first prompt
        // as a trailing internal frame (see `render_assistant_brief`).
        let brief = req
            .assistant
            .as_ref()
            .and_then(|a| render_assistant_brief(&a.name, &a.instructions));

        // Reserve this delegation (both ids) BEFORE sending its first prompt.
        // `send_prompt_linked_for_delegation` persists the delegation link onto
        // the child row (arming the lifecycle resolver) AND dispatches the
        // prompt — after which a fast/empty turn's `TurnComplete` OR an
        // immediate child-connection failure can fire before we park the pending
        // entry below. The reservation lets those terminal events buffer their
        // outcome (see `PendingInner`) for the park to drain, rather than
        // no-oping and stranding `rx.await`. There is no `.await` between this
        // reservation and `send_prompt` (so nothing the child does can be
        // observed before the reservation is in place); it's cleared at park or
        // on the send-failure path. Reserving by `call_id` AND
        // `child_connection_id` lets each resolver gate on the id it holds —
        // `complete_call` the `call_id`, `cancel_by_child_connection` the
        // `child_connection_id`.
        self.pending
            .inner
            .lock()
            .await
            .reserve(&call_id, &child_connection_id);

        let child_conversation_id = match self
            .spawner
            .send_prompt_linked_for_delegation(&child_connection_id, req.task.clone(), link, brief)
            .await
        {
            Ok(cid) => cid,
            Err(e) => {
                // Setup failed before parking — release the reservation (and
                // discard any terminal that buffered against this delegation in
                // the window) so nothing lingers or mis-binds a future id, and
                // drop the in-flight record in the same lock acquisition.
                {
                    let mut inner = self.pending.inner.lock().await;
                    inner.unreserve(&call_id, &child_connection_id);
                    inner.deregister_inflight(inflight_id);
                }
                let _ = self.spawner.disconnect(&child_connection_id).await;
                return report_err(
                    req.agent_type,
                    DelegationError::SpawnFailed(e.to_string()),
                    None,
                );
            }
        };

        // The child is now running. Stamp the start so terminal paths can
        // report a real `duration_ms`.
        let started_at = Instant::now();
        self.status_lookup
            .keep_reason(child_conversation_id, &reason)
            .await;

        // --- Mark the parent's tool call as in-flight -------------------------
        // The frontend's DelegationContext seeds its `parent_tool_use_id`-keyed
        // binding map from this meta on snapshot replay, so a page refresh
        // mid-delegation can reconstruct the child connection / conversation
        // ids without depending on the live `delegation_started` event having
        // been received.
        self.write_meta_if_real(
            &req.parent_connection_id,
            &req.parent_tool_use_id,
            build_delegation_meta(
                "running",
                Some(&child_connection_id),
                Some(child_conversation_id),
                None,
                None,
                // No meaningful elapsed yet — the child just started.
                None,
                Some(&task_preview),
                Some(&call_id),
                identity.as_ref(),
            ),
        )
        .await;

        // Announce the live delegation on the PARENT's event stream so the
        // frontend `DelegationContext` binds the child inline and attaches its
        // live sub-thread. Symmetric with the terminal `emit_completed_if_real`,
        // and — unlike the removed child-stream emit in `send_prompt_linked` —
        // delivered on a stream the parent is already attached to in web/server
        // mode, carrying the real `parent_connection_id`.
        self.emit_started_if_real(
            &req.parent_connection_id,
            &req.parent_tool_use_id,
            &child_connection_id,
            child_conversation_id,
            req.agent_type,
            identity.as_ref(),
            &task_preview,
            &call_id,
        )
        .await;

        // --- Register pending, or resolve a terminal that beat us -------------
        // Under a single lock, decide this delegation's fate atomically against
        // everything a concurrent resolver may have recorded while we were
        // setting up:
        //   * a child terminal buffered against the reservation — a
        //     `TurnComplete` via `complete_call` (keyed by `call_id`) OR a child
        //     failure via `cancel_by_child_connection` (keyed by
        //     `child_connection_id`); either can race ahead of this park; or
        //   * a parent cancel that flagged this in-flight setup
        //     (`mark_inflight_canceled_for_parent`, which runs in the SAME lock
        //     acquisition that drains the parked `calls`).
        // Precedence: strict first-terminal-wins by arrival stamp. Both a child
        // terminal and a parent cancel carry the `seq` clock value they were
        // recorded at, so whichever landed FIRST wins — a child that completed
        // before the cancel keeps its result; a cancel that beat the completion
        // discards it (the parent had already abandoned the turn). Ties are
        // impossible: every event draws a distinct stamp under this one lock.
        // Only when NOTHING beat us do we park for a future resolver,
        // deregistering the in-flight record adjacent to `calls.insert` with no
        // `.await` between — so a parent cancel serialized AFTER us finds the
        // entry in `calls` and drains it, while one serialized BEFORE us is seen
        // here via its stamp. When a terminal/cancel DID beat us we deliberately
        // DON'T park: resolving inline (never leaving an entry for a second
        // resolver to grab) rules out a double-finalize.
        enum Disposition {
            ChildTerminal(DelegationOutcome),
            ParentCanceled,
            Running,
        }
        // Near-zero elapsed for these setup-window races, but measured for
        // consistency with the normal terminal paths.
        let setup_duration_ms = started_at.elapsed().as_millis() as u64;
        let disposition = {
            let mut inner = self.pending.inner.lock().await;
            // Each buffered child terminal carries (arrival_stamp, outcome).
            let child_terminal: Option<(u64, DelegationOutcome)> =
                if let Some((stamp, outcome)) = inner.take_early_complete(&call_id) {
                    Some((stamp, outcome))
                } else {
                    inner
                        .take_early_cancel(&child_connection_id)
                        .map(|(stamp, reason)| {
                            (
                                stamp,
                                DelegationOutcome::from_err(
                                    DelegationError::Canceled { reason },
                                    Some(child_conversation_id),
                                ),
                            )
                        })
                };
            let parent_canceled_at = inner.inflight_canceled_at(inflight_id);
            let held = inner.unreserve(&call_id, &child_connection_id);
            // For both terminal dispositions we record the completed result
            // INSIDE this lock (atomically with unreserve/deregister) so a
            // concurrent `get_delegation_status` can never observe the task as
            // neither running nor completed. The `Running` arm inserts the live
            // task instead of parking a `oneshot` — the caller returns the ack.
            let record = |inner: &mut PendingInner, outcome: &DelegationOutcome| {
                inner.insert_completed(
                    &call_id,
                    build_completed(
                        &req.parent_connection_id,
                        child_conversation_id,
                        req.agent_type,
                        identity.as_ref(),
                        setup_duration_ms,
                        outcome,
                    ),
                );
            };
            match (child_terminal, parent_canceled_at) {
                // Both raced in the setup window: the earlier arrival stamp wins.
                (Some((child_stamp, outcome)), Some(cancel_stamp)) => {
                    inner.deregister_inflight(inflight_id);
                    if child_stamp < cancel_stamp {
                        record(&mut inner, &outcome);
                        Disposition::ChildTerminal(outcome)
                    } else {
                        record(
                            &mut inner,
                            &canceled_outcome(child_conversation_id, "parent canceled"),
                        );
                        Disposition::ParentCanceled
                    }
                }
                // Only a child terminal fired.
                (Some((_, outcome)), None) => {
                    inner.deregister_inflight(inflight_id);
                    record(&mut inner, &outcome);
                    Disposition::ChildTerminal(outcome)
                }
                // Only a parent cancel fired.
                (None, Some(_)) => {
                    inner.deregister_inflight(inflight_id);
                    record(
                        &mut inner,
                        &canceled_outcome(child_conversation_id, "parent canceled"),
                    );
                    Disposition::ParentCanceled
                }
                // Nothing beat us — register the running task for a future
                // resolver, deregistering the in-flight record adjacent to the
                // insert with no `.await` between (so a parent cancel serialized
                // AFTER us finds it in `running` and drains it).
                (None, None) => {
                    inner.running.insert(
                        call_id.clone(),
                        RunningTask {
                            child_connection_id: child_connection_id.clone(),
                            child_conversation_id,
                            parent_connection_id: req.parent_connection_id.clone(),
                            parent_tool_use_id: req.parent_tool_use_id.clone(),
                            agent_type: req.agent_type,
                            assistant: identity.clone(),
                            task_preview: task_preview.clone(),
                            task_id: call_id.clone(),
                            external_handle: req.external_handle.clone(),
                            started_at,
                            last_surfaced_block: None,
                            held,
                        },
                    );
                    inner.deregister_inflight(inflight_id);
                    Disposition::Running
                }
            }
        };

        match disposition {
            // A child terminal beat registration. Finalize (terminal meta +
            // DelegationCompleted event + child teardown) and return the
            // terminal report directly. The completed entry was recorded under
            // the disposition lock above; wake any long-poll waiter.
            Disposition::ChildTerminal(outcome) => {
                self.finalize_delegation(
                    &req.parent_connection_id,
                    &req.parent_tool_use_id,
                    &child_connection_id,
                    child_conversation_id,
                    req.agent_type,
                    identity.as_ref(),
                    setup_duration_ms,
                    &outcome,
                    &task_preview,
                    &call_id,
                )
                .await;
                self.result_notify.notify_waiters();
                return report_from_outcome(
                    Some(call_id),
                    Some(req.agent_type),
                    &outcome,
                    Some(setup_duration_ms),
                );
            }
            // A parent cancel reached this delegation mid-setup — after the
            // prompt was sent, before we registered. Tear the child down
            // ourselves (cancel + disconnect, since a turn is in flight) and
            // return a canceled report. The canceled result was recorded above.
            Disposition::ParentCanceled => {
                self.write_meta_if_real(
                    &req.parent_connection_id,
                    &req.parent_tool_use_id,
                    build_delegation_meta(
                        "failed",
                        Some(&child_connection_id),
                        Some(child_conversation_id),
                        Some("canceled"),
                        None,
                        Some(setup_duration_ms),
                        Some(&task_preview),
                        Some(&call_id),
                        identity.as_ref(),
                    ),
                )
                .await;
                self.emit_completed_if_real(
                    &req.parent_connection_id,
                    &req.parent_tool_use_id,
                    &child_connection_id,
                    child_conversation_id,
                    req.agent_type,
                    identity.as_ref(),
                    DelegationResultSummary::Err {
                        error_code: "canceled".to_string(),
                    },
                )
                .await;
                let _ = self.spawner.cancel(&child_connection_id).await;
                let _ = self.spawner.disconnect(&child_connection_id).await;
                self.result_notify.notify_waiters();
                return report_from_outcome(
                    Some(call_id),
                    Some(req.agent_type),
                    &canceled_outcome(child_conversation_id, "parent canceled"),
                    Some(setup_duration_ms),
                );
            }
            // Registered in `running` — fall through to the second pre-cancel
            // check, then return the ack.
            Disposition::Running => {}
        }

        // Second pre-cancel check: a `notifications/cancelled` may have landed
        // between the entry-side check and the `running` registration above. If
        // so, drain the task ourselves (so a racing `cancel_by_external_handle`
        // doesn't double-finalize), record the canceled result, and return a
        // canceled report instead of the Running ack.
        if let Some(handle) = req.external_handle.as_deref() {
            if self.take_pre_canceled_handle(handle).await {
                // Capture the elapsed ONCE at terminalization (under the lock,
                // when the running task is removed) so the completed-cache, the
                // parent-card meta, and the returned report all report the same
                // duration. `None` when nothing was drained.
                let canceled_duration_ms = {
                    let mut inner = self.pending.inner.lock().await;
                    if inner.running.remove(&call_id).is_some() {
                        let outcome =
                            canceled_outcome(child_conversation_id, "canceled before await");
                        let duration_ms = started_at.elapsed().as_millis() as u64;
                        inner.insert_completed(
                            &call_id,
                            build_completed(
                                &req.parent_connection_id,
                                child_conversation_id,
                                req.agent_type,
                                identity.as_ref(),
                                duration_ms,
                                &outcome,
                            ),
                        );
                        Some(duration_ms)
                    } else {
                        None
                    }
                };
                if let Some(duration_ms) = canceled_duration_ms {
                    self.write_meta_if_real(
                        &req.parent_connection_id,
                        &req.parent_tool_use_id,
                        build_delegation_meta(
                            "failed",
                            Some(&child_connection_id),
                            Some(child_conversation_id),
                            Some("canceled"),
                            None,
                            Some(duration_ms),
                            Some(&task_preview),
                            Some(&call_id),
                            identity.as_ref(),
                        ),
                    )
                    .await;
                    self.emit_completed_if_real(
                        &req.parent_connection_id,
                        &req.parent_tool_use_id,
                        &child_connection_id,
                        child_conversation_id,
                        req.agent_type,
                        identity.as_ref(),
                        DelegationResultSummary::Err {
                            error_code: "canceled".to_string(),
                        },
                    )
                    .await;
                    let _ = self.spawner.cancel(&child_connection_id).await;
                    let _ = self.spawner.disconnect(&child_connection_id).await;
                    self.result_notify.notify_waiters();
                    return report_from_outcome(
                        Some(call_id),
                        Some(req.agent_type),
                        &canceled_outcome(child_conversation_id, "canceled before await"),
                        Some(duration_ms),
                    );
                }
            }
        }

        // Registered and running in the background — return the ack. The child
        // resolves later via the lifecycle → `complete_call` (or a cancel path).
        running_ack(call_id, child_conversation_id, req.agent_type)
    }

    /// Called by the child-session lifecycle subscriber on `TurnComplete`
    /// (success path) or by error mappers (failure path).
    ///
    /// Migrates the task from `running` into `completed` (atomically, under one
    /// lock) and then finalizes (terminal meta + `DelegationCompleted` event +
    /// child teardown) and wakes any `get_delegation_status` long-poll.
    ///
    /// If no entry is in `running` under `call_id`, the outcome is buffered for
    /// a racing `start_delegation` to drain at registration — but ONLY while the
    /// delegation is still reserved (mid-setup). This closes the window where a
    /// fast/empty turn's `TurnComplete` propagates through the lifecycle while
    /// `start_delegation` is still between `send_prompt` and the `running`
    /// insert: the prompt is only *enqueued* by `send_prompt`, and the child
    /// loop emits `TurnComplete` independently, so a completion CAN beat it. When
    /// the `call_id` is no longer reserved the call was already resolved by
    /// another terminal path, so the buffer is skipped (silent no-op).
    pub async fn complete_call(&self, call_id: &str, outcome: DelegationOutcome) {
        // What the child got through, for the finished report. Read with the
        // pending lock released — the child's `SessionState` lock never nests
        // inside it (see the live-reply lock-ordering note) — and before the
        // teardown below takes the child down. Its turn's tool calls are
        // already cleared by now, so this is the tally its `TurnComplete` kept.
        let child_connection_id = {
            let inner = self.pending.inner.lock().await;
            inner
                .running
                .get(call_id)
                .map(|task| task.child_connection_id.clone())
        };
        let progress = match &child_connection_id {
            Some(child) => self.live_reply_lookup.progress(child).await,
            None => None,
        };
        let ended = {
            let mut inner = self.pending.inner.lock().await;
            if inner.running.contains_key(call_id) {
                inner.end_running(call_id, outcome, progress)
            } else {
                // Buffer for the racing `start_delegation` to drain iff still
                // reserved (mid-setup); a no-op otherwise.
                inner.buffer_early_complete(call_id, outcome);
                None
            }
        };
        if let Some(ended) = ended {
            self.tell_ended(ended).await;
        }
    }

    /// Tell everybody that a call has ended, and end its child.
    pub(super) async fn tell_ended(&self, ended: EndedCall) {
        let EndedCall {
            task,
            duration_ms,
            outcome,
        } = ended;
        self.finalize_delegation(
            &task.parent_connection_id,
            &task.parent_tool_use_id,
            &task.child_connection_id,
            task.child_conversation_id,
            task.agent_type,
            task.assistant.as_ref(),
            duration_ms,
            &outcome,
            &task.task_preview,
            &task.task_id,
        )
        .await;
        self.result_notify.notify_waiters();
    }

    /// Keep the task open though the turn of its child, which said `reply`, has
    /// ended at `since` ([`super::held`]): it goes on as a running one, and a
    /// parked status poll returns with that reply. The token is cancelled when
    /// the task ends, however it does. `None`: no such task runs on this
    /// connection, or is about to.
    pub(super) async fn hold_call(
        &self,
        call_id: &str,
        child_connection_id: &str,
        reply: &str,
        since: DateTime<Utc>,
    ) -> Option<CancellationToken> {
        let stop = CancellationToken::new();
        {
            let mut inner = self.pending.inner.lock().await;
            let slot = inner.hold_slot(call_id, child_connection_id)?;
            *slot = Some(HeldTurn {
                reply: reply.to_string(),
                since,
                later: LaterTurns::default(),
                told: None,
                steered: false,
                sending: false,
                wait_anew: false,
                _wait: stop.clone().drop_guard(),
            });
        }
        self.result_notify.notify_waiters();
        Some(stop)
    }

    /// Whether the task on `child_connection_id` waits for work its ended turn
    /// left running.
    pub async fn is_held(&self, child_connection_id: &str) -> bool {
        let mut inner = self.pending.inner.lock().await;
        inner.held_on(child_connection_id).is_some()
    }

    /// Another turn of a held child ended normally: one it began by itself, or
    /// `prompted`. `reply` is the connection's last answer.
    pub(super) async fn note_later_turn(
        &self,
        child_connection_id: &str,
        reply: Option<(DateTime<Utc>, String)>,
        prompted: bool,
    ) {
        {
            let mut inner = self.pending.inner.lock().await;
            let Some(held) = inner.held_on(child_connection_id) else {
                return;
            };
            held.later.record("end_turn", reply);
            if !(prompted && std::mem::take(&mut held.steered)) {
                return;
            }
            held.wait_anew = false;
            held.told = None;
        }
        self.result_notify.notify_waiters();
    }

    /// End a held task with all its child replied, now that its wait ended as
    /// `settled` says; `done` is the turn that began it. A cancel or a message
    /// finds a finished task from here on, though nobody has been told of it:
    /// that is left to [`Self::tell_ended`]. `None`: it has to wait once more —
    /// for a message that went out, or to be registered — or it is over, which
    /// ended the wait.
    pub(super) async fn end_held_call(
        &self,
        call_id: &str,
        child_connection_id: &str,
        done: &DelegationSuccess,
        settled: &HoldResult,
    ) -> Option<EndedCall> {
        let progress = self.live_reply_lookup.progress(child_connection_id).await;
        let mut inner = self.pending.inner.lock().await;
        let held = inner
            .running
            .get_mut(call_id)
            .filter(|task| task.child_connection_id == child_connection_id)?
            .held
            .as_mut()?;
        if held.sending || std::mem::take(&mut held.wait_anew) {
            return None;
        }
        let outcome = DelegationOutcome::Ok(DelegationSuccess {
            text: held.final_reply(settled),
            ..done.clone()
        });
        inner.end_running(call_id, outcome, progress)
    }

    /// Give the child of a held task `message` as its next prompt: it has no
    /// turn to take it into. One at a time: whether one is still on its way is
    /// what keeps the task open. `None`: `task_id` isn't held.
    pub async fn prompt_held_child(
        &self,
        task_id: &str,
        message: String,
    ) -> Option<Result<(), SpawnerError>> {
        let (child_connection_id, child_conversation_id) = {
            let mut inner = self.pending.inner.lock().await;
            let task = inner.running.get_mut(task_id)?;
            let held = task.held.as_mut()?;
            if held.sending {
                let why = "another message to it is still on its way";
                return Some(Err(SpawnerError::Send(why.into())));
            }
            // Ahead of the prompt, whose turn may end before this returns.
            held.steered = true;
            held.sending = true;
            (task.child_connection_id.clone(), task.child_conversation_id)
        };
        let row = self
            .status_lookup
            .find_resume_context_by_call_id(task_id)
            .await;
        let sent = match row {
            Some(row) => {
                self.spawner
                    .send_resume_prompt(
                        &child_connection_id,
                        message,
                        row.folder_id,
                        child_conversation_id,
                        None,
                    )
                    .await
            }
            None => Err(SpawnerError::Send("its conversation was not found".into())),
        };
        let mut inner = self.pending.inner.lock().await;
        let held = inner.running.get_mut(task_id).and_then(|task| task.held.as_mut());
        if let Some(held) = held {
            held.sending = false;
            match sent.is_ok() {
                true => held.wait_anew = true,
                false => held.steered = false,
            }
        }
        Some(sent)
    }

    /// Write the terminal meta, emit `DelegationCompleted`, and tear down the
    /// child for a resolved delegation. Shared by `complete_call` and
    /// `start_delegation`'s early-terminal pickup. Mirrors the resolution onto
    /// the parent's `delegate_to_agent` ToolCallState meta (including a bounded
    /// `text_preview` on the completed path so a post-refresh snapshot renders
    /// the result inline) so snapshot recovery shows the final state without the
    /// live `delegation_completed` event. Does not touch the pending maps — the
    /// caller owns the `running` → `completed` migration.
    ///
    /// `duration_ms` is the broker-measured elapsed time (from `started_at`),
    /// carried onto the event summary so the parent UI shows a real duration.
    #[allow(clippy::too_many_arguments)]
    async fn finalize_delegation(
        &self,
        parent_connection_id: &str,
        parent_tool_use_id: &str,
        child_connection_id: &str,
        child_conversation_id: i32,
        agent_type: AgentType,
        assistant: Option<&AssistantRef>,
        duration_ms: u64,
        outcome: &DelegationOutcome,
        task_preview: &str,
        task_id: &str,
    ) {
        let meta = match outcome {
            DelegationOutcome::Ok(ok) => build_delegation_meta(
                "completed",
                Some(child_connection_id),
                Some(child_conversation_id),
                None,
                build_text_preview(&ok.text).as_deref(),
                Some(duration_ms),
                Some(task_preview),
                Some(task_id),
                assistant,
            ),
            DelegationOutcome::Err { code, .. } => build_delegation_meta(
                "failed",
                Some(child_connection_id),
                Some(child_conversation_id),
                Some(code),
                None,
                Some(duration_ms),
                Some(task_preview),
                Some(task_id),
                assistant,
            ),
        };
        self.write_meta_if_real(parent_connection_id, parent_tool_use_id, meta)
            .await;
        self.emit_completed_if_real(
            parent_connection_id,
            parent_tool_use_id,
            child_connection_id,
            child_conversation_id,
            agent_type,
            assistant,
            outcome_to_summary(outcome, duration_ms),
        )
        .await;
        // v1 one-shot: always tear down the child.
        let _ = self.spawner.disconnect(child_connection_id).await;
    }

    /// Internal helper — apply the meta write iff the parent's
    /// `tool_use_id` refers to a real ACP `tool_call_id`. The
    /// broker-synthesized `"delegation-<uuid>"` placeholder targets no
    /// ToolCallState, so emitting a `ToolCallUpdate` against it would be
    /// noise that the frontend would route through `apply_tool_call_update`
    /// to a non-existent entry. See `meta_writer::is_synthetic_parent_tool_use_id`.
    async fn write_meta_if_real(
        &self,
        parent_connection_id: &str,
        parent_tool_use_id: &str,
        meta: serde_json::Value,
    ) {
        if is_synthetic_parent_tool_use_id(parent_tool_use_id) {
            return;
        }
        self.meta_writer
            .write_meta(parent_connection_id, parent_tool_use_id, meta)
            .await;
    }

    /// Internal helper — emit `AcpEvent::DelegationStarted` on the parent's
    /// stream iff the `parent_tool_use_id` refers to a real ACP tool_call.
    /// Mirror of `emit_completed_if_real`: same synthetic-id skip, and the
    /// event rides the parent's stream so the frontend `DelegationContext`
    /// receives it via the parent's per-connection attach stream in
    /// web/server mode (not only via the desktop firehose). The lifecycle
    /// `DelegationChildRunning` goes out first, for every delegation.
    #[allow(clippy::too_many_arguments)]
    async fn emit_started_if_real(
        &self,
        parent_connection_id: &str,
        parent_tool_use_id: &str,
        child_connection_id: &str,
        child_conversation_id: i32,
        agent_type: AgentType,
        assistant: Option<&AssistantRef>,
        task_preview: &str,
        task_id: &str,
    ) {
        // Every delegation counts for the parent's lifecycle, card or not.
        self.event_emitter
            .emit_child_running(parent_connection_id, child_connection_id, true)
            .await;
        if is_synthetic_parent_tool_use_id(parent_tool_use_id) {
            return;
        }
        self.event_emitter
            .emit_started(
                parent_connection_id,
                parent_tool_use_id,
                child_connection_id,
                child_conversation_id,
                agent_type,
                assistant,
                task_preview,
                task_id,
            )
            .await;
    }

    /// Internal helper — emit `AcpEvent::DelegationCompleted` on the parent's
    /// stream iff the `parent_tool_use_id` refers to a real ACP tool_call.
    /// Synthetic ids (the `"delegation-<uuid>"` UUID fallback) map to no
    /// live UI binding, so the emit would be wasted noise — same skip
    /// criterion as `write_meta_if_real`. The lifecycle
    /// `DelegationChildRunning` is not skipped: the parent still has to know
    /// the child is done.
    #[allow(clippy::too_many_arguments)]
    async fn emit_completed_if_real(
        &self,
        parent_connection_id: &str,
        parent_tool_use_id: &str,
        child_connection_id: &str,
        child_conversation_id: i32,
        agent_type: AgentType,
        assistant: Option<&AssistantRef>,
        result: DelegationResultSummary,
    ) {
        self.event_emitter
            .emit_child_running(parent_connection_id, child_connection_id, false)
            .await;
        // One of the owner's assistants ran it: a line in its own log, off
        // this path (D4).
        if let Some(uid) = assistant.and_then(|a| a.bot_uid.clone()) {
            let assistants = self.assistants.clone();
            let result = result.clone();
            tokio::spawn(async move {
                assistants
                    .record_delegation(&uid, child_conversation_id, &result)
                    .await;
            });
        }
        if is_synthetic_parent_tool_use_id(parent_tool_use_id) {
            return;
        }
        self.event_emitter
            .emit_completed(
                parent_connection_id,
                parent_tool_use_id,
                child_connection_id,
                child_conversation_id,
                agent_type,
                assistant,
                result,
            )
            .await;
    }

    /// Cancel the pending delegation whose `external_handle` matches.
    /// Called by the MCP listener on receipt of `notifications/cancelled`
    /// from a companion. When no matching pending entry exists (the
    /// cancel arrived before `handle_request` reached the
    /// pending-registration phase) the handle is stashed in
    /// `pre_canceled_handles` so the in-flight request can drain itself
    /// when it tries to register or shortly after.
    pub async fn cancel_by_external_handle(&self, external_handle: &str, reason: String) {
        let drained = {
            let mut inner = self.pending.inner.lock().await;
            let keys: Vec<String> = inner
                .running
                .iter()
                .filter(|(_, v)| v.external_handle.as_deref() == Some(external_handle))
                .map(|(k, _)| k.clone())
                .collect();
            drain_and_record_canceled(&mut inner, keys, &reason)
        };
        if drained.is_empty() {
            // Race: the cancel beat the handle's `running` registration. Buffer
            // it (capped, FIFO-evicted) so `start_delegation` can drain itself on
            // the next checkpoint instead of proceeding to spawn the child.
            self.buffer_pre_canceled_handle(external_handle.to_string())
                .await;
            return;
        }
        for (task, duration_ms) in drained {
            // A turn is in flight, so cancel + disconnect.
            self.teardown_canceled_child(&task, duration_ms, true).await;
        }
        self.result_notify.notify_waiters();
    }

    /// Resolve the pending delegation whose child matches
    /// `child_connection_id` with a `canceled` outcome. Used when a child
    /// session disconnects or errors out without firing a clean
    /// TurnComplete — the parent's `tool_use_id` shouldn't dangle.
    /// No-op when no matching entry exists.
    ///
    /// `terminal_error` carries the child connection's last `AcpEvent::Error`
    /// detail when the lifecycle worker is dispatching off an `Error` event
    /// (vs. a bare `Disconnected`). When present, it gets appended to the
    /// `Canceled { reason }` string so the parent agent's tool-call result
    /// surfaces the real cause (e.g. "Authentication required",
    /// "transport closed") instead of the opaque default. Falls back to
    /// the default reason when `None`.
    pub async fn cancel_by_child_connection(
        &self,
        child_connection_id: &str,
        terminal_error: Option<&str>,
    ) {
        let reason = child_canceled_reason(terminal_error);
        let drained = {
            let mut inner = self.pending.inner.lock().await;
            let keys: Vec<String> = inner
                .running
                .iter()
                .filter(|(_, v)| v.child_connection_id == child_connection_id)
                .map(|(k, _)| k.clone())
                .collect();
            if keys.is_empty() {
                // No running entry. If the child is still reserved,
                // `start_delegation` is mid-setup and this failure beat the
                // `running` insert — buffer its detail for it to drain at
                // registration instead of no-oping. `buffer_child_failure` is a
                // no-op when the child isn't reserved, so a normal
                // post-resolution child teardown accumulates nothing.
                inner.buffer_child_failure(
                    child_connection_id,
                    terminal_error.map(|s| s.to_string()),
                );
                Vec::new()
            } else {
                drain_and_record_canceled(&mut inner, keys, &reason)
            }
        };
        for (task, duration_ms) in drained {
            // The child already disconnected/errored — disconnect-only teardown
            // (no spawner `cancel`, there's no live turn to interrupt).
            self.teardown_canceled_child(&task, duration_ms, false).await;
        }
        self.result_notify.notify_waiters();
    }

    /// Cascade-cancel every pending delegation owned by `parent_connection_id`
    /// when the parent **connection tears down** (disconnect / `run_connection`
    /// exit). Drops the parent's entire tool_call tracker bucket (`pending` +
    /// `consumed`) since the connection is going away. Runs fully inline — the
    /// connection is already exiting, so there is no next prompt to unblock.
    pub async fn cancel_by_parent(&self, parent_connection_id: &str) {
        let drained = self
            .drain_for_parent_cancel(parent_connection_id, false)
            .await;
        self.finalize_parent_cancel(drained).await;
    }

    /// Turn-scoped **detach** for a parent turn that just ended without
    /// consuming its results — a user interrupt/Cancel, or any non-`end_turn`
    /// turn exit. The dying turn's tool-call bookkeeping is separated, but its
    /// RUNNING CHILDREN ARE LEFT ALONE: delegated children are background work
    /// by the `delegate_to_agent` contract, the completed-cache outlives the
    /// turn, and the next turn's `get_delegation_status` collects their
    /// results — exactly the semantics an `end_turn` already has.
    ///
    /// This replaces the old cascade-cancel, which conflated "stop the
    /// parent's generation" with "kill its fan-out": on 2026-10-31 one
    /// coordinator lost seven children (~1.2 h of child time) to owner
    /// interrupts as mild as a mid-run progress question, each kill followed
    /// by a hand-written "the cancel was an interruption, not a business
    /// decision" recovery delegation.
    ///
    /// What this does: tombstone the cancelled turn's unclaimed `pending`
    /// tool_call ids into `consumed` (RETAINING the consumed memory — dropping
    /// it would let a host re-emit of an already-handled `tool_call_id`
    /// re-register and mis-bind the next same-key delegation on this live
    /// connection; see `drop_tool_calls_for_parent`). Synchronous by nature —
    /// the caller awaits it before the connection loop accepts the next
    /// prompt, so it can't race a next-turn registration.
    ///
    /// A delegation still in its SETUP window is the exception: its
    /// `delegate_to_agent` call has not answered yet, so the dying turn will
    /// never see its task_id and nothing could ever poll or cancel it. Those
    /// setups are flagged canceled (the same `inflight` flag a connection
    /// teardown uses), so `start_delegation` tears their child down at its
    /// next checkpoint instead of starting work nobody tracks — hosts that do
    /// send `notifications/cancelled` on an interrupt reach the same end via
    /// [`Self::cancel_by_external_handle`]. Only delegations whose ack already
    /// went out keep running.
    ///
    /// What else still kills children: `cancel_delegation` (the per-task
    /// tool), an explicit stop of the parent's work
    /// ([`Self::cancel_children_of_parent`]), a parent CONNECTION teardown
    /// ([`Self::cancel_by_parent`]), and the child's own terminal turn.
    pub async fn detach_parent_turn(&self, parent_connection_id: &str) {
        self.drop_tool_calls_for_parent(parent_connection_id, true)
            .await;
        self.pending
            .inner
            .lock()
            .await
            .mark_inflight_canceled_for_parent(parent_connection_id);
    }

    /// Cancel every delegation `parent_connection_id` still runs while the
    /// parent connection STAYS ALIVE — for an explicit stop of the parent's
    /// work (`ConnectionCommand::StopWork`, sent by
    /// `ConnectionManager::cancel_with_delegated_children` — a personal
    /// assistant stopping work it handed out, a chat channel's `/cancel`), not
    /// for a mere turn interrupt, which [`Self::detach_parent_turn`] handles.
    ///
    /// The fast part — tombstoning the tool_call tracker (RETAINING
    /// `consumed`, see `drop_tool_calls_for_parent`), flagging in-flight
    /// setups and draining the running tasks into the completed-cache as
    /// `Canceled` so the still-alive LLM can query them — runs inline; only
    /// the slow child teardown (meta/emit + spawner `cancel` / `disconnect`,
    /// which can block on slow agents) is backgrounded.
    pub async fn cancel_children_of_parent(&self, parent_connection_id: &str) {
        let drained = self
            .drain_for_parent_cancel(parent_connection_id, true)
            .await;
        let broker = self.clone();
        tokio::spawn(async move {
            broker.finalize_parent_cancel(drained).await;
        });
    }

    /// Fast, lock-guarded part of a parent cancel: drop/tombstone this parent's
    /// tool_call tracker (per `keep_consumed`, see `drop_tool_calls_for_parent`)
    /// and remove every running task it owns, returning them for the (slow)
    /// child teardown. Touches only the two broker mutexes — no spawner I/O — so
    /// it is safe to await inline in the connection loop before the next prompt
    /// is accepted.
    ///
    /// `keep_consumed` also governs the completed-cache: a **live-parent** cancel
    /// (`true`) records each drained task as `Canceled` so the still-alive
    /// connection's LLM can still query it; a **connection teardown** (`false`)
    /// drops the parent's whole completed-cache instead — the parent is gone, so
    /// nothing will query it.
    async fn drain_for_parent_cancel(
        &self,
        parent_connection_id: &str,
        keep_consumed: bool,
    ) -> Vec<(RunningTask, u64)> {
        // Also drain any tool_call ids captured ahead of an MCP round-trip that
        // never arrived — keeps the map bounded across parent reconnects.
        // Teardown drops the whole bucket; a live-parent cancel keeps
        // `consumed` so a later re-emit can't mis-bind the next delegation.
        self.drop_tool_calls_for_parent(parent_connection_id, keep_consumed)
            .await;
        let drained = {
            let mut inner = self.pending.inner.lock().await;
            // Flag every still-in-flight setup this parent owns in the SAME lock
            // acquisition that drains its running tasks: a delegation is then
            // caught either here (mid-setup → `start_delegation` tears its child
            // down at the next checkpoint) or by the running drain below (already
            // registered) — there is no interleaving where both miss it.
            inner.mark_inflight_canceled_for_parent(parent_connection_id);
            let keys: Vec<String> = inner
                .running
                .iter()
                .filter(|(_, v)| v.parent_connection_id == parent_connection_id)
                .map(|(k, _)| k.clone())
                .collect();
            if keep_consumed {
                // Live-parent cancel: connection stays alive → keep each
                // canceled result queryable.
                drain_and_record_canceled(&mut inner, keys, "parent canceled")
            } else {
                // Connection teardown: just remove the running tasks and drop the
                // whole completed-cache for this parent. No completed entry to
                // match, but still capture the elapsed once (at drain time) so
                // the teardown meta doesn't recompute it later.
                let drained: Vec<(RunningTask, u64)> = keys
                    .into_iter()
                    .map(|k| {
                        let task = inner.running.remove(&k).expect("key just observed");
                        let duration_ms = task.started_at.elapsed().as_millis() as u64;
                        (task, duration_ms)
                    })
                    .collect();
                inner.drop_completed_for_parent(parent_connection_id);
                drained
            }
        };
        self.result_notify.notify_waiters();
        drained
    }

    /// Slow part of a parent cancel: for each drained task, patch the parent
    /// meta, emit `DelegationCompleted`, and tear the child down. The canceled
    /// result was already recorded into `completed` (live-parent cancel) by
    /// `drain_for_parent_cancel` under the lock, so this is pure I/O. Split out
    /// so a live-parent cancel can background it without delaying the fast
    /// drain.
    async fn finalize_parent_cancel(&self, drained: Vec<(RunningTask, u64)>) {
        for (task, duration_ms) in drained {
            // A turn was in flight → cancel + disconnect.
            self.teardown_canceled_child(&task, duration_ms, true).await;
        }
    }

    /// Shared canceled-child teardown: best-effort `failed`/`canceled` meta
    /// patch (so a parent-side snapshot post-cancel shows the delegation as
    /// canceled rather than stuck on "running"), a `DelegationCompleted` err
    /// event, then child teardown. `cancel_turn` is `true` when a turn is in
    /// flight (cancel + disconnect) and `false` when the child already
    /// disconnected/errored (disconnect only). Does NOT touch the pending maps —
    /// the caller already migrated the task into `completed`.
    ///
    /// `duration_ms` is the elapsed captured by `drain_and_record_canceled` at
    /// drain time — reused here (not recomputed) so the parent-card meta matches
    /// the completed-cache duration the status/cancel cards report, even when
    /// this teardown is backgrounded.
    async fn teardown_canceled_child(
        &self,
        task: &RunningTask,
        duration_ms: u64,
        cancel_turn: bool,
    ) {
        self.write_meta_if_real(
            &task.parent_connection_id,
            &task.parent_tool_use_id,
            build_delegation_meta(
                "failed",
                Some(&task.child_connection_id),
                Some(task.child_conversation_id),
                Some("canceled"),
                None,
                Some(duration_ms),
                Some(&task.task_preview),
                Some(&task.task_id),
                task.assistant.as_ref(),
            ),
        )
        .await;
        self.emit_completed_if_real(
            &task.parent_connection_id,
            &task.parent_tool_use_id,
            &task.child_connection_id,
            task.child_conversation_id,
            task.agent_type,
            task.assistant.as_ref(),
            DelegationResultSummary::Err {
                error_code: "canceled".to_string(),
            },
        )
        .await;
        if cancel_turn {
            let _ = self.spawner.cancel(&task.child_connection_id).await;
        }
        let _ = self.spawner.disconnect(&task.child_connection_id).await;
    }

    /// Backs the `get_delegation_status` tool for a single task id — a thin
    /// wrapper over [`Self::get_tasks_status`] so the single- and batch-poll
    /// paths share one snapshot/wait implementation. A one-id batch's
    /// "any task settled" wake condition is exactly "this task settled", so the
    /// blocking semantics are identical to the historical single-task loop.
    pub async fn get_task_status(
        &self,
        parent_connection_id: &str,
        parent_conversation_id: Option<i32>,
        task_id: &str,
        wait: StatusWait,
    ) -> DelegationTaskReport {
        let ids = [task_id.to_string()];
        self.get_tasks_status(parent_connection_id, parent_conversation_id, &ids, wait)
            .await
            .pop()
            .unwrap_or_else(|| unknown_report(task_id))
    }

    /// Wake every parked status long-poll so it can re-probe its children.
    ///
    /// Called by the lifecycle dispatcher when ANY connection raises or resolves
    /// a blocking prompt — permission, question, or plan approval. Cheap and
    /// unconditional: these events are rare, and a wake for a connection that
    /// isn't anybody's delegation child just re-snapshots and re-parks, exactly
    /// like the spurious wakes `get_tasks_status` already tolerates.
    pub fn note_blocking_changed(&self) {
        self.result_notify.notify_waiters();
    }

    /// Backs the batch `get_delegation_status` tool. Resolves the status of one
    /// or many task ids in a single pass — each from the completed-cache, then
    /// the running set, then the DB fallback — scoped to the calling parent (a
    /// task owned by another parent reports `Unknown`, never leaking it). Returns
    /// one report per requested id, in request order.
    ///
    /// Blocking obeys [`StatusWait`]: `Immediate` returns the first snapshot.
    /// `Bounded`/`Infinite` return as soon as ANY requested task is terminal —
    /// INCLUDING one already terminal at entry, so a completed result is never
    /// held hostage to a long-running sibling (the caller re-polls the
    /// still-running ids to collect the rest) — **or as soon as one becomes
    /// blocked on a user decision**. Only an all-running, nothing-newly-blocked
    /// batch parks: it wakes when a task settles (the running count drops below
    /// the total), when a child raises a blocking prompt, or — for `Bounded` —
    /// when the deadline elapses. An all-settled batch returns immediately even
    /// under `Infinite`, so it never parks forever.
    ///
    /// The blocked-return is what closes #447. Without it, a child that hits a
    /// permission prompt parks the parent's `wait_ms: 0` call for as long as the
    /// user takes to notice — indefinitely, for an unattended run — and the
    /// orchestrating LLM cannot even report the stall, because "working" and
    /// "waiting on a human" look identical from here. Each blocking prompt is
    /// surfaced ONCE (see `RunningTask::last_surfaced_block`), so re-polling an
    /// already-reported block goes back to waiting rather than spinning.
    ///
    /// A child that has replied while something it started still runs returns
    /// the same way, once, with that reply (see `RunningTask::held`): what runs
    /// may never end, and the caller may have no need of it.
    pub async fn get_tasks_status(
        &self,
        parent_connection_id: &str,
        parent_conversation_id: Option<i32>,
        task_ids: &[String],
        wait: StatusWait,
    ) -> Vec<DelegationTaskReport> {
        self.answer_status(parent_connection_id, parent_conversation_id, task_ids, wait)
            .await
            .0
    }

    /// [`Self::get_tasks_status`], with the claim on the early replies told in
    /// the reports, if any. Whoever can't deliver the reports gives it back
    /// ([`Self::untell_early_replies`]).
    pub(super) async fn answer_status(
        &self,
        parent_connection_id: &str,
        parent_conversation_id: Option<i32>,
        task_ids: &[String],
        wait: StatusWait,
    ) -> (Vec<DelegationTaskReport>, Option<u64>) {
        if task_ids.is_empty() {
            return (Vec::new(), None);
        }
        // A bounded wait gets a single fixed deadline; Immediate and Infinite
        // carry none — Immediate returns on the first pass, Infinite parks on
        // `result_notify` until a task is terminal or newly blocked.
        let deadline = match wait {
            StatusWait::Bounded(ms) => Some(Instant::now() + Duration::from_millis(ms)),
            StatusWait::Immediate | StatusWait::Infinite => None,
        };
        loop {
            // Arm the notify BEFORE the snapshot so a completion landing between
            // the snapshot and the await isn't lost (enable() registers now).
            let notified = self.result_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            // One lock acquisition classifies every requested id. The async
            // resolution of running (live reply) / not-in-memory (DB) ids is
            // deferred to `assemble_reports`, OUTSIDE this lock.
            let classes: Vec<StatusClass> = {
                let inner = self.pending.inner.lock().await;
                task_ids
                    .iter()
                    .map(|id| classify_locked(&inner, parent_connection_id, id))
                    .collect()
            };
            let running_count = classes
                .iter()
                .filter(|c| matches!(c, StatusClass::Running { .. }))
                .count();

            // Probe each running child for a blocking prompt. Done HERE, after
            // the pending lock was dropped at the end of the block above and
            // before any early return, because it takes the child's
            // `SessionState` lock — the same ordering `attach_live_reply` has
            // always used. The result rides along to `assemble_reports` so a
            // pass never probes the same child twice.
            let blocked = self.probe_blocked(&classes).await;

            // Return now when the poll is Immediate, OR when at least one
            // requested task is already (or now) terminal — i.e. not EVERY task
            // is still running. This honors the contract "returns as soon as ANY
            // requested task reaches a terminal state": a mixed [terminal,
            // running] batch surfaces the terminal report immediately instead of
            // holding it hostage to a long-running sibling, and the caller
            // re-polls (narrowing to the still-running ids) to collect the rest.
            // `running_count == 0` (all settled) is the special case that also
            // makes Infinite safe. The id set is fixed and a task can only LEAVE
            // the running map during a wait (never (re)enter), so once a parked
            // all-running batch is woken by a settle the count has dropped below
            // the total and this returns; a spurious wake (another parent's task)
            // re-snapshots all-running and re-parks.
            //
            // So does a child's early reply.
            let early = early_replies(task_ids, &classes, &blocked);
            if matches!(wait, StatusWait::Immediate)
                || running_count < task_ids.len()
                || !early.is_empty()
            {
                let reports = self
                    .assemble_reports(parent_conversation_id, task_ids, classes, blocked)
                    .await;
                if early.is_empty() {
                    return (reports, None);
                }
                // Last, with nothing awaited after it: an answer dropped before
                // it was ready has told nothing. One that another answer was
                // ahead of is made anew.
                if let Some(claim) = self.claim_early_replies(&early).await {
                    return (reports, Some(claim));
                }
                continue;
            }
            // Every task is still running, but one of them just parked on the
            // user. That is not progress and no completion signal is coming
            // until a human acts, so stop waiting and say so. The claim marks
            // each prompt as surfaced, so the NEXT poll on the same prompt falls
            // through to the park below instead of returning instantly.
            let claimed = self.claim_new_blocks(task_ids, &blocked).await;
            if claimed.any_claimed {
                let reports = self
                    .assemble_reports(parent_conversation_id, task_ids, classes, blocked)
                    .await;
                return (reports, None);
            }
            // A `Bounded` wait gives up at its deadline and returns the running
            // snapshot.
            let now = Instant::now();
            if deadline.is_some_and(|d| now >= d) {
                let reports = self
                    .assemble_reports(parent_conversation_id, task_ids, classes, blocked)
                    .await;
                return (reports, None);
            }
            // Park until the next completion signal — bounded by the deadline
            // when there is one, and ALWAYS bounded by `retry_at` when a
            // suppressed block is waiting to become reportable again. Without
            // that second bound an `Infinite` wait would park on a notify that
            // nothing is going to fire: a child parked on a permission emits
            // nothing further by itself, so the resurface valve would never get
            // a chance to run and a report lost in transit would strand the
            // caller for good.
            let wake_at = match (deadline, claimed.retry_at) {
                (Some(d), Some(r)) => Some(d.min(r)),
                (d, r) => d.or(r),
            };
            match wake_at {
                Some(t) => {
                    let remaining = t.saturating_duration_since(now);
                    tokio::select! {
                        _ = &mut notified => {}
                        _ = tokio::time::sleep(remaining) => {}
                    }
                }
                None => {
                    notified.await;
                }
            }
            // Loop: re-snapshot (a task likely just completed, the deadline
            // passed and the next pass returns the running snapshot, or a
            // suppressed block is now reportable again).
        }
    }

    /// Ask each `Running` entry's child what it is blocked on, position-aligned
    /// with `classes` (non-running slots are `None`). One probe per child per
    /// pass; must be called with the pending lock RELEASED (it takes the child's
    /// `SessionState` lock).
    async fn probe_blocked(&self, classes: &[StatusClass]) -> Vec<Option<BlockedOn>> {
        let mut out = Vec::with_capacity(classes.len());
        for class in classes {
            let blocked = match class {
                StatusClass::Running {
                    child_connection_id,
                    ..
                } => self.live_reply_lookup.blocked_on(child_connection_id).await,
                _ => None,
            };
            out.push(blocked);
        }
        out
    }

    /// Claim the blocking prompts in `blocked` that are reportable right now,
    /// returning whether any was — and, when none was, the earliest [`Instant`]
    /// at which one becomes reportable again.
    ///
    /// This is the ratchet: a `wait_ms: 0` poll returns the first time a child
    /// parks, but a re-poll while the SAME prompt is still unanswered finds
    /// nothing new and goes back to waiting — otherwise the caller's wait loop
    /// would return instantly forever and burn a round-trip per iteration while
    /// the user is simply slow to click. A second, different prompt is new
    /// again and returns, and so does the same prompt once
    /// [`BLOCK_RESURFACE_INTERVAL`] has passed (the delivery-failure valve — see
    /// [`RunningTask::last_surfaced_block`]).
    ///
    /// Positionally aligned with `task_ids`. Silently skips ids no longer in the
    /// running map (settled between the snapshot and here) — those return via
    /// the terminal path on the next pass anyway.
    async fn claim_new_blocks(
        &self,
        task_ids: &[String],
        blocked: &[Option<BlockedOn>],
    ) -> ClaimedBlocks {
        let mut out = ClaimedBlocks::default();
        if blocked.iter().all(|b| b.is_none()) {
            return out;
        }
        let now = Instant::now();
        let mut inner = self.pending.inner.lock().await;
        for (id, blocked) in task_ids.iter().zip(blocked) {
            let Some(blocked) = blocked else { continue };
            let Some(task) = inner.running.get_mut(id) else {
                continue;
            };
            if let Some(prev) = task.last_surfaced_block.as_ref() {
                if prev.request_id == blocked.request_id {
                    let due = prev.at + self.block_resurface;
                    if now < due {
                        // Not reportable yet. Deliberately does NOT refresh
                        // `at` — that would push the valve out forever under
                        // repeated polling.
                        out.retry_at = Some(out.retry_at.map_or(due, |t: Instant| t.min(due)));
                        continue;
                    }
                }
            }
            task.last_surfaced_block = Some(SurfacedBlock {
                request_id: blocked.request_id.clone(),
                at: now,
            });
            out.any_claimed = true;
        }
        out
    }

    /// Mark `early`, the replies in an answer that is ready, as told: all of
    /// them, or `None` when one was told or added to in the meantime.
    async fn claim_early_replies(&self, early: &[(String, String)]) -> Option<u64> {
        let mut inner = self.pending.inner.lock().await;
        let current = early.iter().all(|(id, reply)| {
            let held = inner.running.get(id).and_then(|task| task.held.as_ref());
            held.is_some_and(|held| held.told.is_none() && held.reply_so_far() == *reply)
        });
        if !current {
            return None;
        }
        let claim = inner.tick();
        for (id, _) in early {
            if let Some(held) = inner.running.get_mut(id).and_then(|task| task.held.as_mut()) {
                held.told = Some(claim);
            }
        }
        Some(claim)
    }

    /// The answer with this claim ([`Self::answer_status`]) didn't reach the
    /// delegating agent: the next one tells its early replies again, but for
    /// those another answer has told since.
    pub(super) async fn untell_early_replies(&self, claim: u64) {
        {
            let mut inner = self.pending.inner.lock().await;
            for held in inner.running.values_mut().filter_map(|task| task.held.as_mut()) {
                if held.told == Some(claim) {
                    held.told = None;
                }
            }
        }
        self.result_notify.notify_waiters();
    }

    /// Finish a batch status pass: resolve each [`StatusClass`] into a final
    /// report AFTER the pending lock is released. `Running` ids get their latest
    /// live reply (or blocking prompt) attached; `NotInMemory` ids fall back to
    /// the DB status lookup. Reports come back in `task_ids` order.
    ///
    /// `blocked` is the already-probed result from [`Self::probe_blocked`] for
    /// this same pass, position-aligned with `classes`.
    async fn assemble_reports(
        &self,
        parent_conversation_id: Option<i32>,
        task_ids: &[String],
        classes: Vec<StatusClass>,
        blocked: Vec<Option<BlockedOn>>,
    ) -> Vec<DelegationTaskReport> {
        let mut out = Vec::with_capacity(classes.len());
        let mut blocked = blocked.into_iter().chain(std::iter::repeat_with(|| None));
        for (id, class) in task_ids.iter().zip(classes) {
            let blocked = blocked.next().flatten();
            let report = match class {
                StatusClass::Settled(report) => report,
                StatusClass::Running {
                    mut report,
                    child_connection_id,
                    held,
                    early_reply,
                } => {
                    let wait = match (&blocked, &early_reply, report.child_conversation_id) {
                        (None, None, Some(child)) => self.status_lookup.wait_of(child).await,
                        _ => None,
                    };
                    match (blocked, wait) {
                        // A blocked child's last reply is stale by definition —
                        // it is what it said BEFORE it stopped — so the block
                        // replaces it rather than competing with it. The same
                        // goes for one that waits for its source.
                        (Some(blocked), _) => attach_blocked(&mut report, blocked),
                        (None, Some(wait)) => attach_waiting(&mut report, &wait, WAIT_ON),
                        (None, None) if held => {
                            self.attach_held(&mut report, &child_connection_id, early_reply)
                                .await
                        }
                        (None, None) => {
                            self.attach_live_reply(&mut report, &child_connection_id)
                                .await
                        }
                    }
                    // The steps it got through stay true while it waits, so
                    // they ride along either way.
                    report.progress = self.live_reply_lookup.progress(&child_connection_id).await;
                    report
                }
                StatusClass::NotInMemory => self.status_from_db(parent_conversation_id, id).await,
            };
            out.push(report);
        }
        out
    }

    /// Upgrade a running report's bare `"Running."` message with the child's
    /// latest one-line activity, so the parent LLM gets a concrete sign of
    /// progress it can report in one shot (instead of polling-and-narrating).
    /// Called only on the actual running-return paths, AFTER the pending lock is
    /// released. A no-op when the lookup has nothing (default Noop lookup, child
    /// gone, or no live output yet) — the report stays `"Running."`.
    ///
    /// The hint goes on its OWN line (`"Running.\nLatest sub-agent reply: …"`),
    /// not appended to the marker line. On hosts that persist only the
    /// `CallToolResult` content text (e.g. Claude Code), the frontend recognizes
    /// a still-running poll by the standalone first line `"Running."` — keeping
    /// the child-controlled reply text on a separate line means a *completed*
    /// result that merely starts with "Running. …" can never be misread as
    /// running. See `textRunningStatus` in `src/lib/delegation-status.ts`.
    async fn attach_live_reply(
        &self,
        report: &mut DelegationTaskReport,
        child_connection_id: &str,
    ) {
        if let Some(reply) = self
            .live_reply_lookup
            .latest_reply(child_connection_id)
            .await
        {
            report.message = Some(format!("Running.\nLatest sub-agent reply: {reply}"));
        }
    }

    /// Say in a held child's report what still runs behind its reply, with the
    /// reply itself while the delegating agent hasn't had it. A child that is at
    /// work again reads as any other.
    async fn attach_held(
        &self,
        report: &mut DelegationTaskReport,
        child_connection_id: &str,
        early_reply: Option<String>,
    ) {
        let running = self.live_reply_lookup.behind_the_turn(child_connection_id).await;
        if early_reply.is_none() && running.is_none() {
            return self.attach_live_reply(report, child_connection_id).await;
        }
        let running = running.unwrap_or_default();
        report.message = Some(held_message(&running, early_reply.as_deref()));
    }

    /// Backs the `cancel_delegation` tool. Cancels a running task owned by the
    /// caller (recording it `Canceled` + tearing the child down) and returns the
    /// resulting report. A task that already finished returns its terminal
    /// report; one not in memory falls back to the DB status (a finished task
    /// can't be canceled) — unless it would go on by itself later, which this
    /// ends. Parent-scoped like `get_task_status`.
    pub async fn cancel_task_by_id(
        &self,
        parent_connection_id: &str,
        parent_conversation_id: Option<i32>,
        task_id: &str,
    ) -> DelegationTaskReport {
        let drained = {
            let mut inner = self.pending.inner.lock().await;
            if let Some(c) = inner.completed.get(task_id) {
                if c.parent_connection_id == parent_connection_id {
                    return completed_report(task_id, c);
                }
                return unknown_report(task_id);
            }
            match inner.running.get(task_id) {
                Some(r) if r.parent_connection_id == parent_connection_id => {
                    drain_and_record_canceled(
                        &mut inner,
                        vec![task_id.to_string()],
                        "canceled by request",
                    )
                    .pop()
                }
                Some(_) => return unknown_report(task_id),
                None => None,
            }
        };
        match drained {
            Some((task, duration_ms)) => {
                // A turn is in flight → cancel + disconnect. Reuse the duration
                // captured at drain time for both the teardown meta and the
                // report, so all three (completed-cache, meta, report) agree.
                self.teardown_canceled_child(&task, duration_ms, true).await;
                self.result_notify.notify_waiters();
                report_from_outcome(
                    Some(task_id.to_string()),
                    Some(task.agent_type),
                    &canceled_outcome(task.child_conversation_id, "canceled by request"),
                    Some(duration_ms),
                )
                .with_assistant(task.assistant.as_ref())
            }
            None => {
                self.end_wait_by_id(parent_conversation_id, task_id).await;
                self.status_from_db(parent_conversation_id, task_id).await
            }
        }
    }

    /// End the wait of a child that no task in memory stands for: stopped by its
    /// source before a restart, it would still go on once that works again.
    async fn end_wait_by_id(&self, parent_conversation_id: Option<i32>, task_id: &str) {
        let Some(row) = self.status_lookup.find_by_call_id(task_id).await else {
            return;
        };
        let child = row.child_conversation_id;
        if parent_conversation_id.is_some()
            && row.parent_id == parent_conversation_id
            && !self.spawner.has_live_connection_for_conversation(child).await
        {
            self.status_lookup.end_wait(child).await;
        }
    }

    /// Backs `steer_delegation`: the running child a message for `task_id`
    /// goes to — or, for a task that is not running (finished, failed,
    /// canceled, interrupted), the refusal saying so. Scoped like
    /// [`Self::cancel_task_by_id`]: another parent's task, or one never seen,
    /// reads as unknown.
    ///
    /// Only the lookup: delivery is the caller's, through the child's own
    /// live-feedback channel. The task may still end between this answer and
    /// that delivery, which the channel then refuses as having no turn.
    pub async fn steer_target(
        &self,
        parent_connection_id: &str,
        parent_conversation_id: Option<i32>,
        task_id: &str,
    ) -> SteerTarget {
        let ended = {
            let inner = self.pending.inner.lock().await;
            if let Some(c) = inner.completed.get(task_id) {
                if c.parent_connection_id != parent_connection_id {
                    return SteerTarget::Refused(unknown_report(task_id));
                }
                Some(completed_report(task_id, c))
            } else {
                match inner.running.get(task_id) {
                    Some(r) if r.parent_connection_id == parent_connection_id => {
                        return SteerTarget::Running {
                            child_connection_id: r.child_connection_id.clone(),
                            report: running_report(task_id, r),
                        };
                    }
                    Some(_) => return SteerTarget::Refused(unknown_report(task_id)),
                    None => None,
                }
            }
        };
        let report = match ended {
            Some(report) => report,
            None => self.status_from_db(parent_conversation_id, task_id).await,
        };
        if report.status == TaskStatus::Unknown {
            return SteerTarget::Refused(report);
        }
        let why = not_running_steer_reason(report.status);
        SteerTarget::Refused(not_steered_report(report, why))
    }

    /// DB status fallback for a task evicted from / never in the in-memory maps.
    /// Scopes to the caller's conversation: a child whose `parent_id` doesn't
    /// match (or when the caller has no active conversation) reports `Unknown`.
    async fn status_from_db(
        &self,
        parent_conversation_id: Option<i32>,
        task_id: &str,
    ) -> DelegationTaskReport {
        match self.status_lookup.find_by_call_id(task_id).await {
            Some(rec)
                if parent_conversation_id.is_some() && rec.parent_id == parent_conversation_id =>
            {
                // Not in memory, so not a running delegation of this app run:
                // a running row nothing drives is what `resume_delegation`
                // calls a stale crash leftover.
                let stranded = rec.status == TaskStatus::Running
                    && !self
                        .spawner
                        .has_live_connection_for_conversation(rec.child_conversation_id)
                        .await;
                let mut report = db_report(task_id, &rec, stranded);
                // A restart leaves the row of a child that waits looking
                // interrupted, but the wait goes on.
                if matches!(
                    rec.status,
                    TaskStatus::Running | TaskStatus::Canceled | TaskStatus::Failed
                ) {
                    let wait = self.status_lookup.wait_of(rec.child_conversation_id).await;
                    if let Some(wait) = wait {
                        attach_waiting(&mut report, &wait, ASK_LATER);
                    }
                }
                report
            }
            _ => unknown_report(task_id),
        }
    }

    /// Backs the `resume_delegation` tool: bring an INTERRUPTED delegation task
    /// back to life under its original `task_id`.
    ///
    /// Resumable states — and nothing else:
    ///   * `Canceled` — explicit `cancel_delegation`, parent teardown, a child
    ///     process dying without `TurnComplete`, or app shutdown; the child row
    ///     records `cancelled`.
    ///   * A stale `in_progress` child row with NO live connection — the
    ///     leftover of a hard crash that never ran any cancel path.
    ///   * A row that says the turn failed, with nothing in memory on how: a
    ///     crash, or a child process dying mid-turn, leaves the same one.
    ///
    /// Everything else is refused with `error_code: "not_resumable"` and the
    /// task's actual status: a running task keeps running (poll it), and a
    /// `Completed` / `Failed` task ended by its own doing — resuming it would
    /// be a new iteration on the original task, which this tool deliberately
    /// does not do (that is `delegate_to_agent`'s job). The same contract is
    /// why there is no task-text parameter: the child continues the ORIGINAL
    /// task in its own resumed session (`session/load` via the row's
    /// `external_id`), nudged by a fixed continuation prompt that may carry
    /// only the bounded `reason` as interruption context.
    ///
    /// The resumed run KEEPS the task id: the child row already persists it as
    /// `delegation_call_id`, so the lifecycle's TurnComplete routing
    /// (`forward_turn_complete_to_broker` → [`Self::complete_call`]) re-arms
    /// automatically once the continuation prompt lands in the same row — and
    /// the caller's `get_delegation_status` / `cancel_delegation` keep working
    /// on the id they already hold. Ownership is re-anchored to the CALLER:
    /// the registered [`RunningTask`] carries the calling connection (the
    /// original one is usually gone — that is why the task needed resuming),
    /// while meta writes / events reuse the row's original
    /// `parent_tool_use_id` so the parent's original delegation card re-binds
    /// to the resumed child.
    #[tracing::instrument(target = "codeg_lib::acp::delegation::broker", 
        name = "delegation_resume",
        skip_all,
        fields(
            parent_connection_id = %req.parent_connection_id,
            task_id = %req.task_id,
            child_connection_id = tracing::field::Empty,
        )
    )]
    pub async fn resume_delegation(&self, req: ResumeDelegationRequest) -> DelegationTaskReport {
        // Same parent-cancel coverage contract as `start_delegation`: register
        // the in-flight setup FIRST so a parent cancel landing anywhere from
        // here to park reaches it; deregistered on every exit path.
        let inflight_id = self
            .pending
            .inner
            .lock()
            .await
            .register_inflight(&req.parent_connection_id);
        // Pre-cancel short-circuit — the companion already received
        // `notifications/cancelled` for this `tools/call` before we started.
        // No tool-call claim to drain here: the resume tool never claims
        // delegate-keyed ACP ids.
        if let Some(handle) = req.external_handle.as_deref() {
            if self.take_pre_canceled_handle(handle).await {
                self.drop_inflight(inflight_id).await;
                let (agent_type, assistant) = self.owned_task_identity(&req).await;
                return report_from_outcome(
                    Some(req.task_id.clone()),
                    agent_type,
                    &DelegationOutcome::from_err(
                        DelegationError::Canceled {
                            reason: "canceled before resume".into(),
                        },
                        None,
                    ),
                    None,
                )
                .with_assistant(assistant.as_ref());
            }
        }
        let cfg = self.config_snapshot().await;
        if !cfg.enabled {
            self.drop_inflight(inflight_id).await;
            let (agent_type, assistant) = self.owned_task_identity(&req).await;
            return report_from_outcome(
                Some(req.task_id.clone()),
                agent_type,
                &DelegationOutcome::from_err(
                    DelegationError::Canceled {
                        reason: "delegation disabled".into(),
                    },
                    None,
                ),
                None,
            )
            .with_assistant(assistant.as_ref());
        }

        // --- In-memory gate ---------------------------------------------------
        // One lock pass over the live maps. Only a CANCELED, caller-owned cached
        // entry may proceed (its removal is deferred to the registration lock so
        // a failed resume leaves the record answering status queries); a running
        // task and fresher terminal states refuse, and cross-parent hits stay
        // opaque — exactly the `classify_locked` scoping rules.
        //
        // A proceed also CLAIMS the id in `resuming` (same lock), which is what
        // stops two concurrent resumes of one task from both passing this gate
        // and spawning two children onto the same agent session. In the
        // not-in-memory branch ownership isn't proven yet, so a failed claim is
        // carried as `claimed: false` and only refused AFTER the DB ownership
        // check — refusing it here would leak the task's existence to a caller
        // who merely guessed the id.
        enum MemGate {
            Proceed { claimed: bool },
            Refuse(Box<DelegationTaskReport>),
        }
        let gate = {
            let mut inner = self.pending.inner.lock().await;
            if let Some(c) = inner.completed.get(&req.task_id) {
                if c.parent_connection_id != req.parent_connection_id {
                    MemGate::Refuse(Box::new(unknown_report(&req.task_id)))
                } else {
                    // Copy the report fields out so the `completed` borrow ends
                    // before the Canceled arm's mutable `resuming` claim.
                    let (status, child_conversation_id, agent_type, assistant) = (
                        c.status,
                        c.child_conversation_id,
                        c.agent_type,
                        c.assistant.clone(),
                    );
                    match status {
                        TaskStatus::Canceled => {
                            // Caller-owned — safe to name the contention.
                            if inner.resuming.insert(req.task_id.clone()) {
                                MemGate::Proceed { claimed: true }
                            } else {
                                MemGate::Refuse(Box::new(not_resumable_report(
                                    &req.task_id,
                                    status,
                                    Some(child_conversation_id),
                                    Some(agent_type),
                                    "a resume of this task is already in progress.",
                                ).with_assistant(assistant.as_ref())))
                            }
                        }
                        TaskStatus::Completed => MemGate::Refuse(Box::new(not_resumable_report(
                            &req.task_id,
                            status,
                            Some(child_conversation_id),
                            Some(agent_type),
                            "the task already completed — resume only applies to a \
                             canceled or interrupted task. Start a new \
                             delegate_to_agent call for follow-up work.",
                        ).with_assistant(assistant.as_ref()))),
                        _ => MemGate::Refuse(Box::new(not_resumable_report(
                            &req.task_id,
                            status,
                            Some(child_conversation_id),
                            Some(agent_type),
                            "the task ended in failure rather than being \
                             interrupted — resume only applies to a canceled or \
                             interrupted task. Start a new delegate_to_agent call \
                             to retry it.",
                        ).with_assistant(assistant.as_ref()))),
                    }
                }
            } else if let Some(r) = inner.running.get(&req.task_id) {
                if r.parent_connection_id != req.parent_connection_id {
                    MemGate::Refuse(Box::new(unknown_report(&req.task_id)))
                } else {
                    MemGate::Refuse(Box::new(not_resumable_report(
                        &req.task_id,
                        TaskStatus::Running,
                        Some(r.child_conversation_id),
                        Some(r.agent_type),
                        "the task is still running — resume only applies to a \
                         canceled or interrupted task. Poll it with \
                         get_delegation_status (or stop it with cancel_delegation) \
                         instead.",
                    ).with_assistant(r.assistant.as_ref())))
                }
            } else {
                let claimed = inner.resuming.insert(req.task_id.clone());
                MemGate::Proceed { claimed }
            }
        };
        let claimed = match gate {
            MemGate::Refuse(report) => {
                self.drop_inflight(inflight_id).await;
                return *report;
            }
            MemGate::Proceed { claimed } => claimed,
        };

        // Everything past the gate runs in a helper so this single exit point
        // can release the claim on EVERY path — success (the task is in
        // `running` by then, which re-arms the gate's normal refusals) and
        // failure alike. A `claimed: false` outcome belongs to the concurrent
        // resume that holds it; never released here.
        let claim_key = req.task_id.clone();
        let report = self
            .resume_delegation_gated(req, inflight_id, cfg, claimed)
            .await;
        if claimed {
            self.pending.inner.lock().await.resuming.remove(&claim_key);
        }
        report
    }

    /// Whose task a resume refused before reaching its gates names: its agent
    /// and assistant — but only when the caller owns it, in memory or on the
    /// child's row. Nothing for anyone else's task, or an unknown one.
    async fn owned_task_identity(
        &self,
        req: &ResumeDelegationRequest,
    ) -> (Option<AgentType>, Option<AssistantRef>) {
        {
            let inner = self.pending.inner.lock().await;
            if let Some(c) = inner.completed.get(&req.task_id) {
                return if c.parent_connection_id == req.parent_connection_id {
                    (Some(c.agent_type), c.assistant.clone())
                } else {
                    (None, None)
                };
            }
            if let Some(r) = inner.running.get(&req.task_id) {
                return if r.parent_connection_id == req.parent_connection_id {
                    (Some(r.agent_type), r.assistant.clone())
                } else {
                    (None, None)
                };
            }
        }
        match self.status_lookup.find_by_call_id(&req.task_id).await {
            Some(rec) if rec.parent_id == Some(req.parent_conversation_id) => {
                (Some(rec.agent_type), rec.assistant)
            }
            _ => (None, None),
        }
    }

    /// The post-gate body of [`Self::resume_delegation`]: DB context + status
    /// gates, child re-spawn, continuation send, and registration. Split out so
    /// the caller can release the `resuming` claim at one exit point.
    async fn resume_delegation_gated(
        &self,
        req: ResumeDelegationRequest,
        inflight_id: u64,
        cfg: DelegationConfig,
        claimed: bool,
    ) -> DelegationTaskReport {
        // --- DB context + status gate -----------------------------------------
        // The DB row is authoritative for resumability even when the in-memory
        // cache still remembers the cancel: the user may have driven the child
        // session onward in the meantime, and resuming over that would be a new
        // iteration in disguise.
        let Some(ctx) = self
            .status_lookup
            .find_resume_context_by_call_id(&req.task_id)
            .await
        else {
            self.drop_inflight(inflight_id).await;
            return unknown_report(&req.task_id);
        };
        // Every report from here on names the assistant the child ran as (an
        // `Unknown` one excepted — see `with_assistant`).
        let identity = ctx.assistant.identity();
        self.resume_with_context(req, inflight_id, cfg, claimed, ctx)
            .await
            .with_assistant(identity.as_ref())
    }

    /// [`Self::resume_delegation_gated`] once the child row's context is in
    /// hand: ownership and status gates, re-spawn, continuation send, and
    /// registration.
    async fn resume_with_context(
        &self,
        req: ResumeDelegationRequest,
        inflight_id: u64,
        cfg: DelegationConfig,
        claimed: bool,
        ctx: ChildResumeContext,
    ) -> DelegationTaskReport {
        let identity = ctx.assistant.identity();
        if ctx.parent_id != Some(req.parent_conversation_id) {
            self.drop_inflight(inflight_id).await;
            return unknown_report(&req.task_id);
        }
        // Deferred claim-contention refusal (see the gate): the caller owns the
        // task, so naming the in-flight resume leaks nothing.
        if !claimed {
            self.drop_inflight(inflight_id).await;
            return not_resumable_report(
                &req.task_id,
                ctx.status,
                Some(ctx.child_conversation_id),
                Some(ctx.agent_type),
                "a resume of this task is already in progress.",
            );
        }
        match ctx.status {
            // Recorded canceled — the canonical interrupted state — or failed,
            // which a turn that was cut off is recorded as too.
            TaskStatus::Canceled | TaskStatus::Failed => {}
            // `in_progress` row: a live connection means the child session is
            // genuinely active (either as somebody's running delegation or
            // driven by the user in a tab) — hands off. No live connection
            // means a hard crash stranded the row mid-run: the exact
            // "unexpected termination" this tool exists for.
            TaskStatus::Running => {
                if self
                    .spawner
                    .has_live_connection_for_conversation(ctx.child_conversation_id)
                    .await
                {
                    self.drop_inflight(inflight_id).await;
                    return not_resumable_report(
                        &req.task_id,
                        TaskStatus::Running,
                        Some(ctx.child_conversation_id),
                        Some(ctx.agent_type),
                        "the child session is currently active — resume only \
                         applies to a canceled or interrupted task.",
                    );
                }
            }
            TaskStatus::Completed => {
                self.drop_inflight(inflight_id).await;
                return not_resumable_report(
                    &req.task_id,
                    TaskStatus::Completed,
                    Some(ctx.child_conversation_id),
                    Some(ctx.agent_type),
                    "the task already completed — resume only applies to a \
                     canceled or interrupted task. Start a new delegate_to_agent \
                     call for follow-up work.",
                );
            }
            TaskStatus::Unknown => {
                self.drop_inflight(inflight_id).await;
                return unknown_report(&req.task_id);
            }
        }
        let Some(external_id) = ctx.external_id.clone() else {
            self.drop_inflight(inflight_id).await;
            return not_resumable_report(
                &req.task_id,
                ctx.status,
                Some(ctx.child_conversation_id),
                Some(ctx.agent_type),
                "no agent session id was recorded for the child session, so \
                 there is nothing to load. Start a new delegate_to_agent call \
                 instead.",
            );
        };
        let Some(working_dir) = ctx.working_dir.clone() else {
            self.drop_inflight(inflight_id).await;
            return not_resumable_report(
                &req.task_id,
                ctx.status,
                Some(ctx.child_conversation_id),
                Some(ctx.agent_type),
                "the child session's project folder no longer exists. Start a \
                 new delegate_to_agent call in a valid directory instead.",
            );
        };

        let assistant = match &ctx.assistant {
            ResumeAssistant::None => None,
            ResumeAssistant::Snapshot(assistant) => Some(assistant),
            ResumeAssistant::Unrecoverable { bot_uid, .. } => {
                self.drop_inflight(inflight_id).await;
                // Named as a new call would name it: the owner's assistant
                // by its uid, an old one by its id.
                let how = match bot_uid {
                    Some(uid) => format!("with bot \"{uid}\""),
                    None => "with its assistant_id".to_string(),
                };
                return not_resumable_report(
                    &req.task_id,
                    ctx.status,
                    Some(ctx.child_conversation_id),
                    Some(ctx.agent_type),
                    &format!(
                        "the assistant settings this task ran with could not be read back, so \
                         it cannot be resumed as that assistant. Start a new delegate_to_agent \
                         call {how} instead."
                    ),
                );
            }
        };

        // --- Re-spawn the child, resuming its agent session --------------------
        // Same launch preferences as a fresh spawn — an assistant child's come
        // from its row's snapshot, never from the assistant's current row nor
        // the per-agent defaults; no depth re-check — the child row already
        // exists at its chain position, resume adds no node.
        let (preferred_mode_id, preferred_config_values) = launch_preferences(
            assistant,
            cfg.agent_defaults.get(&ctx.agent_type).map(|d| &d.options),
        );
        // The child resumes on the instance it ran on — its session lives in
        // that account's home — and only while that instance may still run.
        let instance = ctx.instance();
        if let Some(reason) = self.status_lookup.instance_refusal(&instance).await {
            self.drop_inflight(inflight_id).await;
            return report_from_outcome(
                Some(req.task_id.clone()),
                Some(ctx.agent_type),
                &DelegationOutcome::from_err(
                    DelegationError::SpawnFailed(format!("resume: {reason}")),
                    Some(ctx.child_conversation_id),
                ),
                None,
            );
        }
        // Checkpoint #1: a parent cancel during the gates — nothing spawned yet.
        if self.take_inflight_cancel(inflight_id).await {
            return report_from_outcome(
                Some(req.task_id.clone()),
                Some(ctx.agent_type),
                &canceled_outcome(ctx.child_conversation_id, "parent canceled"),
                None,
            );
        }
        let spawned = match self
            .spawner
            .spawn_for_resume_instance(
                &req.parent_connection_id,
                &instance,
                Some(working_dir),
                &external_id,
                preferred_mode_id,
                preferred_config_values,
            )
            .await
        {
            Ok(s) => s,
            Err(e) => {
                self.drop_inflight(inflight_id).await;
                return report_from_outcome(
                    Some(req.task_id.clone()),
                    Some(ctx.agent_type),
                    &DelegationOutcome::from_err(
                        DelegationError::SpawnFailed(format!("resume: {e}")),
                        Some(ctx.child_conversation_id),
                    ),
                    None,
                );
            }
        };
        let child_connection_id = spawned.connection_id.clone();
        // Checkpoint #2: a parent cancel during spawn — the connection exists
        // but no prompt went out; disconnect-only teardown. A DEDUP-REUSED
        // connection (the user has the child session open — see
        // `ResumedSpawn::reused`) is not ours to tear down: nothing was sent
        // on it, so abandoning the resume leaves it exactly as found.
        if self.take_inflight_cancel(inflight_id).await {
            if !spawned.reused {
                let _ = self.spawner.disconnect(&child_connection_id).await;
            }
            return report_from_outcome(
                Some(req.task_id.clone()),
                Some(ctx.agent_type),
                &canceled_outcome(ctx.child_conversation_id, "parent canceled"),
                None,
            );
        }

        let call_id = req.task_id.clone();
        tracing::Span::current().record("child_connection_id", child_connection_id.as_str());
        // Label for meta writes / the started event: the child row's title was
        // seeded from the original task text, so it is the closest thing to the
        // original `task_preview` the broker no longer holds.
        let task_preview = ctx
            .title
            .as_deref()
            .map(|t| truncate_on_char_boundary(t, TASK_PREVIEW_CAP))
            .unwrap_or_else(|| "(resumed delegation)".to_string());
        // The resumed run reuses the ORIGINAL parent-side tool_use_id persisted
        // on the row so the parent's original delegation card re-binds; a row
        // without one gets a synthetic id, which `write_meta_if_real` /
        // `emit_*_if_real` skip.
        let parent_tool_use_id = ctx
            .parent_tool_use_id
            .clone()
            .unwrap_or_else(|| format!("delegation-{}", uuid::Uuid::new_v4()));

        // Reserve BEFORE sending — identical race contract to
        // `start_delegation`: once the continuation prompt is dispatched, a
        // fast TurnComplete (`complete_call`, keyed by `call_id` — live again
        // because the row's `delegation_call_id` never changed) or an immediate
        // child failure (`cancel_by_child_connection`, keyed by connection) can
        // fire before the entry is parked; the reservation buffers either for
        // the disposition block to drain.
        self.pending
            .inner
            .lock()
            .await
            .reserve(&call_id, &child_connection_id);

        if let Err(e) = self
            .spawner
            .send_resume_prompt(
                &child_connection_id,
                build_resume_prompt(req.reason.as_deref()),
                ctx.folder_id,
                ctx.child_conversation_id,
                // The brief rides every resume prompt too: a second copy of the
                // instructions costs nothing, and an agent that lost the
                // session's history would otherwise lose them with it.
                assistant.and_then(|a| render_assistant_brief(&a.name, &a.instructions)),
            )
            .await
        {
            {
                let mut inner = self.pending.inner.lock().await;
                inner.unreserve(&call_id, &child_connection_id);
                inner.deregister_inflight(inflight_id);
            }
            // Tear the connection down iff WE spawned it. A fresh connection is
            // ours to disconnect even when the failed send got far enough to
            // bind it to the conversation (a post-link status-write / enqueue
            // failure) — skipping it there would leak a live, bound connection
            // that blocks every future resume behind the "currently active"
            // gate. A DEDUP-REUSED connection is the opposite: it belonged to
            // whoever was already driving it (the user's open tab, having
            // raced past the live-connection gate), so it is left alone. The
            // spawn-time `reused` fact is the only reliable discriminator — a
            // post-hoc liveness probe can't tell our own just-bound connection
            // from a foreign one.
            if !spawned.reused {
                let _ = self.spawner.disconnect(&child_connection_id).await;
            }
            return report_from_outcome(
                Some(call_id),
                Some(ctx.agent_type),
                &DelegationOutcome::from_err(
                    DelegationError::SpawnFailed(format!("resume send: {e}")),
                    Some(ctx.child_conversation_id),
                ),
                None,
            );
        }

        let started_at = Instant::now();

        // Re-mark the parent's original card in-flight and re-announce the live
        // delegation so the frontend re-binds the child sub-thread.
        self.write_meta_if_real(
            &req.parent_connection_id,
            &parent_tool_use_id,
            build_delegation_meta(
                "running",
                Some(&child_connection_id),
                Some(ctx.child_conversation_id),
                None,
                None,
                None,
                Some(&task_preview),
                Some(&call_id),
                identity.as_ref(),
            ),
        )
        .await;
        self.emit_started_if_real(
            &req.parent_connection_id,
            &parent_tool_use_id,
            &child_connection_id,
            ctx.child_conversation_id,
            ctx.agent_type,
            identity.as_ref(),
            &task_preview,
            &call_id,
        )
        .await;

        // --- Register running, or resolve a terminal that beat us --------------
        // Same atomic disposition as `start_delegation` (see the long comment
        // there), with one resume-specific addition: the STALE canceled cache
        // entry (if any) is removed inside this same lock — after this point the
        // task is either running again or freshly terminal, and either way the
        // old record must not shadow it (`classify_locked` consults `completed`
        // first) nor double-count the byte valve on re-insert.
        enum Disposition {
            ChildTerminal(DelegationOutcome),
            ParentCanceled,
            Running,
        }
        let setup_duration_ms = started_at.elapsed().as_millis() as u64;
        let disposition = {
            let mut inner = self.pending.inner.lock().await;
            inner.remove_completed(&call_id);
            let child_terminal: Option<(u64, DelegationOutcome)> =
                if let Some((stamp, outcome)) = inner.take_early_complete(&call_id) {
                    Some((stamp, outcome))
                } else {
                    inner
                        .take_early_cancel(&child_connection_id)
                        .map(|(stamp, reason)| {
                            (
                                stamp,
                                DelegationOutcome::from_err(
                                    DelegationError::Canceled { reason },
                                    Some(ctx.child_conversation_id),
                                ),
                            )
                        })
                };
            let parent_canceled_at = inner.inflight_canceled_at(inflight_id);
            let held = inner.unreserve(&call_id, &child_connection_id);
            let record = |inner: &mut PendingInner, outcome: &DelegationOutcome| {
                inner.insert_completed(
                    &call_id,
                    build_completed(
                        &req.parent_connection_id,
                        ctx.child_conversation_id,
                        ctx.agent_type,
                        identity.as_ref(),
                        setup_duration_ms,
                        outcome,
                    ),
                );
            };
            match (child_terminal, parent_canceled_at) {
                (Some((child_stamp, outcome)), Some(cancel_stamp)) => {
                    inner.deregister_inflight(inflight_id);
                    if child_stamp < cancel_stamp {
                        record(&mut inner, &outcome);
                        Disposition::ChildTerminal(outcome)
                    } else {
                        record(
                            &mut inner,
                            &canceled_outcome(ctx.child_conversation_id, "parent canceled"),
                        );
                        Disposition::ParentCanceled
                    }
                }
                (Some((_, outcome)), None) => {
                    inner.deregister_inflight(inflight_id);
                    record(&mut inner, &outcome);
                    Disposition::ChildTerminal(outcome)
                }
                (None, Some(_)) => {
                    inner.deregister_inflight(inflight_id);
                    record(
                        &mut inner,
                        &canceled_outcome(ctx.child_conversation_id, "parent canceled"),
                    );
                    Disposition::ParentCanceled
                }
                (None, None) => {
                    inner.running.insert(
                        call_id.clone(),
                        RunningTask {
                            child_connection_id: child_connection_id.clone(),
                            child_conversation_id: ctx.child_conversation_id,
                            parent_connection_id: req.parent_connection_id.clone(),
                            parent_tool_use_id: parent_tool_use_id.clone(),
                            agent_type: ctx.agent_type,
                            assistant: identity.clone(),
                            task_preview: task_preview.clone(),
                            task_id: call_id.clone(),
                            external_handle: req.external_handle.clone(),
                            started_at,
                            last_surfaced_block: None,
                            held,
                        },
                    );
                    inner.deregister_inflight(inflight_id);
                    Disposition::Running
                }
            }
        };

        match disposition {
            Disposition::ChildTerminal(outcome) => {
                self.finalize_delegation(
                    &req.parent_connection_id,
                    &parent_tool_use_id,
                    &child_connection_id,
                    ctx.child_conversation_id,
                    ctx.agent_type,
                    identity.as_ref(),
                    setup_duration_ms,
                    &outcome,
                    &task_preview,
                    &call_id,
                )
                .await;
                self.result_notify.notify_waiters();
                return report_from_outcome(
                    Some(call_id),
                    Some(ctx.agent_type),
                    &outcome,
                    Some(setup_duration_ms),
                );
            }
            Disposition::ParentCanceled => {
                self.write_meta_if_real(
                    &req.parent_connection_id,
                    &parent_tool_use_id,
                    build_delegation_meta(
                        "failed",
                        Some(&child_connection_id),
                        Some(ctx.child_conversation_id),
                        Some("canceled"),
                        None,
                        Some(setup_duration_ms),
                        Some(&task_preview),
                        Some(&call_id),
                        identity.as_ref(),
                    ),
                )
                .await;
                self.emit_completed_if_real(
                    &req.parent_connection_id,
                    &parent_tool_use_id,
                    &child_connection_id,
                    ctx.child_conversation_id,
                    ctx.agent_type,
                    identity.as_ref(),
                    DelegationResultSummary::Err {
                        error_code: "canceled".to_string(),
                    },
                )
                .await;
                let _ = self.spawner.cancel(&child_connection_id).await;
                let _ = self.spawner.disconnect(&child_connection_id).await;
                self.result_notify.notify_waiters();
                return report_from_outcome(
                    Some(call_id),
                    Some(ctx.agent_type),
                    &canceled_outcome(ctx.child_conversation_id, "parent canceled"),
                    Some(setup_duration_ms),
                );
            }
            Disposition::Running => {}
        }

        // Second pre-cancel check — a `notifications/cancelled` that landed
        // between the entry-side check and the registration above. Mirror of
        // `start_delegation`'s second check.
        if let Some(handle) = req.external_handle.as_deref() {
            if self.take_pre_canceled_handle(handle).await {
                let canceled_duration_ms = {
                    let mut inner = self.pending.inner.lock().await;
                    if inner.running.remove(&call_id).is_some() {
                        let outcome = canceled_outcome(
                            ctx.child_conversation_id,
                            "canceled before await",
                        );
                        let duration_ms = started_at.elapsed().as_millis() as u64;
                        inner.insert_completed(
                            &call_id,
                            build_completed(
                                &req.parent_connection_id,
                                ctx.child_conversation_id,
                                ctx.agent_type,
                                identity.as_ref(),
                                duration_ms,
                                &outcome,
                            ),
                        );
                        Some(duration_ms)
                    } else {
                        None
                    }
                };
                if let Some(duration_ms) = canceled_duration_ms {
                    self.write_meta_if_real(
                        &req.parent_connection_id,
                        &parent_tool_use_id,
                        build_delegation_meta(
                            "failed",
                            Some(&child_connection_id),
                            Some(ctx.child_conversation_id),
                            Some("canceled"),
                            None,
                            Some(duration_ms),
                            Some(&task_preview),
                            Some(&call_id),
                            identity.as_ref(),
                        ),
                    )
                    .await;
                    self.emit_completed_if_real(
                        &req.parent_connection_id,
                        &parent_tool_use_id,
                        &child_connection_id,
                        ctx.child_conversation_id,
                        ctx.agent_type,
                        identity.as_ref(),
                        DelegationResultSummary::Err {
                            error_code: "canceled".to_string(),
                        },
                    )
                    .await;
                    let _ = self.spawner.cancel(&child_connection_id).await;
                    let _ = self.spawner.disconnect(&child_connection_id).await;
                    self.result_notify.notify_waiters();
                    return report_from_outcome(
                        Some(call_id),
                        Some(ctx.agent_type),
                        &canceled_outcome(ctx.child_conversation_id, "canceled before await"),
                        Some(duration_ms),
                    );
                }
            }
        }

        resume_ack(call_id, ctx.child_conversation_id, ctx.agent_type)
    }

    /// Test-only shim preserving the old blocking `handle_request` contract over
    /// the async path: start the delegation, then block until it reaches a
    /// terminal state (driven by the test's `complete_call` / cancel), mapping
    /// the terminal report back to a `DelegationOutcome`. Keeps the broker's
    /// extensive setup-window race tests exercising the same lifecycle without
    /// each rewriting to the start/poll/collect shape.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn handle_request(&self, req: DelegationRequest) -> DelegationOutcome {
        let parent_connection_id = req.parent_connection_id.clone();
        let parent_conversation_id = Some(req.parent_conversation_id);
        let ack = self.start_delegation(req).await;
        let task_id = match ack.task_id.clone() {
            Some(id) => id,
            // Setup failed before a task existed — the ack itself is terminal.
            None => return report_to_outcome(&ack),
        };
        if ack.status != TaskStatus::Running {
            return report_to_outcome(&ack);
        }
        // Block until terminal via the long-poll path (re-issued so an
        // indefinitely-pending task in a test simply parks here, mirroring the
        // old unbounded `rx.await`).
        loop {
            let report = self
                .get_task_status(
                    &parent_connection_id,
                    parent_conversation_id,
                    &task_id,
                    StatusWait::Bounded(3_600_000),
                )
                .await;
            if report.status != TaskStatus::Running {
                return report_to_outcome(&report);
            }
        }
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub async fn peek_first_pending_call_id(&self) -> Option<String> {
        self.pending
            .inner
            .lock()
            .await
            .running
            .keys()
            .next()
            .cloned()
    }

    /// How many delegation calls are parked awaiting a child's `TurnComplete`
    /// right now. Surfaced by the codeg-mcp service-status indicator so the
    /// popover can say the service is actually carrying traffic, not just
    /// listening.
    pub async fn running_delegation_count(&self) -> usize {
        self.pending.inner.lock().await.running.len()
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub async fn pending_count(&self) -> usize {
        self.running_delegation_count().await
    }

    /// Count of cached completed results across all parents.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn completed_count(&self) -> usize {
        self.pending.inner.lock().await.completed.len()
    }

    /// Count of in-flight (registered-at-entry, not-yet-parked / not-yet-exited)
    /// `handle_request` setups. Should return to 0 on every exit path.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn inflight_count(&self) -> usize {
        self.pending.inner.lock().await.inflight.len()
    }

    /// Count of in-setup (reserved, not-yet-parked) delegations. Each holds one
    /// child and one call_id, so this counts both.
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn reserved_child_count(&self) -> usize {
        self.pending.inner.lock().await.setups.len()
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub async fn reserved_call_count(&self) -> usize {
        self.pending.inner.lock().await.setups.len()
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub async fn early_cancel_count(&self) -> usize {
        self.pending.inner.lock().await.early_cancels.len()
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub async fn early_complete_count(&self) -> usize {
        self.pending.inner.lock().await.early_completes.len()
    }

    /// First reserved (mid-setup) `call_id`, if any — lets a test resolve a
    /// delegation via `complete_call` while it's pinned in the reserve→park
    /// window (its entry isn't parked yet, so `peek_first_pending_call_id`
    /// can't see it).
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn peek_reserved_call_id(&self) -> Option<String> {
        self.pending
            .inner
            .lock()
            .await
            .setups
            .keys()
            .next()
            .cloned()
    }
}

/// `ConversationDepthLookup` over the live `AppDatabase`. Used by the
/// production wiring; tests use the in-module `MockDepth`.
pub struct DbDepthLookup {
    pub db: Arc<crate::db::AppDatabase>,
}

#[async_trait]
impl ConversationDepthLookup for DbDepthLookup {
    async fn parent_of(&self, conversation_id: i32) -> Result<Option<i32>, DelegationError> {
        use sea_orm::EntityTrait;
        let row = crate::db::entities::conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await
            .map_err(|e| DelegationError::SubagentRuntimeError(format!("db: {e}")))?;
        // Only a delegation counts toward the depth: an ask conversation hangs
        // off the conversation it was asked from, but the user drives it, so
        // it delegates from the top like any root.
        Ok(row
            .filter(|r| r.kind == crate::db::entities::conversation::ConversationKind::Delegate)
            .and_then(|r| r.parent_id))
    }
}

/// `ChildStatusLookup` over the live `AppDatabase`. Recovers a delegation
/// task's terminal status (NOT its text — child output isn't in codeg's DB)
/// from the child conversation row once its in-memory result was evicted.
pub struct DbChildStatusLookup {
    pub db: Arc<crate::db::AppDatabase>,
    pub data_dir: PathBuf,
}

/// Map the serialized `ConversationStatus` string on a child conversation row
/// onto the delegation [`TaskStatus`] vocabulary. Shared by the status fallback
/// and the resume-context lookup so the two can't drift. `turn_failed` tells a
/// `cancelled` row that nobody stopped from one that was.
fn task_status_from_row(status: &str, turn_failed: bool) -> TaskStatus {
    match status {
        "in_progress" => TaskStatus::Running,
        "pending_review" | "completed" => TaskStatus::Completed,
        "cancelled" if turn_failed => TaskStatus::Failed,
        "cancelled" => TaskStatus::Canceled,
        _ => TaskStatus::Unknown,
    }
}

/// Who a delegation child ran as, off its row: one of the owner's
/// assistants (`bot_uid`, its row's id read again — a deleted one's too), or
/// a collaboration settings' assistant from before them (`assistant_id`).
/// `None` for a plain agent child.
async fn child_identity(
    db: &crate::db::AppDatabase,
    summary: &crate::models::DbConversationSummary,
) -> Option<AssistantRef> {
    let name = summary.assistant_name.clone().unwrap_or_default();
    if let Some(uid) = summary.bot_uid.clone() {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let id = crate::db::entities::personal_agent::Entity::find()
            .filter(crate::db::entities::personal_agent::Column::Uid.eq(uid.clone()))
            .one(&db.conn)
            .await
            .ok()
            .flatten()
            .map(|b| b.id)
            .unwrap_or(0);
        return Some(AssistantRef {
            id,
            name,
            bot_uid: Some(uid),
        });
    }
    summary.assistant_id.map(|id| AssistantRef {
        id,
        name,
        bot_uid: None,
    })
}

#[async_trait]
impl ChildStatusLookup for DbChildStatusLookup {
    async fn find_by_call_id(&self, call_id: &str) -> Option<ChildStatusRecord> {
        let summary = crate::db::service::conversation_service::get_by_delegation_call_id(
            &self.db.conn,
            call_id,
        )
        .await
        .ok()
        .flatten()?;
        Some(ChildStatusRecord {
            child_conversation_id: summary.id,
            status: task_status_from_row(&summary.status, summary.turn_failed),
            agent_type: summary.agent_type,
            parent_id: summary.parent_id,
            assistant: child_identity(&self.db, &summary).await,
        })
    }

    async fn find_resume_context_by_call_id(&self, call_id: &str) -> Option<ChildResumeContext> {
        let summary = crate::db::service::conversation_service::get_by_delegation_call_id(
            &self.db.conn,
            call_id,
        )
        .await
        .ok()
        .flatten()?;
        // The row's folder supplies the resumed connection's working_dir. A
        // deleted folder yields `working_dir: None`, which the broker turns
        // into an explicit "folder no longer exists" refusal.
        let working_dir =
            crate::db::service::folder_service::get_folder_by_id(&self.db.conn, summary.folder_id)
                .await
                .ok()
                .flatten()
                .map(|f| f.path);
        // The assistant AS IT WAS when the delegation started, off the row —
        // never the assistant's current configuration. Whether the child IS an
        // assistant child is the summary's say (`assistant_id`), so a failed or
        // unreadable snapshot read cannot pass one off as a plain agent child.
        let assistant = match child_identity(&self.db, &summary).await {
            None => ResumeAssistant::None,
            Some(who) => match crate::db::service::conversation_service::get_assistant_run(
                &self.db.conn,
                summary.id,
            )
            .await
            {
                Ok(Some(Some(snapshot))) => ResumeAssistant::Snapshot(DelegationAssistant {
                    id: who.id,
                    bot_uid: who.bot_uid.clone(),
                    name: snapshot.name,
                    agent_options: snapshot.agent_options,
                    instructions: snapshot.instructions,
                    avatar: snapshot.avatar,
                }),
                Ok(_) => ResumeAssistant::Unrecoverable {
                    id: who.id,
                    bot_uid: who.bot_uid.clone(),
                    name: summary.assistant_name.clone(),
                },
                Err(e) => {
                    tracing::warn!(target: "codeg_lib::acp::delegation::broker", 
                        "[delegation] assistant snapshot read for child {} failed: {e}",
                        summary.id
                    );
                    ResumeAssistant::Unrecoverable {
                        id: who.id,
                        bot_uid: who.bot_uid.clone(),
                        name: summary.assistant_name.clone(),
                    }
                }
            },
        };
        // The instance it ran on, off its row: NULL (every row from before
        // instances) is the kind's default. A failed read refuses the resume
        // rather than guess another account's home.
        use crate::acp::delegation::instances;
        let agent_instance = match instances::conversation_column(&self.db.conn, summary.id).await {
            Ok(column) => instances::conversation_instance(summary.agent_type, column.as_deref()),
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::delegation::broker",
                    "[delegation] agent instance read for child {} failed: {e}",
                    summary.id
                );
                return None;
            }
        };
        Some(ChildResumeContext {
            child_conversation_id: summary.id,
            status: task_status_from_row(&summary.status, summary.turn_failed),
            agent_type: summary.agent_type,
            agent_instance: (!agent_instance.is_default()).then_some(agent_instance),
            parent_id: summary.parent_id,
            parent_tool_use_id: summary.parent_tool_use_id,
            external_id: summary.external_id,
            folder_id: summary.folder_id,
            working_dir,
            title: summary.title,
            assistant,
        })
    }

    async fn wait_of(&self, child_conversation_id: i32) -> Option<ChildWait> {
        use crate::db::service::conversation_stop_service::{self as stops, StopState};
        let row = match stops::get(&self.db.conn, child_conversation_id).await {
            Ok(row) => row.filter(|row| row.state == StopState::Waiting)?,
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::delegation::broker",
                    "[delegation] could not read what child {child_conversation_id} waits \
                     for: {e}"
                );
                return None;
            }
        };
        Some(ChildWait {
            reason: stops::reason_of(&row),
            until: row.until?,
        })
    }

    async fn end_wait(&self, child_conversation_id: i32) {
        use crate::db::service::conversation_stop_service::{self as stops, StopState};
        let conn = &self.db.conn;
        // Taken, it isn't there any more for whoever goes on with it at its
        // time. They may have been first.
        let taken = match stops::get(conn, child_conversation_id).await {
            Ok(Some(row)) if row.state == StopState::Waiting => stops::take(conn, &row).await,
            Ok(_) => Ok(false),
            Err(e) => Err(e),
        };
        let canceled = match taken {
            Ok(false) => return,
            Ok(true) => {
                crate::sources::stops::moved_on(child_conversation_id).await;
                crate::db::service::conversation_service::stop_own_turn(conn, child_conversation_id)
                    .await
            }
            Err(e) => Err(e),
        };
        match canceled {
            Ok(true) => {}
            Ok(false) => tracing::warn!(target: "codeg_lib::acp::delegation::broker",
                "[delegation] child {child_conversation_id} no longer waits, but its row \
                 doesn't say canceled"
            ),
            Err(e) => tracing::warn!(target: "codeg_lib::acp::delegation::broker",
                "[delegation] could not cancel waiting child {child_conversation_id}: {e}"
            ),
        }
    }

    async fn source_of_child(
        &self,
        pick: &AgentPick,
        parent_conversation_id: i32,
        working_dir: Option<&str>,
    ) -> Result<Picked, String> {
        crate::acp::delegation::instances::source_of_child(
            &self.db,
            &self.data_dir,
            pick,
            parent_conversation_id,
            working_dir,
        )
        .await
    }

    async fn keep_reason(&self, child_conversation_id: i32, reason: &PickReason) {
        let kept = crate::db::service::conversation_source_service::set_reason(
            &self.db.conn,
            child_conversation_id,
            Some(reason),
        )
        .await;
        if let Err(e) = kept {
            tracing::warn!(target: "codeg_lib::acp::delegation::broker",
                "[delegation] could not keep why child {child_conversation_id} is on its \
                 connection: {e}"
            );
        }
    }

    async fn instance_refusal(&self, instance: &AgentInstanceId) -> Option<String> {
        crate::acp::delegation::instances::instance_refusal(&self.db.conn, instance).await
    }

    async fn naming_refusal(&self, instance: &AgentInstanceId) -> Option<String> {
        crate::acp::delegation::instances::naming_refusal(&self.db, &self.data_dir, instance).await
    }

    async fn delegate_instance_targets(&self, disabled_wire_slugs: &[String]) -> Vec<String> {
        crate::acp::delegation::instances::delegate_instance_targets(
            &self.db.conn,
            disabled_wire_slugs,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::delegation::spawner::{mock::MockSpawner, ResumedSpawn, SpawnerError};
    use crate::acp::turn_end_hold::{HoldOutcome, TurnEndProbe};
    use crate::models::AgentType;

    /// Test-only `ConversationDepthLookup` that resolves against a flat
    /// (id, parent_id) table. Unknown ids return `Ok(None)` to keep test
    /// setup small.
    struct MockDepth(Vec<(i32, Option<i32>)>);

    #[async_trait]
    impl ConversationDepthLookup for MockDepth {
        async fn parent_of(&self, id: i32) -> Result<Option<i32>, DelegationError> {
            Ok(self.0.iter().find(|(c, _)| *c == id).and_then(|(_, p)| *p))
        }
    }

    fn shallow_lookup() -> Arc<dyn ConversationDepthLookup> {
        // parent conversation is the root — depth = 0, no rejection.
        Arc::new(MockDepth(vec![(1, None)])) as Arc<dyn ConversationDepthLookup>
    }

    fn request(parent_conv: i32, tool_use: &str) -> DelegationRequest {
        DelegationRequest {
            parent_connection_id: "parent-conn".into(),
            parent_conversation_id: parent_conv,
            parent_tool_use_id: tool_use.into(),
            agent_type: AgentType::ClaudeCode,
            agent_instance: None,
            task: "do x".into(),
            working_dir: None,
            requested_working_dir: None,
            external_handle: None,
            assistant: None,
            asked: None,
        }
    }

    fn request_with_handle(parent_conv: i32, tool_use: &str, handle: &str) -> DelegationRequest {
        let mut r = request(parent_conv, tool_use);
        r.external_handle = Some(handle.to_string());
        r
    }

    /// Bring the broker's `enabled` switch up before driving any test that
    /// hits `handle_request`. Production now defaults to `enabled: false`,
    /// so a bare `DelegationBroker::new(...)` would short-circuit before
    /// parking a pending entry. Tests that assert disabled behavior set
    /// their own config explicitly and skip this helper.
    async fn enable_delegation(broker: &DelegationBroker) {
        broker
            .set_config(DelegationConfig {
                enabled: true,
                ..DelegationConfig::default()
            })
            .await;
    }

    // -- Task 4.3 -----------------------------------------------------------

    #[tokio::test]
    async fn config_round_trip() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .set_config(DelegationConfig {
                enabled: false,
                depth_limit: 5,
                ..DelegationConfig::default()
            })
            .await;
        let got = broker.config_snapshot().await;
        assert!(!got.enabled);
        assert_eq!(got.depth_limit, 5);
    }

    #[tokio::test]
    async fn disabled_returns_canceled_without_touching_spawner() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        broker
            .set_config(DelegationConfig {
                enabled: false,
                depth_limit: 2,
                ..DelegationConfig::default()
            })
            .await;
        let outcome = broker.handle_request(request(1, "pt-1")).await;
        match outcome {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            _ => panic!("expected Err"),
        }
        assert!(mock.disconnects.lock().await.is_empty());
    }

    // -- Task 4.4: happy path ----------------------------------------------

    #[tokio::test]
    async fn happy_path_returns_ok_after_complete_call() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-1")).await })
        };

        // Spin until the broker has registered the pending call so the test
        // doesn't race the spawn/send awaits.
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "4".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 50,
                    token_usage: None,
                }),
            )
            .await;

        let outcome = driver.await.unwrap();
        match outcome {
            DelegationOutcome::Ok(s) => {
                assert_eq!(s.text, "4");
                assert_eq!(s.child_conversation_id, 42);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(broker.pending_count().await, 0);
        // complete_call disconnects the child once.
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["child-conn-1"]);
    }

    /// `StatusWait::Infinite` (the explicit `wait_ms = 0` escape hatch) must
    /// park while the task is still running rather than returning the running
    /// snapshot, then resolve to the terminal report once the task completes —
    /// no matter how long the child takes.
    #[tokio::test]
    async fn infinite_wait_parks_until_terminal() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let ack = broker.start_delegation(request(1, "pt-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        let task_id = ack.task_id.clone().expect("running task carries an id");

        // Infinite wait: parks on the completion signal instead of returning
        // the still-running snapshot.
        let waiter = {
            let broker = broker.clone();
            let task_id = task_id.clone();
            tokio::spawn(async move {
                broker
                    .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Infinite)
                    .await
            })
        };

        // Give the waiter a beat — it must still be parked, not finished.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !waiter.is_finished(),
            "infinite wait must park while the task is running"
        );

        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;

        let report = waiter.await.unwrap();
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(report.text.as_deref(), Some("done"));
    }

    /// A running snapshot upgrades its bare `"Running."` message with the child's
    /// latest one-line reply when the live-reply lookup has one.
    #[tokio::test]
    async fn running_status_appends_live_reply_when_available() {
        use crate::acp::delegation::live_reply::mock::MockChildLiveReplyLookup;

        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup())
                .with_live_reply_lookup(Arc::new(MockChildLiveReplyLookup::new(Some(
                    "Reading config.rs".into(),
                ))));
        enable_delegation(&broker).await;

        let ack = broker.start_delegation(request(1, "pt-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        let task_id = ack.task_id.clone().expect("running task carries an id");

        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Running);
        // The live hint lands on its own line so a content-only host can anchor
        // "still running" to the standalone first line "Running.".
        assert_eq!(
            report.message.as_deref(),
            Some("Running.\nLatest sub-agent reply: Reading config.rs")
        );
    }

    /// A running report carries the child's progress, and the finished one the
    /// tally its session kept at the end — the parent's card draws both.
    #[tokio::test]
    async fn status_reports_carry_the_childs_progress() {
        use crate::acp::delegation::live_reply::mock::MockChildLiveReplyLookup;
        use crate::acp::delegation::types::StepMark;

        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let lookup = Arc::new(MockChildLiveReplyLookup::new(None));
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup())
                .with_live_reply_lookup(lookup.clone());
        enable_delegation(&broker).await;
        let task_id = broker
            .start_delegation(request(1, "pt-1"))
            .await
            .task_id
            .expect("running task carries an id");

        let midway = DelegationProgress {
            steps: 2,
            marks: vec![StepMark::Ok, StepMark::Failed],
            last_step: Some("pnpm test".into()),
        };
        lookup.set_progress(Some(midway.clone()));
        let running = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(running.status, TaskStatus::Running);
        assert_eq!(running.progress, Some(midway));

        let done = DelegationProgress {
            steps: 3,
            marks: vec![StepMark::Ok, StepMark::Failed, StepMark::Ok],
            last_step: Some("pnpm test".into()),
        };
        lookup.set_progress(Some(done.clone()));
        broker
            .complete_call(
                &task_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "fixed".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 0,
                    token_usage: None,
                }),
            )
            .await;
        // The child is gone once it finished: the report keeps what it
        // recorded at completion.
        lookup.set_progress(None);
        let finished = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(finished.status, TaskStatus::Completed);
        assert_eq!(finished.progress, Some(done));
    }

    /// With no live reply (default Noop lookup / child produced nothing yet) the
    /// running snapshot stays the bare `"Running."`.
    #[tokio::test]
    async fn running_status_stays_bare_without_live_reply() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let ack = broker.start_delegation(request(1, "pt-1")).await;
        let task_id = ack.task_id.clone().expect("running task carries an id");

        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Running);
        assert_eq!(report.message.as_deref(), Some("Running."));
    }

    // -- Blocked sub-agents (#447) -----------------------------------------

    fn permission_block(request_id: &str, title: &str) -> BlockedOn {
        BlockedOn {
            kind: BlockedKind::Permission,
            request_id: request_id.into(),
            title: Some(title.into()),
        }
    }

    /// Spin up a broker whose children all report `blocked` (settable later) and
    /// one running task on it. Returns `(broker, lookup, task_id)`.
    async fn broker_with_blockable_child() -> (
        DelegationBroker,
        Arc<crate::acp::delegation::live_reply::mock::MockChildLiveReplyLookup>,
        String,
    ) {
        // The production interval is minutes; every test but the valve one
        // wants "effectively never re-surfaces during this test".
        broker_with_blockable_child_resurfacing(Duration::from_secs(3600)).await
    }

    async fn broker_with_blockable_child_resurfacing(
        resurface: Duration,
    ) -> (
        DelegationBroker,
        Arc<crate::acp::delegation::live_reply::mock::MockChildLiveReplyLookup>,
        String,
    ) {
        use crate::acp::delegation::live_reply::mock::MockChildLiveReplyLookup;

        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let lookup = Arc::new(MockChildLiveReplyLookup::new(Some("Reading x".into())));
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup())
                .with_live_reply_lookup(lookup.clone())
                .with_block_resurface(resurface);
        enable_delegation(&broker).await;
        let task_id = broker
            .start_delegation(request(1, "pt-1"))
            .await
            .task_id
            .expect("running task carries an id");
        (broker, lookup, task_id)
    }

    /// A child parked on a permission reports `Running` + `blocked_on`, and its
    /// message says so INSTEAD of the (now stale) live reply.
    #[tokio::test]
    async fn blocked_child_reports_blocked_on_over_live_reply() {
        let (broker, lookup, task_id) = broker_with_blockable_child().await;
        lookup.set_blocked(Some(permission_block("req-1", "rm -rf /tmp/x")));

        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;

        // Status stays wire-stable `running` — the block rides alongside it, so
        // a consumer that predates the field still resolves the poll correctly.
        assert_eq!(report.status, TaskStatus::Running);
        let blocked = report.blocked_on.expect("blocked_on is set");
        assert_eq!(blocked.kind, BlockedKind::Permission);
        assert_eq!(blocked.request_id, "req-1");
        let message = report.message.expect("blocked report carries a message");
        // First line must stay the bare running marker (content-only hosts
        // anchor on it), with the note on its own second line.
        let mut lines = message.lines();
        assert_eq!(lines.next(), Some("Running."));
        assert_eq!(
            lines.next(),
            Some("Awaiting your decision: rm -rf /tmp/x"),
            "the blocked note replaces the live reply, which is stale by definition"
        );
        assert!(!message.contains("Latest sub-agent reply"));
    }

    /// The whole point of #447: a `wait_ms: 0` (Infinite) wait must NOT park
    /// forever behind a permission prompt. Nothing settles this task — if the
    /// block didn't wake it, this test would hang.
    #[tokio::test]
    async fn infinite_wait_returns_when_the_child_becomes_blocked() {
        let (broker, lookup, task_id) = broker_with_blockable_child().await;
        lookup.set_blocked(Some(permission_block("req-1", "write to /etc/hosts")));

        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Infinite)
            .await;

        assert_eq!(report.status, TaskStatus::Running);
        assert!(report.blocked_on.is_some());
    }

    /// ...but each prompt is surfaced ONCE. A re-poll while the same prompt is
    /// still unanswered goes back to waiting instead of returning instantly,
    /// which is what keeps an LLM's wait loop from spinning. A *second*,
    /// different prompt is new again and returns.
    #[tokio::test]
    async fn a_reported_block_does_not_return_twice() {
        let (broker, lookup, task_id) = broker_with_blockable_child().await;
        lookup.set_blocked(Some(permission_block("req-1", "first")));

        // First observation returns.
        let first = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Infinite)
            .await;
        assert_eq!(first.blocked_on.map(|b| b.request_id).as_deref(), Some("req-1"));

        // Same prompt, still unanswered: a bounded wait now runs to its deadline
        // rather than returning immediately.
        let started = Instant::now();
        let second = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Bounded(120))
            .await;
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "an already-reported block must not short-circuit the wait"
        );
        // It still REPORTS the block on the way out — only the early return is
        // suppressed, never the information.
        assert!(second.blocked_on.is_some());

        // A different prompt is a new event and returns early again.
        lookup.set_blocked(Some(permission_block("req-2", "second")));
        let started = Instant::now();
        let third = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Bounded(5_000))
            .await;
        assert!(
            started.elapsed() < Duration::from_millis(2_000),
            "a NEW blocking prompt must wake the wait"
        );
        assert_eq!(third.blocked_on.map(|b| b.request_id).as_deref(), Some("req-2"));
    }

    /// The delivery-failure valve: marking a block reported is not proof the
    /// parent RECEIVED it (the report still has to cross the listener, the
    /// companion's stdout and the agent CLI, and a cancelled or aborted
    /// `tools/call` discards it silently). So the SAME unanswered prompt
    /// becomes reportable again after the resurface interval — otherwise that
    /// one lost report was the only one ever offered and the caller is stranded
    /// exactly as before #447.
    ///
    /// Uses `Infinite`, which has no deadline of its own: if the park weren't
    /// bounded by the pending resurface, nothing would ever wake it (a blocked
    /// child emits nothing further) and this test would hang.
    #[tokio::test]
    async fn an_undelivered_block_resurfaces_after_the_interval() {
        let (broker, lookup, task_id) =
            broker_with_blockable_child_resurfacing(Duration::from_millis(150)).await;
        lookup.set_blocked(Some(permission_block("req-1", "first")));

        // First report — imagine this one never reaches the LLM.
        let first = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Infinite)
            .await;
        assert!(first.blocked_on.is_some());

        let started = Instant::now();
        let second = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Infinite)
            .await;
        assert_eq!(
            second.blocked_on.map(|b| b.request_id).as_deref(),
            Some("req-1"),
            "the same unanswered prompt must become reportable again"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(120),
            "it must WAIT out the interval, not return instantly (that would be the spin)"
        );
    }

    /// An unblocked child is unchanged: no `blocked_on`, live reply intact, and
    /// an Infinite wait still parks (proven by a Bounded wait running its full
    /// deadline out).
    #[tokio::test]
    async fn unblocked_child_still_parks_and_keeps_its_live_reply() {
        let (broker, _lookup, task_id) = broker_with_blockable_child().await;

        let started = Instant::now();
        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Bounded(120))
            .await;
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(report.blocked_on.is_none());
        assert_eq!(
            report.message.as_deref(),
            Some("Running.\nLatest sub-agent reply: Reading x")
        );
    }

    // -- Sub-agents that wait for their source -----------------------------

    /// Test-only `ChildStatusLookup` whose child waits as set.
    #[derive(Default)]
    struct MockWaitLookup {
        rec: Option<ChildStatusRecord>,
        wait: Mutex<Option<ChildWait>>,
        /// The children whose wait was ended.
        ended: Mutex<Vec<i32>>,
    }

    #[async_trait]
    impl ChildStatusLookup for MockWaitLookup {
        async fn find_by_call_id(&self, _call_id: &str) -> Option<ChildStatusRecord> {
            self.rec.clone()
        }
        async fn wait_of(&self, child_conversation_id: i32) -> Option<ChildWait> {
            assert_eq!(child_conversation_id, 42);
            *self.wait.lock().await
        }
        async fn end_wait(&self, child_conversation_id: i32) {
            if self.wait.lock().await.take().is_some() {
                self.ended.lock().await.push(child_conversation_id);
            }
        }
    }

    fn at_its_limit() -> ChildWait {
        ChildWait {
            reason: OutReason::UsageLimit,
            until: Utc::now() + chrono::Duration::hours(30),
        }
    }

    /// The first two lines of a report on a child that waits as `wait` says.
    fn says_it_waits(report: &DelegationTaskReport, wait: &ChildWait) {
        assert_eq!(report.status, TaskStatus::Running);
        assert_eq!(report.error_code, None);
        let message = report.message.as_deref().unwrap_or_default();
        let until = start::clock(wait.until, Utc::now());
        let mut lines = message.lines();
        assert_eq!(lines.next(), Some("Running."), "{message}");
        assert_eq!(
            lines.next(),
            Some(
                format!("Waiting until {until}: the connection it runs on is at its usage limit.")
                    .as_str()
            )
        );
    }

    /// The delegating agent hears that the work stands still, why, and until
    /// when; a decision the user has to take comes first.
    #[tokio::test]
    async fn a_child_at_its_limit_is_reported_as_waiting() {
        let (broker, live, task_id) = broker_with_blockable_child().await;
        let lookup = Arc::new(MockWaitLookup::default());
        let broker = broker.with_status_lookup(lookup.clone() as Arc<dyn ChildStatusLookup>);
        let status = |wait| broker.get_task_status("parent-conn", Some(1), &task_id, wait);

        let wait = at_its_limit();
        *lookup.wait.lock().await = Some(wait);
        let report = status(StatusWait::Immediate).await;
        says_it_waits(&report, &wait);
        let message = report.message.unwrap();
        assert!(message.contains("wait_ms 0"), "{message}");
        assert!(!message.contains("Latest sub-agent reply"), "{message}");

        live.set_blocked(Some(permission_block("req-1", "rm -rf /tmp/x")));
        let report = status(StatusWait::Immediate).await;
        assert!(report.blocked_on.is_some());
        assert!(!report.message.unwrap().contains("Waiting until"));

        // It goes on.
        live.set_blocked(None);
        *lookup.wait.lock().await = None;
        let report = status(StatusWait::Immediate).await;
        assert_eq!(
            report.message.as_deref(),
            Some("Running.\nLatest sub-agent reply: Reading x")
        );
    }

    /// Nothing has ended: whoever waits for the result goes on waiting.
    #[tokio::test]
    async fn a_child_that_waits_does_not_end_the_wait_for_it() {
        let (broker, _live, task_id) = broker_with_blockable_child().await;
        let wait = at_its_limit();
        let lookup = Arc::new(MockWaitLookup {
            wait: Mutex::new(Some(wait)),
            ..MockWaitLookup::default()
        });
        let broker = broker.with_status_lookup(lookup as Arc<dyn ChildStatusLookup>);
        let started = Instant::now();
        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Bounded(120))
            .await;
        assert!(started.elapsed() >= Duration::from_millis(100));
        says_it_waits(&report, &wait);
    }

    /// Codeg was restarted: the child's row reads canceled, but its wait goes
    /// on, and it with it. Finished work is what it was.
    #[tokio::test]
    async fn a_child_that_waits_over_a_restart_is_not_interrupted() {
        for (status, waits) in [
            (TaskStatus::Canceled, true),
            (TaskStatus::Running, true),
            (TaskStatus::Failed, true),
            (TaskStatus::Completed, false),
        ] {
            let wait = at_its_limit();
            let lookup = Arc::new(MockWaitLookup {
                rec: Some(ChildStatusRecord {
                    child_conversation_id: 42,
                    status,
                    agent_type: AgentType::ClaudeCode,
                    parent_id: Some(1),
                    assistant: None,
                }),
                wait: Mutex::new(Some(wait)),
                ..MockWaitLookup::default()
            });
            let spawner = Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>;
            let broker = DelegationBroker::new(spawner, shallow_lookup())
                .with_status_lookup(lookup as Arc<dyn ChildStatusLookup>);
            let report = broker
                .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
                .await;
            if !waits {
                assert_eq!(report.status, status);
                continue;
            }
            says_it_waits(&report, &wait);
            let message = report.message.unwrap();
            assert!(!message.contains("resume_delegation"), "{message}");
            assert!(message.ends_with("ask again after that time."), "{message}");
        }
    }

    /// Nor does anything in memory stand for such a child: a cancel ends its
    /// wait all the same, for the one that delegated it, unless it went on.
    #[tokio::test]
    async fn a_child_that_waits_over_a_restart_can_be_canceled() {
        for (parent, waits, live, status) in [
            (Some(1), true, false, TaskStatus::Canceled),
            (Some(1), true, true, TaskStatus::Running),
            (Some(1), false, false, TaskStatus::Failed),
            (Some(2), true, false, TaskStatus::Unknown),
            (None, true, false, TaskStatus::Unknown),
        ] {
            let ends = status == TaskStatus::Canceled;
            let lookup = Arc::new(MockWaitLookup {
                rec: Some(ChildStatusRecord {
                    child_conversation_id: 42,
                    status: match ends {
                        true => TaskStatus::Canceled,
                        false => TaskStatus::Failed,
                    },
                    agent_type: AgentType::ClaudeCode,
                    parent_id: Some(1),
                    assistant: None,
                }),
                wait: Mutex::new(waits.then(at_its_limit)),
                ..MockWaitLookup::default()
            });
            let mock = Arc::new(MockSpawner::new());
            if live {
                mock.mark_conversation_live(42).await;
            }
            let broker =
                DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup())
                    .with_status_lookup(lookup.clone() as Arc<dyn ChildStatusLookup>);
            let report = broker.cancel_task_by_id("parent-conn", parent, "task-1").await;
            let case = format!("{parent:?}, waits: {waits}, live: {live}");
            assert_eq!(report.status, status, "{case}");
            assert_eq!(!lookup.ended.lock().await.is_empty(), ends, "{case}");
            assert!(mock.disconnects.lock().await.is_empty(), "{case}");
        }
    }

    // -- Sub-agents whose turn left work running ---------------------------

    const SERVER_LINE: &str = "Running.\nStill running behind its reply: npm run dev";

    /// The child of `task_id` ends its turn with `reply`, a server still up.
    async fn hold(broker: &DelegationBroker, task_id: &str, reply: &str) -> CancellationToken {
        broker
            .hold_call(task_id, "child-conn-1", reply, Utc::now())
            .await
            .expect("the task runs")
    }

    /// How the turn that began such a hold ended.
    fn turn_done() -> DelegationSuccess {
        DelegationSuccess {
            text: "The server is up.".into(),
            child_conversation_id: 42,
            child_agent_type: AgentType::ClaudeCode,
            turn_count: 1,
            duration_ms: 5,
            token_usage: None,
        }
    }

    /// The end of its wait, nothing said since.
    fn drained() -> HoldResult {
        HoldResult {
            outcome: HoldOutcome::Drained,
            last: None,
        }
    }

    /// Whoever waits for the result gets the reply ahead of it, once, and what
    /// still runs; from then on it waits for the result again.
    #[tokio::test]
    async fn a_reply_ahead_of_the_result_is_reported_once() {
        let (broker, live, task_id) = broker_with_blockable_child().await;
        live.set_behind_the_turn(Some(&["npm run\n  dev"]));
        let parked = {
            let (broker, task_id) = (broker.clone(), task_id.clone());
            tokio::spawn(async move {
                broker
                    .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Infinite)
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!parked.is_finished());
        hold(&broker, &task_id, "The server is up.\n").await;

        let report = parked.await.unwrap();
        assert_eq!(report.status, TaskStatus::Running);
        assert_eq!(report.text, None);
        let early = format!(
            "{SERVER_LINE}\nThe sub-agent's turn is over, but the task is not: the final result \
             comes once that has ended and the sub-agent has read how. Wait again for it, go on \
             with what is here, or end both with cancel_delegation.\nIts reply so far:\n\n\
             The server is up."
        );
        assert_eq!(report.message, Some(early));

        let status = |wait| broker.get_task_status("parent-conn", Some(1), &task_id, wait);
        let started = Instant::now();
        let report = status(StatusWait::Bounded(120)).await;
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(report.message.as_deref(), Some(SERVER_LINE));

        // It works again.
        live.set_behind_the_turn(None);
        assert_eq!(
            status(StatusWait::Immediate).await.message.as_deref(),
            Some("Running.\nLatest sub-agent reply: Reading x")
        );
    }

    /// Of two answers made at the same time, one has the reply.
    #[tokio::test]
    async fn a_reply_is_told_in_one_of_two_answers() {
        let (broker, live, task_id) = broker_with_blockable_child().await;
        live.set_behind_the_turn(Some(&["npm run dev"]));
        hold(&broker, &task_id, "The server is up.").await;
        let status =
            || broker.get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate);
        let (one, other) = tokio::join!(status(), status());
        let mut messages = [one.message.unwrap(), other.message.unwrap()];
        messages.sort_by_key(String::len);
        assert_eq!(messages[0], SERVER_LINE);
        assert!(messages[1].ends_with("The server is up."), "{}", messages[1]);
    }

    /// A decision the user has to take comes first, and the reply after it.
    #[tokio::test]
    async fn a_blocked_child_keeps_its_reply_for_later() {
        let (broker, live, task_id) = broker_with_blockable_child().await;
        let status = |wait| broker.get_task_status("parent-conn", Some(1), &task_id, wait);
        live.set_behind_the_turn(Some(&["npm run dev"]));
        live.set_blocked(Some(permission_block("req-1", "rm -rf /tmp/x")));
        hold(&broker, &task_id, "The server is up.").await;
        let report = status(StatusWait::Infinite).await;
        assert!(report.blocked_on.is_some());
        assert!(!report.message.unwrap().contains("The server is up."));

        live.set_blocked(None);
        let message = status(StatusWait::Infinite).await.message.unwrap();
        assert!(message.ends_with("Its reply so far:\n\nThe server is up."), "{message}");
    }

    /// The child has no turn to take a message into, so it starts one, and what
    /// it answers is told as the first reply was.
    #[tokio::test]
    async fn a_held_child_answers_a_message_in_its_next_turn() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Running))).await;
        let task_id = start_running(&broker, &mock, "child-conn-1", 42, "pt-1").await;
        let status = |wait| broker.get_task_status("parent-conn", Some(1), &task_id, wait);
        let send = |text: &str| broker.prompt_held_child(&task_id, text.to_string());
        let turn_ends = |text: &str, prompted: bool| {
            let reply = Some((Utc::now(), text.to_string()));
            broker.note_later_turn("child-conn-1", reply, prompted)
        };
        assert!(send("stop it").await.is_none(), "its turn still runs");

        hold(&broker, &task_id, "The server is up.").await;
        let message = status(StatusWait::Immediate).await.message.unwrap();
        assert!(message.ends_with("The server is up."), "{message}");

        mock.queue_resume_send(Err(SpawnerError::Send("busy".into()))).await;
        assert!(matches!(send("stop it").await, Some(Err(_))));
        mock.queue_resume_send(Ok(())).await;
        assert!(matches!(send("stop it").await, Some(Ok(()))));
        let sends = mock.resume_send_args.lock().await.clone();
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[1].conn_id, "child-conn-1");
        assert_eq!(sends[1].prompt, "stop it");
        assert_eq!(sends[1].folder_id, 7);
        assert_eq!(sends[1].child_conversation_id, 42);

        // A turn it began by itself is not the answer.
        turn_ends("Still up.", false).await;
        let message = status(StatusWait::Bounded(60)).await.message.unwrap();
        assert!(!message.contains("Still up."), "{message}");
        turn_ends("Stopped it.", true).await;
        let message = status(StatusWait::Infinite).await.message.unwrap();
        assert!(message.ends_with("The server is up.\n\nStopped it."), "{message}");
    }

    /// An answer that got lost takes back what it told, not what another one
    /// told after it.
    #[tokio::test]
    async fn a_lost_answer_takes_back_only_its_own_reply() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Running))).await;
        let task_id = start_running(&broker, &mock, "child-conn-1", 42, "pt-1").await;
        let ids = [task_id.clone()];
        let answer =
            || broker.answer_status("parent-conn", Some(1), &ids, StatusWait::Immediate);
        hold(&broker, &task_id, "The server is up.").await;
        let lost = answer().await.1.expect("it told the reply");

        mock.queue_resume_send(Ok(())).await;
        assert!(matches!(
            broker.prompt_held_child(&task_id, "stop it".into()).await,
            Some(Ok(()))
        ));
        let reply = Some((Utc::now(), "Stopped it.".to_string()));
        broker.note_later_turn("child-conn-1", reply, true).await;
        let later = answer().await.1.expect("it told the next one");

        broker.untell_early_replies(lost).await;
        assert_eq!(answer().await.1, None);
        broker.untell_early_replies(later).await;
        let (reports, again) = answer().await;
        assert!(again.is_some());
        let message = reports[0].message.as_deref().unwrap();
        assert!(message.ends_with("The server is up.\n\nStopped it."), "{message}");
    }

    /// The end of a task excludes a message to its child: the one that is
    /// first counts, and a cancel after the end finds a finished task.
    #[tokio::test]
    async fn a_held_task_ends_for_everybody_at_once() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Running))).await;
        let task_id = start_running(&broker, &mock, "child-conn-1", 42, "pt-1").await;
        let stop = hold(&broker, &task_id, "The server is up.").await;
        let (done, settled) = (turn_done(), drained());
        let ends = || broker.end_held_call(&task_id, "child-conn-1", &done, &settled);

        let sent = mock.install_send_gate().await;
        mock.queue_resume_send(Ok(())).await;
        let sending = {
            let (broker, task_id) = (broker.clone(), task_id.clone());
            tokio::spawn(async move { broker.prompt_held_child(&task_id, "stop it".into()).await })
        };
        while mock.resume_send_args.lock().await.is_empty() {
            tokio::task::yield_now().await;
        }
        let second = broker.prompt_held_child(&task_id, "go on".into()).await;
        assert!(matches!(second, Some(Err(_))), "one at a time");
        assert_eq!(mock.resume_send_args.lock().await.len(), 1);
        assert!(ends().await.is_none(), "a message is on its way");
        sent.send(()).unwrap();
        assert!(matches!(sending.await.unwrap(), Some(Ok(()))));
        assert!(ends().await.is_none(), "the wait ended ahead of the message");
        assert!(!stop.is_cancelled());

        let ended = ends().await.expect("nothing went out since");
        assert!(broker.prompt_held_child(&task_id, "wait".into()).await.is_none());
        let report = broker
            .cancel_task_by_id("parent-conn", Some(1), &task_id)
            .await;
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(report.text.as_deref(), Some("The server is up."));
        assert!(mock.disconnects.lock().await.is_empty());
        broker.tell_ended(ended).await;
        assert_eq!(*mock.disconnects.lock().await, ["child-conn-1"]);
        assert!(stop.is_cancelled());
    }

    #[tokio::test]
    async fn the_end_of_a_held_task_ends_its_wait() {
        let (broker, _live, task_id) = broker_with_blockable_child().await;
        let elsewhere = broker
            .hold_call(&task_id, "child-conn-2", "Up.", Utc::now())
            .await;
        assert!(elsewhere.is_none(), "another connection's turn");
        let stop = hold(&broker, &task_id, "Up.").await;
        assert!(broker.is_held("child-conn-1").await);
        assert!(!stop.is_cancelled());

        let report = broker
            .cancel_task_by_id("parent-conn", Some(1), &task_id)
            .await;
        assert_eq!(report.status, TaskStatus::Canceled);
        assert!(stop.is_cancelled());
        assert!(!broker.is_held("child-conn-1").await);
        let ended = broker
            .end_held_call(&task_id, "child-conn-1", &turn_done(), &drained())
            .await;
        assert!(ended.is_none());
    }

    /// What was ended with the child is told where there is room for it.
    #[tokio::test]
    async fn the_last_answer_outlasts_the_note_on_what_was_stopped() {
        for (first, noted) in [("Up.".to_string(), true), ("x".repeat(COMPLETED_TEXT_CAP), false)] {
            let (broker, _live, task_id) = broker_with_blockable_child().await;
            hold(&broker, &task_id, &first).await;
            let last = Utc::now() + chrono::Duration::seconds(1);
            let reply = Some((last, "No.".to_string()));
            broker.note_later_turn("child-conn-1", reply, false).await;
            let settled = HoldResult {
                outcome: HoldOutcome::TimedOut,
                last: Some(TurnEndProbe {
                    blocker: None,
                    activity: (None, None, None),
                    events: 0,
                    last_background_reply: None,
                    last_turn: None,
                    waits_on_limit: false,
                    running: vec!["npm run dev".into()],
                }),
            };
            let ended = broker
                .end_held_call(&task_id, "child-conn-1", &turn_done(), &settled)
                .await;
            broker.tell_ended(ended.expect("it ends")).await;
            let report = broker
                .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
                .await;
            let text = report.text.unwrap();
            assert!(text.len() <= COMPLETED_TEXT_CAP);
            assert_eq!(text.ends_with("a sign of it: npm run dev.)"), noted);
            assert_eq!(text.ends_with("x…\n\nNo."), !noted);
            assert!(text.contains("\n\nNo."));
        }
    }

    #[test]
    fn a_reply_and_what_was_added_to_it_read_as_one() {
        for (reply, added, all) in [
            ("Started.\n", None, "Started."),
            ("Started.\n", Some("All green.\n"), "Started.\n\nAll green."),
            // The last turn said nothing, so this is still the first one's.
            ("Started.", Some("Started."), "Started."),
            ("Not ready.", Some("ready."), "Not ready.\n\nready."),
            ("", Some("All green."), "All green."),
            ("", None, ""),
        ] {
            assert_eq!(joined_reply(reply, added), all, "{reply:?} {added:?}");
        }

        // The last answer is kept whole when both are too much.
        let much = "x".repeat(COMPLETED_TEXT_CAP);
        let both = joined_reply(&much, Some("All green."));
        assert_eq!(both.len(), COMPLETED_TEXT_CAP);
        assert!(both.starts_with("xxx") && both.ends_with("x…\n\nAll green."));
        assert_eq!(joined_reply("Started.", Some(&much)), much);

        let nothing = held_message(&[], Some(""));
        assert!(nothing.starts_with("Running.\nStill running behind its reply: work it started\n"));
        assert!(nothing.ends_with("\nIt has said nothing so far."), "{nothing}");
    }

    // -- Batch get_tasks_status --------------------------------------------

    /// Queue one spawn+send pair and start a delegation, returning its task id.
    /// Each call consumes one queued `(spawn, send)` from the mock.
    async fn start_running(
        broker: &DelegationBroker,
        mock: &MockSpawner,
        child_conn: &str,
        child_conv: i32,
        tool_use: &str,
    ) -> String {
        mock.queue_spawn(Ok(child_conn.into())).await;
        mock.queue_send(Ok(child_conv)).await;
        broker
            .start_delegation(request(1, tool_use))
            .await
            .task_id
            .expect("running task carries an id")
    }

    /// The single-id batch agrees with `get_task_status` for a completed task —
    /// the refactor that routes the single path through `get_tasks_status` keeps
    /// the historical contract.
    #[tokio::test]
    async fn get_tasks_status_single_matches_get_task_status() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let t1 = start_running(&broker, &mock, "child-1", 42, "pt-1").await;
        broker
            .complete_call(
                &t1,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 7,
                    token_usage: None,
                }),
            )
            .await;

        let single = broker
            .get_task_status("parent-conn", Some(1), &t1, StatusWait::Immediate)
            .await;
        let batch = broker
            .get_tasks_status(
                "parent-conn",
                Some(1),
                std::slice::from_ref(&t1),
                StatusWait::Immediate,
            )
            .await;
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].status, single.status);
        assert_eq!(batch[0].text, single.text);
        assert_eq!(batch[0].task_id, single.task_id);
    }

    /// An immediate batch poll resolves a mix of completed / running / unknown
    /// tasks in ONE pass, preserving request order.
    #[tokio::test]
    async fn batch_status_immediate_mixed_preserves_order() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let t1 = start_running(&broker, &mock, "child-1", 1, "pt-1").await;
        let t2 = start_running(&broker, &mock, "child-2", 2, "pt-2").await;
        broker
            .complete_call(
                &t1,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "first".into(),
                    child_conversation_id: 1,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 3,
                    token_usage: None,
                }),
            )
            .await;

        let ids = vec![t1.clone(), t2.clone(), "no-such-id".to_string()];
        let reports = broker
            .get_tasks_status("parent-conn", Some(1), &ids, StatusWait::Immediate)
            .await;
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].status, TaskStatus::Completed);
        assert_eq!(reports[0].text.as_deref(), Some("first"));
        assert_eq!(reports[0].task_id.as_deref(), Some(t1.as_str()));
        assert_eq!(reports[1].status, TaskStatus::Running);
        assert_eq!(reports[1].task_id.as_deref(), Some(t2.as_str()));
        assert_eq!(reports[2].status, TaskStatus::Unknown);
    }

    /// A batch `Infinite` wait returns as soon as ANY requested task settles,
    /// leaving the still-running siblings in the snapshot.
    #[tokio::test]
    async fn batch_infinite_returns_when_any_settles() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let t1 = start_running(&broker, &mock, "child-1", 1, "pt-1").await;
        let t2 = start_running(&broker, &mock, "child-2", 2, "pt-2").await;

        let waiter = {
            let broker = broker.clone();
            let ids = vec![t1.clone(), t2.clone()];
            tokio::spawn(async move {
                broker
                    .get_tasks_status("parent-conn", Some(1), &ids, StatusWait::Infinite)
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !waiter.is_finished(),
            "batch infinite wait must park while both tasks run"
        );

        broker
            .complete_call(
                &t1,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "first-done".into(),
                    child_conversation_id: 1,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 4,
                    token_usage: None,
                }),
            )
            .await;

        let reports = waiter.await.unwrap();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].status, TaskStatus::Completed);
        assert_eq!(reports[0].text.as_deref(), Some("first-done"));
        assert_eq!(reports[1].status, TaskStatus::Running);
    }

    /// A batch `Infinite` wait must NOT hold an already-terminal result hostage
    /// to a still-running sibling: when a task is terminal at call ENTRY (it
    /// completed before the poll), return immediately with the current snapshot
    /// rather than parking for the runner. This is the mixed-at-entry case the
    /// transition-only wake used to miss — distinct from
    /// [`batch_infinite_returns_when_any_settles`] (both running at entry).
    #[tokio::test]
    async fn batch_infinite_returns_immediately_when_one_already_terminal() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let t1 = start_running(&broker, &mock, "child-1", 1, "pt-1").await;
        let t2 = start_running(&broker, &mock, "child-2", 2, "pt-2").await;
        // t1 completes BEFORE the poll; t2 keeps running.
        broker
            .complete_call(
                &t1,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "first-done".into(),
                    child_conversation_id: 1,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 4,
                    token_usage: None,
                }),
            )
            .await;

        // Infinite wait, but one task is already terminal at entry → must return
        // at once (a bounded timeout guards against the regression: parking here
        // would block until t2 settles, which it never does in this test).
        let ids = vec![t1.clone(), t2.clone()];
        let reports = tokio::time::timeout(
            Duration::from_secs(2),
            broker.get_tasks_status("parent-conn", Some(1), &ids, StatusWait::Infinite),
        )
        .await
        .expect("a batch with an already-terminal task must not park under Infinite");
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].status, TaskStatus::Completed);
        assert_eq!(reports[0].text.as_deref(), Some("first-done"));
        assert_eq!(reports[1].status, TaskStatus::Running);
    }

    /// A batch `Infinite` wait where NOTHING is running (all ids unknown) must
    /// return immediately rather than parking forever.
    #[tokio::test]
    async fn batch_infinite_all_settled_returns_immediately() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let ids = vec!["nope-1".to_string(), "nope-2".to_string()];
        let reports = tokio::time::timeout(
            Duration::from_secs(2),
            broker.get_tasks_status("parent-conn", Some(1), &ids, StatusWait::Infinite),
        )
        .await
        .expect("all-settled infinite batch must not hang");
        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|r| r.status == TaskStatus::Unknown));
    }

    /// A bounded batch wait with no completion returns the running snapshot once
    /// the deadline elapses (the child keeps running; the caller re-polls).
    #[tokio::test]
    async fn batch_bounded_deadline_returns_running_snapshot() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let t1 = start_running(&broker, &mock, "child-1", 1, "pt-1").await;
        let reports = broker
            .get_tasks_status("parent-conn", Some(1), &[t1], StatusWait::Bounded(40))
            .await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].status, TaskStatus::Running);
    }

    /// A task owned by a different parent reports `Unknown` in a batch — never
    /// leaking another parent's task, just like the single-task path.
    #[tokio::test]
    async fn batch_status_scopes_to_parent() {
        let mock = Arc::new(MockSpawner::new());
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let t1 = start_running(&broker, &mock, "child-1", 1, "pt-1").await;
        let reports = broker
            .get_tasks_status("other-parent", Some(2), &[t1], StatusWait::Immediate)
            .await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].status, TaskStatus::Unknown);
    }

    // -- Task 4.5: error paths ---------------------------------------------

    #[tokio::test]
    async fn spawn_failure_maps_to_spawn_failed() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Err(SpawnerError::Spawn("nope".into())))
            .await;
        let broker = DelegationBroker::new(mock as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let outcome = broker.handle_request(request(1, "pt-1")).await;
        match outcome {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "spawn_failed"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn agent_defaults_are_forwarded_to_spawner() {
        // Configure broker with per-agent defaults for ClaudeCode and verify
        // they reach the spawner. Other agent types should still get the
        // empty/None defaults.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-1".into())).await;
        mock.queue_send(Err(SpawnerError::Send("stop after spawn".into())))
            .await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());

        let mut claude_cfg = BTreeMap::new();
        claude_cfg.insert("model".into(), "claude-sonnet-4-5".into());
        let mut agent_defaults = BTreeMap::new();
        agent_defaults.insert(
            AgentType::ClaudeCode,
            AgentDelegationDefaults {
                mode_id: Some("auto".into()),
                config_values: claude_cfg.clone(),
            }
            .into(),
        );
        broker
            .set_config(DelegationConfig {
                enabled: true,
                depth_limit: 8,
                agent_defaults,
                ..DelegationConfig::default()
            })
            .await;

        let _ = broker.handle_request(request(1, "pt-1")).await;

        let args = mock.spawn_args.lock().await;
        assert_eq!(args.len(), 1);
        let call = &args[0];
        assert_eq!(call.agent_type, AgentType::ClaudeCode);
        assert_eq!(call.preferred_mode_id.as_deref(), Some("auto"));
        assert_eq!(call.preferred_config_values, claude_cfg);
    }

    #[tokio::test]
    async fn agent_with_no_defaults_gets_empty_preferred_args() {
        // ClaudeCode is configured in agent_defaults; a Codex request should
        // still receive (None, empty) — no cross-contamination.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-1".into())).await;
        mock.queue_send(Err(SpawnerError::Send("stop after spawn".into())))
            .await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());

        let mut agent_defaults = BTreeMap::new();
        agent_defaults.insert(
            AgentType::ClaudeCode,
            AgentDelegationDefaults {
                mode_id: Some("auto".into()),
                config_values: BTreeMap::new(),
            }
            .into(),
        );
        broker
            .set_config(DelegationConfig {
                enabled: true,
                depth_limit: 8,
                agent_defaults,
                ..DelegationConfig::default()
            })
            .await;

        let mut codex_req = request(1, "pt-1");
        codex_req.agent_type = AgentType::Codex;
        let _ = broker.handle_request(codex_req).await;

        let args = mock.spawn_args.lock().await;
        assert_eq!(args.len(), 1);
        assert_eq!(args[0].agent_type, AgentType::Codex);
        assert!(args[0].preferred_mode_id.is_none());
        assert!(args[0].preferred_config_values.is_empty());
    }

    #[tokio::test]
    async fn send_failure_after_spawn_disconnects_child() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c1".into())).await;
        mock.queue_send(Err(SpawnerError::Send("agent rejected prompt".into())))
            .await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let outcome = broker.handle_request(request(1, "pt-1")).await;
        match outcome {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "spawn_failed"),
            other => panic!("expected Err, got {other:?}"),
        }
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c1"]);
    }

    #[tokio::test]
    async fn handle_request_waits_indefinitely_for_completion() {
        // No timeout race anymore: handle_request blocks on `rx.await` until
        // complete_call / cancel_* fires. This test asserts the pending entry
        // sticks around even after a generous idle window.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c1".into())).await;
        mock.queue_send(Ok(99)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-1")).await })
        };

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(broker.pending_count().await, 1);
        assert!(mock.cancels.lock().await.is_empty());

        let call_id = broker.peek_first_pending_call_id().await.unwrap();
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 99,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 50,
                    token_usage: None,
                }),
            )
            .await;

        let outcome = driver.await.unwrap();
        match outcome {
            DelegationOutcome::Ok(s) => assert_eq!(s.text, "done"),
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c1"]);
    }

    // -- Task 4.6: parent-cancel cascade -----------------------------------

    #[tokio::test]
    async fn parent_cancel_cancels_all_pending_children() {
        let mock = Arc::new(MockSpawner::new());
        for i in 0..3 {
            mock.queue_spawn(Ok(format!("c{i}"))).await;
            mock.queue_send(Ok(100 + i)).await;
        }
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let mut handles = Vec::new();
        for i in 0..3 {
            let broker = broker.clone();
            handles.push(tokio::spawn(async move {
                broker.handle_request(request(1, &format!("pt-{i}"))).await
            }));
        }

        // Wait until all three are parked.
        while broker.pending_count().await < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        broker.cancel_by_parent("parent-conn").await;
        for h in handles {
            let outcome = h.await.unwrap();
            match outcome {
                DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
                other => panic!("expected canceled, got {other:?}"),
            }
        }
        assert_eq!(mock.cancels.lock().await.len(), 3);
        // Each child disconnects exactly once via cancel_by_parent.
        assert_eq!(mock.disconnects.lock().await.len(), 3);
    }

    #[tokio::test]
    async fn cancel_by_parent_ignores_other_parents() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c1".into())).await;
        mock.queue_send(Ok(200)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-1")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        broker.cancel_by_parent("other-parent").await;
        // No effect — pending entry still there.
        assert_eq!(broker.pending_count().await, 1);

        let call_id = broker.peek_first_pending_call_id().await.unwrap();
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 200,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 10,
                    token_usage: None,
                }),
            )
            .await;
        let outcome = driver.await.unwrap();
        assert!(matches!(outcome, DelegationOutcome::Ok(_)));
    }

    // -- Task 4.7: depth limit ---------------------------------------------

    #[tokio::test]
    async fn depth_limit_rejects_before_spawn() {
        let mock = Arc::new(MockSpawner::new());
        // No queued spawn results — if the broker tries to spawn, it errors loudly.
        // chain: 1 (root, None) <- 2 (child of 1) <- 3 (grandchild of 2).
        // Parent = grandchild (id 3): parent_depth = 2. With limit = 2, child
        // would sit at depth 3 → reject.
        let lookup = Arc::new(MockDepth(vec![(1, None), (2, Some(1)), (3, Some(2))]))
            as Arc<dyn ConversationDepthLookup>;
        let broker = DelegationBroker::new(mock as Arc<dyn ConnectionSpawner>, lookup);
        broker
            .set_config(DelegationConfig {
                enabled: true,
                depth_limit: 2,
                ..DelegationConfig::default()
            })
            .await;
        let outcome = broker.handle_request(request(3, "pt-1")).await;
        match outcome {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "depth_limit"),
            other => panic!("expected depth_limit, got {other:?}"),
        }
    }

    // -- Pending tool_call_id queue (MCP `_meta.tool_use_id` fallback) ----

    #[tokio::test]
    async fn pending_tool_call_register_and_take_is_fifo() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        broker.register_pending_tool_call("p1", "tc-b".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-a")
        );
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-b")
        );
        assert!(broker.take_pending_tool_call("p1").await.is_none());
    }

    #[tokio::test]
    async fn register_dedupes_repeated_tool_call_id() {
        // Regression: some hosts re-emit `sessionUpdate(tool_call)` (not
        // `tool_call_update`) for the same call as raw_input chunks arrive
        // or as the status flips. Without dedupe the second push leaves a
        // stale id in the queue that mis-binds the next delegation.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-a")
        );
        assert!(
            broker.take_pending_tool_call("p1").await.is_none(),
            "duplicate register must not leave a stale id in the queue"
        );
    }

    #[tokio::test]
    async fn register_after_claim_drops_stale_re_emit() {
        // Regression for the post-claim re-emit race: a host re-sends
        // `sessionUpdate(tool_call)` for the same id after the matching
        // MCP round-trip already consumed it (e.g. shipping the
        // `completed` status flip or a settled `raw_input`). The
        // in-queue dedupe alone leaves the queue empty at that moment,
        // so without the recently-consumed memory the re-emit would
        // sneak into the queue and mis-bind the next delegation.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-a")
        );
        // Re-emit of the same id after it was already claimed.
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        assert!(
            broker.take_pending_tool_call("p1").await.is_none(),
            "post-claim re-emit of the same id must not be re-queued"
        );
        // A genuinely new id on the same parent still flows through.
        broker.register_pending_tool_call("p1", "tc-b".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-b")
        );
    }

    #[tokio::test]
    async fn concurrent_take_and_re_register_never_leaks_stale_duplicate() {
        // TOCTOU regression: a host re-emit of the same tool_call_id
        // racing against the matching take must never inject a stale
        // duplicate. Co-locating `pending` and `consumed` under the
        // same mutex guarantees the claim → mark-consumed pair is
        // atomic, so the only two legal interleavings are:
        //
        //   * take wins → pending=[], consumed=[id]; re-register sees
        //     the id in consumed and drops it.
        //   * register wins → pending=[id] (still the original entry,
        //     in-queue dedupe drops the re-emit); take then pops it
        //     and records it in consumed.
        //
        // In neither case may the queue retain a duplicate id once
        // both futures settle. We drive many rounds with `tokio::spawn`
        // to stress the interleaving.
        let broker = std::sync::Arc::new(DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        ));
        for _ in 0..200 {
            broker.register_pending_tool_call("p1", "tc-a".into()).await;
            let b_take = broker.clone();
            let b_reg = broker.clone();
            let h_take = tokio::spawn(async move {
                b_take.take_pending_tool_call("p1").await;
            });
            let h_reg = tokio::spawn(async move {
                b_reg.register_pending_tool_call("p1", "tc-a".into()).await;
            });
            let _ = tokio::join!(h_take, h_reg);
            assert!(
                broker.take_pending_tool_call("p1").await.is_none(),
                "stale duplicate of tc-a leaked after concurrent take + re-register"
            );
        }
    }

    #[tokio::test]
    async fn consumed_memory_outlives_pending_ttl_for_long_running_delegation() {
        // Regression: a delegated child agent can run for
        // minutes-to-hours. When it finishes, the host may re-emit
        // the parent-side `tool_call` (e.g. as a `completed` status
        // flip via the non-update `ToolCall` variant). That re-emit
        // arrives well after PENDING_TOOL_CALL_TTL, so the consumed
        // memory MUST NOT age out under that TTL — otherwise the
        // stale id slips back into pending and mis-binds the next
        // delegation. Consumed entries are scoped to the parent
        // connection's lifetime instead.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-a")
        );
        // Simulate the host re-emitting the same tool_call_id 10×
        // the pending TTL later (i.e. a long-running delegation that
        // finishes after the pending eviction window).
        let long_after = Instant::now() + PENDING_TOOL_CALL_TTL * 10;
        broker
            .register_pending_tool_call_with_key_at("p1", "tc-a".into(), None, false, long_after)
            .await;
        assert!(
            broker
                .take_pending_tool_call_at("p1", long_after)
                .await
                .is_none(),
            "consumed memory must outlast the pending TTL so terminal status re-emits cannot leak through"
        );
    }

    #[tokio::test]
    async fn consumed_memory_unbounded_across_high_fan_out() {
        // Regression for the cap removal: a parent session with many
        // delegations (well past any prior per-bucket cap) must still
        // reject a late re-emit of the very first delegation's id,
        // because the consumed half has no cap. A bounded consumed
        // set with FIFO eviction would silently re-enable the
        // mis-binding bug at high fan-out.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        let first_id = "tc-first".to_string();
        broker
            .register_pending_tool_call("p1", first_id.clone())
            .await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some(first_id.as_str())
        );
        // Issue many more delegations than any prior per-bucket cap. With
        // no cap on consumed, the first id must remain remembered for the
        // lifetime of the parent connection.
        for i in 0..128 {
            let id = format!("tc-{i}");
            broker.register_pending_tool_call("p1", id.clone()).await;
            assert_eq!(
                broker.take_pending_tool_call("p1").await.as_deref(),
                Some(id.as_str())
            );
        }
        // Late re-emit of the very first id (would have been evicted
        // by the prior bounded consumed FIFO).
        broker
            .register_pending_tool_call("p1", first_id.clone())
            .await;
        assert!(
            broker.take_pending_tool_call("p1").await.is_none(),
            "consumed memory must retain the very first id even after high fan-out"
        );
    }

    #[tokio::test]
    async fn consumed_memory_cleared_on_parent_disconnect() {
        // The companion to the long-running invariant above: consumed
        // memory is scoped to the parent connection's lifetime, so
        // `drop_pending_tool_calls_for_parent` (called when the
        // parent disconnects) must clear it. Otherwise a brand-new
        // connection reusing the same id (UUID collision is unlikely
        // but UUIDs are not the only id scheme in play) would be
        // permanently blocked.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-a")
        );
        broker.drop_pending_tool_calls_for_parent("p1").await;
        broker.register_pending_tool_call("p1", "tc-a".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-a"),
            "parent disconnect must clear consumed memory so id reuse is acceptable"
        );
    }

    #[tokio::test]
    async fn take_skips_entries_older_than_ttl() {
        // Regression: an ACP `tool_call` whose matching MCP round-trip
        // never arrives (host changed its mind, transport dropped, etc.)
        // must not sit in the queue forever and mis-bind a subsequent
        // delegation. TTL eviction is exercised by advancing the
        // injected `as of` instant past PENDING_TOOL_CALL_TTL.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        let t0 = Instant::now();
        broker
            .register_pending_tool_call("p1", "stale".into())
            .await;
        // Fresh id registered "just before" the future `now`.
        broker
            .register_pending_tool_call("p1", "fresh".into())
            .await;
        let future_now = t0 + PENDING_TOOL_CALL_TTL + Duration::from_millis(50);
        // Forge "fresh" so it survives the TTL: rewrite its timestamp to
        // ~now-relative-to-future-now. Direct field access is OK — we're
        // a sibling test in the same module.
        {
            let mut map = broker.tool_calls.inner.lock().await;
            let bucket = map.get_mut("p1").expect("bucket present");
            // Re-stamp the second entry ("fresh") to `future_now`.
            if let Some(entry) = bucket
                .pending
                .iter_mut()
                .find(|p| p.tool_call_id == "fresh")
            {
                entry.registered_at = future_now;
            }
        }
        // First entry ("stale", stamped at ~t0) is past TTL relative to
        // future_now; the second ("fresh") was just re-stamped to
        // future_now and must survive.
        assert_eq!(
            broker
                .take_pending_tool_call_at("p1", future_now)
                .await
                .map(|(id, _)| id)
                .as_deref(),
            Some("fresh")
        );
        assert!(broker.take_pending_tool_call("p1").await.is_none());
    }

    #[tokio::test]
    async fn pending_tool_call_is_isolated_per_parent() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "p1-a".into()).await;
        broker.register_pending_tool_call("p2", "p2-a".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("p1-a")
        );
        assert_eq!(
            broker.take_pending_tool_call("p2").await.as_deref(),
            Some("p2-a")
        );
        assert!(broker.take_pending_tool_call("p1").await.is_none());
        assert!(broker.take_pending_tool_call("p2").await.is_none());
    }

    // -- (agent_type, task) correlation for parallel delegations ----------

    /// Build a match key with a fixed agent and no explicit working_dir for
    /// the common case where the test only varies the task. Use `key_for` to
    /// vary the agent, or `key_with_dir` to vary the directory.
    fn task_key(task: &str) -> DelegationMatchKey {
        key_for(AgentType::Codex, task)
    }

    fn key_for(agent_type: AgentType, task: &str) -> DelegationMatchKey {
        DelegationMatchKey {
            target: crate::acp::delegation::types::DelegationTarget::Agent(
                AgentInstanceId::default_for(agent_type),
            ),
            task: task.to_string(),
            working_dir: None,
        }
    }

    fn key_with_dir(task: &str, working_dir: &str) -> DelegationMatchKey {
        DelegationMatchKey {
            target: crate::acp::delegation::types::DelegationTarget::Agent(
                AgentInstanceId::default_for(AgentType::Codex),
            ),
            task: task.to_string(),
            working_dir: Some(working_dir.to_string()),
        }
    }

    #[tokio::test]
    async fn parallel_delegations_bind_by_key_regardless_of_order() {
        // Two `delegate_to_agent` calls fire in parallel; both ACP tool_call
        // events register with their key. The MCP round-trips can claim in
        // EITHER order — each must bind to its own id by key match, never
        // swap. Pure FIFO would hand the first claimer "tc-A" regardless of
        // which call it represented.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-A".into(), Some(task_key("task A")))
            .await;
        broker
            .register_pending_tool_call_with_key("p1", "tc-B".into(), Some(task_key("task B")))
            .await;
        // Claim "task B" first (reverse of registration order).
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task B"))
                .await
                .as_deref(),
            Some("tc-B")
        );
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-A")
        );
        // A re-claim of an already-consumed key finds nothing.
        assert!(broker
            .take_matching_tool_call("p1", &task_key("task A"))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn parallel_same_task_different_agent_do_not_swap() {
        // Regression for Codex review: two parallel calls with the SAME task
        // text but DIFFERENT agents must bind by the full key, not by task
        // alone — otherwise the codex card could show the claude_code child
        // and vice versa.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-codex".into(),
                Some(key_for(AgentType::Codex, "review this")),
            )
            .await;
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-claude".into(),
                Some(key_for(AgentType::ClaudeCode, "review this")),
            )
            .await;
        // The claude_code round-trip must claim the claude_code id even though
        // the codex entry shares the identical task and registered first.
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &key_for(AgentType::ClaudeCode, "review this"))
                .await
                .as_deref(),
            Some("tc-claude")
        );
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &key_for(AgentType::Codex, "review this"))
                .await
                .as_deref(),
            Some("tc-codex")
        );
    }

    #[tokio::test]
    async fn parallel_same_task_same_agent_different_dir_do_not_swap() {
        // Regression for Codex review round 2: two parallel calls with the
        // SAME agent and SAME task text but DIFFERENT explicit working_dir
        // (e.g. "run tests" against /repo-a vs /repo-b) must bind by the full
        // key including working_dir. Claimed in reverse registration order to
        // prove it's not arrival-order FIFO.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-a".into(),
                Some(key_with_dir("run tests", "/repo-a")),
            )
            .await;
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-b".into(),
                Some(key_with_dir("run tests", "/repo-b")),
            )
            .await;
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &key_with_dir("run tests", "/repo-b"))
                .await
                .as_deref(),
            Some("tc-b")
        );
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &key_with_dir("run tests", "/repo-a"))
                .await
                .as_deref(),
            Some("tc-a")
        );
    }

    #[tokio::test]
    async fn claim_does_not_steal_sibling_and_waits_for_own_registration() {
        // Regression for the reported bug: with only the SIBLING's keyed id
        // registered, a delegation must NOT grab it (which would swap the two
        // cards) — it waits for its own id. The brief-wait loop picks it up
        // once it registers shortly after.
        let broker = std::sync::Arc::new(DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        ));
        broker
            .register_pending_tool_call_with_key("p1", "tc-A".into(), Some(task_key("task A")))
            .await;
        // Immediate claim for "task B" while only tc-A (task A) is pending
        // must refuse to steal tc-A.
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task B"))
                .await
                .is_none(),
            "must not steal a sibling's keyed id"
        );
        // tc-A is still claimable by its own key.
        let broker_bg = broker.clone();
        let register_late = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            broker_bg
                .register_pending_tool_call_with_key("p1", "tc-B".into(), Some(task_key("task B")))
                .await;
        });
        // The brief-wait claim polls until tc-B (task B) registers.
        let claimed = broker
            .claim_pending_tool_call_with_brief_wait("p1", &task_key("task B"))
            .await;
        register_late.await.unwrap();
        assert_eq!(claimed.map(|(id, _)| id).as_deref(), Some("tc-B"));
        // tc-A remains for its own key.
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-A")
        );
    }

    #[tokio::test]
    async fn lone_unkeyed_entry_is_not_claimed_in_loop_only_post_budget() {
        // A host that ships no parseable `raw_input` registers match_key=None.
        // The in-loop path NEVER claims it — not even when it's the only entry,
        // and regardless of how old it gets (10s here). Entry age is no proof a
        // key isn't still coming: a serialized round-trip can register/backfill
        // arbitrarily late, and the entry could belong to a parallel sibling
        // whose owner hasn't registered yet (the staggered-singleton race —
        // Codex review). Arrival-order FIFO is reserved for the post-budget last
        // resort, which only runs once the CALLER has waited its full budget.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        // Even aged 10s (well past any heuristic grace, still < TTL so not
        // evicted), the in-loop claim refuses to hand out the unkeyed id.
        let way_aged = Instant::now() + Duration::from_secs(10);
        assert!(
            broker
                .take_matching_tool_call_at("p1", &task_key("whatever"), way_aged)
                .await
                .is_none(),
            "an unkeyed entry must never be claimed in-loop, regardless of age"
        );
        // The post-budget last resort is where a genuinely keyless entry binds.
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-A")
        );
    }

    #[tokio::test]
    async fn parallel_unkeyed_entries_are_not_claimed_in_loop() {
        // THE Finding 1 regression. Two delegations whose initial ToolCalls
        // registered UNKEYED (args arrive later on a ToolCallUpdate). Before
        // either is keyed, a round-trip arrives. The old `all unkeyed →
        // pop_front` handed it the OLDEST entry (tc-A), mis-binding it to the
        // wrong delegation. The in-loop claim now withholds (None) because no
        // key matches — arrival-order FIFO is left to the post-budget last
        // resort. Age never unlocks an in-loop claim.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        broker.register_pending_tool_call("p1", "tc-B".into()).await;
        // Aged (but < TTL, so not evicted): still withheld in-loop.
        let aged = Instant::now() + Duration::from_secs(5);
        assert!(
            broker
                .take_matching_tool_call_at("p1", &task_key("task B"), aged)
                .await
                .is_none(),
            "unkeyed siblings must not be FIFO-claimed in-loop"
        );
        // Neither entry was consumed.
        let map = broker.tool_calls.inner.lock().await;
        assert_eq!(map.get("p1").expect("bucket present").pending.len(), 2);
    }

    #[tokio::test]
    async fn parallel_unkeyed_resolves_by_backfilled_key_not_fifo() {
        // The pay-off: while the claim is withheld, the args arrive and
        // backfill a key onto the sibling. The round-trip then binds by EXACT
        // MATCH to its own id — never the FIFO-oldest. This is the would-be
        // mis-bind turned into a correct correlation.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        broker.register_pending_tool_call("p1", "tc-B".into()).await;
        // tc-B's args land → backfills its key.
        broker
            .register_pending_tool_call_with_key("p1", "tc-B".into(), Some(task_key("task B")))
            .await;
        // The "task B" round-trip binds to tc-B by key, not to the older tc-A.
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task B"))
                .await
                .as_deref(),
            Some("tc-B")
        );
        // tc-A is untouched, still pending for its own key/round-trip.
        let map = broker.tool_calls.inner.lock().await;
        let pending = &map.get("p1").expect("bucket present").pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tool_call_id, "tc-A");
    }

    #[tokio::test]
    async fn post_budget_fallback_still_fifos_parallel_unkeyed() {
        // A genuinely keyless host (no key ever lands) must still bind both
        // parallel delegations end-to-end. The in-loop claim withholds them,
        // but the post-budget last resort `take_pending_tool_call` claims them
        // oldest-first — the best a keyless host allows, and unchanged from
        // before. Only the premature in-loop FIFO is gone.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        broker.register_pending_tool_call("p1", "tc-B".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-A")
        );
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-B")
        );
    }

    #[tokio::test]
    async fn brief_wait_binds_own_late_registration_not_unkeyed_sibling() {
        // The staggered-singleton timeline Codex flagged, end-to-end: only an
        // UNKEYED sibling (tc-A) is visible when a DIFFERENT delegation's
        // round-trip (task B) starts claiming; B's own keyed `tool_call`
        // registers a little later, still inside the wait budget. The brief-wait
        // loop must bind B to its OWN id (tc-B) by exact match, never FIFO-steal
        // the older unkeyed tc-A. The old in-loop FIFO popped tc-A on the very
        // first poll (all-unkeyed); a grace gate would still steal it once tc-A
        // aged past the grace before tc-B arrived. Deferring all FIFO to the
        // post-budget — i.e. binding by exact match in-loop only — is what makes
        // this correct.
        let broker = std::sync::Arc::new(DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        ));
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        // B's own ACP registration lands ~200ms in — well after any age-based
        // heuristic would have fired, but far inside the ~2s claim budget.
        let broker_bg = broker.clone();
        let register_late = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            broker_bg
                .register_pending_tool_call_with_key("p1", "tc-B".into(), Some(task_key("task B")))
                .await;
        });
        let claimed = broker
            .claim_pending_tool_call_with_brief_wait("p1", &task_key("task B"))
            .await;
        register_late.await.unwrap();
        assert_eq!(
            claimed.map(|(id, _)| id).as_deref(),
            Some("tc-B"),
            "must wait for its own registration, not FIFO-steal the unkeyed sibling"
        );
        // tc-A is untouched, still pending for its own correlation.
        let map = broker.tool_calls.inner.lock().await;
        let pending = &map.get("p1").expect("bucket present").pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tool_call_id, "tc-A");
    }

    #[tokio::test]
    async fn reemit_backfills_key_onto_unkeyed_entry() {
        // A host that re-emits the `session/update(tool_call)` variant: the
        // first ToolCall has no parseable args (registers match_key=None), a
        // later re-emit carries the full args. The re-emit must backfill the
        // key onto the existing entry (not push a duplicate, not be dropped)
        // so key matching works.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        broker
            .register_pending_tool_call_with_key("p1", "tc-A".into(), Some(task_key("task A")))
            .await;
        // Now claimable by the backfilled key.
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-A")
        );
        assert!(broker.take_pending_tool_call("p1").await.is_none());
    }

    #[tokio::test]
    async fn fallback_never_steals_a_keyed_sibling() {
        // A keyed sibling is pending but the requesting round-trip's key never
        // matches (its own tool_call was genuinely lost). The post-budget last
        // resort must NOT hand out the keyed sibling — stealing it would just
        // move the dead card from this delegation to the sibling. It returns
        // None (→ caller mints a synthetic id), and the sibling stays claimable
        // by its own round-trip. (Regression: the old behavior FIFO-popped the
        // keyed entry here, swapping which delegation broke.)
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-A".into(), Some(task_key("task A")))
            .await;
        // No entry matches "task Z", and a keyed entry is present, so the
        // match step refuses to claim.
        assert!(broker
            .take_matching_tool_call("p1", &task_key("task Z"))
            .await
            .is_none());
        // The post-budget last resort steps over the keyed entry → None.
        assert!(
            broker.take_pending_tool_call("p1").await.is_none(),
            "must not steal a keyed sibling via the anonymous fallback"
        );
        // The keyed sibling is untouched — still claimable by its own key.
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-A")
        );
    }

    #[tokio::test]
    async fn keyed_entry_survives_past_ttl_for_serialized_round_trip() {
        // THE headline regression for the reported bug. A 2nd parallel
        // delegation's tool_call registers (keyed), then its MCP round-trip is
        // serialized far behind the 1st delegation — arriving well past
        // PENDING_TOOL_CALL_TTL. The keyed entry must NOT be aged out: an exact
        // key match claims it at any age, so the parent card binds instead of
        // falling to a synthetic id. (Observed live: round-trip landed 77s
        // after registration, past the 60s TTL → evicted → synthetic → dead
        // card stuck on "sub-agent running…".)
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-late".into(),
                Some(task_key("slow task")),
            )
            .await;
        // Claim "as of" long past the TTL — simulates the round-trip arriving
        // after a many-times-TTL wait behind a serialized sibling.
        let way_past_ttl = Instant::now() + PENDING_TOOL_CALL_TTL * 10;
        assert_eq!(
            broker
                .take_matching_tool_call_at("p1", &task_key("slow task"), way_past_ttl)
                .await
                .as_deref(),
            Some("tc-late"),
            "a keyed entry must remain claimable by exact key match regardless of age"
        );
    }

    #[tokio::test]
    async fn unkeyed_entry_is_still_aged_out() {
        // The flip side: UNKEYED entries (host shipped no parseable raw_input)
        // remain anonymous and arrival-order-correlated, so a stale one MUST
        // still be GC'd by age — otherwise it could mis-bind a much later
        // unkeyed delegation via the FIFO path.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call("p1", "tc-stale".into())
            .await;
        let way_past_ttl = Instant::now() + PENDING_TOOL_CALL_TTL * 10;
        // Unkeyed + stale → evicted by the match path's GC → nothing to claim.
        assert!(broker
            .take_matching_tool_call_at("p1", &task_key("whatever"), way_past_ttl)
            .await
            .is_none());
        // And the anonymous path agrees it's gone.
        assert!(broker
            .take_pending_tool_call_at("p1", way_past_ttl)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn explicit_tool_use_id_consumes_pending_entry_acp_first() {
        // Codex review fix: client supplies the real id via `_meta.tool_use_id`
        // AFTER the dispatcher already registered it (ACP-before-MCP). The
        // explicit-id path must consume the keyed pending entry so it can't
        // linger (keyed entries are retained indefinitely) and be mis-claimed
        // by a later same-key delegation.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-x".into(), Some(task_key("task A")))
            .await;
        broker.consume_explicit_tool_call("p1", "tc-x").await;
        // No longer claimable by its key.
        assert!(broker
            .take_matching_tool_call("p1", &task_key("task A"))
            .await
            .is_none());
        // A late ACP re-registration of the same id is dropped (consumed).
        broker
            .register_pending_tool_call_with_key("p1", "tc-x".into(), Some(task_key("task A")))
            .await;
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .is_none(),
            "a re-registration after explicit consume must stay dropped"
        );
    }

    #[tokio::test]
    async fn explicit_tool_use_id_consumes_pending_entry_mcp_first() {
        // The MCP-before-ACP order: the explicit-id request is handled before
        // the ACP tool_call event registers. consume_explicit_tool_call records
        // the id as consumed up front, so the later registration is dropped.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.consume_explicit_tool_call("p1", "tc-y").await;
        broker
            .register_pending_tool_call_with_key("p1", "tc-y".into(), Some(task_key("task B")))
            .await;
        assert!(broker
            .take_matching_tool_call("p1", &task_key("task B"))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn tombstone_removes_stale_keyed_entry() {
        // A `delegate_to_agent` tool call registered a keyed entry but its MCP
        // round-trip never reached the broker (the call failed / the turn was
        // interrupted). A terminal `ToolCallUpdate` tombstones the entry so it
        // can't linger indefinitely (keyed entries are never aged out).
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-stale".into(), Some(task_key("task A")))
            .await;
        assert!(broker.tombstone_pending_tool_call("p1", "tc-stale").await);
        assert!(broker
            .take_matching_tool_call("p1", &task_key("task A"))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn tombstone_prevents_same_key_misbind() {
        // The High regression: without the tombstone, a stale keyed entry is
        // retained forever and a LATER identical-key delegation claims its dead
        // id (the exact-key scan returns the oldest match). After tombstoning the
        // stale entry, a fresh registration for the same key binds to the FRESH
        // id instead.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-stale".into(), Some(task_key("task A")))
            .await;
        broker.tombstone_pending_tool_call("p1", "tc-stale").await;
        broker
            .register_pending_tool_call_with_key("p1", "tc-fresh".into(), Some(task_key("task A")))
            .await;
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-fresh"),
            "a later same-key delegation must claim the fresh id, not the tombstoned one"
        );
    }

    #[tokio::test]
    async fn tombstone_leaves_other_entries_intact() {
        // A terminal update for an unrelated (non-delegation) id no-ops and must
        // leave a registered delegation untouched.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-keep".into(), Some(task_key("task A")))
            .await;
        assert!(
            !broker
                .tombstone_pending_tool_call("p1", "tc-bash-123")
                .await
        );
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-keep")
        );
    }

    #[tokio::test]
    async fn tombstone_then_reregister_same_id_stays_dropped() {
        // After tombstoning a real entry, an out-of-order re-registration of the
        // same id is dropped by the Tier-1 consumed check — mirrors
        // `explicit_tool_use_id_consumes_pending_entry_acp_first`.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-stale".into(), Some(task_key("task A")))
            .await;
        assert!(broker.tombstone_pending_tool_call("p1", "tc-stale").await);
        broker
            .register_pending_tool_call_with_key("p1", "tc-stale".into(), Some(task_key("task A")))
            .await;
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .is_none(),
            "a re-registration after tombstone must stay dropped"
        );
    }

    #[tokio::test]
    async fn tombstone_noop_does_not_record_consumed() {
        // The tombstone runs for EVERY terminal tool-call update, most of them
        // non-delegations. A no-op tombstone (id not pending) must NOT record
        // `consumed` — otherwise `consumed` (no TTL/cap) would grow with every
        // completed tool call, and a later legitimate registration of that id
        // would be wrongly dropped.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        assert!(!broker.tombstone_pending_tool_call("p1", "tc-x").await);
        broker
            .register_pending_tool_call_with_key("p1", "tc-x".into(), Some(task_key("task A")))
            .await;
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-x"),
            "a no-op tombstone must not record consumed and drop a later registration"
        );
    }

    #[tokio::test]
    async fn tombstone_removes_only_the_matching_entry_from_a_multi_entry_bucket() {
        // Tombstoning a MIDDLE entry removes only that id (retain is by exact
        // tool_call_id, position-independent) and leaves the siblings claimable
        // by their own keys.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-a".into(), Some(task_key("task A")))
            .await;
        broker
            .register_pending_tool_call_with_key("p1", "tc-b".into(), Some(task_key("task B")))
            .await;
        broker
            .register_pending_tool_call_with_key("p1", "tc-c".into(), Some(task_key("task C")))
            .await;
        assert!(broker.tombstone_pending_tool_call("p1", "tc-b").await);
        assert!(broker
            .take_matching_tool_call("p1", &task_key("task B"))
            .await
            .is_none());
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-a")
        );
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task C"))
                .await
                .as_deref(),
            Some("tc-c")
        );
    }

    #[tokio::test]
    async fn keyed_pending_entries_have_no_count_cap() {
        // Regression for the PENDING_QUEUE_CAP removal: a high-fan-out parent
        // can register hundreds of keyed pending tool_calls — each awaiting its
        // own serialized MCP round-trip — and EVERY one is retained. The old
        // hard cap evicted the oldest keyed entry past 32, orphaning its card to
        // a synthetic id. Keyed entries are now bounded only by claim, terminal
        // tombstoning, and per-parent teardown.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        const N: usize = 256;
        for i in 0..N {
            broker
                .register_pending_tool_call_with_key(
                    "p1",
                    format!("tc-{i}"),
                    Some(task_key(&format!("task {i}"))),
                )
                .await;
        }
        {
            let map = broker.tool_calls.inner.lock().await;
            let bucket = map.get("p1").expect("bucket present");
            assert_eq!(
                bucket.pending.len(),
                N,
                "all keyed pending entries must be retained — no count cap"
            );
        }
        // Each entry stays individually claimable by its exact key, in any
        // order — proving none were dropped or mis-bound by fan-out.
        for i in [0usize, N / 2, N - 1] {
            let claimed = broker
                .take_matching_tool_call("p1", &task_key(&format!("task {i}")))
                .await;
            assert_eq!(claimed.as_deref(), Some(format!("tc-{i}").as_str()));
        }
    }

    #[tokio::test]
    async fn keyed_pending_entry_drains_via_tombstone() {
        // The drain path the no-cap design relies on: when the parent-side ACP
        // tool_call goes terminal before its MCP round-trip ever claims it,
        // `tombstone_pending_tool_call` removes the keyed entry (so it can't
        // linger) AND records it consumed (so a late re-emit can't mis-bind a
        // later delegation sharing the same key).
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-x".into(), Some(task_key("task x")))
            .await;
        assert!(
            broker.tombstone_pending_tool_call("p1", "tc-x").await,
            "tombstone must report it removed the pending entry"
        );
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task x"))
                .await
                .is_none(),
            "a tombstoned entry must be drained from pending"
        );
        // Re-register of the same id after tombstoning is dropped by the
        // Tier-1 consumed check, so it can never be claimed.
        broker
            .register_pending_tool_call_with_key("p1", "tc-x".into(), Some(task_key("task x")))
            .await;
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task x"))
                .await
                .is_none(),
            "consumed memory must reject a re-emit of a tombstoned id"
        );
    }

    #[tokio::test]
    async fn reregistration_refines_key_with_late_working_dir() {
        // Codex re-review fix: the same tool_call_id first registers with a key
        // LACKING working_dir (an early parseable raw_input), then a later
        // ToolCallUpdate completes it with the explicit working_dir. The stored
        // key must be REPLACED with the fuller one — otherwise the MCP claim
        // keying on Some(dir) can't match the stale None and orphans to a
        // synthetic id (dead card for explicit-working-dir delegations).
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-d".into(),
                Some(key_for(AgentType::Codex, "build")),
            )
            .await;
        // Later update adds the explicit working_dir → key is refined in place.
        broker
            .register_pending_tool_call_with_key(
                "p1",
                "tc-d".into(),
                Some(key_with_dir("build", "/repo")),
            )
            .await;
        // The stale `working_dir: None` key no longer matches (it was replaced)…
        assert!(broker
            .take_matching_tool_call("p1", &key_for(AgentType::Codex, "build"))
            .await
            .is_none());
        // …and the refined `Some("/repo")` key claims the real id.
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &key_with_dir("build", "/repo"))
                .await
                .as_deref(),
            Some("tc-d"),
            "the MCP claim with the explicit working_dir must match the refined key"
        );
    }

    #[tokio::test]
    async fn empty_parent_tool_use_id_claims_pending_then_completes() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c1".into())).await;
        mock.queue_send(Ok(7)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        broker
            .register_pending_tool_call("parent-conn", "tu-from-acp".into())
            .await;
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The captured ACP id was consumed.
        assert!(broker.take_pending_tool_call("parent-conn").await.is_none());
        let call_id = broker.peek_first_pending_call_id().await.unwrap();
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 7,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let outcome = driver.await.unwrap();
        assert!(matches!(outcome, DelegationOutcome::Ok(_)));
    }

    #[tokio::test]
    async fn empty_parent_tool_use_id_claims_pending_arriving_late() {
        // Regression: when the parent's ACP `session/update(tool_call)`
        // lands at the lifecycle dispatcher AFTER `broker.handle_request`
        // already entered the claim phase, the brief poll loop must still
        // pick it up rather than falling back to the synthetic UUID.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-late".into())).await;
        mock.queue_send(Ok(13)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };

        // Give the driver time to enter the claim wait loop on an empty
        // queue, then register the ACP id (simulates the dispatcher's
        // ToolCall handling landing late).
        tokio::time::sleep(Duration::from_millis(30)).await;
        broker
            .register_pending_tool_call("parent-conn", "tu-late".into())
            .await;

        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The late-arriving ACP id was consumed by the broker — no leftover
        // entry.
        assert!(broker.take_pending_tool_call("parent-conn").await.is_none());
        let call_id = broker.peek_first_pending_call_id().await.unwrap();
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "late ok".into(),
                    child_conversation_id: 13,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let outcome = driver.await.unwrap();
        assert!(matches!(outcome, DelegationOutcome::Ok(_)));
    }

    #[tokio::test]
    async fn empty_parent_tool_use_id_with_no_pending_falls_back_to_uuid() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c1".into())).await;
        mock.queue_send(Ok(11)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let call_id = broker.peek_first_pending_call_id().await.unwrap();
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "fallback ok".into(),
                    child_conversation_id: 11,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let outcome = driver.await.unwrap();
        assert!(matches!(outcome, DelegationOutcome::Ok(_)));
    }

    #[tokio::test]
    async fn cancel_by_parent_also_drops_pending_tool_calls() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call("parent-conn", "tu-1".into())
            .await;
        broker.cancel_by_parent("parent-conn").await;
        assert!(broker.take_pending_tool_call("parent-conn").await.is_none());
    }

    #[tokio::test]
    async fn turn_cancel_keeps_consumed_rejects_reemit() {
        // A turn/prompt cancel (parent connection STAYS ALIVE) must NOT drop the
        // `consumed` tool_call memory. Otherwise a host re-emit of an
        // already-claimed id (e.g. a terminal status-flip) re-registers as fresh
        // `pending` and the next same-key delegation mis-binds to it — the
        // dead-card/wrong-child class this correlation machinery exists to
        // prevent. `detach_parent_turn` retains `consumed`, so the re-emit
        // stays rejected by the Tier-1 consumed check.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        // Register + claim a keyed id (the delegation that just ran).
        broker
            .register_pending_tool_call_with_key("p1", "tc-A".into(), Some(task_key("task A")))
            .await;
        assert_eq!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .as_deref(),
            Some("tc-A"),
        );
        // Turn detach — parent still alive.
        broker.detach_parent_turn("p1").await;
        // Host re-emits the now-consumed id with the same key.
        broker
            .register_pending_tool_call_with_key("p1", "tc-A".into(), Some(task_key("task A")))
            .await;
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task A"))
                .await
                .is_none(),
            "re-emit of a consumed id must stay rejected across a turn cancel"
        );
    }

    #[tokio::test]
    async fn turn_cancel_drops_unclaimed_pending() {
        // The unclaimed `pending` half is cleared by a turn cancel (tombstoned
        // into `consumed`): the cancelled turn's serial round-trip won't arrive,
        // so the stale keyed entry must not remain claimable by a later same-key
        // delegation. `take_matching` scans only `pending`, so it returns None.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-B".into(), Some(task_key("task B")))
            .await;
        broker.detach_parent_turn("p1").await;
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task B"))
                .await
                .is_none(),
            "unclaimed pending must not stay claimable after a turn cancel"
        );
    }

    #[tokio::test]
    async fn turn_cancel_tombstones_pending_rejects_late_reemit() {
        // Stronger than the clear test: after a turn cancel clears an UNCLAIMED
        // keyed pending id, a late host re-emit of that SAME id must not
        // resurrect it as a claimable entry — otherwise the next same-key
        // delegation would mis-bind to the stale id. The cancel tombstones the
        // cleared id into `consumed`, so the re-emit is dropped by the Tier-1
        // consumed check and never re-enters `pending`.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .register_pending_tool_call_with_key("p1", "tc-X".into(), Some(task_key("task X")))
            .await;
        broker.detach_parent_turn("p1").await;
        // Late re-emit of the cancelled turn's unclaimed id (same key).
        broker
            .register_pending_tool_call_with_key("p1", "tc-X".into(), Some(task_key("task X")))
            .await;
        assert!(
            broker
                .take_matching_tool_call("p1", &task_key("task X"))
                .await
                .is_none(),
            "a re-emit of a tombstoned (cleared-on-cancel) pending id must not be claimable"
        );
    }

    #[tokio::test]
    async fn teardown_cancel_clears_consumed() {
        // The teardown variant (`cancel_by_parent`) DOES drop consumed — the
        // connection is going away, so a reused connection_id must start clean.
        // Contrast with `turn_cancel_keeps_consumed_rejects_reemit`.
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-A"),
        );
        broker.cancel_by_parent("p1").await;
        // consumed cleared → the same id re-registers and is claimable again.
        broker.register_pending_tool_call("p1", "tc-A".into()).await;
        assert_eq!(
            broker.take_pending_tool_call("p1").await.as_deref(),
            Some("tc-A"),
            "teardown cancel must clear consumed so id reuse is acceptable"
        );
    }

    #[tokio::test]
    async fn turn_detach_tombstones_the_tracker_but_keeps_the_delegation_alive() {
        // A turn-scoped detach must (a) drop the tracker's unclaimed ids
        // SYNCHRONOUSLY — before the connection loop could accept the next
        // prompt — so a delayed detach can't tombstone a NEXT turn's entries
        // (the invariant `drop_tool_calls_for_parent` relies on); and (b) leave
        // the turn's delegation RUNNING: the parked call is not drained, the
        // child is neither canceled nor disconnected, and the driver still
        // resolves normally when the child completes. A 2026-10-31 run lost
        // seven children to the old cascade here — this is the regression
        // test for that conflation of "stop the parent" with "kill its
        // fan-out".
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-1".into())).await;
        mock.queue_send(Ok(7)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        // Park a delegation for "parent-conn"...
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-1")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let call_id = broker.peek_first_pending_call_id().await;
        // ...plus a separate unclaimed keyed tracker entry on the same parent.
        broker
            .register_pending_tool_call_with_key(
                "parent-conn",
                "tc-Z".into(),
                Some(task_key("task Z")),
            )
            .await;

        broker.detach_parent_turn("parent-conn").await;

        // (a) Synchronously — no sleep: the tracker entry is dropped
        // (tombstoned), so it cannot leak into a next-turn registration.
        assert!(
            broker
                .take_matching_tool_call("parent-conn", &task_key("task Z"))
                .await
                .is_none(),
            "tracker pending must be dropped synchronously by the turn detach"
        );

        // (b) The delegation survives: still registered, still parked — and
        // completing it later resolves the driver normally, with the child
        // torn down exactly once by the COMPLETION, never by a cancel.
        assert_eq!(
            broker.pending_count().await,
            1,
            "the turn's parked delegation must survive a turn detach"
        );
        assert!(mock.cancels.lock().await.is_empty());
        assert!(mock.disconnects.lock().await.is_empty());

        let call_id = call_id.expect("parked call id");
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 7,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 10,
                    token_usage: None,
                }),
            )
            .await;
        match driver.await.unwrap() {
            DelegationOutcome::Ok(success) => assert_eq!(success.text, "done"),
            other => panic!("expected the delegation to complete normally, got {other:?}"),
        }
        assert!(mock.cancels.lock().await.is_empty());
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["child-1"]);
    }

    #[tokio::test]
    async fn depth_limit_allows_root() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c1".into())).await;
        mock.queue_send(Ok(7)).await;
        let lookup = Arc::new(MockDepth(vec![(1, None)])) as Arc<dyn ConversationDepthLookup>;
        let broker = DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, lookup);
        broker
            .set_config(DelegationConfig {
                enabled: true,
                depth_limit: 2,
                ..DelegationConfig::default()
            })
            .await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-1")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let call_id = broker.peek_first_pending_call_id().await.unwrap();
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 7,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let outcome = driver.await.unwrap();
        assert!(matches!(outcome, DelegationOutcome::Ok(_)));
    }

    // -- Meta writer lifecycle --------------------------------------------

    use crate::acp::delegation::meta_writer::mock::MockMetaWriter;
    use crate::acp::delegation::meta_writer::DelegationMetaWriter;

    async fn broker_with_meta(
        mock: Arc<MockSpawner>,
        writer: Arc<MockMetaWriter>,
    ) -> DelegationBroker {
        let broker = DelegationBroker::with_meta_writer(
            mock as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
            writer as Arc<dyn DelegationMetaWriter>,
        );
        enable_delegation(&broker).await;
        broker
    }

    #[tokio::test]
    async fn meta_writes_carry_task_preview_and_task_id_on_every_write() {
        // Meta is replace-wholesale on the ToolCallState, so BOTH the running
        // and the terminal writes must carry the task label + broker task id —
        // they are the persisted card's only label source on hosts whose
        // raw_input never carries the arguments (Cursor).
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-t".into())).await;
        mock.queue_send(Ok(42)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-task")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let calls = writer.snapshot().await;
        assert_eq!(calls.len(), 2);
        for call in &calls {
            let inner = call
                .meta
                .get("codeg.delegation")
                .unwrap()
                .as_object()
                .unwrap();
            assert_eq!(
                inner.get("task_preview").unwrap().as_str().unwrap(),
                "do x",
                "every write must keep the task label (status={})",
                inner.get("status").unwrap()
            );
            assert_eq!(
                inner.get("task_id").unwrap().as_str().unwrap(),
                &call_id,
                "task_id must be the broker call id on every write"
            );
        }
    }

    #[tokio::test]
    async fn identityless_fifo_claim_restores_delegate_identity() {
        // Cursor path: the ACP announcement registered an identity-less
        // candidate ("MCP: tool" + "{}"), the MCP round-trip arrives with no
        // explicit tool_use id. The post-budget FIFO claim must land on the
        // candidate AND restore the call's identity (canonical delegate title
        // + reconstructed arguments) on the live tool call.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-i".into())).await;
        mock.queue_send(Ok(43)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;
        broker
            .register_identityless_tool_call("parent-conn", "call-cursor-7\nfc_x_0".into())
            .await;

        let driver = {
            let broker = broker.clone();
            // Empty tool_use id → claim path (2s budget, then FIFO).
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 43,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let identities = writer.identity_snapshot().await;
        assert_eq!(identities.len(), 1, "exactly one identity restoration");
        let id_write = &identities[0];
        assert_eq!(id_write.parent_connection_id, "parent-conn");
        assert_eq!(id_write.tool_call_id, "call-cursor-7\nfc_x_0");
        assert_eq!(
            id_write.title,
            crate::acp::delegation::DELEGATE_TOOL_REWRITE_TITLE
        );
        assert_eq!(
            id_write.raw_input.get("task").unwrap().as_str().unwrap(),
            "do x"
        );
        assert_eq!(
            id_write
                .raw_input
                .get("agent_type")
                .unwrap()
                .as_str()
                .unwrap(),
            "claude_code"
        );
        // The meta writes bound to the REAL claimed id, not a synthetic one.
        let metas = writer.snapshot().await;
        assert!(metas
            .iter()
            .all(|m| m.parent_tool_use_id == "call-cursor-7\nfc_x_0"));
    }

    #[tokio::test]
    async fn keyed_claim_does_not_rewrite_host_identity() {
        // A host that shipped real raw_input (keyed registration) keeps its
        // own wire identity — reconstructing raw_input would clobber
        // host-specific fields.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-k".into())).await;
        mock.queue_send(Ok(44)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;
        broker
            .register_pending_tool_call_with_key(
                "parent-conn",
                "tc-keyed".into(),
                Some(DelegationMatchKey {
                    target: crate::acp::delegation::types::DelegationTarget::Agent(
                        AgentInstanceId::default_for(AgentType::ClaudeCode),
                    ),
                    task: "do x".into(),
                    working_dir: None,
                }),
            )
            .await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 44,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        assert!(
            writer.identity_snapshot().await.is_empty(),
            "keyed (host-identified) claims must not be rewritten"
        );
        let metas = writer.snapshot().await;
        assert!(metas.iter().all(|m| m.parent_tool_use_id == "tc-keyed"));
    }

    #[tokio::test]
    async fn rewrite_identityless_tool_call_claims_and_writes_status_identity() {
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(Arc::new(MockSpawner::new()), writer.clone()).await;
        broker
            .register_identityless_tool_call("parent-conn", "call-status-1".into())
            .await;

        let claimed = broker
            .rewrite_identityless_tool_call(
                "parent-conn",
                crate::acp::delegation::STATUS_TOOL_REWRITE_TITLE,
                serde_json::json!({"task_ids": ["t-1"], "wait_ms": 0}),
            )
            .await;
        assert_eq!(claimed.as_deref(), Some("call-status-1"));
        let identities = writer.identity_snapshot().await;
        assert_eq!(identities.len(), 1);
        assert_eq!(
            identities[0].title,
            crate::acp::delegation::STATUS_TOOL_REWRITE_TITLE
        );
        assert_eq!(
            identities[0].raw_input.get("task_ids").unwrap()[0]
                .as_str()
                .unwrap(),
            "t-1"
        );
        // Consumed: the candidate can't be claimed again by the delegate FIFO.
        assert!(broker.take_pending_tool_call("parent-conn").await.is_none());
    }

    #[tokio::test]
    async fn rewrite_skips_connections_that_never_announced_identityless() {
        // Plain unkeyed registration (a keyless delegation invocation) must
        // NOT be renamed — and the sticky gate must return instantly (no
        // 300 ms poll) for such connections. Also: the entry stays claimable
        // by the delegate FIFO afterwards.
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(Arc::new(MockSpawner::new()), writer.clone()).await;
        broker
            .register_pending_tool_call("parent-conn", "tc-plain".into())
            .await;

        let started = std::time::Instant::now();
        let claimed = broker
            .rewrite_identityless_tool_call(
                "parent-conn",
                crate::acp::delegation::STATUS_TOOL_REWRITE_TITLE,
                serde_json::json!({"task_ids": ["t-1"]}),
            )
            .await;
        assert!(claimed.is_none());
        // The poll path sleeps ≥300 ms (30 × 10 ms lower bounds); the gate
        // path sleeps zero. 280 ms discriminates the two while leaving slack
        // for full-suite parallel-load scheduling jitter.
        assert!(
            started.elapsed() < Duration::from_millis(280),
            "sticky gate must skip the poll for hosts without identity-less announcements"
        );
        assert!(writer.identity_snapshot().await.is_empty());
        assert_eq!(
            broker
                .take_pending_tool_call("parent-conn")
                .await
                .as_deref(),
            Some("tc-plain"),
            "the plain unkeyed entry must remain for the delegate FIFO"
        );
    }

    #[tokio::test]
    async fn meta_writer_records_running_then_completed_on_happy_path() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-real")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let calls = writer.snapshot().await;
        assert_eq!(calls.len(), 2);
        // First write: running, with child connection + conversation ids.
        let first = &calls[0];
        assert_eq!(first.parent_tool_use_id, "pt-real");
        let inner_first = first
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(
            inner_first.get("status").unwrap().as_str().unwrap(),
            "running"
        );
        assert_eq!(
            inner_first
                .get("child_connection_id")
                .unwrap()
                .as_str()
                .unwrap(),
            "child-conn-1"
        );
        assert_eq!(
            inner_first
                .get("child_conversation_id")
                .unwrap()
                .as_i64()
                .unwrap(),
            42
        );
        // Second write: completed.
        let second = &calls[1];
        let inner_second = second
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(
            inner_second.get("status").unwrap().as_str().unwrap(),
            "completed"
        );
    }

    #[tokio::test]
    async fn meta_writer_records_failed_on_err_outcome() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-2".into())).await;
        mock.queue_send(Ok(7)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-err")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::from_err(
                    DelegationError::SubagentRuntimeError("agent died".into()),
                    Some(7),
                ),
            )
            .await;
        driver.await.unwrap();

        let calls = writer.snapshot().await;
        assert_eq!(calls.len(), 2);
        let inner = calls[1]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(inner.get("status").unwrap().as_str().unwrap(), "failed");
        assert_eq!(
            inner.get("error_code").unwrap().as_str().unwrap(),
            "subagent_error"
        );
    }

    // -- Registration-race: child terminal failure before the entry is parked --

    /// Headline regression: a child terminal failure (auth error / immediate
    /// process death) that fires AFTER the broker reserved the child but BEFORE
    /// it parked the pending entry must still resolve the parked request — not
    /// no-op and strand it on `rx.await` forever. The `send_gate` pins
    /// `handle_request` in exactly that window; we fire the failure, release the
    /// gate, and assert the request resolves as canceled (carrying the
    /// terminal-error detail) with a single child disconnect and a clean
    /// running→failed meta trail.
    #[tokio::test]
    async fn child_failure_before_park_resolves_instead_of_hanging() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-fast-fail".into())).await;
        mock.queue_send(Ok(55)).await;
        let release = mock.install_send_gate().await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-fast")).await })
        };

        // Wait until handle_request has spawned + reserved the child and is
        // held inside send_prompt by the gate — entry NOT yet parked.
        loop {
            if broker.reserved_child_count().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(broker.pending_count().await, 0, "entry not parked yet");

        // Child dies before the entry is parked. With the reservation in place
        // this buffers (rather than no-oping on a not-yet-existent entry).
        broker
            .cancel_by_child_connection("c-fast-fail", Some("Authentication required"))
            .await;
        assert_eq!(broker.early_cancel_count().await, 1, "failure buffered");

        // Release send_prompt → handle_request parks, drains the buffered
        // failure, and resolves inline instead of hanging.
        let _ = release.send(());
        let outcome = driver.await.unwrap();
        match outcome {
            DelegationOutcome::Err {
                code,
                message,
                child_conversation_id,
            } => {
                assert_eq!(code, "canceled");
                assert!(
                    message.contains("Authentication required"),
                    "reason should carry the terminal-error detail, got: {message}"
                );
                assert_eq!(child_conversation_id, Some(55));
            }
            other => panic!("expected canceled Err, got {other:?}"),
        }

        // Reservation + buffer drained; child torn down exactly once.
        assert_eq!(broker.pending_count().await, 0);
        assert_eq!(broker.reserved_child_count().await, 0);
        assert_eq!(broker.early_cancel_count().await, 0);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c-fast-fail"]);

        // Meta trail: running (written pre-park) then failed/canceled (pickup).
        let calls = writer.snapshot().await;
        assert_eq!(calls.len(), 2);
        let running = calls[0]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(running.get("status").unwrap().as_str().unwrap(), "running");
        let failed = calls[1]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(failed.get("status").unwrap().as_str().unwrap(), "failed");
        assert_eq!(
            failed.get("error_code").unwrap().as_str().unwrap(),
            "canceled"
        );
    }

    /// The SAME race on the SUCCESS path: a `TurnComplete` whose `complete_call`
    /// fires AFTER the delegation reserved but BEFORE `handle_request` parked (a
    /// fast/empty turn whose completion propagates while the broker is still
    /// awaiting the parent `write_meta`) must still resolve the request. The
    /// prompt is only *enqueued* by `send_prompt`, so the child loop can emit
    /// `TurnComplete` before the park. The `send_gate` pins `handle_request` in
    /// the reserve→park window; we resolve via the reserved `call_id` (the entry
    /// isn't parked yet) and assert the request returns Ok instead of hanging.
    #[tokio::test]
    async fn completion_before_park_resolves_instead_of_hanging() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-fast-ok".into())).await;
        mock.queue_send(Ok(70)).await;
        let release = mock.install_send_gate().await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-ok")).await })
        };

        // Wait until reserved (spawned + id minted, held in send_prompt by the
        // gate); the entry is NOT parked yet, so grab the call_id from the
        // reservation rather than the parked-calls map.
        let call_id = loop {
            if let Some(id) = broker.peek_reserved_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(broker.pending_count().await, 0, "entry not parked yet");

        // TurnComplete beats the park. With the reservation in place this
        // buffers (rather than no-oping on a not-yet-existent entry).
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "fast done".into(),
                    child_conversation_id: 70,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        assert_eq!(
            broker.early_complete_count().await,
            1,
            "completion buffered"
        );

        // Release send_prompt → handle_request parks, drains the buffered
        // completion, and resolves inline instead of hanging.
        let _ = release.send(());
        let outcome = driver.await.unwrap();
        match outcome {
            DelegationOutcome::Ok(s) => {
                assert_eq!(s.text, "fast done");
                assert_eq!(s.child_conversation_id, 70);
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        assert_eq!(broker.pending_count().await, 0);
        assert_eq!(broker.reserved_call_count().await, 0);
        assert_eq!(broker.reserved_child_count().await, 0);
        assert_eq!(broker.early_complete_count().await, 0);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c-fast-ok"]);

        // Meta trail: running (written pre-park) then completed (pickup).
        let calls = writer.snapshot().await;
        assert_eq!(calls.len(), 2);
        let running = calls[0]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(running.get("status").unwrap().as_str().unwrap(), "running");
        let completed = calls[1]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(
            completed.get("status").unwrap().as_str().unwrap(),
            "completed"
        );
    }

    /// The reservation is released at park, and a SUCCESSFUL completion buffers
    /// nothing. The child's post-completion disconnect (normal v1 one-shot
    /// teardown) finds the child un-reserved and must NOT buffer a spurious
    /// cancel — otherwise every completed delegation would leak a buffer entry.
    #[tokio::test]
    async fn normal_completion_leaves_no_reservation_or_buffer() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-clean".into())).await;
        mock.queue_send(Ok(60)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-clean")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        // Parked → reservation already released.
        assert_eq!(
            broker.reserved_child_count().await,
            0,
            "park releases the reservation"
        );

        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 60,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        assert!(matches!(driver.await.unwrap(), DelegationOutcome::Ok(_)));

        // The child's post-completion disconnect arrives. Child is no longer
        // reserved → must NOT buffer a spurious cancel.
        broker.cancel_by_child_connection("c-clean", None).await;
        assert_eq!(
            broker.early_cancel_count().await,
            0,
            "a post-resolution teardown must not buffer a spurious cancel"
        );
        assert_eq!(broker.pending_count().await, 0);
    }

    /// A turn detach still tears down a delegation caught in its SETUP window:
    /// its `delegate_to_agent` call never answered the dying turn, so no
    /// task_id reached the LLM and nothing could ever poll or cancel the child.
    /// Only acked (running) delegations survive a turn interrupt.
    #[tokio::test]
    async fn turn_detach_in_spawn_window_still_tears_the_unacked_child_down() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-setup".into())).await;
        mock.queue_send(Ok(99)).await; // staged but must NOT be consumed
        let release = mock.install_spawn_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-setup")).await })
        };
        loop {
            if !mock.spawn_args.lock().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(broker.inflight_count().await, 1);

        broker.detach_parent_turn("parent-conn").await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            other => panic!("expected canceled, got {other:?}"),
        }
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c-setup"]);
        assert_eq!(
            mock.send_results.lock().await.len(),
            1,
            "no prompt may reach a child whose task_id the parent never got"
        );
        assert_eq!(broker.inflight_count().await, 0);
    }

    /// An explicit stop of the parent's work (`cancel_children_of_parent`, the
    /// connection staying up) still cascades: the tracker is tombstoned and the
    /// parked delegation drained synchronously, then the child is torn down in
    /// the background and the result recorded as canceled exactly once.
    #[tokio::test]
    async fn cancel_children_of_parent_drains_synchronously_then_tears_down_child() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-1".into())).await;
        mock.queue_send(Ok(7)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-1")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker
            .register_pending_tool_call_with_key(
                "parent-conn",
                "tc-z".into(),
                Some(task_key("task Z")),
            )
            .await;

        broker.cancel_children_of_parent("parent-conn").await;

        // Synchronously — no sleep.
        assert_eq!(broker.pending_count().await, 0);
        assert!(broker
            .take_matching_tool_call("parent-conn", &task_key("task Z"))
            .await
            .is_none());

        match driver.await.unwrap() {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            other => panic!("expected canceled, got {other:?}"),
        }
        // The teardown is backgrounded: the canceled result can be observed
        // before it runs, so wait for it.
        tokio::time::timeout(Duration::from_secs(5), async {
            while mock.disconnects.lock().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("background child teardown");
        assert_eq!(mock.cancels.lock().await.as_slice(), &["child-1"]);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["child-1"]);
    }

    // -- Item 1: parent-cancel coverage of the `handle_request` setup window --

    /// A parent cancel that lands while `handle_request` is INSIDE `spawn` (the
    /// child exists but no prompt has been sent) must disconnect the child and
    /// bail — never send it a prompt — instead of no-oping and letting it run
    /// orphaned. Pinned with the spawn gate.
    #[tokio::test]
    async fn parent_cancel_in_spawn_window_disconnects_child_without_sending() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c2".into())).await;
        mock.queue_send(Ok(99)).await; // staged but must NOT be consumed
        let release = mock.install_spawn_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-2")).await })
        };
        // Inside spawn (call recorded, held by the gate): registered in-flight,
        // not yet reserved.
        loop {
            if !mock.spawn_args.lock().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(broker.inflight_count().await, 1);
        assert_eq!(broker.reserved_child_count().await, 0, "not reserved yet");

        broker.cancel_by_parent("parent-conn").await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            other => panic!("expected canceled, got {other:?}"),
        }
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c2"]);
        assert!(
            mock.cancels.lock().await.is_empty(),
            "no prompt was sent, so no cancel — disconnect only"
        );
        assert_eq!(
            mock.send_results.lock().await.len(),
            1,
            "send must not be consumed — no prompt sent to an abandoned child"
        );
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.reserved_child_count().await, 0);
    }

    /// A parent cancel that lands in the reserve→park window (prompt already
    /// sent, entry not yet parked) must cancel AND disconnect the child and
    /// resolve the request as canceled. Pinned with the send gate; also asserts
    /// the running→failed/canceled meta trail.
    #[tokio::test]
    async fn parent_cancel_in_reserve_park_window_tears_down_child() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c3".into())).await;
        mock.queue_send(Ok(33)).await;
        let release = mock.install_send_gate().await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-3")).await })
        };
        // Spawned + reserved, held inside send_prompt.
        loop {
            if broker.reserved_child_count().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(broker.inflight_count().await, 1);
        assert_eq!(broker.pending_count().await, 0, "not parked yet");

        broker.cancel_by_parent("parent-conn").await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err {
                code,
                child_conversation_id,
                ..
            } => {
                assert_eq!(code, "canceled");
                assert_eq!(child_conversation_id, Some(33));
            }
            other => panic!("expected canceled, got {other:?}"),
        }
        // Prompt was sent → child cancel()'d AND disconnected.
        assert_eq!(mock.cancels.lock().await.as_slice(), &["c3"]);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c3"]);
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.reserved_child_count().await, 0);
        assert_eq!(broker.early_cancel_count().await, 0);
        assert_eq!(broker.pending_count().await, 0);

        // Meta trail: running (pre-park) then failed/canceled (ParentCanceled).
        let calls = writer.snapshot().await;
        assert_eq!(calls.len(), 2);
        let running = calls[0]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(running.get("status").unwrap().as_str().unwrap(), "running");
        let failed = calls[1]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(failed.get("status").unwrap().as_str().unwrap(), "failed");
        assert_eq!(
            failed.get("error_code").unwrap().as_str().unwrap(),
            "canceled"
        );
    }

    /// Strict first-terminal-wins: when a child completion buffers FIRST and a
    /// parent cancel lands afterward, the child's earlier arrival stamp wins and
    /// its real result is preserved (the cancel is moot — the child already
    /// finished before it).
    #[tokio::test]
    async fn child_terminal_wins_over_later_parent_cancel() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c4".into())).await;
        mock.queue_send(Ok(44)).await;
        let release = mock.install_send_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-4")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_reserved_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(broker.inflight_count().await, 1);

        // Child completes FIRST, then the parent cancels — child result wins.
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 44,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        broker.cancel_by_parent("parent-conn").await;
        let _ = release.send(());

        assert!(matches!(driver.await.unwrap(), DelegationOutcome::Ok(_)));
        assert!(
            mock.cancels.lock().await.is_empty(),
            "child completed — the moot parent cancel must not cancel it"
        );
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.early_complete_count().await, 0);
    }

    /// Strict first-terminal-wins (Item 3): when the parent cancel is recorded
    /// BEFORE the child completion buffers, the cancel wins — the late
    /// completion is discarded and the child is torn down, because the parent
    /// had already abandoned the turn by the time the completion landed.
    #[tokio::test]
    async fn parent_cancel_wins_when_it_arrives_before_child_terminal() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c5".into())).await;
        mock.queue_send(Ok(55)).await;
        let release = mock.install_send_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-5")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_reserved_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        // Parent cancels FIRST (earlier arrival stamp); the child completes
        // afterward (later stamp) — first-terminal-wins judges the cancel the
        // winner and discards the late completion.
        broker.cancel_by_parent("parent-conn").await;
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "late".into(),
                    child_conversation_id: 55,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err {
                code,
                child_conversation_id,
                ..
            } => {
                assert_eq!(code, "canceled");
                assert_eq!(child_conversation_id, Some(55));
            }
            other => panic!(
                "first-terminal-wins: an earlier parent cancel must beat a later completion, got {other:?}"
            ),
        }
        // The abandoned child is torn down (prompt was sent → cancel + disconnect).
        assert_eq!(mock.cancels.lock().await.as_slice(), &["c5"]);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c5"]);
        assert_eq!(broker.inflight_count().await, 0);
        // The buffered completion was drained (and discarded), leaving no leak.
        assert_eq!(broker.early_complete_count().await, 0);
    }

    /// Strict first-terminal-wins through the child-FAILURE buffer: a child
    /// failure that buffers BEFORE a parent cancel keeps its (earlier) arrival
    /// stamp and wins, so the request resolves with the child's failure detail
    /// and the child is torn down once (disconnect only — the child already
    /// failed, so there's no in-flight prompt to cancel). Exercises the
    /// `early_cancels` stamp path that mirrors the completion case above.
    #[tokio::test]
    async fn child_failure_wins_over_later_parent_cancel() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("cF".into())).await;
        mock.queue_send(Ok(66)).await;
        let release = mock.install_send_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-f")).await })
        };
        // Spawned + reserved, held inside send_prompt by the gate.
        loop {
            if broker.reserved_child_count().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Child fails FIRST (earlier stamp), then the parent cancels (later
        // stamp) — the child terminal wins and carries its failure detail.
        broker
            .cancel_by_child_connection("cF", Some("boom detail"))
            .await;
        broker.cancel_by_parent("parent-conn").await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err {
                code,
                message,
                child_conversation_id,
            } => {
                assert_eq!(code, "canceled");
                assert!(
                    message.contains("boom detail"),
                    "child failure detail must survive, got: {message}"
                );
                assert_eq!(child_conversation_id, Some(66));
            }
            other => panic!("expected child failure Err, got {other:?}"),
        }
        // Child-terminal path tears down via disconnect only (no cancel).
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["cF"]);
        assert!(
            mock.cancels.lock().await.is_empty(),
            "child already failed — the moot parent cancel must not cancel it"
        );
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.early_cancel_count().await, 0);
    }

    /// The teardown variant `cancel_by_parent` covers the same reserve→park
    /// window as the turn variant — both funnel through `drain_for_parent_cancel`
    /// where the in-flight mark is applied.
    #[tokio::test]
    async fn parent_teardown_in_reserve_park_window_tears_down_child() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c7".into())).await;
        mock.queue_send(Ok(77)).await;
        let release = mock.install_send_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-7")).await })
        };
        loop {
            if broker.reserved_child_count().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker.cancel_by_parent("parent-conn").await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            other => panic!("expected canceled, got {other:?}"),
        }
        assert_eq!(mock.cancels.lock().await.as_slice(), &["c7"]);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c7"]);
        assert_eq!(broker.inflight_count().await, 0);
    }

    /// A cancel targeting a DIFFERENT parent must not flag this setup: it parks
    /// normally and resolves via its own child terminal.
    #[tokio::test]
    async fn parent_cancel_for_other_parent_leaves_setup_intact() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c8".into())).await;
        mock.queue_send(Ok(88)).await;
        let release = mock.install_send_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-8")).await })
        };
        loop {
            if broker.reserved_child_count().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Wrong-parent cancel — a no-op for this setup.
        broker.cancel_by_parent("some-other-parent").await;
        let _ = release.send(());

        // It must park normally; resolve it via its child completion.
        let parked = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &parked,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "fine".into(),
                    child_conversation_id: 88,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        assert!(matches!(driver.await.unwrap(), DelegationOutcome::Ok(_)));
        assert!(
            mock.cancels.lock().await.is_empty(),
            "a wrong-parent cancel must not tear this child down"
        );
        assert_eq!(broker.inflight_count().await, 0);
    }

    /// The in-flight record is deregistered on every exit path: the normal park
    /// hand-off, and each early-return (disabled / spawn-fail / send-fail).
    #[tokio::test]
    async fn inflight_drained_on_normal_park() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-ok".into())).await;
        mock.queue_send(Ok(70)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-ok")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        // Parked → the in-flight record was handed off (deregistered) at park.
        assert_eq!(
            broker.inflight_count().await,
            0,
            "park deregisters in-flight"
        );
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 70,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        assert!(matches!(driver.await.unwrap(), DelegationOutcome::Ok(_)));
        assert_eq!(broker.inflight_count().await, 0);
    }

    #[tokio::test]
    async fn inflight_drained_on_disabled() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        // `enabled` defaults to false → short-circuits at the disabled check.
        let outcome = broker.handle_request(request(1, "pt-d")).await;
        assert!(matches!(outcome, DelegationOutcome::Err { .. }));
        assert_eq!(broker.inflight_count().await, 0);
    }

    #[tokio::test]
    async fn inflight_drained_on_spawn_failure() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Err(SpawnerError::Spawn("nope".into())))
            .await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        match broker.handle_request(request(1, "pt-sf")).await {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "spawn_failed"),
            other => panic!("expected spawn_failed, got {other:?}"),
        }
        assert_eq!(broker.inflight_count().await, 0);
        assert!(mock.disconnects.lock().await.is_empty());
    }

    #[tokio::test]
    async fn inflight_drained_on_send_failure() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c6".into())).await;
        mock.queue_send(Err(SpawnerError::Send("boom".into())))
            .await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        match broker.handle_request(request(1, "pt-sendf")).await {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "spawn_failed"),
            other => panic!("expected spawn_failed, got {other:?}"),
        }
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c6"]);
        assert!(mock.cancels.lock().await.is_empty());
    }

    /// A terminal failure for a child the broker never reserved (unknown id, or
    /// one whose delegation already fully resolved) is a clean no-op — it must
    /// not buffer, so the buffer can only ever hold genuine pre-registration
    /// races.
    #[tokio::test]
    async fn cancel_for_unreserved_child_never_buffers() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        broker
            .cancel_by_child_connection("never-reserved", Some("boom"))
            .await;
        assert_eq!(broker.early_cancel_count().await, 0);
        assert_eq!(broker.pending_count().await, 0);
    }

    #[tokio::test]
    async fn meta_writer_records_failed_on_parent_cancel() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-cancel".into())).await;
        mock.queue_send(Ok(33)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-pcancel")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker.cancel_by_parent("parent-conn").await;
        let outcome = driver.await.unwrap();
        assert!(matches!(outcome, DelegationOutcome::Err { .. }));

        let calls = writer.snapshot().await;
        // running + canceled
        assert_eq!(calls.len(), 2);
        let inner = calls[1]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(inner.get("status").unwrap().as_str().unwrap(), "failed");
        assert_eq!(
            inner.get("error_code").unwrap().as_str().unwrap(),
            "canceled"
        );
    }

    #[tokio::test]
    async fn meta_writer_skipped_for_synthetic_parent_tool_use_id() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-synth".into())).await;
        mock.queue_send(Ok(8)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let broker = broker_with_meta(mock.clone(), writer.clone()).await;

        // Empty `parent_tool_use_id` triggers the broker's UUID fallback —
        // `"delegation-<uuid>"` — which the writer must skip because no
        // matching ACP tool_call_id exists.
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 8,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let calls = writer.snapshot().await;
        assert!(
            calls.is_empty(),
            "writer should be skipped for synthetic parent_tool_use_id, got {:?}",
            calls
        );
    }

    // -- Event emitter lifecycle ------------------------------------------
    //
    // Issue: `.docs/issues/2026-05-24-delegation-termination-cascade.md`.
    // The broker must emit `AcpEvent::DelegationCompleted` once per drained
    // pending entry, regardless of which terminal path drained it (happy
    // `complete_call`, MCP `cancel_by_external_handle`, child-disconnect
    // cleanup, or parent-cancel cascade). Without these emits the frontend's live
    // delegation binding stays at "running" forever — see the issue doc
    // for the full path matrix.

    use crate::acp::delegation::event_emitter::mock::MockEventEmitter;
    use crate::acp::delegation::event_emitter::DelegationEventEmitter;
    use crate::acp::types::DelegationResultSummary;

    async fn broker_with_emitter(
        mock: Arc<MockSpawner>,
        writer: Arc<MockMetaWriter>,
        emitter: Arc<MockEventEmitter>,
    ) -> DelegationBroker {
        let broker = DelegationBroker::with_writers(
            mock as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
            writer as Arc<dyn DelegationMetaWriter>,
            emitter as Arc<dyn DelegationEventEmitter>,
        );
        enable_delegation(&broker).await;
        broker
    }

    #[tokio::test]
    async fn emitter_records_ok_on_complete_call_happy_path() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-ok")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 73,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let calls = emitter.snapshot().await;
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.parent_tool_use_id, "pt-ok");
        assert_eq!(call.child_connection_id, "child-conn-1");
        assert_eq!(call.child_conversation_id, 42);
        // The completed event carries the child agent_type (from the running
        // task), so a frontend that missed `DelegationStarted` still binds the
        // correct agent. `request()` delegates to ClaudeCode.
        assert_eq!(call.agent_type, AgentType::ClaudeCode);
        // duration_ms is now broker-measured (not the outcome's value); assert
        // the Ok variant + the enriched text_preview instead.
        assert!(
            matches!(
                &call.result,
                DelegationResultSummary::Ok { text_preview, .. }
                    if text_preview.as_deref() == Some("done")
            ),
            "expected Ok with preview, got {:?}",
            call.result
        );
    }

    #[tokio::test]
    async fn emitter_records_started_on_start_delegation_happy_path() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-start".into())).await;
        mock.queue_send(Ok(55)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-start")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        // `started` fires during setup, BEFORE the task parks — so it is already
        // recorded by the time a pending entry is visible, and it must not be
        // conflated with the (not-yet-emitted) terminal.
        let started = emitter.started_snapshot().await;
        assert_eq!(started.len(), 1, "exactly one DelegationStarted per task");
        let s = &started[0];
        assert_eq!(s.parent_connection_id, "parent-conn");
        assert_eq!(s.parent_tool_use_id, "pt-start");
        assert_eq!(s.child_connection_id, "child-conn-start");
        assert_eq!(s.child_conversation_id, 55);
        assert_eq!(s.agent_type, AgentType::ClaudeCode);
        assert_eq!(
            emitter.count().await,
            0,
            "no terminal emit before completion"
        );

        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 55,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 10,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        // Completion adds exactly one terminal emit; started stays at 1.
        assert_eq!(emitter.started_count().await, 1);
        assert_eq!(emitter.count().await, 1);
    }

    /// A delegation whose parent tool call couldn't be identified has no card,
    /// so its started/completed events are skipped — but it still dies with its
    /// parent (`cancel_by_parent`), so the parent's lifecycle accounting must
    /// hear about it from start to finish.
    #[tokio::test]
    async fn child_running_is_reported_for_a_synthetic_parent_tool_use_id() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-synth-life".into())).await;
        mock.queue_send(Ok(9)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(
            emitter.child_running_snapshot().await,
            vec![("parent-conn".to_string(), "c-synth-life".to_string(), true)],
            "the running child is reported while it runs"
        );
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 9,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        assert_eq!(
            emitter.child_running_snapshot().await,
            vec![
                ("parent-conn".to_string(), "c-synth-life".to_string(), true),
                ("parent-conn".to_string(), "c-synth-life".to_string(), false),
            ]
        );
        assert_eq!(emitter.started_count().await, 0, "no card event");
        assert_eq!(emitter.count().await, 0, "no card event");
    }

    #[tokio::test]
    async fn emitter_skips_started_for_synthetic_parent_tool_use_id() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-synth-start".into())).await;
        mock.queue_send(Ok(9)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        // Empty parent_tool_use_id → broker falls back to a synthetic
        // `delegation-<uuid>` id (no ACP tool_call to claim in a mock harness).
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 9,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        assert_eq!(
            emitter.started_count().await,
            0,
            "started emit must skip synthetic parent_tool_use_id (same rule as the meta writer / completed emit)"
        );
    }

    #[tokio::test]
    async fn emitter_records_err_on_complete_call_err_outcome() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-err".into())).await;
        mock.queue_send(Ok(11)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-err")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::from_err(
                    DelegationError::SubagentRuntimeError("agent died".into()),
                    Some(11),
                ),
            )
            .await;
        driver.await.unwrap();

        let calls = emitter.snapshot().await;
        assert_eq!(calls.len(), 1);
        match &calls[0].result {
            DelegationResultSummary::Err { error_code } => {
                assert_eq!(error_code, "subagent_error")
            }
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn emitter_records_canceled_on_cancel_by_external_handle() {
        // MCP-driven cancel path: companion received notifications/cancelled
        // and the listener forwarded it to broker.cancel_by_external_handle.
        // The broker must drain the pending entry, cancel + disconnect the
        // child, and emit DelegationCompleted with error_code = "canceled".
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-h".into())).await;
        mock.queue_send(Ok(91)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .handle_request(request_with_handle(1, "pt-mcp-cancel", "h-1"))
                    .await
            })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker
            .cancel_by_external_handle("h-1", "user requested".into())
            .await;
        let outcome = driver.await.unwrap();
        assert!(matches!(
            outcome,
            DelegationOutcome::Err { ref code, .. } if code == "canceled"
        ));

        assert_eq!(mock.cancels.lock().await.as_slice(), &["child-conn-h"]);
        let calls = emitter.snapshot().await;
        assert_eq!(calls.len(), 1, "expected exactly one emit, got {calls:?}");
        let call = &calls[0];
        assert_eq!(call.parent_tool_use_id, "pt-mcp-cancel");
        assert_eq!(call.child_connection_id, "child-conn-h");
        assert_eq!(call.child_conversation_id, 91);
        match &call.result {
            DelegationResultSummary::Err { error_code } => {
                assert_eq!(error_code, "canceled")
            }
            other => panic!("expected Err{{canceled}}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancel_by_external_handle_no_match_buffers_pre_cancel() {
        // Cancel arrives before handle_request reaches pending registration.
        // The broker must buffer the handle in pre_canceled_handles so the
        // in-flight call drains itself on its post-registration checkpoint.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-conn-pre".into())).await;
        mock.queue_send(Ok(13)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        // Pre-cancel before spawning the driver — handle is unknown to the
        // broker right now, but a buffered entry should make the next
        // handle_request with the same handle bail out canceled.
        broker
            .cancel_by_external_handle("h-pre", "early cancel".into())
            .await;
        // Pre-cancel set is single-shot: a second call with the same handle
        // and no pending entry just buffers it again (idempotent in practice).
        let outcome = broker
            .handle_request(request_with_handle(1, "pt-pre", "h-pre"))
            .await;
        match outcome {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            other => panic!("expected canceled, got {other:?}"),
        }
        // Since the cancel won pre-spawn, no child connection should have
        // been opened.
        assert!(mock.cancels.lock().await.is_empty());
        assert!(mock.disconnects.lock().await.is_empty());
        // The pre-cancel early-return must also drop the in-flight record
        // (registered as handle_request's first statement, before this check).
        assert_eq!(broker.inflight_count().await, 0);
    }

    /// The real MCP-shaped path carries an `external_handle`. Registration now
    /// happens as `handle_request`'s FIRST statement — before the pre-cancel
    /// `.await` — so a parent cancel in the setup window reaches these requests
    /// too, not just the synthetic-id path. Guards the regression Codex flagged
    /// (registration ordered after the pre-cancel await left a miss window).
    #[tokio::test]
    async fn parent_cancel_covers_external_handle_setup_window() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-eh".into())).await;
        mock.queue_send(Ok(21)).await;
        let release = mock.install_send_gate().await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .handle_request(request_with_handle(1, "pt-eh", "h-eh"))
                    .await
            })
        };
        loop {
            if broker.reserved_child_count().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(broker.inflight_count().await, 1);

        broker.cancel_by_parent("parent-conn").await;
        let _ = release.send(());

        match driver.await.unwrap() {
            DelegationOutcome::Err { code, .. } => assert_eq!(code, "canceled"),
            other => panic!("expected canceled, got {other:?}"),
        }
        assert_eq!(mock.cancels.lock().await.as_slice(), &["c-eh"]);
        assert_eq!(mock.disconnects.lock().await.as_slice(), &["c-eh"]);
        assert_eq!(broker.inflight_count().await, 0);
    }

    #[tokio::test]
    async fn emitter_records_canceled_on_cancel_by_child_connection() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-dropped".into())).await;
        mock.queue_send(Ok(55)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-cbc")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker.cancel_by_child_connection("c-dropped", None).await;
        let outcome = driver.await.unwrap();
        match &outcome {
            DelegationOutcome::Err { code, message, .. } => {
                assert_eq!(code, "canceled");
                // No terminal_error supplied → falls back to default reason.
                assert_eq!(
                    message,
                    "canceled: child session ended without TurnComplete"
                );
            }
            other => panic!("expected Err{{canceled}}, got {other:?}"),
        }

        let calls = emitter.snapshot().await;
        assert_eq!(calls.len(), 1);
        match &calls[0].result {
            DelegationResultSummary::Err { error_code } => {
                assert_eq!(error_code, "canceled")
            }
            other => panic!("expected Err{{canceled}}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancel_by_child_connection_threads_terminal_error_into_reason() {
        // The lifecycle worker forwards the child's last AcpEvent::Error
        // detail through `cancel_by_child_connection`. The broker stitches it
        // into the `Canceled { reason }` message so the parent's
        // `delegate_to_agent` tool-call result surfaces the real failure
        // cause (e.g. Gemini OAuth expired) instead of the opaque default.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-auth".into())).await;
        mock.queue_send(Ok(77)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-auth")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker
            .cancel_by_child_connection("c-auth", Some("[auth_required] Authentication required"))
            .await;
        let outcome = driver.await.unwrap();
        match &outcome {
            DelegationOutcome::Err { code, message, .. } => {
                assert_eq!(code, "canceled");
                assert_eq!(
                    message,
                    "canceled: child session ended without TurnComplete: \
                     [auth_required] Authentication required"
                );
            }
            other => panic!("expected Err{{canceled}}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancel_by_child_connection_ignores_empty_terminal_error() {
        // Whitespace-only or empty detail strings shouldn't produce a
        // dangling "...:" suffix on the reason — fall back to the default.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-empty".into())).await;
        mock.queue_send(Ok(78)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-empty")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker
            .cancel_by_child_connection("c-empty", Some("   "))
            .await;
        let outcome = driver.await.unwrap();
        match &outcome {
            DelegationOutcome::Err { message, .. } => {
                assert_eq!(
                    message,
                    "canceled: child session ended without TurnComplete"
                );
            }
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn emitter_records_one_event_per_drained_entry_on_cancel_by_parent() {
        let mock = Arc::new(MockSpawner::new());
        for i in 0..3 {
            mock.queue_spawn(Ok(format!("c{i}"))).await;
            mock.queue_send(Ok(100 + i)).await;
        }
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let mut handles = Vec::new();
        for i in 0..3 {
            let broker = broker.clone();
            handles.push(tokio::spawn(async move {
                broker.handle_request(request(1, &format!("pt-{i}"))).await
            }));
        }
        while broker.pending_count().await < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker.cancel_by_parent("parent-conn").await;
        for h in handles {
            let _ = h.await.unwrap();
        }

        let calls = emitter.snapshot().await;
        assert_eq!(calls.len(), 3, "expected 3 emits, got {calls:?}");
        let mut parent_tool_use_ids: Vec<String> =
            calls.iter().map(|c| c.parent_tool_use_id.clone()).collect();
        parent_tool_use_ids.sort();
        assert_eq!(
            parent_tool_use_ids,
            vec!["pt-0".to_string(), "pt-1".to_string(), "pt-2".to_string()]
        );
        for call in &calls {
            match &call.result {
                DelegationResultSummary::Err { error_code } => {
                    assert_eq!(error_code, "canceled")
                }
                other => panic!("expected Err{{canceled}}, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn emitter_does_not_double_emit_on_repeat_cancel_by_parent() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-once".into())).await;
        mock.queue_send(Ok(42)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-idem")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // First call drains the entry + emits one.
        broker.cancel_by_parent("parent-conn").await;
        // Second call finds the pending map empty — no extra emit.
        broker.cancel_by_parent("parent-conn").await;
        // Cleanup-guard-style triple call also stays bounded.
        broker.cancel_by_parent("parent-conn").await;
        let _ = driver.await.unwrap();

        assert_eq!(emitter.count().await, 1);
    }

    #[tokio::test]
    async fn emitter_skipped_for_synthetic_parent_tool_use_id() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-synth".into())).await;
        mock.queue_send(Ok(8)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 8,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let calls = emitter.snapshot().await;
        assert!(
            calls.is_empty(),
            "emitter must skip synthetic parent_tool_use_id (same rule as meta writer); got {calls:?}"
        );
    }

    #[tokio::test]
    async fn emitter_records_after_meta_write_on_complete_call() {
        // Frontend's snapshot-recovery path reads `meta["codeg.delegation"]`
        // first and the live event second; if the emit lands before the
        // meta write, a snapshot taken between them would see "running"
        // meta paired with a "completed" event. Enforce meta-before-emit
        // by checking the MockMetaWriter has at least one call before the
        // emitter records.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("c-order".into())).await;
        mock.queue_send(Ok(7)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = broker_with_emitter(mock.clone(), writer.clone(), emitter.clone()).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-order")).await })
        };
        let call_id = loop {
            if let Some(id) = broker.peek_first_pending_call_id().await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        broker
            .complete_call(
                &call_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "ok".into(),
                    child_conversation_id: 7,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        driver.await.unwrap();

        let meta_calls = writer.snapshot().await;
        let event_calls = emitter.snapshot().await;
        // running (from handle_request) + completed (from complete_call) =
        // 2 meta writes. The single event must be the "completed" one,
        // and it must land AFTER the running meta — guaranteed structurally
        // by complete_call's order (write_meta_if_real then emit).
        assert_eq!(meta_calls.len(), 2);
        assert_eq!(event_calls.len(), 1);
        let inner_second = meta_calls[1]
            .meta
            .get("codeg.delegation")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(
            inner_second.get("status").unwrap().as_str().unwrap(),
            "completed"
        );
    }

    // -- Production-path fanout coverage ----------------------------------
    //
    // Every other emitter test in this module uses `MockEventEmitter`. The
    // production wiring goes through `ConnectionManagerEventEmitter`, which
    // resolves `(state, emitter)` against the live `ConnectionManager` and
    // hands the event to `emit_with_state` so it fans out to (1) the parent
    // connection's `ConnectionEventStream` (the WS attach path) and (2) the
    // `InternalEventBus` (the lifecycle/pet/chat-channel subscriber path).
    // These tests exercise that real fanout end-to-end so a regression in
    // `get_state_and_emitter` lookup, `emit_with_state` routing, or the
    // `EventEmitter::WebOnly { bus, .. }` wiring is caught here even when
    // every mock-backed test stays green.

    #[tokio::test]
    async fn real_emitter_fans_out_delegation_completed_to_parent_stream_and_bus() {
        use crate::acp::delegation::event_emitter::ConnectionManagerEventEmitter;
        use crate::acp::manager::ConnectionManager;
        use crate::acp::types::AcpEvent;
        use crate::web::event_bridge::{EventEmitter, WebEventBroadcaster};

        // Real ConnectionManager + fake parent wired to a WebOnly emitter so
        // the InternalEventBus gets typed envelopes and we can subscribe to
        // verify the lifecycle-path delivery alongside the per-connection
        // stream delivery.
        let manager = ConnectionManager::new();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let parent_emitter = EventEmitter::test_web_only(broadcaster);
        let bus = parent_emitter
            .acp_event_bus()
            .expect("WebOnly emitter must expose an InternalEventBus");
        manager
            .insert_test_connection("parent-conn", AgentType::ClaudeCode, None, parent_emitter)
            .await;

        // Subscribe BEFORE triggering events — broadcast channels drop
        // sends that happen with no receivers registered.
        let mut bus_rx = bus.subscribe();
        let (parent_state, _) = manager
            .get_state_and_emitter("parent-conn")
            .await
            .expect("parent just inserted");
        let mut stream_rx = parent_state.read().await.event_stream().subscribe();

        // Build the broker with the PRODUCTION emitter; meta writer can stay
        // noop because this test is asserting the event-fanout invariant.
        let mock_spawner = Arc::new(MockSpawner::new());
        mock_spawner.queue_spawn(Ok("child-conn-real".into())).await;
        mock_spawner.queue_send(Ok(77)).await;
        let real_emitter = Arc::new(ConnectionManagerEventEmitter {
            manager: Arc::new(manager.clone_ref()),
        });
        let broker = DelegationBroker::with_writers(
            mock_spawner.clone() as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
            Arc::new(crate::acp::delegation::meta_writer::NoopMetaWriter)
                as Arc<dyn crate::acp::delegation::meta_writer::DelegationMetaWriter>,
            real_emitter as Arc<dyn crate::acp::delegation::event_emitter::DelegationEventEmitter>,
        );
        enable_delegation(&broker).await;

        // Park a pending entry then trigger cancel_by_parent to drive the
        // production emit path. `request()` hard-codes parent_connection_id
        // = "parent-conn" which matches the insert above.
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-fanout")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker.cancel_by_parent("parent-conn").await;
        let _ = driver.await.unwrap();

        // Per-connection stream (WS attach delivery path) must receive the
        // envelope tagged with the right connection + payload shape.
        // The parent stream now also carries the setup-time DelegationStarted
        // and the lifecycle DelegationChildRunning frames; skip past them to
        // the terminal DelegationCompleted, noting the lifecycle frames.
        let mut lifecycle = Vec::new();
        let envelope = loop {
            let env = tokio::time::timeout(Duration::from_millis(500), stream_rx.recv())
                .await
                .expect("per-connection stream should receive DelegationCompleted within 500ms")
                .expect("envelope recv must not error");
            match &env.payload {
                AcpEvent::DelegationStarted { .. } => continue,
                AcpEvent::DelegationChildRunning {
                    child_connection_id,
                    running,
                } => {
                    lifecycle.push((child_connection_id.clone(), *running));
                    continue;
                }
                _ => break env,
            }
        };
        assert_eq!(
            lifecycle,
            vec![
                ("child-conn-real".to_string(), true),
                ("child-conn-real".to_string(), false),
            ],
            "the parent hears the child start and stop before the card settles"
        );
        assert_eq!(envelope.connection_id, "parent-conn");
        match &envelope.payload {
            AcpEvent::DelegationCompleted {
                parent_tool_use_id,
                child_connection_id,
                child_conversation_id,
                result,
                ..
            } => {
                assert_eq!(parent_tool_use_id, "pt-fanout");
                assert_eq!(child_connection_id, "child-conn-real");
                assert_eq!(*child_conversation_id, 77);
                match result {
                    DelegationResultSummary::Err { error_code } => {
                        assert_eq!(error_code, "canceled");
                    }
                    other => panic!("expected Err{{canceled}}, got {other:?}"),
                }
            }
            other => panic!("expected DelegationCompleted, got {other:?}"),
        }

        // InternalEventBus (lifecycle/pet/chat-channel subscriber path) must
        // also receive the same envelope — proves the WebOnly emitter's bus
        // arm in `emit_with_state` is reached.
        let bus_envelope = loop {
            let env = tokio::time::timeout(Duration::from_millis(500), bus_rx.recv())
                .await
                .expect("InternalEventBus should receive DelegationCompleted within 500ms")
                .expect("bus recv must not error");
            if matches!(
                env.payload,
                AcpEvent::DelegationStarted { .. } | AcpEvent::DelegationChildRunning { .. }
            ) {
                continue;
            }
            break env;
        };
        assert_eq!(bus_envelope.connection_id, "parent-conn");
        assert!(matches!(
            bus_envelope.payload,
            AcpEvent::DelegationCompleted { .. }
        ));
    }

    #[tokio::test]
    async fn real_emitter_fans_out_delegation_started_to_parent_stream_and_bus() {
        use crate::acp::delegation::event_emitter::ConnectionManagerEventEmitter;
        use crate::acp::manager::ConnectionManager;
        use crate::acp::types::AcpEvent;
        use crate::web::event_bridge::{EventEmitter, WebEventBroadcaster};

        // Web/server delivery shape: a real ConnectionManager + a fake parent on
        // a WebOnly emitter. `DelegationStarted` must land on the PARENT's
        // per-connection stream (the WS attach path the frontend subscribes to
        // in web/server mode) AND the InternalEventBus — mirroring the
        // completed-path invariant. This is the regression lock for the
        // web-mode live-delegation gap: before moving the emit to the parent
        // stream, started rode the (un-attached) child stream and was lost here.
        let manager = ConnectionManager::new();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let parent_emitter = EventEmitter::test_web_only(broadcaster);
        let bus = parent_emitter
            .acp_event_bus()
            .expect("WebOnly emitter must expose an InternalEventBus");
        manager
            .insert_test_connection("parent-conn", AgentType::ClaudeCode, None, parent_emitter)
            .await;

        // Subscribe BEFORE triggering events — broadcast channels drop sends
        // that happen with no receivers registered.
        let mut bus_rx = bus.subscribe();
        let (parent_state, _) = manager
            .get_state_and_emitter("parent-conn")
            .await
            .expect("parent just inserted");
        let mut stream_rx = parent_state.read().await.event_stream().subscribe();

        let mock_spawner = Arc::new(MockSpawner::new());
        mock_spawner
            .queue_spawn(Ok("child-conn-started".into()))
            .await;
        mock_spawner.queue_send(Ok(88)).await;
        let real_emitter = Arc::new(ConnectionManagerEventEmitter {
            manager: Arc::new(manager.clone_ref()),
        });
        let broker = DelegationBroker::with_writers(
            mock_spawner.clone() as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
            Arc::new(crate::acp::delegation::meta_writer::NoopMetaWriter)
                as Arc<dyn crate::acp::delegation::meta_writer::DelegationMetaWriter>,
            real_emitter as Arc<dyn crate::acp::delegation::event_emitter::DelegationEventEmitter>,
        );
        enable_delegation(&broker).await;

        // `started` fires during setup, before park — drive the request, wait
        // for it to park, then assert the envelope already arrived.
        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-started")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // The lifecycle frame goes out first, for every delegation.
        let lifecycle = tokio::time::timeout(Duration::from_millis(500), stream_rx.recv())
            .await
            .expect("per-connection stream should receive DelegationChildRunning within 500ms")
            .expect("envelope recv must not error");
        assert_eq!(lifecycle.connection_id, "parent-conn");
        assert!(
            matches!(
                &lifecycle.payload,
                AcpEvent::DelegationChildRunning { child_connection_id, running: true }
                    if child_connection_id == "child-conn-started"
            ),
            "expected the child's running frame, got {:?}",
            lifecycle.payload
        );
        let envelope = tokio::time::timeout(Duration::from_millis(500), stream_rx.recv())
            .await
            .expect("per-connection stream should receive DelegationStarted within 500ms")
            .expect("envelope recv must not error");
        assert_eq!(envelope.connection_id, "parent-conn");
        match &envelope.payload {
            AcpEvent::DelegationStarted {
                parent_connection_id,
                parent_tool_use_id,
                child_connection_id,
                child_conversation_id,
                agent_type,
                task_preview,
                task_id,
                ..
            } => {
                assert_eq!(parent_connection_id, "parent-conn");
                assert_eq!(parent_tool_use_id, "pt-started");
                assert_eq!(child_connection_id, "child-conn-started");
                assert_eq!(*child_conversation_id, 88);
                assert_eq!(*agent_type, AgentType::ClaudeCode);
                // The event labels the card even when the parent tool call's
                // raw_input never carried the arguments (identity-less hosts).
                assert_eq!(task_preview, "do x");
                assert!(!task_id.is_empty(), "broker-minted task id must ride the event");
            }
            other => panic!("expected DelegationStarted, got {other:?}"),
        }

        let bus_envelope = loop {
            let env = tokio::time::timeout(Duration::from_millis(500), bus_rx.recv())
                .await
                .expect("InternalEventBus should receive DelegationStarted within 500ms")
                .expect("bus recv must not error");
            if matches!(env.payload, AcpEvent::DelegationChildRunning { .. }) {
                continue;
            }
            break env;
        };
        assert_eq!(bus_envelope.connection_id, "parent-conn");
        assert!(matches!(
            bus_envelope.payload,
            AcpEvent::DelegationStarted { .. }
        ));

        // Drain the parked driver so the test doesn't leak the spawned task.
        broker.cancel_by_parent("parent-conn").await;
        let _ = driver.await.unwrap();
    }

    #[tokio::test]
    async fn real_emitter_is_silent_no_op_when_parent_already_detached() {
        // Parent torn down mid-delegation: `get_state_and_emitter` returns
        // None, the emit silently drops, BUT the broker still drains its
        // pending table and surfaces the outcome to the awaiting caller.
        // This is the "parent disappeared before terminal" path that the
        // mock-backed tests can't observe.
        use crate::acp::delegation::event_emitter::ConnectionManagerEventEmitter;
        use crate::acp::manager::ConnectionManager;

        let manager = ConnectionManager::new();
        // Intentionally no insert_test_connection — parent is absent.
        let real_emitter = Arc::new(ConnectionManagerEventEmitter {
            manager: Arc::new(manager.clone_ref()),
        });
        let mock_spawner = Arc::new(MockSpawner::new());
        mock_spawner.queue_spawn(Ok("c-orphan".into())).await;
        mock_spawner.queue_send(Ok(1)).await;
        let broker = DelegationBroker::with_writers(
            mock_spawner.clone() as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
            Arc::new(crate::acp::delegation::meta_writer::NoopMetaWriter)
                as Arc<dyn crate::acp::delegation::meta_writer::DelegationMetaWriter>,
            real_emitter as Arc<dyn crate::acp::delegation::event_emitter::DelegationEventEmitter>,
        );
        enable_delegation(&broker).await;

        let driver = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.handle_request(request(1, "pt-orphan")).await })
        };
        while broker.pending_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        broker.cancel_by_parent("parent-conn").await;
        let outcome = driver.await.unwrap();

        assert!(matches!(
            outcome,
            DelegationOutcome::Err { ref code, .. } if code == "canceled"
        ));
        assert_eq!(
            broker.pending_count().await,
            0,
            "broker must drain pending even when no parent exists to receive the emit"
        );
    }

    // -- Async-cutover review regressions -----------------------------------

    /// A pre-cancel that bails `start_delegation` before the claim path must
    /// still drain the keyed ACP tool_call, so a later same-key delegation
    /// can't claim the canceled call's id and mis-bind to the wrong card.
    #[tokio::test]
    async fn pre_cancel_drains_keyed_tool_call_to_avoid_misbinding() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        enable_delegation(&broker).await;
        let key = DelegationMatchKey {
            target: crate::acp::delegation::types::DelegationTarget::Agent(
                AgentInstanceId::default_for(AgentType::ClaudeCode),
            ),
            task: "do x".into(),
            working_dir: None,
        };
        // The lifecycle registered the keyed tool_call for this delegation.
        broker
            .register_pending_tool_call_with_key("parent-conn", "tc-1".into(), Some(key.clone()))
            .await;
        // notifications/cancelled lands before the round-trip → buffered (no
        // running task yet).
        broker.cancel_by_external_handle("h-1", "user".into()).await;
        // The MCP round-trip arrives (empty parent_tool_use_id, same key) and
        // bails at the first pre-cancel check.
        let report = broker
            .start_delegation(request_with_handle(1, "", "h-1"))
            .await;
        assert_eq!(report.status, TaskStatus::Canceled);
        // The keyed entry must have been drained — not claimable afterward.
        assert_eq!(
            broker.take_matching_tool_call("parent-conn", &key).await,
            None
        );
    }

    /// The running ack must carry the literal task_id in its message, so a
    /// client that only surfaces MCP `content` text (not `structuredContent`)
    /// can still call get_delegation_status / cancel_delegation.
    #[test]
    fn running_ack_message_embeds_task_id() {
        let report = running_ack("task-xyz".into(), 42, AgentType::Codex);
        assert_eq!(report.task_id.as_deref(), Some("task-xyz"));
        assert!(
            report.message.as_deref().unwrap().contains("task-xyz"),
            "ack message must embed the literal task_id, got {:?}",
            report.message
        );
    }

    /// Previews and cached text must stay within their advertised BYTE caps
    /// (including the appended ellipsis), and truncate on UTF-8 boundaries.
    #[test]
    fn previews_and_cached_text_respect_byte_caps() {
        let preview = build_text_preview(&"x".repeat(STATUS_PREVIEW_CAP * 2)).unwrap();
        assert!(
            preview.len() <= STATUS_PREVIEW_CAP,
            "preview {} > cap {STATUS_PREVIEW_CAP}",
            preview.len()
        );
        let cached = cap_completed_text(&"y".repeat(COMPLETED_TEXT_CAP * 2));
        assert!(cached.len() <= COMPLETED_TEXT_CAP);
        // Multibyte safety: 3-byte chars must not be split, and the cap holds.
        let multibyte = build_text_preview(&"€".repeat(STATUS_PREVIEW_CAP)).unwrap();
        assert!(multibyte.len() <= STATUS_PREVIEW_CAP);
        assert!(std::str::from_utf8(multibyte.as_bytes()).is_ok());
    }

    // -- completed-cache byte valve ----------------------------------------

    fn completed_with_text(parent: &str, text_len: usize) -> CompletedTask {
        CompletedTask {
            parent_connection_id: parent.to_string(),
            child_conversation_id: 1,
            agent_type: AgentType::ClaudeCode,
            status: TaskStatus::Completed,
            text: Some("x".repeat(text_len)),
            error_code: None,
            message: None,
            duration_ms: 0,
            assistant: None,
            progress: None,
        }
    }

    #[test]
    fn completed_cache_valve_evicts_oldest_over_byte_budget() {
        let mut inner = PendingInner {
            completed_cap_bytes: 1000,
            ..Default::default()
        };
        // Three 400-byte results = 1200 bytes > 1000 cap. Oldest must evict.
        inner.insert_completed("a", completed_with_text("p1", 400));
        inner.insert_completed("b", completed_with_text("p1", 400));
        inner.insert_completed("c", completed_with_text("p1", 400));
        assert!(!inner.completed.contains_key("a"), "oldest must be evicted");
        assert!(inner.completed.contains_key("b"));
        assert!(inner.completed.contains_key("c"), "newest must be retained");
        // Counter + order reflect only the two retained entries.
        assert_eq!(inner.completed_bytes.get("p1").copied(), Some(800));
        assert_eq!(inner.completed_order.get("p1").map(|o| o.len()), Some(2));
        // Survivors keep their FULL text — the valve drops whole entries, it
        // never truncates a survivor.
        assert_eq!(
            inner
                .completed
                .get("c")
                .unwrap()
                .text
                .as_deref()
                .map(str::len),
            Some(400)
        );
    }

    #[test]
    fn completed_cache_valve_keeps_newest_even_if_alone_over_budget() {
        // A single result larger than the whole budget is still retained — the
        // valve never evicts the entry just inserted (the LLM's immediate
        // get_delegation_status must hit). Per-result text is independently
        // bounded by COMPLETED_TEXT_CAP.
        let mut inner = PendingInner {
            completed_cap_bytes: 100,
            ..Default::default()
        };
        inner.insert_completed("solo", completed_with_text("p1", 500));
        assert!(inner.completed.contains_key("solo"));
        assert_eq!(inner.completed_bytes.get("p1").copied(), Some(500));
    }

    #[test]
    fn completed_cache_unlimited_when_cap_zero() {
        let mut inner = PendingInner::default(); // completed_cap_bytes == 0
        for i in 0..50 {
            inner.insert_completed(&format!("t{i}"), completed_with_text("p1", 10_000));
        }
        assert_eq!(inner.completed.len(), 50, "cap 0 disables eviction");
        assert_eq!(inner.completed_bytes.get("p1").copied(), Some(500_000));
    }

    #[test]
    fn completed_cache_valve_is_per_parent() {
        let mut inner = PendingInner {
            completed_cap_bytes: 1000,
            ..Default::default()
        };
        // p1 overflows; p2 stays under its own independent budget.
        inner.insert_completed("a1", completed_with_text("p1", 600));
        inner.insert_completed("a2", completed_with_text("p1", 600)); // evicts a1
        inner.insert_completed("b1", completed_with_text("p2", 600));
        assert!(!inner.completed.contains_key("a1"));
        assert!(inner.completed.contains_key("a2"));
        assert!(
            inner.completed.contains_key("b1"),
            "p2 must be untouched by p1 overflow"
        );
        assert_eq!(inner.completed_bytes.get("p1").copied(), Some(600));
        assert_eq!(inner.completed_bytes.get("p2").copied(), Some(600));
    }

    #[test]
    fn drop_completed_for_parent_clears_byte_counter() {
        let mut inner = PendingInner::default(); // unlimited; teardown still clears
        inner.insert_completed("a", completed_with_text("p1", 100));
        inner.insert_completed("b", completed_with_text("p2", 100));
        inner.drop_completed_for_parent("p1");
        assert!(!inner.completed.contains_key("a"));
        assert!(inner.completed.contains_key("b"));
        assert_eq!(
            inner.completed_bytes.get("p1"),
            None,
            "byte counter must be cleared on teardown"
        );
        assert_eq!(inner.completed_bytes.get("p2").copied(), Some(100));
    }

    #[tokio::test]
    async fn lowering_cap_prunes_existing_completed_results() {
        let broker = DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        );
        // Start unlimited and retain several results for one parent.
        broker
            .set_config(DelegationConfig {
                completed_cache_cap_bytes: 0,
                ..DelegationConfig::default()
            })
            .await;
        {
            let mut inner = broker.pending.inner.lock().await;
            for i in 0..5 {
                inner.insert_completed(&format!("t{i}"), completed_with_text("p1", 400));
            }
            assert_eq!(inner.completed.len(), 5);
            assert_eq!(inner.completed_bytes.get("p1").copied(), Some(2000));
        }
        // Lower the cap to 1000 bytes — existing results must be pruned NOW,
        // not only on the next completion (which may never arrive).
        broker
            .set_config(DelegationConfig {
                completed_cache_cap_bytes: 1000,
                ..DelegationConfig::default()
            })
            .await;
        let inner = broker.pending.inner.lock().await;
        assert!(
            inner.completed_bytes.get("p1").copied().unwrap_or(0) <= 1000,
            "retained bytes must fit the lowered cap"
        );
        assert!(
            inner.completed.contains_key("t4"),
            "newest result must survive pruning"
        );
        assert!(
            !inner.completed.contains_key("t0"),
            "oldest result must be pruned"
        );
    }

    // -- resume_delegation ---------------------------------------------------

    /// Test-only `ChildStatusLookup` whose resume context is seeded per test.
    /// Answers ANY call_id with the seeded context (broker tests mint task ids
    /// as UUIDs, so keying by exact id would force awkward post-hoc setup).
    #[derive(Default)]
    struct MockResumeLookup {
        ctx: Mutex<Option<ChildResumeContext>>,
    }

    #[async_trait]
    impl ChildStatusLookup for MockResumeLookup {
        async fn find_by_call_id(&self, _call_id: &str) -> Option<ChildStatusRecord> {
            self.ctx.lock().await.as_ref().map(|c| ChildStatusRecord {
                child_conversation_id: c.child_conversation_id,
                status: c.status,
                agent_type: c.agent_type,
                parent_id: c.parent_id,
                assistant: c.assistant.identity(),
            })
        }
        async fn find_resume_context_by_call_id(
            &self,
            _call_id: &str,
        ) -> Option<ChildResumeContext> {
            self.ctx.lock().await.clone()
        }
    }

    fn resume_ctx(status: TaskStatus) -> ChildResumeContext {
        ChildResumeContext {
            child_conversation_id: 42,
            status,
            agent_type: AgentType::ClaudeCode,
            agent_instance: None,
            parent_id: Some(1),
            parent_tool_use_id: Some("pt-orig".into()),
            external_id: Some("ext-session-1".into()),
            folder_id: 7,
            working_dir: Some("/work".into()),
            title: Some("do x".into()),
            assistant: ResumeAssistant::None,
        }
    }

    fn resume_request(task_id: &str) -> ResumeDelegationRequest {
        ResumeDelegationRequest {
            parent_connection_id: "parent-conn".into(),
            parent_conversation_id: 1,
            task_id: task_id.into(),
            reason: None,
            external_handle: None,
        }
    }

    /// Broker wired with a MockSpawner + seedable resume lookup, enabled.
    async fn resume_harness(
        ctx: Option<ChildResumeContext>,
    ) -> (Arc<MockSpawner>, Arc<MockResumeLookup>, DelegationBroker) {
        let mock = Arc::new(MockSpawner::new());
        let lookup = Arc::new(MockResumeLookup::default());
        *lookup.ctx.lock().await = ctx;
        let broker = DelegationBroker::new(
            mock.clone() as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
        )
        .with_status_lookup(lookup.clone() as Arc<dyn ChildStatusLookup>);
        enable_delegation(&broker).await;
        (mock, lookup, broker)
    }

    #[test]
    fn resume_prompt_carries_bounded_reason_only() {
        let bare = build_resume_prompt(None);
        assert!(bare.contains("interrupted before completion"));
        assert!(!bare.contains("Context on why"));
        // Whitespace-only reason collapses to the bare prompt.
        assert_eq!(build_resume_prompt(Some("   ")), bare);
        let with_reason = build_resume_prompt(Some("app crashed"));
        assert!(with_reason.contains("Context on why the run was interrupted"));
        assert!(with_reason.contains("app crashed"));
        // An oversized reason is truncated, not passed through.
        let huge = "x".repeat(10 * 1024);
        let capped = build_resume_prompt(Some(&huge));
        assert!(capped.len() < bare.len() + RESUME_REASON_CAP + 128);
    }

    /// The status of interrupted work points at `resume_delegation` — the
    /// agent learns of the interruption from that read, nowhere else.
    #[tokio::test]
    async fn interrupted_status_points_at_resume() {
        // Recorded canceled (e.g. the parent's connection went away).
        let (_mock, _lookup, broker) =
            resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Canceled);
        let message = report.message.unwrap();
        assert!(message.starts_with("Result no longer cached"), "{message}");
        assert!(message.ends_with(RESUME_HINT), "{message}");

        // A running row nothing drives: a crash stranded it.
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Running))).await;
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Running);
        assert_eq!(report.message.as_deref(), Some(RESUME_HINT));
        // The same row while the user drives the child in a tab: not stranded.
        mock.mark_conversation_live(42).await;
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert!(!report.message.unwrap().contains("resume_delegation"));

        // Finished work is not offered a resume.
        let (_mock, _lookup, broker) =
            resume_harness(Some(resume_ctx(TaskStatus::Completed))).await;
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert!(!report.message.unwrap().contains("resume_delegation"));
    }

    /// A row that says no more than that it failed may stand for a task a crash
    /// cut off, so that one can go on.
    #[tokio::test]
    async fn a_task_that_failed_by_its_row_alone_can_be_resumed() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Failed))).await;
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Failed);
        let message = report.message.unwrap();
        assert!(message.ends_with(FAILED_HINT), "{message}");

        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Ok(())).await;
        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert_eq!(ack.error_code, None);
    }

    /// A crash-interrupted task (nothing in memory, DB row `cancelled`) resumes:
    /// Running ack under the SAME id, the child re-spawned by loading the
    /// recorded agent session in the recorded working dir, the continuation
    /// prompt sent into the SAME conversation row — and a later `complete_call`
    /// on the unchanged id finishes it normally.
    #[tokio::test]
    async fn resume_after_interruption_runs_under_same_id_then_completes() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Ok(())).await;

        let mut req = resume_request("task-1");
        req.reason = Some("machine rebooted".into());
        let ack = broker.resume_delegation(req).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert_eq!(ack.task_id.as_deref(), Some("task-1"));
        assert_eq!(ack.child_conversation_id, Some(42));
        assert!(ack.message.unwrap().starts_with("Delegation resumed. task_id=task-1"));

        // The spawn resumed the recorded agent session in the recorded dir.
        let spawns = mock.resume_spawn_args.lock().await;
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].external_session_id, "ext-session-1");
        assert_eq!(spawns[0].working_dir.as_deref(), Some("/work"));
        drop(spawns);
        // The continuation prompt targeted the SAME child row and carried the
        // reason as bounded context.
        let sends = mock.resume_send_args.lock().await;
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].child_conversation_id, 42);
        assert_eq!(sends[0].folder_id, 7);
        assert!(sends[0].prompt.contains("machine rebooted"));
        drop(sends);

        // Status now reports Running for the same id, scoped to the caller.
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Running);

        // TurnComplete routes through the unchanged delegation_call_id.
        broker
            .complete_call(
                "task-1",
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "finished".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let report = broker
            .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(report.text.as_deref(), Some("finished"));
    }

    /// The resumed turn may be over before its task is registered again: what it
    /// left running is waited for all the same, unless the task never starts.
    #[tokio::test]
    async fn a_resumed_turn_that_ends_at_once_holds_its_task() {
        for starts in [true, false] {
            let ctx = resume_ctx(TaskStatus::Canceled);
            let (mock, _lookup, broker) = resume_harness(Some(ctx)).await;
            mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-1"))).await;
            mock.queue_resume_send(match starts {
                true => Ok(()),
                false => Err(SpawnerError::Send("busy".into())),
            })
            .await;
            let sent = mock.install_send_gate().await;
            let resuming = {
                let broker = broker.clone();
                tokio::spawn(async move {
                    broker.resume_delegation(resume_request("task-1")).await
                })
            };
            while broker.reserved_call_count().await == 0 {
                tokio::task::yield_now().await;
            }
            let stop = hold(&broker, "task-1", "The server is up.").await;
            assert!(broker.is_held("child-conn-1").await);
            sent.send(()).unwrap();
            let ack = resuming.await.unwrap();
            assert_eq!(ack.status == TaskStatus::Running, starts);
            assert_eq!(broker.is_held("child-conn-1").await, starts);
            assert_eq!(stop.is_cancelled(), !starts);
            if starts {
                let report = broker
                    .get_task_status("parent-conn", Some(1), "task-1", StatusWait::Immediate)
                    .await;
                assert!(report.message.unwrap().ends_with("The server is up."));
            }
        }
    }

    /// An in-session cancel leaves a Canceled completed-cache entry; resuming
    /// must atomically clear it (with its byte/order bookkeeping) so the task
    /// classifies as Running again — and a later re-terminal re-inserts exactly
    /// one record.
    #[tokio::test]
    async fn resume_clears_canceled_cache_entry_and_reregisters() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        // Seed a real canceled task via the live path: delegate → cancel.
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();
        assert_eq!(ack.status, TaskStatus::Running);
        let canceled = broker
            .cancel_task_by_id("parent-conn", Some(1), &task_id)
            .await;
        assert_eq!(canceled.status, TaskStatus::Canceled);
        assert_eq!(broker.completed_count().await, 1);
        // Read back from the cache, the canceled task points at the resume.
        let cached = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert!(cached.message.unwrap().ends_with(RESUME_HINT));

        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Ok(())).await;
        let ack = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(ack.status, TaskStatus::Running);
        // The stale canceled record is gone; the task is running again.
        assert_eq!(broker.completed_count().await, 0);
        assert_eq!(broker.pending_count().await, 1);

        // Re-terminal lands exactly one completed record under the same id.
        broker
            .complete_call(
                &task_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done after resume".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        assert_eq!(broker.completed_count().await, 1);
        let report = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(report.status, TaskStatus::Completed);
    }

    /// A still-running task is NOT resumable — and stays untouched.
    #[tokio::test]
    async fn resume_refuses_running_task() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();

        let report = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(report.status, TaskStatus::Running);
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(report.message.unwrap().starts_with("Not resumed:"));
        // No resume spawn happened; the running task is still there.
        assert!(mock.resume_spawn_args.lock().await.is_empty());
        assert_eq!(broker.pending_count().await, 1);
    }

    /// A task that completed on its own is NOT resumable (cache-fresh variant).
    #[tokio::test]
    async fn resume_refuses_completed_task() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();
        broker
            .complete_call(
                &task_id,
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "done".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::ClaudeCode,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;

        let report = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(mock.resume_spawn_args.lock().await.is_empty());
        // The completed record is untouched — its result stays collectable.
        let status = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(status.status, TaskStatus::Completed);
        assert_eq!(status.text.as_deref(), Some("done"));
    }

    /// A failure the child produced itself (refusal etc.) is NOT an
    /// interruption — refused with the task's actual Failed status.
    #[tokio::test]
    async fn resume_refuses_failed_task() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();
        broker
            .complete_call(
                &task_id,
                DelegationOutcome::from_err(DelegationError::ChildRefusal, Some(42)),
            )
            .await;

        let report = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(mock.resume_spawn_args.lock().await.is_empty());
    }

    /// DB says the child row is still `in_progress`: with NO live connection it
    /// is a crash leftover (resumable); with one it is genuinely active
    /// (refused).
    #[tokio::test]
    async fn resume_stale_in_progress_row_depends_on_live_connection() {
        // Live connection bound to the child conversation → refuse.
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Running))).await;
        mock.mark_conversation_live(42).await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.status, TaskStatus::Running);
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(mock.resume_spawn_args.lock().await.is_empty());

        // No live connection → the stranded row resumes.
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Running))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Ok(())).await;
        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert_eq!(ack.error_code, None);
        assert_eq!(broker.pending_count().await, 1);
    }

    /// Unknown ids, cross-parent ids, and rows owned by another conversation
    /// all stay opaque — exactly the status-tool scoping rules.
    #[tokio::test]
    async fn resume_scoping_unknown_and_cross_parent() {
        // No DB row at all.
        let (mock, _lookup, broker) = resume_harness(None).await;
        let report = broker.resume_delegation(resume_request("nope")).await;
        assert_eq!(report.status, TaskStatus::Unknown);
        assert!(mock.resume_spawn_args.lock().await.is_empty());

        // Row owned by a different parent conversation.
        let mut foreign = resume_ctx(TaskStatus::Canceled);
        foreign.parent_id = Some(99);
        let (mock, _lookup, broker) = resume_harness(Some(foreign)).await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.status, TaskStatus::Unknown);
        assert!(mock.resume_spawn_args.lock().await.is_empty());

        // Canceled cache entry owned by ANOTHER parent connection: opaque.
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();
        broker
            .cancel_task_by_id("parent-conn", Some(1), &task_id)
            .await;
        let mut req = resume_request(&task_id);
        req.parent_connection_id = "other-parent".into();
        let report = broker.resume_delegation(req).await;
        assert_eq!(report.status, TaskStatus::Unknown);
    }

    /// A child row without a recorded agent session id has nothing to load.
    #[tokio::test]
    async fn resume_refuses_when_no_external_session_id() {
        let mut ctx = resume_ctx(TaskStatus::Canceled);
        ctx.external_id = None;
        let (mock, _lookup, broker) = resume_harness(Some(ctx)).await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(report.message.unwrap().contains("no agent session id"));
        assert!(mock.resume_spawn_args.lock().await.is_empty());
    }

    /// Resume honors the global delegation switch like every other entry point.
    #[tokio::test]
    async fn resume_refuses_when_delegation_disabled() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        broker
            .set_config(DelegationConfig {
                enabled: false,
                ..DelegationConfig::default()
            })
            .await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.status, TaskStatus::Canceled);
        assert!(report.message.unwrap().contains("delegation disabled"));
        assert!(mock.resume_spawn_args.lock().await.is_empty());
    }

    /// A resume whose spawn fails reports the failure but leaves the task's
    /// canceled record intact — the task is still canceled, still resumable.
    #[tokio::test]
    async fn resume_spawn_failure_preserves_canceled_record() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();
        broker
            .cancel_task_by_id("parent-conn", Some(1), &task_id)
            .await;

        mock.queue_resume_spawn(Err(SpawnerError::Spawn("agent not installed".into())))
            .await;
        let report = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("spawn_failed"));
        // The canceled record still answers status queries.
        let status = broker
            .get_task_status("parent-conn", Some(1), &task_id, StatusWait::Immediate)
            .await;
        assert_eq!(status.status, TaskStatus::Canceled);
        // In-flight bookkeeping is clean.
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.reserved_call_count().await, 0);
    }

    /// A resume whose SEND fails (after spawn) disconnects the fresh child and
    /// releases the reservation.
    #[tokio::test]
    async fn resume_send_failure_disconnects_and_unreserves() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Err(SpawnerError::Send("stdin closed".into())))
            .await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("spawn_failed"));
        assert_eq!(
            mock.disconnects.lock().await.as_slice(),
            &["child-conn-2".to_string()]
        );
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.reserved_call_count().await, 0);
        assert_eq!(broker.pending_count().await, 0);
    }

    /// While one resume of a task is mid-setup, a second resume of the SAME id
    /// is refused (owner-visible "already in progress") instead of spawning a
    /// second child onto the same agent session — in both gate branches: the
    /// caller-owned canceled cache entry, and the crash case where ownership is
    /// only proven by the DB row.
    #[tokio::test]
    async fn concurrent_resume_of_same_task_is_refused() {
        // Cache-owned branch.
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_spawn(Ok("child-conn-1".into())).await;
        mock.queue_send(Ok(42)).await;
        let ack = broker.start_delegation(request(1, "pt-orig")).await;
        let task_id = ack.task_id.unwrap();
        broker
            .cancel_task_by_id("parent-conn", Some(1), &task_id)
            .await;
        broker
            .pending
            .inner
            .lock()
            .await
            .resuming
            .insert(task_id.clone());
        let report = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(report.message.unwrap().contains("already in progress"));
        assert!(mock.resume_spawn_args.lock().await.is_empty());

        // Not-in-memory branch: the refusal is deferred until the DB proves
        // ownership, and the contended claim is left in place (it belongs to
        // the resume that holds it).
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        broker
            .pending
            .inner
            .lock()
            .await
            .resuming
            .insert("task-1".into());
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(report.message.unwrap().contains("already in progress"));
        assert!(mock.resume_spawn_args.lock().await.is_empty());
        assert!(broker.pending.inner.lock().await.resuming.contains("task-1"));

        // A successful resume releases its own claim.
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Ok(())).await;
        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert!(broker.pending.inner.lock().await.resuming.is_empty());
    }

    /// A failed send on a DEDUP-REUSED connection must NOT disconnect it — it
    /// belongs to whoever was already driving it (the user's open tab that
    /// raced past the live-connection gate). Only broker-spawned connections
    /// are torn down; bookkeeping still unwinds either way.
    #[tokio::test]
    async fn resume_send_failure_on_reused_connection_skips_disconnect() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::reused("user-conn")))
            .await;
        mock.queue_resume_send(Err(SpawnerError::Send("turn in flight".into())))
            .await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("spawn_failed"));
        assert!(
            mock.disconnects.lock().await.is_empty(),
            "a reused connection must be left alone"
        );
        assert_eq!(broker.inflight_count().await, 0);
        assert_eq!(broker.reserved_call_count().await, 0);
        assert!(broker.pending.inner.lock().await.resuming.is_empty());
    }

    /// A resumed task is cancelable again through the ordinary path — the
    /// running entry belongs to the CALLING parent connection.
    #[tokio::test]
    async fn resumed_task_cancels_like_any_running_task() {
        let (mock, _lookup, broker) = resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-conn-2"))).await;
        mock.queue_resume_send(Ok(())).await;
        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);

        let report = broker
            .cancel_task_by_id("parent-conn", Some(1), "task-1")
            .await;
        assert_eq!(report.status, TaskStatus::Canceled);
        assert!(mock
            .cancels
            .lock()
            .await
            .contains(&"child-conn-2".to_string()));
        assert!(mock
            .disconnects
            .lock()
            .await
            .contains(&"child-conn-2".to_string()));
    }
    // ── Assistant delegations ──────────────────────────────────────────────

    fn reviewer() -> DelegationAssistant {
        DelegationAssistant {
            id: 3,
            bot_uid: None,
            avatar: None,
            name: "Reviewer".into(),
            agent_options: AgentDelegationDefaults {
                mode_id: Some("read-only".into()),
                config_values: BTreeMap::from([("model".into(), "gpt-5.5".into())]),
            },
            instructions: "Cite line numbers.".into(),
        }
    }

    fn assistant_request(parent_conv: i32, tool_use: &str) -> DelegationRequest {
        DelegationRequest {
            agent_type: AgentType::Codex,
            assistant: Some(reviewer()),
            ..request(parent_conv, tool_use)
        }
    }

    /// The per-agent defaults the user configured for direct delegations — the
    /// assistant must not inherit ANY of them, not even a key it lacks.
    fn codex_defaults() -> BTreeMap<AgentType, DelegationAgentDefaults> {
        BTreeMap::from([(
            AgentType::Codex,
            AgentDelegationDefaults {
                mode_id: Some("auto".into()),
                config_values: BTreeMap::from([
                    ("model".into(), "gpt-5.4".into()),
                    ("sandbox".into(), "read-only".into()),
                ]),
            }
            .into(),
        )])
    }

    #[tokio::test]
    async fn an_assistant_runs_on_its_own_selection_and_brief_only() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-a".into())).await;
        mock.queue_send(Ok(42)).await;
        let writer = Arc::new(MockMetaWriter::new());
        let emitter = Arc::new(MockEventEmitter::new());
        let broker = DelegationBroker::with_writers(
            mock.clone() as Arc<dyn ConnectionSpawner>,
            shallow_lookup(),
            writer.clone() as Arc<dyn DelegationMetaWriter>,
            emitter.clone() as Arc<dyn DelegationEventEmitter>,
        );
        broker
            .set_config(DelegationConfig {
                enabled: true,
                agent_defaults: codex_defaults(),
                ..DelegationConfig::default()
            })
            .await;

        let ack = broker.start_delegation(assistant_request(1, "pt-a")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert_eq!(ack.assistant_id, Some(3));
        assert_eq!(ack.assistant_name.as_deref(), Some("Reviewer"));
        assert_eq!(ack.agent_type, Some(AgentType::Codex));

        let spawn = mock.spawn_args.lock().await[0].clone();
        assert_eq!(spawn.agent_type, AgentType::Codex);
        assert_eq!(spawn.preferred_mode_id.as_deref(), Some("read-only"));
        assert_eq!(
            spawn.preferred_config_values,
            BTreeMap::from([("model".to_string(), "gpt-5.5".to_string())]),
            "nothing from agent_defaults — not even the sandbox the assistant does not set"
        );

        let send = mock.send_args.lock().await[0].clone();
        assert_eq!(send.task, "do x", "the task goes out untouched");
        let brief = send.brief.expect("the brief rides the first prompt");
        assert!(brief.contains(r#"{"name":"Reviewer","instructions":"Cite line numbers."}"#));
        let link = send.link.assistant.expect("the child row learns its assistant");
        assert_eq!(link.id, Some(3));
        assert_eq!(link.snapshot, reviewer().run_snapshot());

        let started = emitter.started_snapshot().await;
        assert_eq!(started[0].assistant, Some(reviewer().identity()));
        let writes = writer.snapshot().await;
        let meta = &writes[0].meta["codeg.delegation"];
        assert_eq!(meta["assistant_id"], 3);
        assert_eq!(meta["assistant_name"], "Reviewer");

        // Status keeps naming it; the terminal report and event do too.
        let report = broker
            .get_task_status("parent-conn", Some(1), ack.task_id.as_deref().unwrap(), StatusWait::Immediate)
            .await;
        assert_eq!(report.assistant_id, Some(3));
        broker
            .complete_call(
                ack.task_id.as_deref().unwrap(),
                DelegationOutcome::Ok(DelegationSuccess {
                    text: "looks good".into(),
                    child_conversation_id: 42,
                    child_agent_type: AgentType::Codex,
                    turn_count: 1,
                    duration_ms: 5,
                    token_usage: None,
                }),
            )
            .await;
        let done = broker
            .get_task_status("parent-conn", Some(1), ack.task_id.as_deref().unwrap(), StatusWait::Immediate)
            .await;
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(done.assistant_name.as_deref(), Some("Reviewer"));
        assert_eq!(emitter.snapshot().await[0].assistant, Some(reviewer().identity()));
        let writes = writer.snapshot().await;
        let terminal_meta = &writes.last().unwrap().meta["codeg.delegation"];
        assert_eq!(terminal_meta["status"], "completed");
        assert_eq!(terminal_meta["assistant_id"], 3);
    }

    #[tokio::test]
    async fn an_agent_delegation_is_exactly_as_before() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-b".into())).await;
        mock.queue_send(Ok(43)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        broker
            .set_config(DelegationConfig {
                enabled: true,
                agent_defaults: codex_defaults(),
                ..DelegationConfig::default()
            })
            .await;
        let ack = broker
            .start_delegation(DelegationRequest {
                agent_type: AgentType::Codex,
                ..request(1, "pt-b")
            })
            .await;
        assert_eq!(ack.assistant_id, None);
        assert_eq!(ack.assistant_name, None);
        let spawn = mock.spawn_args.lock().await[0].clone();
        assert_eq!(spawn.preferred_mode_id.as_deref(), Some("auto"));
        assert_eq!(spawn.preferred_config_values.len(), 2);
        let send = mock.send_args.lock().await[0].clone();
        assert!(send.brief.is_none());
        assert!(send.link.assistant.is_none());
    }

    #[tokio::test]
    async fn an_assistant_without_instructions_sends_no_brief() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-c".into())).await;
        mock.queue_send(Ok(44)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let mut req = assistant_request(1, "pt-c");
        req.assistant.as_mut().unwrap().instructions = "   ".into();
        broker.start_delegation(req).await;
        assert!(mock.send_args.lock().await[0].brief.is_none());
    }

    #[tokio::test]
    async fn a_refused_assistant_delegation_still_names_the_assistant() {
        // A setup failure is the card's only result: it must still draw the
        // assistant, not its bare agent.
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Err(SpawnerError::Spawn("codex is not installed".into())))
            .await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let report = broker.start_delegation(assistant_request(1, "pt-d")).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.assistant_id, Some(3));
        assert_eq!(report.assistant_name.as_deref(), Some("Reviewer"));
    }

    #[test]
    fn an_unknown_report_never_names_an_assistant() {
        let stamped = unknown_report("t").with_assistant(Some(&reviewer().identity()));
        assert_eq!(stamped.assistant_id, None);
        assert_eq!(stamped.assistant_name, None);
    }

    /// A resumed assistant child replays the snapshot its row was written with
    /// — the options and brief as they were — and never the per-agent defaults.
    #[tokio::test]
    async fn resuming_an_assistant_child_replays_its_snapshot() {
        let ctx = ChildResumeContext {
            agent_type: AgentType::Codex,
            assistant: ResumeAssistant::Snapshot(reviewer()),
            ..resume_ctx(TaskStatus::Canceled)
        };
        let (mock, _lookup, broker) = resume_harness(Some(ctx)).await;
        broker
            .set_config(DelegationConfig {
                enabled: true,
                agent_defaults: codex_defaults(),
                ..DelegationConfig::default()
            })
            .await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-r"))).await;
        mock.queue_resume_send(Ok(())).await;

        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert_eq!(ack.assistant_id, Some(3));
        assert_eq!(ack.assistant_name.as_deref(), Some("Reviewer"));

        let spawn = mock.resume_spawn_args.lock().await[0].clone();
        assert_eq!(spawn.agent_type, AgentType::Codex);
        assert_eq!(spawn.preferred_mode_id.as_deref(), Some("read-only"));
        assert_eq!(
            spawn.preferred_config_values,
            BTreeMap::from([("model".to_string(), "gpt-5.5".to_string())])
        );
        let send = mock.resume_send_args.lock().await[0].clone();
        assert!(send.prompt.contains("interrupted before completion"));
        assert!(send
            .brief
            .expect("the brief rides the resume prompt too")
            .contains("Cite line numbers."));
    }

    /// An assistant child whose snapshot cannot be read back is refused — never
    /// relaunched on the per-agent defaults (or on nothing) and without its
    /// brief — and the refusal still names the assistant.
    #[tokio::test]
    async fn an_assistant_child_without_a_readable_snapshot_is_not_resumed() {
        let ctx = ChildResumeContext {
            agent_type: AgentType::Codex,
            assistant: ResumeAssistant::Unrecoverable {
                id: 3,
                bot_uid: None,
                name: Some("Reviewer".into()),
            },
            ..resume_ctx(TaskStatus::Canceled)
        };
        let (mock, _lookup, broker) = resume_harness(Some(ctx)).await;
        broker
            .set_config(DelegationConfig {
                enabled: true,
                agent_defaults: codex_defaults(),
                ..DelegationConfig::default()
            })
            .await;
        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.error_code.as_deref(), Some(NOT_RESUMABLE_CODE));
        assert!(report.message.unwrap().contains("could not be read back"));
        assert_eq!(report.assistant_id, Some(3));
        assert_eq!(report.assistant_name.as_deref(), Some("Reviewer"));
        assert!(mock.resume_spawn_args.lock().await.is_empty(), "nothing relaunched");
    }

    /// A resume refused before its gates (delegation switched off) still says
    /// whose task it was — to its owner only.
    #[tokio::test]
    async fn an_early_resume_refusal_names_the_owners_task() {
        let mock = Arc::new(MockSpawner::new());
        mock.queue_spawn(Ok("child-e".into())).await;
        mock.queue_send(Ok(45)).await;
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup());
        enable_delegation(&broker).await;
        let ack = broker.start_delegation(assistant_request(1, "pt-e")).await;
        let task_id = ack.task_id.unwrap();
        broker.cancel_task_by_id("parent-conn", Some(1), &task_id).await;
        broker
            .set_config(DelegationConfig {
                enabled: false,
                ..DelegationConfig::default()
            })
            .await;

        let refused = broker.resume_delegation(resume_request(&task_id)).await;
        assert_eq!(refused.status, TaskStatus::Canceled);
        assert_eq!(refused.agent_type, Some(AgentType::Codex));
        assert_eq!(refused.assistant_id, Some(3));

        let mut foreign = resume_request(&task_id);
        foreign.parent_connection_id = "someone-else".into();
        let refused = broker.resume_delegation(foreign).await;
        assert_eq!(refused.agent_type, None);
        assert_eq!(refused.assistant_id, None, "no identity for a foreign caller");
    }

    /// The DB lookup decides "assistant child" off the row's `assistant_id`,
    /// so a snapshot that is gone or unreadable surfaces as unrecoverable —
    /// never as a plain agent child.
    #[tokio::test]
    async fn the_db_resume_context_never_passes_an_assistant_child_off_as_plain() {
        use crate::acp::delegation::spawner::{AssistantLink, DelegationLink};
        use crate::db::service::conversation_service;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use sea_orm::{ConnectionTrait, DbBackend, Statement};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/resume-ctx").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let link = |call: &str, assistant: Option<AssistantLink>| DelegationLink {
            parent_conversation_id: parent,
            parent_tool_use_id: format!("pt-{call}"),
            delegation_call_id: call.to_string(),
            assistant,
            agent_instance: None,
        };
        conversation_service::create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            None,
            None,
            Some(link(
                "call-a",
                Some(AssistantLink {
                    id: Some(3),
                    bot_uid: None,
                    snapshot: reviewer().run_snapshot(),
                }),
            )),
        )
        .await
        .unwrap();
        let plain = conversation_service::create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            None,
            None,
            Some(link("call-p", None)),
        )
        .await
        .unwrap();
        let lookup = DbChildStatusLookup {
            db: Arc::new(crate::db::AppDatabase {
                conn: db.conn.clone(),
            }),
            data_dir: PathBuf::new(),
        };

        let ctx = lookup.find_resume_context_by_call_id("call-a").await.unwrap();
        assert_eq!(ctx.assistant, ResumeAssistant::Snapshot(reviewer()));
        let ctx = lookup.find_resume_context_by_call_id("call-p").await.unwrap();
        assert_eq!(ctx.assistant, ResumeAssistant::None);
        assert_eq!(plain.assistant_id, None);

        for broken in ["'{'", "NULL"] {
            db.conn
                .execute_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    format!(
                        "UPDATE conversation SET assistant_snapshot = {broken} \
                         WHERE delegation_call_id = 'call-a'"
                    ),
                ))
                .await
                .unwrap();
            let ctx = lookup.find_resume_context_by_call_id("call-a").await.unwrap();
            assert!(
                matches!(ctx.assistant, ResumeAssistant::Unrecoverable { id: 3, .. }),
                "{broken}: {:?}",
                ctx.assistant
            );
        }
    }

    #[tokio::test]
    async fn resuming_an_agent_child_keeps_the_per_agent_defaults_and_no_brief() {
        let (mock, _lookup, broker) =
            resume_harness(Some(resume_ctx(TaskStatus::Canceled))).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-r2"))).await;
        mock.queue_resume_send(Ok(())).await;
        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.assistant_id, None);
        assert!(mock.resume_send_args.lock().await[0].brief.is_none());
    }

    // -- agent instances -----------------------------------------------------

    fn instance(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid instance id")
    }

    /// Test-only `ChildStatusLookup` for agent instances: refuses the seeded
    /// ids with their reasons, offers a fixed list.
    #[derive(Default)]
    struct MockInstanceLookup {
        ctx: Mutex<Option<ChildResumeContext>>,
        refused: Vec<(AgentInstanceId, String)>,
        /// Only used by hand.
        by_hand: Vec<AgentInstanceId>,
        offered: Vec<String>,
        asked_disabled: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ChildStatusLookup for MockInstanceLookup {
        async fn find_by_call_id(&self, _call_id: &str) -> Option<ChildStatusRecord> {
            self.ctx.lock().await.as_ref().map(|c| ChildStatusRecord {
                child_conversation_id: c.child_conversation_id,
                status: c.status,
                agent_type: c.agent_type,
                parent_id: c.parent_id,
                assistant: c.assistant.identity(),
            })
        }
        async fn find_resume_context_by_call_id(
            &self,
            _call_id: &str,
        ) -> Option<ChildResumeContext> {
            self.ctx.lock().await.clone()
        }
        async fn instance_refusal(&self, instance: &AgentInstanceId) -> Option<String> {
            self.refused
                .iter()
                .find(|(id, _)| id == instance)
                .map(|(_, reason)| reason.clone())
        }
        async fn naming_refusal(&self, instance: &AgentInstanceId) -> Option<String> {
            self.by_hand
                .contains(instance)
                .then(|| format!("only the user can choose {instance}"))
        }
        async fn delegate_instance_targets(&self, disabled_wire_slugs: &[String]) -> Vec<String> {
            *self.asked_disabled.lock().await = disabled_wire_slugs.to_vec();
            self.offered.clone()
        }
    }

    async fn instance_harness(
        lookup: MockInstanceLookup,
    ) -> (Arc<MockSpawner>, Arc<MockInstanceLookup>, DelegationBroker) {
        let mock = Arc::new(MockSpawner::new());
        let lookup = Arc::new(lookup);
        let broker =
            DelegationBroker::new(mock.clone() as Arc<dyn ConnectionSpawner>, shallow_lookup())
                .with_status_lookup(lookup.clone() as Arc<dyn ChildStatusLookup>);
        enable_delegation(&broker).await;
        (mock, lookup, broker)
    }

    fn on_instance(raw: &str, tool_use: &str) -> DelegationRequest {
        let id = instance(raw);
        DelegationRequest {
            agent_type: id.kind(),
            agent_instance: Some(id),
            ..request(1, tool_use)
        }
    }

    /// The child row is created on its instance by the link its first prompt
    /// carries — one write with the rest of the delegation, before that prompt
    /// runs — so no child is left resumable on the wrong account.
    #[tokio::test]
    async fn an_added_instance_runs_the_child_and_its_link_carries_it() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup::default()).await;
        mock.queue_spawn(Ok("child-i1".into())).await;
        mock.queue_send(Ok(42)).await;

        let ack = broker.start_delegation(on_instance("codex@work", "pt-i1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        assert_eq!(ack.agent_type, Some(AgentType::Codex));
        let spawn = mock.spawn_args.lock().await[0].clone();
        assert_eq!(spawn.agent_type, AgentType::Codex);
        assert_eq!(spawn.agent_instance, instance("codex@work"));
        let sent = mock.send_args.lock().await[0].clone();
        assert_eq!(sent.conn_id, "child-i1");
        assert_eq!(sent.link.agent_instance, Some(instance("codex@work")));
    }

    #[tokio::test]
    async fn a_default_instance_spawns_the_kind_and_links_no_instance() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup::default()).await;
        mock.queue_spawn(Ok("child-i2".into())).await;
        mock.queue_send(Ok(43)).await;

        let ack = broker.start_delegation(request(1, "pt-i2")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        let spawn = mock.spawn_args.lock().await[0].clone();
        assert_eq!(spawn.agent_instance, instance("claude_code"));
        let sent = mock.send_args.lock().await[0].clone();
        assert_eq!(sent.link.agent_instance, None, "NULL is the default");
    }

    #[tokio::test]
    async fn a_disabled_or_deleted_instance_is_refused_before_anything_spawns() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup {
            refused: vec![
                (
                    instance("codex@off"),
                    "the account codex@off is disabled in settings".to_string(),
                ),
                (
                    instance("codex@gone"),
                    "the account codex@gone was deleted".to_string(),
                ),
            ],
            ..Default::default()
        })
        .await;

        for (raw, why) in [("codex@off", "disabled"), ("codex@gone", "deleted")] {
            let report = broker.start_delegation(on_instance(raw, "pt-i3")).await;
            assert_eq!(report.status, TaskStatus::Failed, "{raw}");
            assert_eq!(report.error_code.as_deref(), Some("spawn_failed"), "{raw}");
            let message = report.message.unwrap();
            assert!(message.contains(raw) && message.contains(why), "{message}");
        }
        assert!(mock.spawn_args.lock().await.is_empty(), "nothing spawned");
        assert!(mock.send_args.lock().await.is_empty(), "no child row");
        assert_eq!(broker.inflight_count().await, 0);
    }

    /// Codex's delegation defaults pick the account `raw`.
    async fn default_codex_account(broker: &DelegationBroker, raw: &str) {
        let mut agent_defaults = codex_defaults();
        agent_defaults
            .get_mut(&AgentType::Codex)
            .expect("codex has defaults")
            .agent_instance = Some(instance(raw));
        broker
            .set_config(DelegationConfig {
                enabled: true,
                agent_defaults,
                ..DelegationConfig::default()
            })
            .await;
    }

    /// The account named in the call, else the one the agent's defaults pick,
    /// else the agent's default one.
    #[tokio::test]
    async fn a_call_for_the_agent_alone_runs_on_its_defaults_account() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup::default()).await;
        default_codex_account(&broker, "codex@work").await;
        for (child, conversation) in [("child-d1", 51), ("child-d2", 52), ("child-d3", 53)] {
            mock.queue_spawn(Ok(child.into())).await;
            mock.queue_send(Ok(conversation)).await;
        }

        let codex_alone = DelegationRequest {
            agent_type: AgentType::Codex,
            ..request(1, "pt-d1")
        };
        for req in [
            codex_alone,
            on_instance("codex@team", "pt-d2"),
            // Another agent: nothing picked for it.
            request(1, "pt-d3"),
        ] {
            let ack = broker.start_delegation(req).await;
            assert_eq!(ack.status, TaskStatus::Running);
        }

        let spawns = mock.spawn_args.lock().await;
        let ran: Vec<String> = spawns.iter().map(|s| s.agent_instance.to_string()).collect();
        assert_eq!(ran, ["codex@work", "codex@team", "claude_code"]);
        // The options stay the agent's, on whichever account.
        assert_eq!(spawns[0].preferred_mode_id.as_deref(), Some("auto"));
        assert_eq!(spawns[1].preferred_mode_id.as_deref(), Some("auto"));
        let sends = mock.send_args.lock().await;
        let linked: Vec<Option<AgentInstanceId>> = sends
            .iter()
            .map(|s| s.link.agent_instance.clone())
            .collect();
        assert_eq!(
            linked,
            [Some(instance("codex@work")), Some(instance("codex@team")), None],
            "each child row is written on the account it ran on"
        );
    }

    /// One the user keeps for themselves runs where they chose it: in the
    /// agent's defaults, or for an assistant's work.
    #[tokio::test]
    async fn an_agent_does_not_choose_a_source_that_is_only_used_by_hand() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup {
            by_hand: vec![instance("codex@mine")],
            ..Default::default()
        })
        .await;
        let report = broker.start_delegation(on_instance("codex@mine", "pt-h1")).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("spawn_failed"));
        assert!(report.message.unwrap().contains("only the user can choose codex@mine"));
        assert!(mock.spawn_args.lock().await.is_empty(), "nothing spawned");
        assert_eq!(broker.inflight_count().await, 0);

        for (child, conversation) in [("child-h1", 61), ("child-h2", 62), ("child-h3", 63)] {
            mock.queue_spawn(Ok(child.into())).await;
            mock.queue_send(Ok(conversation)).await;
        }
        let for_an_assistant = DelegationRequest {
            agent_type: AgentType::Codex,
            agent_instance: Some(instance("codex@mine")),
            ..assistant_request(1, "pt-h2")
        };
        let ack = broker.start_delegation(for_an_assistant).await;
        assert_eq!(ack.status, TaskStatus::Running);
        default_codex_account(&broker, "codex@mine").await;
        let codex_alone = DelegationRequest {
            agent_type: AgentType::Codex,
            ..request(1, "pt-h3")
        };
        for req in [codex_alone, on_instance("codex@mine", "pt-h4")] {
            let ack = broker.start_delegation(req).await;
            assert_eq!(ack.status, TaskStatus::Running);
        }
        let spawns = mock.spawn_args.lock().await;
        assert!(spawns.iter().all(|s| s.agent_instance == instance("codex@mine")));
        assert_eq!(spawns.len(), 3);
    }

    /// An assistant whose work is by the rules stays so, whatever is fixed for
    /// direct delegations to its agent.
    #[tokio::test]
    async fn an_assistant_never_runs_on_the_defaults_source() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup::default()).await;
        default_codex_account(&broker, "codex@work").await;
        mock.queue_spawn(Ok("child-d4".into())).await;
        mock.queue_send(Ok(54)).await;
        let ack = broker.start_delegation(assistant_request(1, "pt-d4")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        let spawn = mock.spawn_args.lock().await[0].clone();
        assert_eq!(spawn.agent_instance, instance("codex"));
    }

    /// An account that is gone refuses the call: it never falls back to
    /// another one.
    #[tokio::test]
    async fn a_defaults_account_that_is_gone_refuses_the_call() {
        let (mock, _lookup, broker) = instance_harness(MockInstanceLookup {
            refused: vec![(
                instance("codex@gone"),
                "there is no account codex@gone".to_string(),
            )],
            ..Default::default()
        })
        .await;
        default_codex_account(&broker, "codex@gone").await;
        let report = broker
            .start_delegation(DelegationRequest {
                agent_type: AgentType::Codex,
                ..request(1, "pt-d5")
            })
            .await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("spawn_failed"));
        assert!(report.message.unwrap().contains("codex@gone"));
        assert!(mock.spawn_args.lock().await.is_empty(), "nothing spawned");
        assert_eq!(broker.inflight_count().await, 0);
    }

    #[tokio::test]
    async fn a_removed_source_is_no_longer_the_fixed_one() {
        let (_mock, _lookup, broker) = instance_harness(MockInstanceLookup::default()).await;
        default_codex_account(&broker, "codex@work").await;
        let fixed = || async {
            let config = broker.config_snapshot().await;
            config.agent_defaults[&AgentType::Codex].agent_instance.clone()
        };
        broker.source_removed(&instance("codex@home")).await;
        assert_eq!(fixed().await, Some(instance("codex@work")));
        broker.source_removed(&instance("codex@work")).await;
        assert_eq!(fixed().await, None);
    }

    #[test]
    fn a_child_runs_on_the_source_named_else_fixed_else_by_the_rules() {
        let codex = |named: Option<&str>| DelegationRequest {
            agent_type: AgentType::Codex,
            agent_instance: named.map(instance),
            ..request(1, "pt-d6")
        };
        let defaults = |fixed: &str| DelegationAgentDefaults {
            agent_instance: Some(instance(fixed)),
            ..Default::default()
        };
        let by_rules = AgentPick::by_rules(AgentType::Codex);

        assert_eq!(child_pick(&codex(None), None), by_rules);
        for fixed in ["codex@work", "codex"] {
            assert_eq!(
                child_pick(&codex(None), Some(&defaults(fixed))).fixed,
                Some(instance(fixed))
            );
        }
        assert_eq!(
            child_pick(&codex(Some("codex@team")), Some(&defaults("codex@work"))).fixed,
            Some(instance("codex@team"))
        );
        // Another agent's source is never used.
        assert_eq!(
            child_pick(&codex(None), Some(&defaults("claude_code@work"))),
            by_rules
        );
    }

    #[tokio::test]
    async fn a_resume_runs_on_the_instance_the_child_ran_on() {
        let lookup = MockInstanceLookup::default();
        *lookup.ctx.lock().await = Some(ChildResumeContext {
            agent_instance: Some(instance("claude_code@team")),
            ..resume_ctx(TaskStatus::Canceled)
        });
        let (mock, _lookup, broker) = instance_harness(lookup).await;
        mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("child-i4")))
            .await;
        mock.queue_resume_send(Ok(())).await;

        let ack = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(ack.status, TaskStatus::Running);
        let spawn = mock.resume_spawn_args.lock().await[0].clone();
        assert_eq!(spawn.agent_instance, instance("claude_code@team"));
        assert_eq!(spawn.external_session_id, "ext-session-1");
    }

    #[tokio::test]
    async fn a_resume_on_an_instance_switched_off_since_is_refused() {
        let lookup = MockInstanceLookup {
            refused: vec![(
                instance("claude_code@team"),
                "the account claude_code@team is disabled in settings".to_string(),
            )],
            ..Default::default()
        };
        *lookup.ctx.lock().await = Some(ChildResumeContext {
            agent_instance: Some(instance("claude_code@team")),
            ..resume_ctx(TaskStatus::Canceled)
        });
        let (mock, _lookup, broker) = instance_harness(lookup).await;

        let report = broker.resume_delegation(resume_request("task-1")).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("spawn_failed"));
        assert!(report.message.unwrap().contains("claude_code@team"));
        assert!(mock.resume_spawn_args.lock().await.is_empty());
        assert_eq!(broker.inflight_count().await, 0);
    }

    #[test]
    fn a_resume_context_of_another_kind_resumes_on_the_default() {
        let ctx = ChildResumeContext {
            agent_instance: Some(instance("codex@work")),
            ..resume_ctx(TaskStatus::Canceled)
        };
        assert_eq!(ctx.instance(), instance("claude_code"));
        assert_eq!(resume_ctx(TaskStatus::Canceled).instance(), instance("claude_code"));
    }

    #[tokio::test]
    async fn the_offered_instances_come_from_the_lookup() {
        let (_mock, lookup, broker) = instance_harness(MockInstanceLookup {
            offered: vec!["codex@work".to_string()],
            ..Default::default()
        })
        .await;
        let offered = broker
            .delegate_instance_targets(&["gemini".to_string()])
            .await;
        assert_eq!(offered, vec!["codex@work".to_string()]);
        assert_eq!(*lookup.asked_disabled.lock().await, vec!["gemini".to_string()]);
    }

    /// The DB lookup reads a child's instance back off its row for a resume:
    /// NULL (every row from before instances) is the kind's default.
    #[tokio::test]
    async fn the_db_resume_context_carries_the_childs_instance() {
        use crate::acp::delegation::spawner::DelegationLink;
        use crate::db::service::conversation_service;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/b3-resume-instance").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let link = |call: &str, agent_instance: Option<AgentInstanceId>| DelegationLink {
            parent_conversation_id: parent,
            parent_tool_use_id: format!("pt-{call}"),
            delegation_call_id: call.to_string(),
            assistant: None,
            agent_instance,
        };
        conversation_service::create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            None,
            None,
            Some(link("call-bound", Some(instance("codex@work")))),
        )
        .await
        .unwrap();
        conversation_service::create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            None,
            None,
            Some(link("call-old", None)),
        )
        .await
        .unwrap();
        let lookup = DbChildStatusLookup {
            db: Arc::new(crate::db::AppDatabase {
                conn: db.conn.clone(),
            }),
            data_dir: PathBuf::new(),
        };

        let ctx = lookup
            .find_resume_context_by_call_id("call-bound")
            .await
            .unwrap();
        assert_eq!(ctx.agent_instance, Some(instance("codex@work")));
        assert_eq!(ctx.instance(), instance("codex@work"));
        let ctx = lookup
            .find_resume_context_by_call_id("call-old")
            .await
            .unwrap();
        assert_eq!(ctx.agent_instance, None);
        assert_eq!(ctx.instance(), instance("codex"));
    }

    /// A turn that failed leaves the status of one that was stopped; its row
    /// tells the two apart.
    #[tokio::test]
    async fn the_db_tells_a_child_that_failed_from_one_that_was_stopped() {
        use crate::acp::delegation::spawner::DelegationLink;
        use crate::db::service::conversation_service;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/child-fails").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let link = DelegationLink {
            parent_conversation_id: parent,
            parent_tool_use_id: "pt-1".to_string(),
            delegation_call_id: "call-1".to_string(),
            assistant: None,
            agent_instance: None,
        };
        let child = conversation_service::create_with_delegation(
            &db.conn,
            folder,
            AgentType::Codex,
            None,
            None,
            Some(link),
        )
        .await
        .unwrap();
        let lookup = DbChildStatusLookup {
            db: Arc::new(crate::db::AppDatabase {
                conn: db.conn.clone(),
            }),
            data_dir: PathBuf::new(),
        };

        assert!(conversation_service::fail_running_turn(&db.conn, child.id).await.unwrap());
        let row = lookup.find_by_call_id("call-1").await.unwrap();
        assert_eq!(row.status, TaskStatus::Failed);
        let ctx = lookup.find_resume_context_by_call_id("call-1").await.unwrap();
        assert_eq!(ctx.status, TaskStatus::Failed);

        assert!(conversation_service::stop_own_turn(&db.conn, child.id).await.unwrap());
        let row = lookup.find_by_call_id("call-1").await.unwrap();
        assert_eq!(row.status, TaskStatus::Canceled);
    }

    /// What a child waits for is its conversation's stop, while it waits. Only
    /// then is there anything to end: a stop somebody acts on stays theirs.
    #[tokio::test]
    async fn the_db_wait_is_the_childs_stop() {
        use crate::db::service::conversation_service;
        use crate::db::service::conversation_stop_service::{get, put, NewStop, StopState};
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/child-waits").await;
        let child = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let lookup = DbChildStatusLookup {
            db: Arc::new(crate::db::AppDatabase {
                conn: db.conn.clone(),
            }),
            data_dir: PathBuf::new(),
        };
        assert_eq!(lookup.wait_of(child).await, None);

        let wait = at_its_limit();
        for (state, waits) in [
            // It is being acted on, or asks: it goes on by nobody's clock.
            (StopState::Taken, false),
            (StopState::Asking, false),
            (StopState::Waiting, true),
        ] {
            let stop = NewStop {
                conversation_id: child,
                attempt_id: "turn-1/1".into(),
                instance: instance("claude_code"),
                reason: wait.reason,
                until: Some(wait.until),
                state,
                failure: None,
                input: None,
                evidence: None,
                owner: None,
                unattended: true,
            };
            put(&db.conn, stop).await.unwrap();
            let read = lookup.wait_of(child).await;
            assert_eq!(read.is_some(), waits, "{state:?}");
            if let Some(read) = read {
                assert_eq!(read.reason, OutReason::UsageLimit);
                assert_eq!(read.until.timestamp(), wait.until.timestamp());
            }

            lookup.end_wait(child).await;
            let row = conversation_service::get_by_id(&db.conn, child).await.unwrap();
            assert_eq!(row.status == "cancelled", waits, "{state:?}");
            assert_eq!(lookup.wait_of(child).await, None);
            if !waits {
                let stop = get(&db.conn, child).await.unwrap().expect("still there");
                assert_eq!(stop.state, state);
            }
        }
    }
}
