//! [`LiveSessionSnapshot`]: what a client attaching to a live ACP connection
//! reads beside the published transcript.

use serde::{Deserialize, Serialize};

use crate::acp::feedback::FeedbackItem;
use crate::acp::types::{
    AsyncTaskRecord, AvailableCommandInfo, BackgroundOutstandingTask, ConfigStaleKind,
    ConnectionStatus, PromptCapabilitiesInfo, RemoteControlInfo, SessionConfigOptionInfo,
    SessionFailureRecord, SessionModeStateInfo, ToolApprovalInfo,
};

use super::{
    ActiveDelegationState, PendingUserMessage, SessionLastError, SessionState, UsageInfo,
};

impl SessionState {
    /// 拷贝出对外可见的 wire-friendly snapshot。Phase 2 snapshot 端点直接调用此方法。
    ///
    /// The turn's messages, tool calls and open requests are not in it: a
    /// client reads those from the published transcript
    /// (`commands::transcript`), like the events of [`only_in_process`](super::only_in_process)
    /// it is not sent.
    pub fn to_snapshot(&self) -> LiveSessionSnapshot {
        LiveSessionSnapshot {
            connection_id: self.connection_id.clone(),
            conversation_id: self.conversation_id,
            folder_id: self.folder_id,
            status: self.status.clone(),
            external_id: self.external_id.clone(),
            ask_delegate: self.ask_delegate,
            pending_user_message: self.pending_user_message.clone(),
            active_delegations: self.active_delegations.values().cloned().collect(),
            delegated_children: self.delegated_children.iter().cloned().collect(),
            feedback: self.feedback.clone(),
            tool_approvals: self.tool_approvals.clone(),
            background_outstanding: self.background_outstanding,
            background_outstanding_tasks: self.background_outstanding_tasks.clone(),
            feedback_tool_available: self.feedback_tool_available,
            native_steering_available: self.native_steering.is_some(),
            modes: self.modes.clone(),
            current_mode: self.current_mode.clone(),
            config_options: self.config_options.clone(),
            prompt_capabilities: self.prompt_capabilities.clone(),
            usage: self.usage.clone(),
            prompt_suggestion: self.prompt_suggestion.clone(),
            remote_control: self.remote_control.clone(),
            fork_supported: self.fork_supported,
            rewind_supported: self.rewind_supported,
            rewind_files: self.rewind_files,
            usage_report_id: self
                .usage_limits_binding
                .as_ref()
                .map(|binding| binding.report_id.clone()),
            available_commands: self.available_commands.clone(),
            selectors_ready: self.selectors_ready,
            composer_mode_id: self.composer_mode_id.clone(),
            config_stale: self.config_stale,
            config_stale_kind: self.config_stale_kind,
            last_error: self.last_error.clone(),
            session_failures: self.session_failures.values().cloned().collect(),
            async_tasks: self.async_tasks.values().cloned().collect(),
            goal_actions: self.goal_actions.clone(),
            event_seq: self.client_seq(),
        }
    }
}

/// `to_snapshot()` 的输出——前端可消费的 wire shape。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSessionSnapshot {
    pub connection_id: String,
    pub conversation_id: Option<i32>,
    pub folder_id: Option<i32>,
    pub status: ConnectionStatus,
    pub external_id: Option<String>,
    /// See `SessionState.ask_delegate`; off the wire when nobody answers for
    /// the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_delegate: Option<crate::acp::types::AskDelegate>,
    /// The in-flight user prompt for the current turn (see
    /// `SessionState.pending_user_message`). `#[serde(default)]` so older
    /// payloads still deserialize; `skip_serializing_if` so the no-pending case
    /// keeps the wire shape byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_user_message: Option<PendingUserMessage>,
    /// Running sub-agent delegations recoverable from the snapshot (see
    /// `SessionState.active_delegations`). `#[serde(default)]` so older server
    /// payloads without this field still deserialize; `skip_serializing_if` so
    /// the common no-delegation case keeps the wire shape byte-identical and
    /// doesn't bloat every snapshot with an empty array.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_delegations: Vec<ActiveDelegationState>,
    /// Every running delegation's child connection id (see
    /// `SessionState.delegated_children`), so a client attaching mid-delegation
    /// keeps the parent alive like one that saw it start. Absent when empty and
    /// on older servers, like `active_delegations`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegated_children: Vec<String>,
    /// Live user-feedback notes for the current turn (see `SessionState.feedback`).
    /// `#[serde(default)]` so older server payloads without this field still
    /// deserialize; `skip_serializing_if` keeps the common empty case off the
    /// wire so every snapshot stays byte-identical with the pre-feature shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feedback: Vec<FeedbackItem>,
    /// The connection's recent approval records (see
    /// `SessionState.tool_approvals`). Same `default` / `skip_serializing_if`
    /// treatment as `feedback`: absent from older payloads, and off the wire
    /// for a connection that has answered nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_approvals: Vec<ToolApprovalInfo>,
    /// Launched-but-unresolved background tasks (see
    /// `SessionState.background_outstanding`) — lets a client attaching
    /// mid-episode (web reconnect, new window) recover the pending count the
    /// one-shot `BackgroundActivity` events won't replay for it. `#[serde(
    /// default)]` so older payloads deserialize to `0`; skipped when `0` so the
    /// common no-background case keeps the wire shape byte-identical.
    #[serde(default, skip_serializing_if = "u32_is_zero")]
    pub background_outstanding: u32,
    /// Those tasks one by one (see `SessionState.background_outstanding_tasks`).
    /// Same `default` / skip-when-empty treatment as the count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_outstanding_tasks: Vec<BackgroundOutstandingTask>,
    /// Whether this agent has the `check_user_feedback` tool (see
    /// `SessionState.feedback_tool_available`). `#[serde(default)]` so older
    /// payloads deserialize to `false`; the frontend gates the feedback bar on
    /// it. Always serialized (a plain bool) so the frontend can rely on it.
    #[serde(default)]
    pub feedback_tool_available: bool,
    /// Whether feedback notes can be sent directly into the running turn
    /// (see `SessionState.native_steering`). `#[serde(default)]` so
    /// older payloads deserialize to `false`; always serialized (plain bool)
    /// like `feedback_tool_available` so the frontend can rely on it.
    #[serde(default)]
    pub native_steering_available: bool,
    pub modes: Option<SessionModeStateInfo>,
    pub current_mode: Option<String>,
    pub config_options: Option<Vec<SessionConfigOptionInfo>>,
    pub prompt_capabilities: Option<PromptCapabilitiesInfo>,
    pub usage: Option<UsageInfo>,
    /// The follow-up prompt the agent last predicted (see
    /// `SessionState.prompt_suggestion`). Omitted when there is none, so the
    /// common snapshot keeps its pre-feature wire shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_suggestion: Option<String>,
    /// Claude Code's Remote Control while it is on (see
    /// `SessionState.remote_control`). Omitted when it is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_control: Option<RemoteControlInfo>,
    pub fork_supported: bool,
    /// Omitted when false, so the common snapshot keeps its pre-feature wire
    /// shape; the frontend reads a missing key as false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rewind_supported: bool,
    /// Whether a rewind can put the files back, too. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rewind_files: bool,
    /// The usage-limits report this session's own login draws on (see
    /// `SessionState.usage_limits_binding` and the `usage_limits_report`
    /// event). Omitted when there is none, so the common snapshot keeps its
    /// pre-feature wire shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_report_id: Option<String>,
    pub available_commands: Vec<AvailableCommandInfo>,
    pub selectors_ready: bool,
    /// The composer's pending mode pick (see `SessionState.composer_mode_id`).
    /// Omitted when there is none, so the common snapshot keeps its
    /// pre-feature wire shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composer_mode_id: Option<String>,
    /// Whether the running session is on stale (launch-time) config after a
    /// later settings save (see `SessionState.config_stale`). `#[serde(default)]`
    /// so older server payloads without the field deserialize to `false`; always
    /// serialized so the frontend can rely on it from the snapshot path.
    #[serde(default)]
    pub config_stale: bool,
    /// Which settings surface drifted (see `SessionState.config_stale_kind`).
    /// `#[serde(default)]` + `skip_serializing_if` keep the common not-stale case
    /// byte-identical with the pre-feature wire shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_stale_kind: Option<ConfigStaleKind>,
    /// Most recent agent/runtime error for this live connection. Omitted when
    /// no error has occurred so older clients and common snapshots stay small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<SessionLastError>,
    /// AIR typed session failure table (resolved entries and revision
    /// watermarks included — see `SessionState.session_failures`). A client
    /// attaching mid-session seeds its reducer from this and keeps applying
    /// the same monotonic merge to live events. Omitted while empty (the
    /// common case) to keep the wire shape byte-identical pre-feature.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_failures: Vec<SessionFailureRecord>,
    /// AIR async tasks, merged (see `SessionState.async_tasks`). Terminal rows
    /// included: they carry the ids the subsequent live deltas revise, so a
    /// client seeded without them would re-create a settled task as a running
    /// one on its next correction. Omitted while empty (the common case) to
    /// keep the wire shape byte-identical pre-feature.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub async_tasks: Vec<AsyncTaskRecord>,
    /// Goal-control action vocabulary the goal card gates its buttons on
    /// (see `SessionState.goal_actions`): the advertised list for neutral-goal
    /// adapters, the legacy ["pause","clear"] pair for the rest.
    ///
    /// Three-valued on purpose, and ALWAYS serialized (no `skip_serializing_if`)
    /// so the client can tell the middle case apart:
    /// * a list — the vocabulary is known, gate the buttons on it;
    /// * `null` — this connection hasn't finished `initialize`, so nothing is
    ///   known yet; the client stays fail-closed (no buttons) and re-reads;
    /// * ABSENT — a server too old to have the field at all, which the client
    ///   maps to the legacy pair.
    #[serde(default)]
    pub goal_actions: Option<Vec<String>>,
    pub event_seq: u64,
}

/// `skip_serializing_if` helper for `LiveSessionSnapshot.background_outstanding`.
fn u32_is_zero(v: &u32) -> bool {
    *v == 0
}
