//! 会话级状态结构。后端权威：流式累积、in-flight tool calls、待处理 permission 等
//! 全部住在这里。Phase 2 的 snapshot 端点直接从此处读取 live 部分。
//!
//! # Two reducers (DESIGN §2.3 "State", §16.1, §16.8)
//!
//! - [`SessionState`] is the ACP path's state as it is today: `apply_event`
//!   folds every `AcpEvent` into it and [`LiveSessionSnapshot`] is what a
//!   client attaching mid-turn reads. It keeps serving the ACP connection
//!   until the ACP mapping (A22/A23) and the native drivers switch over.
//! - [`Transcript`] is the single reducer of the normalized event stream: it
//!   applies every `codeg_protocol::agent::AgentEvent` to items, turns, open
//!   requests and the session view, answers the queries the event consumers
//!   need (background work, open requests, the current turn, the latest
//!   reply), and cuts the tail-windowed
//!   [`TranscriptSnapshot`](codeg_protocol::agent::TranscriptSnapshot) clients
//!   load, with older turns paged on demand
//!   ([`Transcript::older_page`]).
//!
//! # Files
//!
//! - `mod.rs`: the state types, construction, and the helpers several files
//!   share.
//! - `apply.rs`: `SessionState::apply_event`, its arms and the delta /
//!   tool-call helpers they share.
//! - `background.rs`: background-work queries and the keep-alive window.
//! - `progress.rs`: what a running turn shows from outside (its live reply,
//!   its tool-call progress, the prompt it is blocked on).
//! - `live_snapshot.rs`: [`LiveSessionSnapshot`] and `to_snapshot`.
//! - `transcript.rs`: [`Transcript`], its snapshot window and older pages.
//! - `tests.rs`: the tests of `SessionState`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::acp::delegation::types::DelegationProgress;
use crate::acp::event_stream::{ConnectionEventStream, RecentEventsBuffer};
use crate::acp::feedback::{FeedbackItem, NativeSteering};
pub use crate::acp::pending_permission::PendingPermissionState;
use crate::acp::plan_approval::PendingPlanApprovalState;
use crate::acp::question::PendingQuestionState;
use crate::acp::types::{
    AcpEvent, AsyncTaskRecord, AvailableCommandInfo, BackgroundOutstandingTask, ConfigStaleKind,
    ConnectionStatus, EventEnvelope, GrokModelCatalog, GrokModelSpec, PromptCapabilitiesInfo,
    RemoteControlInfo, SessionConfigKindInfo, SessionConfigOptionInfo, SessionFailureRecord,
    SessionModeStateInfo, ToolApprovalInfo, ToolCallImageInfo,
};
use crate::models::agent::AgentType;
use crate::models::message::MessageRole;
use crate::models::CutOff;

mod apply;
mod background;
mod live_snapshot;
mod progress;
#[cfg(test)]
mod tests;
mod transcript;

pub use background::background_keepalive_max_age;
pub use live_snapshot::LiveSessionSnapshot;
pub use transcript::{RequestResolution, StaleCursor, Transcript};

/// 当前 streaming 中的 turn 的累积内容。turn 完成后清空。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveMessage {
    pub id: String,
    pub role: MessageRole,
    pub content: Vec<LiveContentBlock>,
    pub started_at: DateTime<Utc>,
    /// The turn FAILED, in the agent's words: a terminal `SessionFailure`
    /// applied while it ran. Kept so a snapshot taken before `TurnComplete`
    /// closes the turn on the same failure line the watching clients drew
    /// from the event (the frontend's closing `turn_error` block). A field
    /// rather than a content block so a client that predates it ignores it
    /// instead of meeting a block kind it cannot decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error: Option<String>,
}

/// 流式 turn 的内容块。事件按到达顺序追加。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveContentBlock {
    Text {
        text: String,
        /// Subagent attribution (`_meta.claudeCode.parentToolUseId`,
        /// claude-agent-acp ≥0.63 with `subagent-transcript` advertised).
        /// `None` = main-thread content. `default` keeps snapshots written
        /// by older backends parseable; skip-none keeps every other agent's
        /// snapshot byte-identical.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    Thinking {
        text: String,
        /// Same contract as `Text::parent_tool_use_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolCallRef { tool_call_id: String },
    Plan { entries: serde_json::Value },
}

/// 工具调用的运行态。turn 完成时统一 clear。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallState {
    pub id: String,
    pub kind: ToolKind,
    pub label: String,
    pub status: ToolCallStatus,
    pub input: Option<serde_json::Value>,
    pub output: Option<ToolCallOutput>,
    /// Latest rendered content blocks reported by the agent (markdown / text).
    /// Distinct from `output` (which is the parsed `raw_output`); kept as the
    /// most recent value (replace-on-update, not append) for snapshot fidelity.
    pub content: Option<String>,
    /// File locations affected by this tool call (e.g. paths of edits).
    /// Forwarded verbatim from the agent's ToolCall/ToolCallUpdate event.
    /// `None` if the agent didn't supply it. Partial-update preservation:
    /// an incoming `None` from a `ToolCallUpdate` (which typically carries
    /// only changed fields) must NOT clobber a previously-set value.
    pub locations: Option<serde_json::Value>,
    /// ACP extensibility metadata. Used by frontend Phase 1 parent
    /// extraction. `None` if the agent didn't supply it. Same partial-update
    /// preservation semantic as `locations`.
    ///
    /// Convention used by codeg's multi-agent delegation (the `delegate_to_agent`
    /// MCP tool) — `DelegationBroker` writes the following object under
    /// `meta["codeg.delegation"]` on the parent's active tool call:
    ///
    /// ```jsonc
    /// {
    ///   "child_connection_id": "<uuid>",
    ///   "child_conversation_id": <i32>,
    ///   "status": "pending" | "running" | "completed" | "failed"
    /// }
    /// ```
    ///
    /// The frontend reads this to render "Delegating to <agent>…" on the live
    /// tool-call, and to anchor the inline `<DelegatedSubThread>` to the
    /// correct child conversation.
    pub meta: Option<serde_json::Value>,
    /// Latest images attached to this tool call (e.g. codex-acp v0.14+
    /// image generation). Replace-on-update semantics matching `content`:
    /// a fresh `ToolCallUpdate` carrying `Some(images)` replaces the prior
    /// vec, `None` preserves it. Persisted on snapshot so a frontend
    /// reconnecting mid-turn or after refresh sees the same image that was
    /// streamed live. ⚠ base64 image data can be multi-MB per entry; the
    /// snapshot endpoint payload grows accordingly. This is the cost of
    /// surviving page refresh without re-fetching from JSONL.
    #[serde(default)]
    pub images: Vec<ToolCallImageInfo>,
    /// 流式拼接的 input chunks（serde 不输出，仅运行时用）
    #[serde(skip)]
    pub raw_input_chunks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

/// 工具种类。沿用 ACP 协议层枚举。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

/// 工具调用输出。可能是文本、错误、结构化结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolCallOutput {
    Text { content: String },
    Error { message: String },
    Json { value: serde_json::Value },
}

/// 上下文 / 模型用量。
/// Snapshot of the most recent `AcpEvent::Error` or `SessionLoadFailed`.
/// Carried on `SessionState` so post-mortem readers (e.g. the
/// delegation-settings probe) can surface the agent's own error after the
/// connection task has already cleaned up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLastError {
    pub message: String,
    pub code: Option<String>,
    /// Mirrors `AcpEvent::Error.details` so a client that attached after the
    /// error (snapshot path) sees the same diagnostic evidence as one that was
    /// live for it. Already redacted at the source.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub details: Option<String>,
}

/// Where a connection that ends before its session opened leaves its reason
/// for the connect that waits for it. The wait ends when the state is
/// dropped, so the reason can't be read from the state itself.
pub type StartFailure = Arc<std::sync::Mutex<Option<SessionLastError>>>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsageInfo {
    pub used: u64,
    pub size: u64,
}

/// Snapshot-recoverable record of an IN-FLIGHT (running) sub-agent delegation,
/// keyed (in `SessionState.active_delegations`) by the parent's
/// `parent_tool_use_id`.
///
/// This is the live "currently delegating" SET, not a history log:
/// `DelegationStarted` inserts an entry; `DelegationCompleted` REMOVES it. So
/// its size tracks live concurrency (bounded by what the machine actually runs)
/// — there is no cap and no cumulative growth over the parent connection's
/// lifetime.
///
/// Completed delegations are recovered without this field: a live page keeps the
/// binding in `DelegationProvider` for its lifetime, and a cold load / refresh
/// rebuilds `meta["codeg.delegation"]` (status + child id) from the child's
/// persisted DB row via `commands::conversations::inject_delegation_meta`
/// (authoritative, uncapped). The snapshot only has to recover the *running*
/// binding, which the transient `DelegationStarted` event cannot supply on the
/// snapshot attach path (cold attach, lagged re-attach, refresh) — that gap is
/// exactly what this field closes.
///
/// UNLIKE `active_tool_calls`, entries are NOT cleared on `TurnComplete`: an
/// async delegation's child runs in the background long after the parent's
/// `delegate_to_agent` tool call returns and the parent turn completes. The
/// broker emits `DelegationStarted`/`DelegationCompleted` only for a REAL
/// (non-synthetic) `parent_tool_use_id`, so synthetic-fallback cards never
/// create a phantom entry here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActiveDelegationState {
    pub parent_tool_use_id: String,
    pub child_connection_id: String,
    pub child_conversation_id: i32,
    pub agent_type: AgentType,
    /// Bounded task text preview + broker task id, mirrored from
    /// `DelegationStarted` so a snapshot re-attach mid-delegation reseeds the
    /// frontend binding WITH its label — required on hosts whose parent tool
    /// call never carries the arguments in `raw_input` (Cursor). `default` so
    /// a snapshot serialized by an older backend still deserializes.
    #[serde(default)]
    pub task_preview: String,
    #[serde(default)]
    pub task_id: String,
    /// The assistant the child runs as, mirrored from `DelegationStarted` for
    /// the same re-attach reason as the task label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_uid: Option<String>,
}

/// The in-flight user prompt for the current turn. Captured from
/// `AcpEvent::UserMessage` into `SessionState.pending_user_message` and carried
/// on `to_snapshot()` so a client attaching mid-turn can render the user turn
/// even though the one-shot `UserMessage` event won't replay for it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingUserMessage {
    pub message_id: String,
    pub blocks: Vec<crate::acp::types::UserMessageBlock>,
}

/// 后端权威的会话状态。每个 AgentConnection 持有一个 Arc<RwLock<SessionState>>。
///
/// 字段范围：仅当前 turn 的 in-flight 数据 + 元信息 + 协商出的能力。
/// 已完成的 turn 不存在这里——它们由 parser 从 agent JSONL 读。
#[derive(Debug)]
pub struct SessionState {
    // 身份
    pub connection_id: String,
    pub conversation_id: Option<i32>,
    pub external_id: Option<String>,
    /// Wall-clock instant `external_id` last CHANGED value (SessionStarted
    /// for a new/loaded/forked session). The transcript watcher uses this as
    /// its re-arm epoch: records appended to the (forked) transcript between
    /// the session change and the watcher's next poll tick must still count
    /// as this session's — an epoch taken at the tick itself would classify
    /// them as copied history and drop them.
    pub external_id_changed_at: Option<std::time::SystemTime>,
    pub agent_type: AgentType,
    /// What the standard ACP methods and updates of this connection keep
    /// (`acp::connection::standard`): what the agent advertised, the account
    /// the launch runs on, and the values a new session starts with.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub standard: crate::acp::connection::StandardSession,
    pub working_dir: Option<PathBuf>,
    pub owner_window_label: String,
    pub folder_id: Option<i32>,

    // 状态
    pub status: ConnectionStatus,
    pub live_message: Option<LiveMessage>,
    pub active_tool_calls: BTreeMap<String, ToolCallState>,
    /// The answers codeg sent back for Qoder `AskUserQuestion` calls whose
    /// completion has not arrived yet, keyed by tool-call id: the elicitation
    /// reply's `content` as written (`q<n>` → the chosen label, or a
    /// multi-select's chosen labels and the user's own text as separate
    /// entries). Qoder's completion carries the answers only flattened into a
    /// sentence, where a multi-select can no longer be told apart from typed
    /// text, so the live path renders the call from this instead. Written by
    /// the elicitation handler before it replies, taken by the update that
    /// settles the call; per-turn, like `active_tool_calls`.
    pub qoder_ask_replies: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    /// The tool calls codeg matched a permission card to itself, because the
    /// agent's request named its own id instead of the call's (MiniMax Code,
    /// see `dialect::minimax::gated_tool_call_id`). An agent asks about a
    /// call once, so a later request with the same input is about a newer call,
    /// whatever became of the earlier card. Per-turn, like `active_tool_calls`.
    pub permission_matched_calls: BTreeSet<String>,
    pub pending_permission: Option<PendingPermissionState>,

    /// The agent's in-flight `ask_user_question` (one set of multiple-choice
    /// questions awaiting the user's answer). Set by `QuestionRequest`, cleared
    /// by a matching `QuestionResolved` (and defensively on `TurnComplete` /
    /// `UserMessage`). Carried on `to_snapshot()` so a client attaching mid-turn
    /// re-renders the interactive card the one-shot event won't replay for it.
    /// At most one is pending at a time (the agent is blocked in the tool call);
    /// the backend's `pending_questions` registry keys the answer one-shot.
    pub pending_question: Option<PendingQuestionState>,

    /// The agent's in-flight Grok `exit_plan_mode` approval (the plan awaiting the
    /// user's Approve / Request-changes / Abandon decision). Set by
    /// `PlanApprovalRequest`, cleared by a matching `PlanApprovalResolved` (and
    /// defensively on `TurnComplete`). Carried on `to_snapshot()` so a client
    /// attaching mid-turn re-renders the approval card the one-shot event won't
    /// replay for it. At most one is pending (the agent is blocked in its
    /// `exit_plan_mode` tool call); the connection parks the ext responder keyed
    /// by `approval_id`.
    pub pending_plan_approval: Option<PendingPlanApprovalState>,

    /// What the assistant that dispatched this session answers for the owner
    /// (7.3.1): a window holds back its notification of those until one is
    /// forwarded. Set by `AskDelegate`; outlives turns.
    pub ask_delegate: Option<crate::acp::types::AskDelegate>,

    /// In-flight (running) sub-agent delegations keyed by `parent_tool_use_id`.
    /// `DelegationStarted` inserts; `DelegationCompleted` removes. UNLIKE
    /// `active_tool_calls`, NOT cleared on `TurnComplete` (an async delegation
    /// outlives the parent turn). Carried on `to_snapshot()` so a web/server
    /// attach on the snapshot path (cold attach, lagged re-attach, refresh) can
    /// recover the running parent↔child binding the transient `DelegationStarted`
    /// event can't supply there. Size tracks live concurrency — no cap, no
    /// cumulative growth; completed delegations are recovered from the child's
    /// persisted DB row, not from here. See `ActiveDelegationState`.
    pub active_delegations: BTreeMap<String, ActiveDelegationState>,

    /// Child connection ids of EVERY codeg delegation this connection has
    /// running, from `DelegationChildRunning`. Lifecycle accounting, unlike
    /// `active_delegations`, which only holds the ones bound to a card (a
    /// delegation whose parent tool call couldn't be identified runs under a
    /// synthetic id and never reaches it). The idle sweep spares a parent while
    /// one of these is still a live connection, because ending the parent
    /// cancels them (`cancel_by_parent`). On `to_snapshot()` too, so a client
    /// that attaches mid-delegation holds the same gate.
    pub delegated_children: BTreeSet<String>,

    /// Live user-feedback ("steering") notes for the current turn. Appended by
    /// `FeedbackSubmitted` (a user note while the agent works), flipped to
    /// `Delivered` by `FeedbackConsumed` (the agent read them via the
    /// `check_user_feedback` MCP tool), and cleared on the next turn's
    /// `UserMessage` (notes are turn-scoped steering, not durable history).
    /// Carried on `to_snapshot()` so a client attaching mid-turn renders the
    /// pending notes the one-shot `FeedbackSubmitted` event won't replay for it.
    /// Size is human-bounded (one entry per note the user types this turn).
    pub feedback: Vec<FeedbackItem>,

    /// This connection's answered permission requests, as records about their
    /// tool calls (`AcpEvent::ToolApproval`), oldest first, one per tool call.
    /// NOT turn-scoped: the transcript keeps drawing a call's approval after
    /// its turn ends, and a client attaching later has no other live source
    /// for the ones the lifecycle worker may not have stored yet. Carried on
    /// `to_snapshot()`; capped at [`MAX_TOOL_APPROVALS`], past which the
    /// `tool_approval` table serves the transcript on its own.
    pub tool_approvals: Vec<ToolApprovalInfo>,

    /// Launched-but-unresolved background tasks (async sub-agents + background
    /// shell tasks), mirrored from the transcript watcher's authoritative
    /// accounting via `AcpEvent::BackgroundActivity` (`apply_event` is the only
    /// writer). Drives `has_active_background_work()` — the idle-sweep
    /// exemption that keeps the agent CLI alive through a silent background
    /// build (killing the connection kills the CLI, and the background work
    /// dies with it). Carried on `to_snapshot()` so a client attaching
    /// mid-episode recovers the pending count without replaying events.
    pub background_outstanding: u32,
    /// The same tasks one by one (`BackgroundActivity::outstanding_tasks`), so
    /// a client attaching mid-episode can list WHICH background sub-agents
    /// still run, not just how many. `apply_event` is the only writer.
    pub background_outstanding_tasks: Vec<BackgroundOutstandingTask>,
    /// Instant of the most recent `BackgroundActivity` event, or of the last
    /// output the watcher saw a tracked task write. Bounds the sweep
    /// exemption: if the watcher stops reporting and the tasks stop writing
    /// (task died, bug) the exemption lapses after
    /// `background_keepalive_max_age()` instead of pinning the connection
    /// alive forever. Backend-internal; not serialized.
    pub background_activity_at: Option<DateTime<Utc>>,
    /// The last answer Claude Code wrote in a turn it started on its own (the
    /// follow-up to a `<task-notification>`), with when it was read. Those
    /// turns never reach the wire as a prompt's turn — no `TurnComplete`, no
    /// [`Self::last_assistant_text`] — and arrive only as the watcher's
    /// `BackgroundActivity` turns, so this is the one place an engine that
    /// waited them out can read what the agent finally said (see
    /// `acp::turn_end_hold`). `apply_event` is the only writer.
    /// Backend-internal; not serialized.
    pub last_background_reply: Option<(DateTime<Utc>, String)>,

    // ACP 协商出的能力
    pub modes: Option<SessionModeStateInfo>,
    pub current_mode: Option<String>,
    pub config_options: Option<Vec<SessionConfigOptionInfo>>,
    /// Grok only: per-model reasoning-effort specs, parsed from the top-level
    /// `models` of the session-establishment response (guaranteed on
    /// `session/new`; opportunistic on resume/fork) and refreshed by each model
    /// catalog broadcast (`_x.ai/models/update`). Grok never re-sends this on
    /// `set_model`, so it is cached here to rebuild the composer's effort
    /// selector for the target model on a mid-session model switch. `None` for
    /// non-Grok agents and when the response carried no `models` (flat fallback)
    /// and no broadcast has come in since. Backend-internal — not serialized.
    pub grok_model_specs: Option<std::collections::HashMap<String, GrokModelSpec>>,
    /// Grok only: the latest model catalog grok broadcast on
    /// `_x.ai/models/update` since the current session establishment began,
    /// for that establishment to fold into the picker it emits (see
    /// `dialect::grok::selectors::emit_grok_established_picker`).
    ///
    /// The broadcast names no session and can land at any point of an
    /// establishment, including after the handshake answered but before its
    /// picker went out — and the handshake itself may predate the catalog it
    /// brings. Every broadcast also goes straight into the picker already on
    /// screen, if any; this slot covers the one being built. Set by every
    /// broadcast, taken by the establishment's emit, and cleared when a fork
    /// sends `session/fork` — so a broadcast from before an establishment began
    /// can never overrule that establishment's fresher handshake.
    /// Backend-internal — not serialized.
    pub grok_catalog_broadcast: Option<GrokModelCatalog>,

    /// Kiro only: the reasoning-effort state from its latest
    /// `_kiro.dev/metadata` (which arrives on its own schedule — after
    /// `session/new`, and again after every model or effort change). Kept here
    /// so the effort selector can be built whether that notification lands
    /// before or after the session's selectors are first emitted. `None` =
    /// Kiro has said nothing yet. Backend-internal — not serialized.
    pub kiro_reasoning: Option<crate::acp::types::KiroReasoning>,

    /// TRAE CLI only: whether the session runs its model's max (long-context)
    /// backend variant, which the composer's Max Mode switch shows and which
    /// TRAE's `configOptions` do not carry (see
    /// `dialect::trae::TRAE_MAX_MODE_OPTION_ID`). Set by each establishment
    /// and each switch; cleared whenever the model in force has no such
    /// variant. Backend-internal — not serialized.
    pub trae_max_mode: bool,

    /// TRAE CLI only: the session-model ids the establishing answer lists in
    /// its legacy `models.availableModels` (`<model>/<effort>`,
    /// `<model>/max/<effort>`) — the only ids its `session/set_model` acts on:
    /// it answers any other with `{}` and changes nothing. Empty when the
    /// answer listed none. Backend-internal — not serialized.
    pub trae_session_model_ids: Vec<String>,

    /// Config-option values codeg asserted while establishing this session
    /// (`apply_preferred_session_options`) and the agent confirmed — the user's
    /// saved preferences on a connect, the parent's selectors on a fork.
    ///
    /// Kept only until the user's first prompt, to arbitrate ONE race: an agent
    /// may re-pin its own model AFTER answering our `set_config_option`, and the
    /// resulting `config_option_update` push is indistinguishable from the user
    /// picking that model themselves. Claude does exactly this on the resume
    /// that re-establishes a forked session — the push lands ~2ms after our
    /// apply and silently reverts it, and effort follows because a model switch
    /// re-scopes the effort option. Before the user has said anything, such a
    /// push can only be establishment noise, so the connection re-asserts once
    /// (see `take_asserted_config_drift`). Once a prompt is sent, every push is
    /// attributable to what the user asked for — `/model` typed in chat is one —
    /// so the map is cleared and the agent wins from then on.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub asserted_config_values: BTreeMap<String, String>,
    /// Each config option's value as the agent itself picked it for this
    /// session: the establishment's own answer (or the picker Grok's handshake
    /// yields), read BEFORE codeg replays any saved preference over it.
    /// Rewritten by every establishment, whether or not it had preferences to
    /// replay.
    ///
    /// Only the options probe reads it (`ConnectionManager::probe_agent_options`).
    /// The probe applies the caller's model so that options the agent derives
    /// from it — opencode re-lists `effort` per model — answer for that model.
    /// `config_options` then holds the caller's own model as the current one,
    /// while what the probe must report for an applied option is what it runs
    /// when left unset: the agent's default, kept here.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub agent_chosen_config_values: BTreeMap<String, String>,
    /// Config-option ids this launch pinned through the environment, which the
    /// agent will therefore refuse to change for as long as the process lives.
    ///
    /// Cline forced this. codeg pins the provider with `CLINE_PROVIDER` — the
    /// only way a bring-your-own provider clears cline's ACP auth gate — and
    /// cline then answers `set_config_option("provider", …)` with `Invalid
    /// params: Cannot change provider: CLINE_PROVIDER environment variable is
    /// set`. It keeps advertising the selector regardless, so without this the
    /// composer offers a dropdown whose every choice is an error, and a
    /// preference saved from one of those clicks is replayed — and fails —
    /// on every later connect.
    ///
    /// codeg is what disabled the control, so codeg is what withholds it: these
    /// ids are dropped from what the frontend is told about and skipped when
    /// saved preferences are replayed.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub env_pinned_config_option_ids: Vec<String>,
    /// The one provider this OpenCode launch may use, when its source is one
    /// (`acp::opencode_source`); every session it opens is checked against it.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub opencode_limit: Option<crate::acp::opencode_source::Limit>,
    /// The model provider this launch runs on, where its dialect checks each
    /// session against it: Kimi Code's and Cline's.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub launch_provider: Option<crate::acp::provider_binding::LaunchProvider>,
    /// The session goes on here after a last turn that went somewhere else: to
    /// another source, or where this one led then. A model it is still on may
    /// be one that only is there.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub from_elsewhere: bool,
    /// TRAE CLI only: whether this launch carries a personal access token
    /// (`acp::trae::pat_sign_in_requested`), so the handshake signs in with
    /// TRAE's PAT auth method before it opens a session. TRAE CLI does not
    /// read the token on its own. Always `false` for every other agent.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub trae_pat_sign_in: bool,
    /// 仅 Google Antigravity 使用：当用户在设置面板选择了非交互认证方式
    /// （`gemini-api-key` 或 `agent-platform`）时，在 `initialize` 之后、
    /// `session/new` 之前主动发送一次 ACP `authenticate`，避免 `agy acp`
    /// 因未设置 `acp-auth-state.json` 而返回 `-32000 Authentication required`
    /// 或继续沿用之前缓存的认证方式。
    ///
    /// 仅后端内部使用，不序列化。
    pub antigravity_auth_method: Option<&'static str>,
    /// The usage-limits report this Claude or Codex session's own rate-limit
    /// figures go to, and the login it started on
    /// (`usage_limits::claude_binding` / `codex_binding`). Set shortly after
    /// launch; `None` for any other agent, or one that runs on a key, a
    /// gateway or another provider. A hosted connection's names the report
    /// of its launch's `credential_binding`, for the composer only.
    pub usage_limits_binding: Option<crate::usage_limits::PassiveBinding>,
    pub prompt_capabilities: Option<PromptCapabilitiesInfo>,
    pub fork_supported: bool,
    /// Whether the agent offers `_session/rewind` (`AcpEvent::RewindSupported`).
    pub rewind_supported: bool,
    /// Whether a rewind can put the files back, too.
    pub rewind_files: bool,
    /// A rewound session waiting for the edited message that replaces what it
    /// cut (see `crate::acp::rewind::RewindHold`). While it holds, every other
    /// prompt, fork and rewind on this connection is turned away as busy.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub rewind_hold: Option<crate::acp::rewind::RewindHold>,
    /// A fork is on its way whose session may not be kept: until it is on the
    /// conversation, which session that is in is for the fork to write
    /// (`ConnectionManager::fork_session`), not for whoever sees one start.
    ///
    /// Backend-internal — not serialized, not carried on `to_snapshot()`.
    pub fork_writes_session: bool,
    pub available_commands: Vec<AvailableCommandInfo>,
    pub usage: Option<UsageInfo>,
    /// The follow-up prompt the agent last predicted (`AcpEvent::PromptSuggestion`),
    /// offered by the composer while it is empty. Cleared when a prompt starts,
    /// as the frontend reducer clears it, and when the connection moves to
    /// another session: it predicted what follows THAT session's last turn.
    /// Carried on `to_snapshot()` so a client attaching between turns offers it
    /// too.
    pub prompt_suggestion: Option<String>,
    /// Whether this connection's sessions ask the agent to predict the next
    /// prompt, which costs one request after every turn (see
    /// `connection::apply_prompt_suggestion_env_policy`).
    /// Fixed at creation by [`owner_composes_prompts`]. Backend-internal — not
    /// serialized, not carried on `to_snapshot()`.
    pub wants_prompt_suggestions: bool,
    /// Claude Code's Remote Control while it is on (`AcpEvent::RemoteControl`):
    /// the session can be continued from claude.ai/code or a phone. It lives
    /// in the agent CLI, so the idle sweeps leave the connection alone while
    /// this is set (`manager::sweep_idle`). Cleared when the connection moves
    /// to another session, since codeg closes the session a fork leaves and
    /// its CLI with it. Carried on `to_snapshot()`.
    pub remote_control: Option<RemoteControlInfo>,
    /// True once the agent's initial selectors handshake (modes +
    /// config_options) has finished and `SelectorsReady` has fired. Persisted
    /// on the snapshot so a frontend that reconnects after refresh can see
    /// "init complete" without waiting for an event that already fired.
    pub selectors_ready: bool,
    /// True while a session establishment is in progress and its selectors
    /// are not settled yet: from creation / every `SessionStarted` (new,
    /// resumed, loaded, forked session) until the following `SelectorsReady`.
    /// The conversation's stored selection is never written while this is set
    /// — that is exactly when the agent's pre-application defaults are
    /// visible (a resume emits `session.modes()` before replaying the stored
    /// selection; a fork emits the forked session's defaults before restoring
    /// the inherited ones). Backend-internal; not serialized.
    pub selectors_settling: bool,
    /// The conversation row this connection writes its selection to before
    /// the first prompt links it (`conversation_id` is only set by
    /// `ConversationLinked`): set by `acp_connect` for an existing
    /// conversation (`ConnectionManager::bind_selection_conversation`).
    /// Backend-internal; not serialized.
    pub selection_conversation_id: Option<i32>,
    /// The saved conversation this connection was opened for, and its folder,
    /// when its caller knew them (`SpawnSeed::conversation_id`): what the
    /// extensions' session events name until the first prompt links the row
    /// (`conversation_id`). Never a link; backend-internal; not serialized.
    pub opened_conversation_id: Option<i32>,
    /// See `opened_conversation_id`.
    pub opened_folder_id: Option<i32>,
    /// How often the connection was stopped (`ConnectionManager::cancel`,
    /// `stop_work`). A prompt whose extension admission began before a stop
    /// is void (extensions plan §7.1, §7.3: stopped while admitted, nothing
    /// goes out). Backend-internal; not serialized.
    pub admission_cancels: u64,
    /// Woken (`notify_waiters`) each time `admission_cancels` grows, so an
    /// admission still waiting for slow extension hooks ends at the stop
    /// instead of after the hooks. Backend-internal; not serialized.
    pub admission_stopped: Arc<tokio::sync::Notify>,
    /// A mode the user picked in a tab's composer that the tab applies at its
    /// next send (legacy-modes picks are deferred to send time), recorded so a
    /// close-and-reopen without sending keeps the pick. Never sent to the
    /// agent from here. Written only by `AcpEvent::ComposerModeChanged`;
    /// carried on `to_snapshot()`.
    pub composer_mode_id: Option<String>,
    /// Latched by the first EXPLICIT composer pick on this connection, never
    /// reset. A draft's one-time hand-over of its pick (and a reconnect's
    /// restore of the stored intent) applies only while this is false, so it
    /// can never overwrite a pick another surface already made.
    /// Backend-internal; not serialized.
    pub composer_mode_touched: bool,
    /// The mode the user last picked in Codeg for this session, on this
    /// connection or before it (`ConversationSelection::picked_mode`).
    /// Backend-internal; not serialized.
    pub picked_mode: Option<String>,
    /// Set by the connection's driver once its loop has ended, right before
    /// the final selection flush. From then on direct selection mutations
    /// (`acp_set_composer_mode`, `bind_selection_conversation`) are refused,
    /// so a pick is either in the flushed row or rejected, never accepted and
    /// lost. Backend-internal; not serialized.
    pub selection_finalized: bool,

    /// Most recent unresolved `AcpEvent::Error` payload. Cleared when a new
    /// prompt starts, matching the frontend reducer's live-event behavior. The
    /// probe path reads this after `wait_for_session_options` errors so it can
    /// fold the agent's own error message into the returned `AcpError` instead
    /// of surfacing a generic "connection not found" once the connection task
    /// has cleaned up its map entry.
    ///
    /// Exposed on `to_snapshot()` so clients that reconnect after missing the
    /// live `AcpEvent::Error` can still surface the latest agent failure.
    pub last_error: Option<SessionLastError>,

    /// Single-fire signal that fires when `SessionStarted` applies (i.e.
    /// `external_id` transitioned from None → Some), or, for a launch with an
    /// `opencode_limit` or a `launch_provider` and an agent that needs a model
    /// (`AcpDialect::needs_a_model`), at the `SelectorsReady` after it. `ConnectionManager::spawn_agent` holds the per-(agent, working_dir,
    /// session_id) dedup lock until this fires (or times out), so a concurrent
    /// acp_connect for the same logical session sees the populated
    /// `external_id` and reuses instead of spawning a duplicate. `Some`
    /// immediately after `install_session_started_signal()`; `take()`'d in
    /// `apply_event` as it fires; `None` thereafter (the signal is one-shot per
    /// connection). Lives only on the in-memory `SessionState`; not transmitted
    /// on the wire (`LiveSessionSnapshot` doesn't include it).
    pub session_started_tx: Option<tokio::sync::oneshot::Sender<()>>,

    /// See [`StartFailure`]; written only while `session_started_tx` is
    /// still there.
    pub start_failure: StartFailure,

    // 事件锚点
    /// The number of events applied: what the envelopes of the in-process
    /// readers carry. Clients count by [`Self::client_seq`].
    pub event_seq: u64,
    pub last_activity_at: DateTime<Utc>,

    /// Per-connection event broadcaster used by the WS attach protocol.
    /// New subscribers register receivers here while holding the SessionState
    /// read lock; `emit_with_state` broadcasts after releasing the write
    /// lock. Wrapped in `Arc` so subscriber tasks can hold a reference
    /// independent of the SessionState lock.
    pub event_stream: Arc<ConnectionEventStream>,

    /// Bounded ring buffer of recent envelopes (most-recent-last). Pushed
    /// by `emit_with_state` inside the write-lock critical section, kept in
    /// strict lockstep with `client_seq`. Read by attach handlers under the
    /// read lock to decide between sending a snapshot or a batched replay.
    /// See `event_stream` module for size limits.
    pub recent_events: RecentEventsBuffer,

    /// The stream and ring of the readers inside Codeg, who hear the events
    /// the clients don't get as well ([`only_in_process`]).
    in_process: Box<InProcessEvents>,

    /// Per-launch token registered with the delegation broker's
    /// `TokenRegistry` when `codeg-mcp` is injected at init.
    /// Revoked when the connection tears down so a leaked binary can't
    /// keep round-tripping after the parent session ends.
    pub delegation_token: Option<String>,

    /// Whether `delegate_to_agent` was exposed to THIS agent at launch (the
    /// `delegation` feature was on when its companion was injected). The sole
    /// gate on appending the `@agent` routing frame: an agent with no such tool
    /// would just be told to route through something it cannot call. Backend-only
    /// and fixed for the connection's lifetime.
    pub delegation_enabled: bool,

    /// Whether the `check_user_feedback` MCP tool was exposed to THIS agent at
    /// launch (the `feedback` feature was on when its companion was injected).
    /// Fixed for the connection's lifetime — tool exposure can't change after
    /// launch. The authoritative gate for both the submit path and the UI: a
    /// session started before the feature was enabled has no tool, so notes
    /// would strand; one started after has it. Carried on `to_snapshot()` so the
    /// frontend gates the feedback bar on the agent's actual capability, not the
    /// (possibly later-toggled) global setting.
    pub feedback_tool_available: bool,

    /// Whether `submit_result` was exposed to THIS agent at launch: the
    /// connection had a `cli_output_schema`, and its codeg-mcp was injected.
    /// Fixed for the connection's lifetime. Decides how the run's prompt says
    /// to hand the result in. Backend-only.
    pub result_tool_available: bool,

    /// Antigravity question ids (`interaction_<hex>`) whose answered card
    /// `try_bridge_antigravity_ask` has recorded. Antigravity closes each such
    /// id with a `tool_call_update` of its own ("Response received" /
    /// "Interaction cancelled") that would replace the card's answer, so the
    /// live loop drops that frame for an id in this set, removing the id as it
    /// does. A question left on the approval card, or abandoned before an
    /// answer, is never recorded, so its placeholder row still settles.
    /// Backend-only.
    pub antigravity_answered_interactions: BTreeSet<String>,

    /// Call ids of `agy acp` `ask_question` elicitations whose synthesized
    /// answered card has already been emitted via `handle_elicitation_request`.
    /// `agy acp` follows its RPC reply with trailing `tool_call_update` frames
    /// (`in_progress` and `completed`, with `rawOutput: null`) that would
    /// regress the card status or overwrite its trimmed input/output, so live
    /// updates for ids in this set are dropped until a terminal update
    /// (`Completed | Failed`), a fresh wire `SessionUpdate::ToolCall` for the
    /// same id, or turn end clears the id. Backend-only.
    pub antigravity_answered_elicitations: BTreeSet<String>,

    /// Whether the adapter on this connection is antigravity-acp, so that its
    /// `interaction_<hex>` questions are bridged into the question card
    /// (`connection::permissions::try_bridge_antigravity_ask`). Always true for the
    /// built-in Antigravity. A custom agent gets it at initialize only when
    /// the RUNNING adapter reports `agentInfo.name == "antigravity-acp"` (a
    /// second Antigravity account registered as a custom agent, say), because
    /// the id prefix alone says nothing about who minted it
    /// (`connection::handshake::speaks_antigravity_interactions`). Backend-only.
    pub antigravity_interactions: bool,
    /// Whether a declined bridged Antigravity question stops the turn: the
    /// running adapter reported 1.5.1 or later at initialize
    /// (`connection::handshake::antigravity_skip_cancels_turn`). Backend-only.
    pub antigravity_skip_cancels_turn: bool,
    /// Configured Gemini home for this launch's trajectory (backend only).
    pub antigravity_sessions_dir: Option<std::path::PathBuf>,
    /// Where the built-in Kimi Code of this launch keeps its sessions, read for
    /// what its turn end leaves out and for how far back a message is
    /// (`dialect::kimi_code`). Backend-only.
    pub kimi_sessions_dir: Option<std::path::PathBuf>,
    /// What Kimi Code answered codeg's own `/undo` so far, while that is out.
    /// Backend-only.
    pub kimi_undo_answer: Option<String>,
    /// A transiently unreadable task DB at the foreground boundary. Passive
    /// releases wait for the next successful read (bounded if the DB is lost).
    pub antigravity_reconcile_at: Option<DateTime<Utc>>,

    /// Native input protocol negotiated at initialize. Exposed to clients as a
    /// single capability. An extension that returns `startedNewTurn` loses it.
    pub native_steering: Option<NativeSteering>,

    /// What the RUNNING adapter said it is at initialize: `agentInfo`'s
    /// `(name, version)`, when it sent one: the fork check and the permission
    /// replies go by the version. Backend-only: not part of the client
    /// snapshot.
    pub agent_info: Option<(String, String)>,

    /// Which `session_info_update` meta key carries goal snapshots for this
    /// connection: `true` ⇒ the provider-neutral `_meta.goal` (adapter
    /// advertised the goal extension at initialize — claude-agent-acp 0.66+,
    /// codex-acp 1.2+, which dropped the legacy key in the same release),
    /// `false` ⇒ the legacy `_meta.codex.goal`. Pinned ONCE at initialize
    /// (`connection::ext::init_advertises_goal`) so a transitional adapter
    /// double-publishing a goal transition through both namespaces — even
    /// across separate updates — can never render two goal cards.
    /// Backend-internal routing only: not part of the client snapshot.
    pub neutral_goal_channel: bool,

    /// Goal-control request method for this connection. Defaults to codex's
    /// legacy bespoke `_codex/session/goal_control`; overwritten at
    /// initialize when the adapter advertises the provider-neutral goal
    /// extension's `controlMethod` (`_session/goal`, claude 0.66+/codex
    /// 1.2+). Both take the same `{sessionId, action}` params, so
    /// `send_goal_control` just uses whatever is stored here.
    /// Backend-internal: not part of the client snapshot.
    pub goal_control_method: String,

    /// The goal-control action vocabulary this connection's adapter offers —
    /// the advertised `_meta.goal.actions` when the neutral extension is
    /// present (claude: ["set","clear"] — NO pause; codex 1.2+: all four),
    /// else the legacy default ["pause","clear"] so an older codex keeps
    /// today's affordances. Carried on the snapshot: the goal card gates its
    /// Pause/Clear buttons on this list, so a claude session never offers a
    /// pause the adapter would reject.
    ///
    /// Whether the adapter's last goal snapshot left a run OPEN — i.e. the goal
    /// is `active` and driving work. Mirrored from the live goal state in
    /// `emit_conversation_update`; backend-internal, not on the client
    /// snapshot. An active goal keeps the connection busy between turns
    /// (`ConnectionManager`'s busy check).
    pub goal_active: bool,

    /// Until when the agent's process has to stay for the jobs the session
    /// scheduled (Claude's), which end with it; `None`: no job waits.
    /// Backend-internal, not on the client snapshot.
    pub waits_until: Option<DateTime<Utc>>,

    /// `None` means NOT YET KNOWN — the initialize response hasn't been
    /// applied. That state is real and observable: `spawn_agent` returns (and
    /// the frontend learns the connection id, then fetches this snapshot) while
    /// `initialize` is still in flight. Defaulting to the legacy pair at
    /// CONSTRUCTION would hand that early reader a plausible-looking
    /// `["pause","clear"]` it latches forever — which is exactly how a claude
    /// session ended up offering a Pause its adapter answers with
    /// `Invalid params: goal action must be "set" or "clear"`. The legacy
    /// fallback is therefore decided at INITIALIZE (see `acp::connection`), not
    /// here, so "unknown" and "legacy" stay distinguishable on the wire.
    pub goal_actions: Option<Vec<String>>,

    /// AIR typed session failures projected by `id` (see
    /// [`SessionFailureRecord`] for the wire contract). Entries are RETAINED
    /// for the connection's lifetime — resolved ones included — both because
    /// the protocol keeps resolved records as history and because each entry
    /// doubles as the per-id revision watermark: dropping an entry would let
    /// a delayed lower-revision upsert resurrect it. Carried on
    /// `to_snapshot()` (whole table, watermarks included) so a client
    /// attaching mid-session applies the same monotonic merge against
    /// subsequent live events. BTreeMap for a deterministic snapshot order.
    pub session_failures: BTreeMap<String, SessionFailureRecord>,

    /// AIR async tasks projected by task id (see [`AsyncTaskRecord`]) — the
    /// merged form of the deltas on `AcpEvent::AsyncTask`.
    ///
    /// Terminal rows are RETAINED for the connection's lifetime rather than
    /// dropped on their last state update. The adapter revises a task after it
    /// settles (a late `outputFilePath`, and a `task_notification` that corrects
    /// a best-effort `stopped` into the real `completed`/`failed`), so an
    /// evicted row would be re-created by its own correction — as a fresh
    /// "running" one, since `spawned` is what carries the identity. Presentation
    /// decides what to show; this table decides what is true. BTreeMap for a
    /// deterministic snapshot order.
    pub async_tasks: BTreeMap<String, AsyncTaskRecord>,

    /// When the last async-task delta of any kind landed. Bounds the keep-alive
    /// exemption in `has_active_background_work` exactly the way
    /// `background_activity_at` bounds the watcher's half — see
    /// [`Self::has_live_async_task`].
    pub async_task_activity_at: Option<DateTime<Utc>>,

    /// Concatenated text content of the just-completed turn's assistant
    /// message. Captured at TurnComplete (just before live_message is
    /// cleared) so the lifecycle subscriber can surface it as the
    /// `delegation_call_id`-bound child outcome. Cleared on the next prompt.
    pub last_assistant_text: Option<String>,

    /// When the last turn's `TurnComplete` was applied here — the moment
    /// [`Self::last_assistant_text`] was captured, so the two read together
    /// say which answer came when. Stamped here rather than where a consumer
    /// reads the event, which can lag the bus: an engine comparing this answer
    /// with [`Self::last_background_reply`] (see `acp::turn_end_hold`) needs
    /// both on the same clock. Backend-internal; not serialized.
    pub last_turn_completed_at: Option<DateTime<Utc>>,

    /// The just-completed turn's tool-call progress ([`Self::turn_progress`]),
    /// captured at TurnComplete beside `last_assistant_text` — by the time the
    /// delegation broker records a finished child's result, the turn's tool
    /// calls are already cleared. Backend-internal, like
    /// `last_assistant_text`.
    pub last_turn_progress: Option<DelegationProgress>,

    /// The just-completed turn's failure, in the agent's words: the
    /// `LiveMessage::turn_error` a terminal `SessionFailure` set while it ran,
    /// captured at TurnComplete beside `last_assistant_text`, or what the end
    /// itself says for one that named nothing. An adapter that
    /// reports a failed turn this way still ends it `end_turn` (claude-agent-acp
    /// for a used-up window, an overloaded API, and from 0.117.1 a 403), so the
    /// lifecycle subscriber reads this to resolve a delegation child as failed
    /// rather than as an empty success. Backend-internal, like
    /// `last_assistant_text`.
    pub last_turn_error: Option<String>,

    /// How the last prompt's turn ended, whatever the agent went on with by
    /// itself since. For whoever settles something on that end and may miss its
    /// event: a subscriber that lags drops events. Backend-internal.
    pub last_prompt_end: Option<PromptEnd>,

    /// What a terminal `SessionFailure` told during the turn under way says,
    /// blank when it names nothing. The turn's `TurnComplete` takes it along
    /// (`TurnComplete::failure`, filled in by `acp::emit`). Backend-internal.
    pub turn_failure: Option<String>,

    /// The in-flight user prompt for the current turn, captured from
    /// `AcpEvent::UserMessage` and cleared on `TurnComplete` (alongside
    /// `live_message`). Carried on `to_snapshot()` so a client attaching
    /// mid-turn renders the user turn even though no `UserMessage` event will
    /// replay for it. `None` outside an active turn.
    pub pending_user_message: Option<PendingUserMessage>,

    /// Backend wall-clock instant the in-flight turn started, captured alongside
    /// `pending_user_message` from `AcpEvent::UserMessage` and cleared on
    /// `TurnComplete`. The detail endpoint uses it to tell the in-flight prompt
    /// — persisted at/after this instant by the agent CLI, a local subprocess
    /// sharing this machine's clock — apart from a prior identical prompt
    /// persisted during an earlier turn (see `apply_in_flight_message_id`). Not
    /// serialized: backend-internal, like `turn_in_flight`. `None` outside an
    /// active turn.
    pub pending_user_message_started_at: Option<DateTime<Utc>>,

    /// True between a prompt being accepted (enqueued to the connection loop)
    /// and that turn completing. Set by the manager BEFORE the enqueue (so it
    /// is guaranteed set before the loop can dequeue) and cleared on
    /// `TurnComplete`. The manager rejects a second prompt with
    /// `AcpError::TurnInProgress` while this is set — otherwise the second
    /// `Prompt` would queue behind the active turn and be silently dropped by
    /// the loop's in-turn command handler (`_ => {}`), with the caller still
    /// seeing success. Not serialized: it is a connection-loop liveness flag,
    /// not part of the client-visible snapshot.
    pub turn_in_flight: bool,

    /// The cut-off mark (`conversation.cut_off_at`) the latest prompt took off
    /// its conversation, `None` when there was none. Written with
    /// `turn_in_flight`, by every prompt. It goes back when the agent refuses
    /// that prompt (`ConnectionManager::put_back_refused_cut_off`). Not
    /// serialized: backend-internal.
    pub cut_off_taken: Option<CutOff>,

    /// Whether the open turn is one the AGENT started on its own (Grok's
    /// follow-up to a background workflow, Codex's `/goal` continuation),
    /// which the idle loop renders as a turn so its content isn't dropped
    /// between turns. Such a turn never took
    /// the `turn_in_flight` gate, so its `TurnComplete` must leave the gate
    /// alone: a prompt the manager admitted while it ran owns it. Set only by
    /// [`Self::begin_agent_initiated_turn`]; cleared by `TurnComplete`. Not
    /// serialized: backend-internal, like `turn_in_flight`.
    pub agent_initiated_turn: bool,

    /// How many `TurnComplete`s this connection has applied — the turn's
    /// IDENTITY, paired with `turn_in_flight`. `turn_in_flight` alone only says
    /// "some turn is running"; a caller that admitted itself against turn N and
    /// then awaited something cannot tell, on waking, whether it is still
    /// looking at turn N or at an N+1 that started meanwhile. Comparing this
    /// counter answers that: it moves only when a turn ends, so it is stable
    /// for a turn's whole life and differs across turns.
    ///
    /// Incremented unconditionally next to the `turn_in_flight` clear below —
    /// `TurnComplete` has three emitters and a repeat can land on an already
    /// settled turn, so this is a monotonic marker, not an exact turn count.
    /// Only inequality is ever read. Not serialized: backend-internal, like
    /// `turn_in_flight`. Sole consumer today is
    /// `ConnectionManager::submit_feedback_native`, which re-checks it across
    /// attachment hydration so a steered note cannot ride into the next turn.
    pub turns_completed: u64,

    /// The turn (its `turns_completed`) the last
    /// [`crate::acp::connection::ConnectionCommand::CancelTurn`] actually
    /// stopped, written by the loop as it takes the command — before that
    /// turn's end is applied. A cancel dropped because its turn was already
    /// over never writes it, so a `cancelled` end matching it was that
    /// cancel's doing. Not serialized: backend-internal.
    pub cancel_applied_for_turn: Option<u64>,

    /// Auto-preview work scheduled by `apply_event` for the files the running
    /// turn's tool calls name (see `crate::agent_turn_files`). `apply_event`
    /// runs under the session lock and never touches the filesystem; the
    /// emitter (`emit_with_state_built`) drains this after applying and runs
    /// the jobs on a blocking thread. Bounded: a caller that applies events
    /// without draining (tests, side paths) cannot grow it.
    pub turn_file_jobs: Vec<crate::agent_turn_files::TurnFileJob>,

    /// Whether the most recently completed turn ended via a stop reason other
    /// than `"end_turn"` (cancelled, refusal, max_tokens, max_turn_requests,
    /// empty, unknown — the same "abnormal ending" bucket `acp::connection`
    /// already treats uniformly for cascade-cancelling child delegations). Set
    /// by `AcpEvent::TurnComplete`, alongside `pending_user_message`/
    /// `turn_in_flight` clearing. The transcript watcher reads this at the
    /// Prompting→Connected falling edge: an abnormal ending means the turn's
    /// content never reached the wire (the ACP call was torn down before a
    /// held sub-agent's real completion), so `current_turn_launched_ids`
    /// must release immediately instead of waiting for the next turn — that
    /// content has nowhere else to render. Not serialized: backend-internal,
    /// like `turn_in_flight`.
    pub last_turn_ended_abnormally: bool,

    /// True when the agent's effective settings changed after this connection
    /// was spawned — the running process is still on its launch-time config and
    /// needs a restart to pick up the change. Set/cleared by
    /// `AcpEvent::SessionConfigStale` (emitted from
    /// `ConnectionManager::refresh_connection_staleness` after a settings save).
    /// Carried on `to_snapshot()` so a client attaching via the snapshot path
    /// (web reconnect, window refresh, a newly-tiled panel) sees the staleness
    /// the transient event won't replay for it.
    pub config_stale: bool,
    /// Which settings surface drifted, for the banner's wording. `Some` iff
    /// `config_stale`; reset to `None` when staleness clears.
    pub config_stale_kind: Option<ConfigStaleKind>,

    /// Last live ACP session title we actually emitted on this connection.
    /// Used to skip identical `session_info_update.title` repeats (CodeBuddy
    /// resends its fallback after every turn with no last-sent guard).
    /// Backend-internal: not on the client snapshot. Cleared on
    /// `ConversationLinked` so a title dropped while the row was still
    /// unbound can be accepted on the next send.
    pub last_native_title: Option<String>,

    /// The headless `codeg-cli` run this connection belongs to — its root
    /// connection, or a delegation child that inherited the tag when it was
    /// spawned. `None` for every other connection. Never on the snapshot.
    pub cli_run: Option<crate::cli_run::CliRunTag>,

    /// The `--output-schema` of the run whose ROOT connection this is: what
    /// codeg-mcp's `submit_result` takes, and what the agent handed in. In
    /// place from the moment the connection exists (`RootSeed`), so the
    /// companion it is given carries the tool; a delegated child never has
    /// one. Never on the snapshot.
    pub cli_output_schema: Option<Arc<crate::cli_run::OutputSchema>>,

    /// The personal agent's own connection: given the personal-agent tool
    /// group and never the delegation or board-authoring ones. Set from the
    /// spawn seed before anything can read it, never inherited by a
    /// delegation child. Never on the snapshot.
    pub personal_agent: bool,

    /// The personal agent's replies, built from the events of the prompts its
    /// engine tagged (see [`crate::acp::reply_turn`]). Opened when such a
    /// prompt starts, fed by [`Self::apply_event`] under the write lock,
    /// released by the engine. Never on the snapshot.
    pub reply_turns: crate::acp::reply_turn::ReplyTurns,

    /// Which writer owns the conversation-status write of a `TurnComplete`,
    /// keyed by that event's envelope `seq`. See [`Self::claim_turn_status`].
    pub turn_status_claim: Option<(u64, TurnStatusWriter)>,

    /// Held over a write of the conversation row's status at either end of a
    /// turn or its stop, together with the word of it to the clients. So the end
    /// of one turn, whose write may be tried again, never lands on the next
    /// one's `in_progress`. Not to be waited for with this state locked.
    pub row_status_write: Arc<tokio::sync::Mutex<()>>,

    /// `turns_completed` when the prompt that has the row's status took it
    /// ([`Self::take_row_status`]); `None` once that prompt's turn has ended.
    pub row_prompt: Option<u64>,

    /// The event up to which the turns that ended are older than what the row
    /// says: the prompt that has its status or had it last, or a stop
    /// ([`Self::stop_row_status`]).
    row_taken_at: Option<u64>,

    /// Extension instructions (extensions plan §7.2, deltas D69) for an agent
    /// that does not take `systemPrompt`: one extension-context frame per
    /// extension, waiting for the first prompt that actually goes out, which
    /// takes them (`ext_launch::take_pending_instructions`) and puts them back
    /// if it is never written. Filled by the handshake and by a fork's own
    /// `session.open.before`; a steer never takes them. Empty while
    /// extensions are off. Never on the snapshot.
    pub pending_extension_instructions: Vec<crate::acp::types::PromptInputBlock>,

    /// Whether the agent advertised `sessionCapabilities.systemPrompt` in its
    /// `initialize` answer: a fork's own instructions go the same way the
    /// launch's went. Set by the handshake. Never on the snapshot.
    pub ext_system_prompt_supported: bool,

    /// The order and cancellation of the host-tool calls an extension's
    /// `hostTool.before` hook sees on this connection
    /// ([`crate::acp::ext_host_tool::HostToolQueue`]): the conversation
    /// loop's cancel paths cancel the calls still waiting. Unused while
    /// extensions are off. Never on the snapshot.
    pub ext_host_tools: crate::acp::ext_host_tool::HostToolQueue,

    /// What publishes this session's transcript from its events
    /// ([`crate::acp::mirror`]). `None` on a hosted connection, whose driver
    /// publishes it. Never on the snapshot.
    pub(crate) mirror: Option<Arc<crate::acp::mirror::Mirror>>,
}

/// The two writers of a `TurnComplete`'s conversation status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStatusWriter {
    /// The lifecycle worker, which writes it for every connection.
    Lifecycle,
    /// A CLI run's fallback, for a turn the worker never got (bus lag).
    CliFallback,
}

/// Whether an event is for Codeg's own readers only (the state, the
/// `InternalEventBus`, [`SessionState::in_process_stream`]) because the
/// clients have what it says from the published transcript: the messages, the
/// tool calls and the requests of a turn. They see neither the event nor a gap
/// in their sequence; every other event reaches them too, on a hosted
/// connection and an ACP one alike. A retry that has no message and only takes
/// words of the reply back is one the transcript tells by the items it drops.
pub(crate) fn only_in_process(event: &AcpEvent) -> bool {
    if let AcpEvent::TurnRetrying {
        message,
        echoed_in_reply: true,
        ..
    } = event
    {
        return message.is_empty();
    }
    matches!(
        event,
        AcpEvent::ContentDelta { .. }
            | AcpEvent::Thinking { .. }
            | AcpEvent::ToolCall { .. }
            | AcpEvent::ToolCallUpdate { .. }
            | AcpEvent::PlanUpdate { .. }
            | AcpEvent::PermissionRequest { .. }
            | AcpEvent::PermissionQueueDepth { .. }
            | AcpEvent::PermissionResolved { .. }
            | AcpEvent::QuestionRequest { .. }
            | AcpEvent::QuestionResolved { .. }
            | AcpEvent::PlanApprovalRequest { .. }
            | AcpEvent::PlanApprovalResolved { .. }
            | AcpEvent::AskForwarded { .. }
            | AcpEvent::BackgroundTaskProgress { .. }
            | AcpEvent::NativeSessionTitle { .. }
            | AcpEvent::TranscriptRolledOver { .. }
    )
}

/// What a connection keeps for its in-process readers, who hear every event
/// ([`only_in_process`]).
#[derive(Debug)]
struct InProcessEvents {
    stream: Arc<ConnectionEventStream>,
    recent: RecentEventsBuffer,
    /// How many of the events counted by `event_seq` the clients never got.
    hidden: u64,
}

/// The end of a prompt's turn, as its `TurnComplete` told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEnd {
    /// That event's envelope `seq`.
    pub seq: u64,
    pub stop_reason: String,
    /// What the turn failed on, when it said so (`TurnComplete::failure`).
    pub failure: Option<String>,
    /// [`SessionState::last_turn_error`] then.
    pub error: Option<String>,
    /// [`SessionState::last_assistant_text`] then.
    pub reply: Option<String>,
}

/// An event as each audience gets it.
pub(super) struct Numbered {
    pub in_process: Arc<EventEnvelope>,
    /// `None` for an event the clients don't get.
    pub client: Option<Arc<EventEnvelope>>,
    /// How many events the clients' ring let go of for it.
    pub evicted: usize,
}

impl SessionState {
    /// Claim the conversation-status write of the `TurnComplete` at `seq` for
    /// `writer`. `true` when `writer` owns it — newly, or already (a retry of
    /// its own write runs again with the same envelope); `false` when the other
    /// writer claimed it first, which then skips the write entirely. So a
    /// fallback write can never be overwritten by a lifecycle write that
    /// arrives late, and neither writer is ever stopped from retrying its own.
    /// Nobody owns it once a later prompt took the row
    /// ([`Self::take_row_status`]) or a later stop is what it says
    /// ([`Self::stop_row_status`]).
    pub fn claim_turn_status(&mut self, seq: u64, writer: TurnStatusWriter) -> bool {
        if self.row_taken_at.is_some_and(|taken| seq <= taken) {
            return false;
        }
        match self.turn_status_claim {
            Some((claimed, owner)) if claimed == seq => owner == writer,
            _ => {
                self.turn_status_claim = Some((seq, writer));
                true
            }
        }
    }

    /// Give up `writer`'s claim on the `TurnComplete` at `seq`, its write
    /// having failed for good: the other writer may still make it.
    pub fn release_turn_status(&mut self, seq: u64, writer: TurnStatusWriter) {
        if self.turn_status_claim == Some((seq, writer)) {
            self.turn_status_claim = None;
        }
    }

    /// The row says `in_progress` for a prompt about to be sent, when
    /// `turns_completed` turns were over: from here on its status is that
    /// prompt's. Under [`Self::row_status_write`].
    pub fn take_row_status(&mut self, turns_completed: u64) {
        self.row_prompt = Some(turns_completed);
        self.row_taken_at = Some(self.event_seq);
    }

    /// The row says `cancelled` for a turn the agent had begun by itself: the
    /// turns that ended before are history, though the write of one may still
    /// be behind. Under [`Self::row_status_write`].
    pub fn stop_row_status(&mut self) {
        self.row_taken_at = Some(self.event_seq);
    }

    pub fn new(
        connection_id: String,
        agent_type: AgentType,
        working_dir: Option<PathBuf>,
        owner_window_label: String,
        folder_id: Option<i32>,
    ) -> Self {
        let wants_prompt_suggestions = owner_composes_prompts(&owner_window_label);
        Self {
            connection_id,
            conversation_id: None,
            external_id: None,
            external_id_changed_at: None,
            agent_type,
            standard: Default::default(),
            working_dir,
            owner_window_label,
            folder_id,
            status: ConnectionStatus::Connecting,
            live_message: None,
            active_tool_calls: BTreeMap::new(),
            qoder_ask_replies: BTreeMap::new(),
            permission_matched_calls: BTreeSet::new(),
            pending_permission: None,
            pending_question: None,
            pending_plan_approval: None,
            ask_delegate: None,
            active_delegations: BTreeMap::new(),
            delegated_children: BTreeSet::new(),
            feedback: Vec::new(),
            tool_approvals: Vec::new(),
            background_outstanding: 0,
            background_outstanding_tasks: Vec::new(),
            background_activity_at: None,
            last_background_reply: None,
            modes: None,
            current_mode: None,
            config_options: None,
            grok_model_specs: None,
            grok_catalog_broadcast: None,
            kiro_reasoning: None,
            trae_max_mode: false,
            trae_session_model_ids: Vec::new(),
            asserted_config_values: BTreeMap::new(),
            agent_chosen_config_values: BTreeMap::new(),
            env_pinned_config_option_ids: Vec::new(),
            opencode_limit: None,
            launch_provider: None,
            from_elsewhere: false,
            trae_pat_sign_in: false,
            antigravity_auth_method: None,
            usage_limits_binding: None,
            prompt_capabilities: None,
            fork_supported: false,
            rewind_supported: false,
            rewind_files: false,
            rewind_hold: None,
            fork_writes_session: false,
            available_commands: Vec::new(),
            usage: None,
            prompt_suggestion: None,
            wants_prompt_suggestions,
            remote_control: None,
            selectors_ready: false,
            selectors_settling: true,
            selection_conversation_id: None,
            opened_conversation_id: None,
            opened_folder_id: None,
            admission_cancels: 0,
            admission_stopped: Arc::new(tokio::sync::Notify::new()),
            composer_mode_id: None,
            composer_mode_touched: false,
            picked_mode: None,
            selection_finalized: false,
            last_error: None,
            session_started_tx: None,
            start_failure: StartFailure::default(),
            event_seq: 0,
            last_activity_at: Utc::now(),
            event_stream: Arc::new(ConnectionEventStream::new()),
            recent_events: RecentEventsBuffer::new(),
            in_process: Box::new(InProcessEvents {
                stream: Arc::new(ConnectionEventStream::new()),
                recent: RecentEventsBuffer::new(),
                hidden: 0,
            }),
            delegation_token: None,
            delegation_enabled: false,
            feedback_tool_available: false,
            result_tool_available: false,
            antigravity_answered_interactions: BTreeSet::new(),
            antigravity_answered_elicitations: BTreeSet::new(),
            antigravity_interactions: agent_type == AgentType::Antigravity,
            antigravity_skip_cancels_turn: false,
            antigravity_sessions_dir: None,
            kimi_sessions_dir: None,
            kimi_undo_answer: None,
            antigravity_reconcile_at: None,
            native_steering: None,
            agent_info: None,
            neutral_goal_channel: false,
            goal_control_method: crate::acp::codex_goal::LEGACY_GOAL_CONTROL_METHOD.to_string(),
            goal_actions: None,
            goal_active: false,
            waits_until: None,
            session_failures: BTreeMap::new(),
            async_tasks: BTreeMap::new(),
            async_task_activity_at: None,
            last_assistant_text: None,
            last_turn_completed_at: None,
            last_turn_progress: None,
            last_turn_error: None,
            last_prompt_end: None,
            turn_failure: None,
            pending_user_message: None,
            pending_user_message_started_at: None,
            turn_in_flight: false,
            cut_off_taken: None,
            agent_initiated_turn: false,
            turns_completed: 0,
            row_status_write: Arc::new(tokio::sync::Mutex::new(())),
            row_prompt: None,
            row_taken_at: None,
            cancel_applied_for_turn: None,
            turn_file_jobs: Vec::new(),
            last_turn_ended_abnormally: false,
            config_stale: false,
            config_stale_kind: None,
            last_native_title: None,
            cli_run: None,
            cli_output_schema: None,
            personal_agent: false,
            reply_turns: Default::default(),
            turn_status_claim: None,
            pending_extension_instructions: Vec::new(),
            ext_system_prompt_supported: false,
            ext_host_tools: Default::default(),
            mirror: None,
        }
    }

    /// The conversation the session belongs to: the one it is linked to, or
    /// until its first prompt links it, the one it was opened for.
    pub(crate) fn known_conversation_id(&self) -> Option<i32> {
        self.conversation_id
            .or(self.opened_conversation_id)
            .or(self.selection_conversation_id)
    }

    /// Clone the broadcaster handle so attach handlers and subscriber tasks
    /// can hold an independent reference. Cheap (Arc clone).
    pub fn event_stream(&self) -> Arc<ConnectionEventStream> {
        Arc::clone(&self.event_stream)
    }

    /// Return events buffered after `since_seq`, or `None` if the cursor is
    /// older than what the ring buffer holds (caller must fall back to a
    /// snapshot). See `RecentEventsBuffer::range_after`.
    pub fn recent_events_after(&self, since_seq: u64) -> Option<Vec<Arc<EventEnvelope>>> {
        self.recent_events.range_after(since_seq)
    }

    /// What is still buffered after `since_seq`, even across a gap.
    pub fn recent_events_retained_after(&self, since_seq: u64) -> Vec<Arc<EventEnvelope>> {
        self.recent_events.retained_after(since_seq)
    }

    /// Push an envelope into the ring buffer. Must be called under the
    /// write lock from `emit_with_state`, immediately after `event_seq`
    /// is incremented, so the buffer's tail seq matches `client_seq`.
    ///
    /// Returns the eviction count (events dropped from the buffer's head to
    /// stay within count/byte caps, plus any wholesale clear triggered by an
    /// oversized event). Caller propagates this into the
    /// `EventBusMetrics::ring_buffer_evict_count` counter.
    #[must_use = "evicted count feeds the ring_buffer_evict_count metric"]
    pub fn push_recent_event(&mut self, envelope: Arc<EventEnvelope>) -> usize {
        self.recent_events.push(envelope)
    }

    /// The sequence number of the last event the clients got: the count they
    /// attach, replay and take a snapshot by.
    pub fn client_seq(&self) -> u64 {
        self.event_seq.saturating_sub(self.in_process.hidden)
    }

    /// Every event of the connection, for a reader inside Codeg.
    pub fn in_process_stream(&self) -> Arc<ConnectionEventStream> {
        Arc::clone(&self.in_process.stream)
    }

    /// [`Self::recent_events_after`] for a reader of
    /// [`Self::in_process_stream`].
    pub fn in_process_events_after(&self, since_seq: u64) -> Option<Vec<Arc<EventEnvelope>>> {
        self.in_process.recent.range_after(since_seq)
    }

    /// [`Self::recent_events_retained_after`] for a reader of
    /// [`Self::in_process_stream`].
    pub fn in_process_events_retained_after(&self, since_seq: u64) -> Vec<Arc<EventEnvelope>> {
        self.in_process.recent.retained_after(since_seq)
    }

    /// Number the event just applied and keep it for replay. Under the write
    /// lock that applied it.
    pub(super) fn number_event(&mut self, payload: AcpEvent) -> Numbered {
        let hidden = only_in_process(&payload);
        self.event_seq += 1;
        self.in_process.hidden += u64::from(hidden);
        let in_process = Arc::new(EventEnvelope {
            seq: self.event_seq,
            connection_id: self.connection_id.clone(),
            payload,
        });
        // The metric counts what a client's replay may miss.
        let _ = self.in_process.recent.push(Arc::clone(&in_process));
        if hidden {
            return Numbered {
                in_process,
                client: None,
                evicted: 0,
            };
        }
        let client_seq = self.client_seq();
        let client = if client_seq == in_process.seq {
            Arc::clone(&in_process)
        } else {
            Arc::new(EventEnvelope {
                seq: client_seq,
                ..EventEnvelope::clone(&in_process)
            })
        };
        let evicted = self.push_recent_event(Arc::clone(&client));
        Numbered {
            in_process,
            client: Some(client),
            evicted,
        }
    }

    /// Install a one-shot signal that fires when `SessionStarted` applies.
    /// Returns the receiver; caller (typically `spawn_agent_connection`)
    /// passes it back to the dedup waiter in `spawn_agent`. Calling this
    /// more than once on the same state replaces the previous sender,
    /// silently dropping it — the contract is "exactly one install per
    /// connection lifetime" and that's what `spawn_agent_connection` does.
    pub fn install_session_started_signal(&mut self) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.session_started_tx = Some(tx);
        rx
    }

    /// Claim the next turn for one the agent is starting on its own, unless a
    /// prompt the manager admitted already owns it. On `true` the caller
    /// announces the turn (`StatusChanged(Prompting)`); on `false` the admitted
    /// prompt is about to start and the agent's output streams into it.
    ///
    /// Decided under the same lock as the manager's admission check, so the two
    /// can never both own a turn: a prompt admitted AFTER the claim keeps its
    /// gate through the agent turn's `TurnComplete` (see
    /// [`Self::agent_initiated_turn`]).
    ///
    /// The turn starts from an empty live message, as the frontend's does at
    /// `Prompting`: whatever sits in `live_message` now arrived between turns
    /// (a late frame of the turn before), which no client rendered, and would
    /// otherwise open this turn's snapshot and its captured result.
    pub fn begin_agent_initiated_turn(&mut self) -> bool {
        if self.turn_in_flight {
            return false;
        }
        self.agent_initiated_turn = true;
        self.live_message = None;
        self.active_tool_calls.clear();
        self.qoder_ask_replies.clear();
        self.antigravity_answered_elicitations.clear();
        self.permission_matched_calls.clear();
        true
    }
}

/// Whether someone types the prompts of a connection with this owner label, so
/// that a predicted follow-up prompt has a composer to appear in.
///
/// Not for the owners codeg drives without one: an automation run (owner
/// `"automation"`, see `automation::engine`), a chat-channel bot (owners
/// `"chat_channel:<channel>:<sender>…"`, see
/// `chat_channel::session_commands::owner_label_for`) and a `codeg-cli` run
/// (owner [`CLI_OWNER_LABEL`](crate::cli_run::CLI_OWNER_LABEL)), whose
/// prompts arrive from a schedule, a messaging app or a command line — and a
/// `codeg-cli` run lets its connection go as soon as its one turn has ended.
/// Nor a one-shot generation (owner
/// [`OWNER_LABEL`](crate::acp::one_shot::OWNER_LABEL)), which has no
/// conversation to continue at all. Nor the personal agent and the work it
/// dispatches ([`crate::personal_agent::ownership::is_personal_agent_owner`]): codeg's
/// own engine writes their prompts.
/// For them a prediction would only be paid for.
/// Everything else is a person's window, a work task (its session takes
/// follow-ups once the task stops), or a delegated child (which inherits its
/// parent's label, and whose session the user can open and continue).
pub fn owner_composes_prompts(owner_window_label: &str) -> bool {
    owner_window_label != "automation"
        && !crate::personal_agent::ownership::is_personal_agent_owner(owner_window_label)
        && owner_window_label != crate::cli_run::CLI_OWNER_LABEL
        && !crate::acp::one_shot::is_one_shot_owner(owner_window_label)
        && !owner_window_label.starts_with("chat_channel:")
}

/// Byte budget for the bulky tool-call payload one snapshot or older page of
/// the [`Transcript`] may carry (see its module docs).
///
/// 2 MiB leaves the newest ~150 finished calls of a typical read/edit/grep turn
/// intact (and, at the 64 KiB per-call ceiling `MAX_SINGLE_EMIT_BYTES` imposes,
/// at least the newest 32 in the worst case) — far more than a client attaching
/// mid-turn has on screen — while holding the #380 session's snapshot at ~2.6 MB
/// instead of 24 MB.
///
/// A ceiling on what is DROPPABLE, not a hard cap on the message: in-flight
/// calls and every call's image data are counted against it but never trimmed
/// by it, so a turn holding more of those than the budget ships more than the
/// budget. That is the same size it ships today.
const MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// How many approval records [`SessionState::tool_approvals`] keeps. A record
/// is a few hundred bytes, and a connection that has answered more than this
/// many permission requests has long had the older ones stored, so the cap
/// only bounds the snapshot of a very long-lived connection.
const MAX_TOOL_APPROVALS: usize = 256;

/// Permission 事件的 `tool_call` 字段是 ACP 的 ToolCall JSON。提取 id 用作
/// `PendingPermissionState.tool_call_id`——快查路径（match by id 时不必每次重
/// 解析整个 tool_call value）。完整 tool_call value 由调用方另行保留，前端
/// 依赖它做 diff / 命令 / plan 渲染。同时兼容 camelCase / snake_case。
pub fn extract_tool_call_id(tool_call: &serde_json::Value) -> String {
    tool_call
        .as_object()
        .and_then(|o| {
            o.get("toolCallId")
                .or_else(|| o.get("tool_call_id"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("")
        .to_string()
}

/// The session mode an agent's mode selector (a `select` config option under
/// the `mode` category or id) currently holds — only when it names one of the
/// session's own modes. Grok publishes reasoning effort under `category:"mode"`
/// too, and its values are no mode of the session, so it never moves one.
pub fn mode_option_value(
    config_options: &[SessionConfigOptionInfo],
    modes: &SessionModeStateInfo,
) -> Option<String> {
    config_options
        .iter()
        .filter(|o| is_mode_option(o))
        .find_map(|o| match &o.kind {
            SessionConfigKindInfo::Select(sel)
                if modes
                    .available_modes
                    .iter()
                    .any(|m| m.id == sel.current_value) =>
            {
                Some(sel.current_value.clone())
            }
            _ => None,
        })
}

/// Whether an option is an agent's mode selector by its signals alone: a
/// `select` under the `mode` category or id. Callers still check its value
/// against the session's modes.
fn is_mode_option(option: &SessionConfigOptionInfo) -> bool {
    option.category.as_deref() == Some("mode") || option.id == "mode"
}

/// Point every mode selector that lists `mode_id` among its rows at it. One
/// that does not list it (Grok's effort under `category:"mode"`) is left alone.
fn point_mode_options_at(options: &mut [SessionConfigOptionInfo], mode_id: &str) {
    for option in options.iter_mut().filter(|o| is_mode_option(o)) {
        let SessionConfigKindInfo::Select(sel) = &mut option.kind else {
            continue;
        };
        let listed = sel.options.iter().any(|o| o.value == mode_id)
            || sel
                .groups
                .iter()
                .any(|g| g.options.iter().any(|o| o.value == mode_id));
        if listed {
            sel.current_value = mode_id.to_string();
        }
    }
}
