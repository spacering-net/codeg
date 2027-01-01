//! Events (plan §6.4): what happened in Codeg, delivered after the fact to the
//! extensions that subscribed (`contributes.events`) and hold the matching
//! `events:*` capability. Best effort, never replayed; each extension's queue
//! holds at most [`crate::protocol::EVENT_QUEUE_CAPACITY`] events, dropping
//! the oldest.
//!
//! On the wire an event is the `event/deliver` notification's params:
//! [`ExtensionEvent`], `{"event": "turn.completed", "payload": {…}}`.
//!
//! # Where events come from
//!
//! - Session, turn, tool and permission events: the root crate's projection
//!   (stream EV) subscribes to the in-process ACP bus
//!   (`codeg-core/acp/internal_bus.rs`). They do not pass through here.
//! - Task, automation, git and conversation events are emitted in lower
//!   crates (`codeg-work`, `codeg-core/commands/folders.rs`, the root's
//!   automation engine, the conversation service) that cannot reach the root
//!   crate. They call [`emit_backend_event`] with the raw data
//!   ([`BackendEvent`]); the root installs the sink
//!   ([`install_backend_event_sink`]) that projects them. Without a sink,
//!   emitting does nothing.
//!
//! # Testing code that emits backend events
//!
//! The sink is process-wide and installed once, so tests never install it.
//! They capture instead: [`capture::record`] routes the current thread's
//! events to a recording sink until its guard drops, ahead of any installed
//! sink. Use it from a `#[test]` or a current-thread `#[tokio::test]` (the
//! default): every task such a test spawns runs on the test's thread, so
//! their events are captured too. Threads of a multi-thread runtime are not.

use std::sync::{Arc, OnceLock};

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::automations::AutomationRunStatus;
use crate::api::conversations::{truncate_utf8, ConversationStatus};
use crate::api::tasks::{TaskCreatedBy, TaskSource, TaskStatus};
use crate::api::TokenUsage;
use crate::capability::{Capability, EventName};
use crate::error::ExtError;
use crate::hooks::{
    ConversationCreateKind, Origin, PermissionOption, PermissionOptionKind, PermissionToolCall,
    ToolLocation,
};

/// Longest raw tool input an event carries, in bytes of its JSON text.
/// Longer input is replaced by a string holding the first 16 KB of the text,
/// and `rawInputTruncated` is `true`.
pub const MAX_EVENT_RAW_INPUT_BYTES: usize = 16 * 1024;

/// A tool's raw input (its JSON text, as the agent sent it) as events carry
/// it: the parsed JSON value when the text is at most
/// [`MAX_EVENT_RAW_INPUT_BYTES`]; otherwise a string holding the first
/// [`MAX_EVENT_RAW_INPUT_BYTES`] of the text, with `true` for "truncated".
/// Text that is not JSON travels as a string.
pub fn event_raw_input(raw_json_text: &str) -> (Value, bool) {
    let (cut, truncated) = truncate_utf8(raw_json_text, MAX_EVENT_RAW_INPUT_BYTES);
    if truncated {
        return (Value::String(cut.to_owned()), true);
    }
    match serde_json::from_str::<Value>(raw_json_text) {
        Ok(value) => (value, false),
        Err(_) => (Value::String(raw_json_text.to_owned()), false),
    }
}

// ---------------------------------------------------------------------------
// Payloads
// ---------------------------------------------------------------------------

// Doc comments on wire types become the descriptions of the published JSON
// Schema, so they are written for extension authors.

/// Payload of `session.started` and `session.closed`: an agent session of a
/// conversation was started, or ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionEvent {
    /// The conversation, once the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The agent's id.
    pub agent: String,
    /// The workspace folder, when the session belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Who started the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

/// Payload of `session.error`: an agent session reported an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionErrorEvent {
    /// The conversation, once the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The agent's id.
    pub agent: String,
    /// The workspace folder, when the session belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Who started the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// What went wrong.
    pub message: String,
    /// A stable code for it, when Codeg has one (e.g. `initialize_timeout`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Whether the session ended because of it; `false` when the session
    /// lives on and the next prompt can still work.
    pub fatal: bool,
}

/// What produced a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum TurnOrigin {
    /// A prompt (from the user, an automation, an extension, …).
    #[default]
    Prompt,
    /// The agent started the turn on its own (e.g. to read a background
    /// task's result).
    AgentInitiated,
    /// An agent-initiated turn Codeg closed to make room for a prompt.
    AgentInitiatedSuperseded,
}

impl TurnOrigin {
    /// The origin for Codeg's internal value (`prompt`, `agent_initiated`,
    /// `agent_initiated_superseded`).
    pub fn from_internal(value: &str) -> Option<Self> {
        match value {
            "prompt" => Some(Self::Prompt),
            "agent_initiated" => Some(Self::AgentInitiated),
            "agent_initiated_superseded" => Some(Self::AgentInitiatedSuperseded),
            _ => None,
        }
    }
}

/// Payload of `turn.completed`: the agent finished a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnCompletedEvent {
    /// The conversation, when the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The agent's id.
    pub agent: String,
    /// The workspace folder, when the session belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// What produced the turn.
    pub origin: TurnOrigin,
    /// Why it ended, as the agent reported it: `end_turn`, `max_tokens`,
    /// `max_turn_requests`, `refusal`, `cancelled`, or Codeg's `rejected`
    /// for a prompt the agent never took.
    pub stop_reason: String,
    /// What the turn failed on, when the agent said so: a turn that failed
    /// may end `end_turn` all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The turn is over and the work isn't: agents it started still work, or
    /// have something to tell it yet, or it waits for the user's answer to a
    /// question. As a rule another turn follows, with an event of its own
    /// (API 1.8).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agents_at_work: bool,
    /// The turn's token usage, when Codeg could get it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
}

/// Payload of `tool.called`: the agent started a tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolCalledEvent {
    /// The conversation, when the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The agent's id for the call; `tool.updated` refers to it.
    pub tool_call_id: String,
    /// The call's kind as the agent reports it (`read`, `edit`, `delete`,
    /// `move`, `search`, `execute`, `think`, `fetch`, `other`).
    pub kind: String,
    /// The call's title.
    pub title: String,
    /// Its status: `pending`, `in_progress`, `completed` or `failed`.
    pub status: String,
    /// Files it touches.
    pub locations: Vec<ToolLocation>,
    /// The call's input, as the agent sent it. When its JSON text is larger
    /// than 16 KB this is instead a string holding the first 16 KB of that
    /// text, and `rawInputTruncated` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Whether `rawInput` was cut.
    pub raw_input_truncated: bool,
}

/// Payload of `tool.updated`: a tool call changed. Absent fields did not
/// change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolUpdatedEvent {
    /// The conversation, when the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The call, as `tool.called` named it.
    pub tool_call_id: String,
    /// Its new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Its new status: `pending`, `in_progress`, `completed` or `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Its new file locations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolLocation>>,
    /// Its new input; cut like `tool.called`'s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Whether `rawInput` was cut.
    pub raw_input_truncated: bool,
}

/// Payload of `permission.requested`: the agent asked for permission and the
/// request is waiting for an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestedEvent {
    /// The conversation, when the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when the session belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The agent's id.
    pub agent: String,
    /// The request's id; `permissions/respond` takes it.
    pub request_id: String,
    /// What the agent wants to do. Its raw input is cut to 16 KB here (the
    /// `permission.request` hook sees up to 1 MB).
    pub tool_call: PermissionToolCall,
    /// The options the agent offers.
    pub options: Vec<PermissionOption>,
}

/// Payload of `permission.resolved`: a permission request was answered, or
/// withdrawn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionResolvedEvent {
    /// The conversation, when the session is bound to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The request's id.
    pub request_id: String,
    /// The option that took effect; absent when the request was withdrawn
    /// (by the agent, or because the turn ended) instead of answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    /// What that option means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_kind: Option<PermissionOptionKind>,
    /// Who answered: a person, an IM channel, a `codeg-cli` policy, the
    /// assistant, or an extension. Absent when withdrawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<Origin>,
}

/// How a board task changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum TaskChangeKind {
    /// Created or changed (any field, any status transition).
    Updated,
    /// Deleted.
    Deleted,
}

/// Payload of `task.changed`: a board task was created, changed or deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskChangedEvent {
    /// The task's id.
    pub task_id: String,
    /// The workspace folder it belongs to.
    pub folder_id: String,
    /// How it changed.
    pub change: TaskChangeKind,
    /// Its status now (for a deleted task, the last one).
    pub status: TaskStatus,
    /// Its status before, when the change moved it and Codeg knows from
    /// where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<TaskStatus>,
    /// What the extension that created it said it is about (as
    /// `Task.source`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TaskSource>,
    /// The extension that created it with `tasks/create` (as
    /// `Task.createdBy`): an extension can pick out its own tasks without a
    /// `tasks/get` per event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<TaskCreatedBy>,
}

/// Payload of `automation.run.started`: an automation run started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunStartedEvent {
    /// The automation's id.
    pub automation_id: String,
    /// The run's id.
    pub run_id: String,
    /// How it was started: `schedule` or `manual`.
    pub trigger: String,
}

/// Payload of `automation.run.finished`: an automation run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunFinishedEvent {
    /// The automation's id.
    pub automation_id: String,
    /// The run's id.
    pub run_id: String,
    /// How it ended: `succeeded`, `failed` or `cancelled`.
    pub status: AutomationRunStatus,
    /// The conversation the run worked in, when it got that far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Payload of `git.committed`: Codeg made a commit (from its git panel or a
/// task merge). Commits made by an agent's own `git` commands, or outside
/// Codeg, are not reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitCommittedEvent {
    /// The workspace folder, when the work tree is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The work tree's absolute path.
    pub path: String,
    /// The new commit's hash, when Codeg read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The branch it was made on; absent on a detached HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// How many files it changed.
    pub files: u32,
}

/// Payload of `git.pushed`: Codeg pushed a branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitPushedEvent {
    /// The workspace folder, when the work tree is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The work tree's absolute path.
    pub path: String,
    /// The remote it was pushed to.
    pub remote: String,
    /// The branch that was pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The commit the remote branch now points at, when Codeg read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// How many commits were pushed, as estimated before the push.
    pub commits: u32,
}

/// How a conversation changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ConversationChangeKind {
    /// Created, or its fields changed (title, tags, folder, …).
    Updated,
    /// Its status changed; see `status`.
    StatusChanged,
    /// Deleted.
    Deleted,
}

/// Payload of `conversation.changed`: a conversation was created, changed or
/// deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationChangedEvent {
    /// The conversation's id.
    pub conversation_id: String,
    /// How it changed.
    pub change: ConversationChangeKind,
    /// Its status now, for `statusChanged` (and when known otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ConversationStatus>,
}

/// Payload of `workspace.opened`, `workspace.closed` and `workspace.archived`
/// (phase two): a workspace folder was opened in Codeg, closed (removed from
/// the open workspace), or archived (removed from the folder history).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEvent {
    /// The folder's id.
    pub folder_id: String,
    /// Its absolute path.
    pub path: String,
    /// Who did it, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

/// Payload of `worktree.created` and `worktree.archived` (phase two): Codeg
/// created a git worktree (and registered it as a folder), or removed one it
/// had created. Worktrees made or removed by `git` outside Codeg are not
/// reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeEvent {
    /// The worktree's folder, once registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The workspace folder it was made from, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_folder_id: Option<String>,
    /// The worktree's absolute path.
    pub path: String,
    /// Its branch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Who asked for it: a person, a board task, an automation run, or
    /// `codeg-cli run --worktree`.
    pub origin: Origin,
}

/// Payload of `conversation.created` (phase two): a conversation was saved,
/// including one created automatically when a prompt was sent. Every new
/// conversation counts, whoever started it: the UI (an ask included), an
/// automation, a board task, an IM chat channel, a personal assistant's
/// session, `codeg-cli run`, an extension. Not reported: a row Codeg splits
/// off an existing conversation to keep its history, and conversations
/// imported from an agent's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationCreatedEvent {
    /// The conversation's id.
    pub conversation_id: String,
    /// Its workspace folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Its agent's id.
    pub agent: String,
    /// What kind of conversation.
    pub kind: ConversationCreateKind,
    /// The parent conversation, for a delegated child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_conversation_id: Option<String>,
    /// Its title, when it has one yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who created it, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

// ---------------------------------------------------------------------------
// The event union
// ---------------------------------------------------------------------------

/// An event as delivered to an extension: the params of the `event/deliver`
/// notification, `{"event": "<name>", "payload": {…}}`.
// Built once per delivery, never stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", content = "payload")]
pub enum ExtensionEvent {
    /// `session.started`.
    #[serde(rename = "session.started")]
    SessionStarted(SessionEvent),
    /// `session.closed`.
    #[serde(rename = "session.closed")]
    SessionClosed(SessionEvent),
    /// `session.error`.
    #[serde(rename = "session.error")]
    SessionError(SessionErrorEvent),
    /// `turn.completed`.
    #[serde(rename = "turn.completed")]
    TurnCompleted(TurnCompletedEvent),
    /// `tool.called`.
    #[serde(rename = "tool.called")]
    ToolCalled(ToolCalledEvent),
    /// `tool.updated`.
    #[serde(rename = "tool.updated")]
    ToolUpdated(ToolUpdatedEvent),
    /// `permission.requested`.
    #[serde(rename = "permission.requested")]
    PermissionRequested(PermissionRequestedEvent),
    /// `permission.resolved`.
    #[serde(rename = "permission.resolved")]
    PermissionResolved(PermissionResolvedEvent),
    /// `task.changed`.
    #[serde(rename = "task.changed")]
    TaskChanged(TaskChangedEvent),
    /// `automation.run.started`.
    #[serde(rename = "automation.run.started")]
    AutomationRunStarted(AutomationRunStartedEvent),
    /// `automation.run.finished`.
    #[serde(rename = "automation.run.finished")]
    AutomationRunFinished(AutomationRunFinishedEvent),
    /// `git.committed`.
    #[serde(rename = "git.committed")]
    GitCommitted(GitCommittedEvent),
    /// `git.pushed`.
    #[serde(rename = "git.pushed")]
    GitPushed(GitPushedEvent),
    /// `conversation.changed`.
    #[serde(rename = "conversation.changed")]
    ConversationChanged(ConversationChangedEvent),
    /// `workspace.opened` (phase two).
    #[serde(rename = "workspace.opened")]
    WorkspaceOpened(WorkspaceEvent),
    /// `workspace.closed` (phase two).
    #[serde(rename = "workspace.closed")]
    WorkspaceClosed(WorkspaceEvent),
    /// `workspace.archived` (phase two).
    #[serde(rename = "workspace.archived")]
    WorkspaceArchived(WorkspaceEvent),
    /// `worktree.created` (phase two).
    #[serde(rename = "worktree.created")]
    WorktreeCreated(WorktreeEvent),
    /// `worktree.archived` (phase two).
    #[serde(rename = "worktree.archived")]
    WorktreeArchived(WorktreeEvent),
    /// `conversation.created` (phase two).
    #[serde(rename = "conversation.created")]
    ConversationCreated(ConversationCreatedEvent),
}

impl ExtensionEvent {
    /// The event's name.
    pub fn name(&self) -> EventName {
        match self {
            ExtensionEvent::SessionStarted(_) => EventName::SessionStarted,
            ExtensionEvent::SessionClosed(_) => EventName::SessionClosed,
            ExtensionEvent::SessionError(_) => EventName::SessionError,
            ExtensionEvent::TurnCompleted(_) => EventName::TurnCompleted,
            ExtensionEvent::ToolCalled(_) => EventName::ToolCalled,
            ExtensionEvent::ToolUpdated(_) => EventName::ToolUpdated,
            ExtensionEvent::PermissionRequested(_) => EventName::PermissionRequested,
            ExtensionEvent::PermissionResolved(_) => EventName::PermissionResolved,
            ExtensionEvent::TaskChanged(_) => EventName::TaskChanged,
            ExtensionEvent::AutomationRunStarted(_) => EventName::AutomationRunStarted,
            ExtensionEvent::AutomationRunFinished(_) => EventName::AutomationRunFinished,
            ExtensionEvent::GitCommitted(_) => EventName::GitCommitted,
            ExtensionEvent::GitPushed(_) => EventName::GitPushed,
            ExtensionEvent::ConversationChanged(_) => EventName::ConversationChanged,
            ExtensionEvent::WorkspaceOpened(_) => EventName::WorkspaceOpened,
            ExtensionEvent::WorkspaceClosed(_) => EventName::WorkspaceClosed,
            ExtensionEvent::WorkspaceArchived(_) => EventName::WorkspaceArchived,
            ExtensionEvent::WorktreeCreated(_) => EventName::WorktreeCreated,
            ExtensionEvent::WorktreeArchived(_) => EventName::WorktreeArchived,
            ExtensionEvent::ConversationCreated(_) => EventName::ConversationCreated,
        }
    }

    /// The capability a subscriber must hold to receive it.
    pub fn required_capability(&self) -> Capability {
        self.name().required_capability()
    }

    /// The event called `name` with `payload` read as that event's payload
    /// type (what `codeg-cli extension emit` sends).
    ///
    /// # Errors
    ///
    /// `invalid_params` when the payload does not match the event's type.
    pub fn from_parts(name: EventName, payload: Value) -> Result<Self, ExtError> {
        let mut envelope = serde_json::Map::new();
        envelope.insert("event".to_owned(), Value::String(name.as_str().to_owned()));
        envelope.insert("payload".to_owned(), payload);
        serde_json::from_value(Value::Object(envelope)).map_err(|error| {
            ExtError::invalid_params(format!("payload of `{}`: {error}", name.as_str()))
        })
    }
}

/// The schema of `name`'s payload (a `$ref` into `generator`'s definitions):
/// what the protocol schema lists per event.
pub fn event_payload_schema(name: EventName, generator: &mut SchemaGenerator) -> Schema {
    match name {
        EventName::SessionStarted | EventName::SessionClosed => {
            generator.subschema_for::<SessionEvent>()
        }
        EventName::SessionError => generator.subschema_for::<SessionErrorEvent>(),
        EventName::TurnCompleted => generator.subschema_for::<TurnCompletedEvent>(),
        EventName::ToolCalled => generator.subschema_for::<ToolCalledEvent>(),
        EventName::ToolUpdated => generator.subschema_for::<ToolUpdatedEvent>(),
        EventName::PermissionRequested => generator.subschema_for::<PermissionRequestedEvent>(),
        EventName::PermissionResolved => generator.subschema_for::<PermissionResolvedEvent>(),
        EventName::TaskChanged => generator.subschema_for::<TaskChangedEvent>(),
        EventName::AutomationRunStarted => generator.subschema_for::<AutomationRunStartedEvent>(),
        EventName::AutomationRunFinished => generator.subschema_for::<AutomationRunFinishedEvent>(),
        EventName::GitCommitted => generator.subschema_for::<GitCommittedEvent>(),
        EventName::GitPushed => generator.subschema_for::<GitPushedEvent>(),
        EventName::ConversationChanged => generator.subschema_for::<ConversationChangedEvent>(),
        EventName::WorkspaceOpened | EventName::WorkspaceClosed | EventName::WorkspaceArchived => {
            generator.subschema_for::<WorkspaceEvent>()
        }
        EventName::WorktreeCreated | EventName::WorktreeArchived => {
            generator.subschema_for::<WorktreeEvent>()
        }
        EventName::ConversationCreated => generator.subschema_for::<ConversationCreatedEvent>(),
    }
}

// ---------------------------------------------------------------------------
// Backend events: the injection point for events lower crates emit
// ---------------------------------------------------------------------------

/// The raw data of an event that happens in a crate below the root, in
/// Codeg's internal terms (database ids, stored status strings). The root
/// crate's sink (stream EV) turns it into an [`ExtensionEvent`], reading what
/// else it needs.
///
/// Variants are only ever added (phase-two workspace events will be), so
/// matches outside this crate need a wildcard arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendEvent {
    /// A board task was created or changed (`task.changed`). Emitted next to
    /// every `task://changed` upsert and delete.
    TaskChanged {
        /// The task's id.
        task_id: i32,
        /// Its folder, when the emitter has it at hand.
        folder_id: Option<i32>,
        /// Its stored status after the change (`todo`, `awaiting_input`, …),
        /// when the emitter has it at hand; the sink reads the row otherwise.
        status: Option<String>,
        /// Its stored status before the change, when the emitter knows it.
        previous_status: Option<String>,
        /// Whether the task was deleted.
        deleted: bool,
    },
    /// An automation run was claimed and launched
    /// (`automation.run.started`). The engine may report one run twice; the
    /// sink delivers the first.
    AutomationRunStarted {
        /// The automation's id.
        automation_id: i32,
        /// The run's id.
        run_id: i32,
        /// What triggered it (`schedule`, `manual`).
        trigger: String,
    },
    /// An automation run reached a terminal state
    /// (`automation.run.finished`).
    AutomationRunFinished {
        /// The automation's id.
        automation_id: i32,
        /// The run's id.
        run_id: i32,
        /// The stored status (`succeeded`, `failed`, `cancelled`).
        status: String,
        /// The run's conversation, when it had one.
        conversation_id: Option<i32>,
        /// The failure, when it failed.
        error: Option<String>,
    },
    /// Codeg made a commit (`git.committed`).
    GitCommitted {
        /// The registered folder, when the path is one.
        folder_id: Option<i32>,
        /// The work tree's path.
        path: String,
        /// How many files the commit changed.
        files: usize,
        /// The new commit's hash, when the emitter has it at hand; the sink
        /// reads `HEAD` otherwise.
        commit: Option<String>,
    },
    /// Codeg pushed a branch (`git.pushed`).
    GitPushed {
        /// The registered folder, when the path is one.
        folder_id: Option<i32>,
        /// The work tree's path.
        path: String,
        /// The remote pushed to.
        remote: String,
        /// The branch pushed; `None` = the current branch.
        branch: Option<String>,
        /// How many commits were pushed (estimated before the push).
        commits: usize,
        /// The commit pushed, when the emitter knows it (a delivery pushes a
        /// snapshot, not the branch head); the sink reads the branch
        /// otherwise.
        commit: Option<String>,
    },
    /// A conversation row was created, changed or deleted
    /// (`conversation.changed`). Emitted next to every
    /// `conversation://changed`.
    ConversationChanged {
        /// The conversation's id.
        conversation_id: i32,
        /// How it changed.
        change: ConversationChangeKind,
        /// Its stored status (`in_progress`, …), for a status change.
        status: Option<String>,
    },
    /// A folder was opened in the workspace (`workspace.opened`, phase two).
    WorkspaceOpened {
        /// The folder's id.
        folder_id: i32,
        /// Its path.
        path: String,
        /// Who opened it, when the emitter knows.
        origin: Option<Origin>,
    },
    /// A folder was removed from the open workspace (`workspace.closed`,
    /// phase two).
    WorkspaceClosed {
        /// The folder's id.
        folder_id: i32,
        /// Its path, when the emitter has it at hand; the sink reads the row
        /// otherwise.
        path: Option<String>,
    },
    /// A folder was removed from the folder history (`workspace.archived`,
    /// phase two).
    WorkspaceArchived {
        /// The folder's id, when the emitter has it.
        folder_id: Option<i32>,
        /// Its path.
        path: String,
    },
    /// Codeg created a git worktree (`worktree.created`, phase two). Emitted
    /// once the worktree is registered as a folder.
    WorktreeCreated {
        /// The worktree's folder.
        folder_id: Option<i32>,
        /// The workspace folder it was made from.
        repository_folder_id: Option<i32>,
        /// The worktree's path.
        path: String,
        /// Its branch.
        branch: Option<String>,
        /// Who asked for it.
        origin: Origin,
    },
    /// Codeg removed a git worktree it had created (`worktree.archived`,
    /// phase two).
    WorktreeArchived {
        /// The worktree's folder, when it was registered.
        folder_id: Option<i32>,
        /// The workspace folder it was made from.
        repository_folder_id: Option<i32>,
        /// The worktree's path.
        path: String,
        /// Its branch.
        branch: Option<String>,
        /// Who removed it.
        origin: Origin,
    },
    /// A conversation row was created (`conversation.created`, phase two).
    /// Emitted next to the `conversation.changed` of the creation, by every
    /// path that saves a new conversation (`origin`: an IM channel's is
    /// `ChatChannel`, an ask `User`, an assistant's session segment
    /// `Assistant`); not for a row `bind_external_id` splits off to keep an
    /// older conversation, nor for imported history.
    ConversationCreated {
        /// The conversation's id.
        conversation_id: i32,
        /// Who created it, when the emitter knows.
        origin: Option<Origin>,
    },
    /// A permission request entered the permission queue to be decided by
    /// extensions first, before any card shows (`permission.requested`; plan
    /// §6.4, §7.4 step 2). A request that goes straight to a card is
    /// announced from the ACP bus instead; the sink announces each request
    /// once, in order with the session's other ACP events (its
    /// `permission.resolved` comes later).
    PermissionRequested {
        /// The ACP connection the request came on.
        connection_id: String,
        /// The request's id.
        request_id: String,
        /// The tool call, as on the request's card (ACP field names:
        /// `toolCallId`, `kind`, `title`, `locations`, `rawInput`).
        tool_call: Value,
        /// The options the agent offers.
        options: Vec<PermissionOption>,
    },
}

impl BackendEvent {
    /// The extension event this becomes.
    pub fn event_name(&self) -> EventName {
        match self {
            BackendEvent::TaskChanged { .. } => EventName::TaskChanged,
            BackendEvent::AutomationRunStarted { .. } => EventName::AutomationRunStarted,
            BackendEvent::AutomationRunFinished { .. } => EventName::AutomationRunFinished,
            BackendEvent::GitCommitted { .. } => EventName::GitCommitted,
            BackendEvent::GitPushed { .. } => EventName::GitPushed,
            BackendEvent::ConversationChanged { .. } => EventName::ConversationChanged,
            BackendEvent::WorkspaceOpened { .. } => EventName::WorkspaceOpened,
            BackendEvent::WorkspaceClosed { .. } => EventName::WorkspaceClosed,
            BackendEvent::WorkspaceArchived { .. } => EventName::WorkspaceArchived,
            BackendEvent::WorktreeCreated { .. } => EventName::WorktreeCreated,
            BackendEvent::WorktreeArchived { .. } => EventName::WorktreeArchived,
            BackendEvent::ConversationCreated { .. } => EventName::ConversationCreated,
            BackendEvent::PermissionRequested { .. } => EventName::PermissionRequested,
        }
    }
}

/// Receives the events lower crates emit. Implemented by the root crate (EV)
/// and installed once per process with [`install_backend_event_sink`].
pub trait BackendEventSink: Send + Sync {
    /// Takes one event.
    ///
    /// Called synchronously at the emit point, sometimes while the emitter
    /// holds its own locks (the automation engine holds a run's fire lock):
    /// must be cheap and must never block or wait. Queue the event (a bounded
    /// `try_send`, dropping when full) and do everything else elsewhere.
    fn emit(&self, event: BackendEvent);

    /// Whether events are wanted at all right now (e.g. the experimental
    /// switch is on and some extension subscribes). Emitters may check it,
    /// through [`backend_events_enabled`], to skip building an event. Cheap
    /// and synchronous; the default says yes.
    fn enabled(&self) -> bool {
        true
    }
}

static SINK: OnceLock<Arc<dyn BackendEventSink>> = OnceLock::new();

/// Installs the process's sink. Called once by the root crate at startup
/// (both entry points); a second install is ignored.
pub fn install_backend_event_sink(sink: Arc<dyn BackendEventSink>) {
    let _ = SINK.set(sink);
}

/// Whether a sink is installed (for startup checks and logs).
pub fn backend_event_sink_installed() -> bool {
    SINK.get().is_some()
}

/// Emits a backend event: hands it to the installed sink, or drops it when
/// none is installed (extensions are not there). Never blocks.
pub fn emit_backend_event(event: BackendEvent) {
    let Some(event) = divert_to_capture(event) else {
        return;
    };
    if let Some(sink) = SINK.get() {
        sink.emit(event);
    }
}

/// Whether emitting would reach a sink that wants events: lets an emit point
/// skip building an event nobody takes. Cheap and synchronous.
pub fn backend_events_enabled() -> bool {
    capture_active() || SINK.get().is_some_and(|sink| sink.enabled())
}

#[cfg(any(test, feature = "test-utils"))]
fn divert_to_capture(event: BackendEvent) -> Option<BackendEvent> {
    capture::divert(event)
}

#[cfg(not(any(test, feature = "test-utils")))]
fn divert_to_capture(event: BackendEvent) -> Option<BackendEvent> {
    Some(event)
}

#[cfg(any(test, feature = "test-utils"))]
fn capture_active() -> bool {
    capture::active()
}

#[cfg(not(any(test, feature = "test-utils")))]
fn capture_active() -> bool {
    false
}

/// Thread-scoped capture of backend events, for tests (see the module docs).
#[cfg(any(test, feature = "test-utils"))]
pub mod capture {
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex, PoisonError};

    use super::{BackendEvent, BackendEventSink};

    thread_local! {
        static SCOPED: RefCell<Option<Arc<dyn BackendEventSink>>> = const { RefCell::new(None) };
    }

    /// Hands `event` to this thread's scoped sink, if one is set (returning
    /// `None`); otherwise gives it back.
    pub(super) fn divert(event: BackendEvent) -> Option<BackendEvent> {
        let scoped = SCOPED.with(|slot| slot.borrow().clone());
        match scoped {
            Some(sink) => {
                sink.emit(event);
                None
            }
            None => Some(event),
        }
    }

    /// Whether this thread has a scoped sink.
    pub(super) fn active() -> bool {
        SCOPED.with(|slot| slot.borrow().is_some())
    }

    /// A sink that keeps every event it gets.
    #[derive(Debug, Default)]
    pub struct RecordingSink {
        events: Mutex<Vec<BackendEvent>>,
    }

    impl RecordingSink {
        /// An empty recorder.
        pub fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        /// The events so far, in order.
        pub fn events(&self) -> Vec<BackendEvent> {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        /// The events so far, emptying the recorder.
        pub fn take(&self) -> Vec<BackendEvent> {
            std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl BackendEventSink for RecordingSink {
        fn emit(&self, event: BackendEvent) {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event);
        }
    }

    /// Routes this thread's backend events to a sink until dropped; then the
    /// previous routing (an outer guard's sink, or the installed sink) is
    /// back.
    #[must_use = "events are captured only while the guard lives"]
    pub struct ScopedSink {
        previous: Option<Arc<dyn BackendEventSink>>,
    }

    impl Drop for ScopedSink {
        fn drop(&mut self) {
            let previous = self.previous.take();
            SCOPED.with(|slot| *slot.borrow_mut() = previous);
        }
    }

    /// Routes this thread's backend events to `sink` until the guard drops.
    pub fn scoped(sink: Arc<dyn BackendEventSink>) -> ScopedSink {
        let previous = SCOPED.with(|slot| slot.borrow_mut().replace(sink));
        ScopedSink { previous }
    }

    /// A recorder, and the guard routing this thread's events to it.
    pub fn record() -> (Arc<RecordingSink>, ScopedSink) {
        let sink = RecordingSink::new();
        let guard = scoped(sink.clone());
        (sink, guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session() -> SessionEvent {
        SessionEvent {
            conversation_id: Some("12".to_owned()),
            agent: "claude_code".to_owned(),
            folder_id: Some("3".to_owned()),
            origin: Some(Origin::Extension {
                instance: "acme.jira".parse().expect("valid instance"),
            }),
        }
    }

    #[test]
    fn events_deliver_wire_form_is_event_and_payload() {
        let event = ExtensionEvent::SessionClosed(session());
        let wire = serde_json::to_value(&event).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "event": "session.closed",
                "payload": {
                    "conversationId": "12",
                    "agent": "claude_code",
                    "folderId": "3",
                    "origin": { "kind": "extension", "instance": "acme.jira" }
                }
            })
        );
        let back: ExtensionEvent = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, event);
        assert_eq!(back.name(), EventName::SessionClosed);
    }

    fn workspace() -> WorkspaceEvent {
        WorkspaceEvent {
            folder_id: "3".to_owned(),
            path: "/work/repo".to_owned(),
            origin: Some(Origin::User),
        }
    }

    fn worktree() -> WorktreeEvent {
        WorktreeEvent {
            folder_id: Some("9".to_owned()),
            repository_folder_id: Some("3".to_owned()),
            path: "/work/repo-task-7".to_owned(),
            branch: Some("task/7".to_owned()),
            origin: Origin::Task,
        }
    }

    #[test]
    fn events_every_name_has_a_payload_type_and_its_capability() {
        let samples = [
            ExtensionEvent::SessionStarted(session()),
            ExtensionEvent::SessionClosed(session()),
            ExtensionEvent::SessionError(SessionErrorEvent {
                conversation_id: None,
                agent: "codex".to_owned(),
                folder_id: None,
                origin: None,
                message: "initialize timed out".to_owned(),
                code: Some("initialize_timeout".to_owned()),
                fatal: true,
            }),
            ExtensionEvent::TurnCompleted(TurnCompletedEvent {
                conversation_id: Some("12".to_owned()),
                agent: "codex".to_owned(),
                folder_id: None,
                origin: TurnOrigin::Prompt,
                stop_reason: "end_turn".to_owned(),
                failure: Some("The API is overloaded.".to_owned()),
                agents_at_work: true,
                usage: None,
            }),
            ExtensionEvent::ToolCalled(ToolCalledEvent {
                conversation_id: None,
                tool_call_id: "t1".to_owned(),
                kind: "execute".to_owned(),
                title: "ls".to_owned(),
                status: "pending".to_owned(),
                locations: Vec::new(),
                raw_input: Some(json!({ "command": "ls" })),
                raw_input_truncated: false,
            }),
            ExtensionEvent::ToolUpdated(ToolUpdatedEvent {
                conversation_id: None,
                tool_call_id: "t1".to_owned(),
                title: None,
                status: Some("completed".to_owned()),
                locations: None,
                raw_input: None,
                raw_input_truncated: false,
            }),
            ExtensionEvent::PermissionRequested(PermissionRequestedEvent {
                conversation_id: None,
                folder_id: None,
                agent: "codex".to_owned(),
                request_id: "r1".to_owned(),
                tool_call: PermissionToolCall::default(),
                options: Vec::new(),
            }),
            ExtensionEvent::PermissionResolved(PermissionResolvedEvent {
                conversation_id: None,
                request_id: "r1".to_owned(),
                option_id: None,
                option_kind: None,
                answered_by: None,
            }),
            ExtensionEvent::TaskChanged(TaskChangedEvent {
                task_id: "5".to_owned(),
                folder_id: "3".to_owned(),
                change: TaskChangeKind::Updated,
                status: TaskStatus::Review,
                previous_status: Some(TaskStatus::Running),
                source: None,
                created_by: None,
            }),
            ExtensionEvent::AutomationRunStarted(AutomationRunStartedEvent {
                automation_id: "2".to_owned(),
                run_id: "40".to_owned(),
                trigger: "manual".to_owned(),
            }),
            ExtensionEvent::AutomationRunFinished(AutomationRunFinishedEvent {
                automation_id: "2".to_owned(),
                run_id: "40".to_owned(),
                status: AutomationRunStatus::Succeeded,
                conversation_id: Some("12".to_owned()),
                error: None,
            }),
            ExtensionEvent::GitCommitted(GitCommittedEvent {
                folder_id: Some("3".to_owned()),
                path: "/work/repo".to_owned(),
                commit: Some("abc".to_owned()),
                branch: Some("main".to_owned()),
                files: 2,
            }),
            ExtensionEvent::GitPushed(GitPushedEvent {
                folder_id: None,
                path: "/work/repo".to_owned(),
                remote: "origin".to_owned(),
                branch: None,
                commit: None,
                commits: 1,
            }),
            ExtensionEvent::ConversationChanged(ConversationChangedEvent {
                conversation_id: "12".to_owned(),
                change: ConversationChangeKind::StatusChanged,
                status: Some(ConversationStatus::PendingReview),
            }),
            ExtensionEvent::WorkspaceOpened(workspace()),
            ExtensionEvent::WorkspaceClosed(workspace()),
            ExtensionEvent::WorkspaceArchived(WorkspaceEvent {
                origin: None,
                ..workspace()
            }),
            ExtensionEvent::WorktreeCreated(worktree()),
            ExtensionEvent::WorktreeArchived(WorktreeEvent {
                folder_id: None,
                ..worktree()
            }),
            ExtensionEvent::ConversationCreated(ConversationCreatedEvent {
                conversation_id: "13".to_owned(),
                folder_id: Some("3".to_owned()),
                agent: "codex".to_owned(),
                kind: ConversationCreateKind::Delegation,
                parent_conversation_id: Some("12".to_owned()),
                title: None,
                origin: Some(Origin::Delegation),
            }),
        ];
        let names: Vec<EventName> = samples.iter().map(ExtensionEvent::name).collect();
        assert_eq!(names, EventName::ALL);
        for event in &samples {
            assert_eq!(
                event.required_capability(),
                event.name().required_capability()
            );
            let wire = serde_json::to_value(event).expect("serialize");
            assert_eq!(wire["event"], json!(event.name().as_str()));
            let back = ExtensionEvent::from_parts(event.name(), wire["payload"].clone())
                .expect("from parts");
            assert_eq!(&back, event);
        }
    }

    #[test]
    fn events_payload_schemas_name_the_payload_types() {
        let mut generator = SchemaGenerator::default();
        for name in EventName::ALL.iter().copied() {
            let schema = event_payload_schema(name, &mut generator);
            let reference = schema
                .get("$ref")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{name} payload is not a named type"));
            assert!(reference.starts_with("#/$defs/"), "{name}: {reference}");
        }
        let definitions = generator.definitions();
        for payload in ["SessionEvent", "TurnCompletedEvent", "GitPushedEvent"] {
            assert!(definitions.contains_key(payload), "{payload}");
        }
    }

    #[test]
    fn events_from_parts_rejects_a_mismatched_payload() {
        let error = ExtensionEvent::from_parts(EventName::TaskChanged, json!({ "taskId": "1" }))
            .expect_err("missing fields");
        assert_eq!(error.code, crate::error::ExtErrorCode::InvalidParams);
        assert!(error.message.contains("task.changed"));
    }

    #[test]
    fn events_raw_input_is_cut_at_16_kb() {
        let (small, cut) = event_raw_input(r#"{"command":"ls","args":["-la"]}"#);
        assert!(!cut);
        assert_eq!(small, json!({ "command": "ls", "args": ["-la"] }));

        let big = format!(r#"{{"data":"{}"}}"#, "x".repeat(MAX_EVENT_RAW_INPUT_BYTES));
        let (value, cut) = event_raw_input(&big);
        assert!(cut);
        let text = value.as_str().expect("a truncated input is a string");
        assert_eq!(text.len(), MAX_EVENT_RAW_INPUT_BYTES);
        assert!(big.starts_with(text));

        let (not_json, cut) = event_raw_input("ls -la");
        assert!(!cut);
        assert_eq!(not_json, json!("ls -la"));
    }

    #[test]
    fn events_turn_origin_maps_internal_values() {
        assert_eq!(
            TurnOrigin::from_internal("agent_initiated"),
            Some(TurnOrigin::AgentInitiated)
        );
        assert_eq!(
            serde_json::to_value(TurnOrigin::AgentInitiatedSuperseded).expect("serialize"),
            json!("agentInitiatedSuperseded")
        );
        assert_eq!(TurnOrigin::from_internal("other"), None);
    }

    #[test]
    fn events_backend_event_names() {
        let event = BackendEvent::GitPushed {
            folder_id: Some(3),
            path: "/work/repo".to_owned(),
            remote: "origin".to_owned(),
            branch: None,
            commits: 2,
            commit: None,
        };
        assert_eq!(event.event_name(), EventName::GitPushed);
        assert_eq!(
            BackendEvent::ConversationChanged {
                conversation_id: 1,
                change: ConversationChangeKind::Deleted,
                status: None,
            }
            .event_name(),
            EventName::ConversationChanged
        );
    }

    /// Without a scoped capture and with no sink installed (no test installs
    /// the process's sink), emitting is a silent no-op.
    #[test]
    fn events_emit_without_a_sink_does_nothing() {
        assert!(!capture::active());
        emit_backend_event(BackendEvent::TaskChanged {
            task_id: 1,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        });
        assert!(!backend_events_enabled());
    }

    #[test]
    fn events_capture_records_this_threads_events_only() {
        let (recorder, guard) = capture::record();
        assert!(backend_events_enabled());
        let event = BackendEvent::AutomationRunStarted {
            automation_id: 2,
            run_id: 40,
            trigger: "manual".to_owned(),
        };
        emit_backend_event(event.clone());

        // Another thread is not captured by this guard.
        std::thread::spawn(|| {
            emit_backend_event(BackendEvent::TaskChanged {
                task_id: 9,
                folder_id: None,
                status: None,
                previous_status: None,
                deleted: true,
            });
        })
        .join()
        .expect("thread");

        assert_eq!(recorder.events(), vec![event.clone()]);
        assert_eq!(recorder.take(), vec![event]);
        assert!(recorder.events().is_empty());
        drop(guard);
        assert!(!capture::active());
    }

    #[test]
    fn events_capture_guards_nest() {
        let (outer, outer_guard) = capture::record();
        {
            let (inner, _inner_guard) = capture::record();
            emit_backend_event(BackendEvent::GitCommitted {
                folder_id: None,
                path: "/a".to_owned(),
                files: 1,
                commit: None,
            });
            assert_eq!(inner.events().len(), 1);
        }
        emit_backend_event(BackendEvent::GitCommitted {
            folder_id: None,
            path: "/b".to_owned(),
            files: 1,
            commit: None,
        });
        let events = outer.events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            BackendEvent::GitCommitted { path, .. } if path == "/b"
        ));
        drop(outer_guard);
    }

    #[tokio::test]
    async fn events_capture_covers_tasks_of_a_current_thread_runtime() {
        let (recorder, _guard) = capture::record();
        tokio::spawn(async {
            emit_backend_event(BackendEvent::ConversationChanged {
                conversation_id: 4,
                change: ConversationChangeKind::Updated,
                status: None,
            });
        })
        .await
        .expect("task");
        assert_eq!(recorder.events().len(), 1);
    }
}
