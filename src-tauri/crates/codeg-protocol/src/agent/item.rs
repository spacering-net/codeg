//! Conversation items (DESIGN §2.3 "Item types"). Live drivers and the
//! history parsers emit the same items with the same ids.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::failure::Failure;
use super::ids::{ItemId, RequestId, TurnId};
use super::instance::AgentInstanceId;
use super::moves::{MoveMethod, MoveReason};
use super::request::{AnswerOrigin, OptionIntent};
use super::source::OutReason;

/// The most an [`ItemBody::Unmodelled`] item keeps of a native frame, in bytes
/// of serialized JSON. A longer frame is dropped and `truncated` is set.
pub const UNMODELLED_PAYLOAD_CAP: usize = 16 * 1024;

/// One transcript item: the common fields plus its body, flattened
/// (`{"id", "status", "type": "tool_call", …}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// The item this one nests under: a tool call inside a subagent, reasoning
    /// or text attributed to a subagent's tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<ItemId>,
    pub status: ItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    #[serde(flatten)]
    pub body: ItemBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Cancelled,
    /// Half-streamed output a retry or the CLI dropped (Claude
    /// `abandoned_blocks`, a retried stream, Codex `willRetry` + a superseding
    /// item). The reducer removes the item and its dependents; closing every
    /// open item at turn end skips it (§16.1).
    Retracted,
}

/// How far a running subagent is. Live only: history has no record of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SubagentProgress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// How much of its context window is used, 0 to 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_percent: Option<f64>,
}

/// What an item is. Open: an unknown `type` reads as [`ItemBody::Unknown`],
/// which the UI renders like `unmodelled`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ItemBody {
    UserMessage {
        source: UserMessageSource,
        content: Vec<UserBlock>,
        /// The dispatch that delivered it (`Dispatch.op_id`), for prompts and
        /// steers Codeg sent. Of a [`UserMessageSource::Collab`] it is there
        /// in history as well, and names the delivery.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op_id: Option<String>,
    },
    AssistantText {
        text: String,
    },
    Reasoning {
        text: String,
    },
    ToolCall(Box<ToolCall>),
    /// A plan the agent proposed (plan mode / a Codex plan item), as markdown.
    Plan {
        text: String,
    },
    /// The agent's to-do list, replaced whole on every update.
    Todo {
        entries: Vec<TodoEntry>,
    },
    ImageGeneration {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    /// A native subagent (Claude `Agent`/`Task`, Codex `spawn_agent`): its
    /// items nest under it through `parent_id`.
    Subagent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// The native subagent type (`Explore`, `worker`, …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        /// How long its run took, where the agent reports it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        /// How far it is, where the agent reports it; only while it runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<SubagentProgress>,
    },
    /// Work the agent left running: a background shell, a monitor, a workflow,
    /// a turn the agent started itself. Running = `in_progress`; the terminal
    /// statuses say how it ended. `SessionState` derives "background work
    /// outstanding" from these (turn-end holds, idle sweeps).
    BackgroundTask {
        task_id: String,
        kind: BackgroundTaskKind,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Whether `stop_task` is offered for it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        can_stop: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        /// Absolute path of the task's output file, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_path: Option<String>,
        /// The tool call that started it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call: Option<ItemId>,
        /// A multi-step task's current phase (a Grok workflow).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        /// The child agent the task is running right now (a Grok workflow).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_agent: Option<String>,
        /// The tool the task called last.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_tool: Option<String>,
    },
    /// A Codeg delegation (`delegate_to_agent`): a child conversation. Its
    /// `parent_id` is the delegating tool call.
    Delegation {
        /// The delegation's task id (`task_id=<id>` in the running ack).
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_conversation_id: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_connection_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentInstanceId>,
        /// A bounded preview of the delegated task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
        /// The assistant the child runs as, when it runs as one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assistant_id: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assistant_name: Option<String>,
    },
    /// Something to tell the user that isn't the agent's reply: a CLI warning
    /// (Pi stderr `Warning:`), an account switch, withdrawn requests.
    Notice {
        severity: NoticeSeverity,
        /// The text as is; the fallback when `code` is absent or unknown.
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Set for Codeg's own notices, which the UI localizes from `code` and
        /// `params`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<NoticeCode>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, String>,
    },
    /// A failure shown in the transcript.
    Error {
        failure: Failure,
    },
    /// The conversation changed instance here, or its session (the two are the
    /// same then). Only a move into a new session (`MoveMethod::opens_segment`)
    /// opens a new transcript segment; one that goes on in the same session
    /// only marks the change. Segments carry their own instance, so the contract
    /// never assumes one kind per conversation.
    SegmentBoundary {
        from_instance: AgentInstanceId,
        to_instance: AgentInstanceId,
        method: MoveMethod,
        reason: MoveReason,
        /// What was the matter with `from_instance`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        because: Option<OutReason>,
        /// The allowance that ran out: a usage window's id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<String>,
        /// The model it goes on with, when that is another one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// A native frame no item models, kept visible. `payload` is at most
    /// [`UNMODELLED_PAYLOAD_CAP`] bytes of JSON; a larger one is dropped (a
    /// compaction's loses its summary first) and `truncated` set.
    Unmodelled {
        /// The frame's native type or method.
        frame: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    #[serde(other)]
    Unknown,
}

/// Where a user message came from. Open: unknown reads as `Unknown`, shown as
/// a plain user message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UserMessageSource {
    /// A prompt Codeg sent.
    Prompt,
    /// A steer injected into a running turn.
    Steer,
    /// The CLI rewrote what was sent (a hook, a command expansion).
    Rewritten,
    /// Text the agent or CLI put in the user role itself (a task
    /// notification).
    Agent,
    /// A message from a peer session (Claude, §16.1).
    Peer,
    /// A message between agents, Codeg's word to one, or the user's answer to
    /// its question; one or several, delivered together. The text tags what each
    /// is and who sent it (`codeg_history::acp::agent_messages`).
    Collab,
    #[serde(other)]
    Unknown,
}

/// One block of a user message (the same projection rule as
/// `codeg_history::acp::types::UserTurnBlock`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UserBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
}

/// A tool call (DESIGN §2.3 "`tool_call` fields"). The item's `status` is the
/// call's status; its `parent_id` nests it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The tool's native name (`Bash`, `exec_command`, `mcp__srv__tool`).
    pub name: String,
    /// The family the UI renders it as; the frontend branches only on this.
    pub canonical: ToolCanonical,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The ACP tool kind, when the agent gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    /// The structured arguments, once complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// The raw arguments while they stream (the `input` text channel).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_streaming: Option<String>,
    /// The output so far (`item.append_output` appends or replaces it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The files it changes: several files, deletes and renames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<FileChange>,
    /// The terminal it runs in, when the agent reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<Location>,
    /// The latest approval asked for this call; one call can carry several
    /// approvals in a row (§16.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ToolApproval>,
    /// The subagent item this call started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_ref: Option<ItemId>,
    /// Driver-private leftovers. The frontend never reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
}

/// The closed set of tool families the UI renders. Open only for reading
/// stored items: an unknown value reads as [`ToolCanonical::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCanonical {
    /// Runs a command (`Bash`, `exec_command`, `shell`).
    Shell,
    /// Reads or stops a background task's output (`BashOutput`, `TaskOutput`,
    /// `KillShell`, `TaskStop`, `write_stdin`).
    Background,
    Read,
    Write,
    /// Edits files (`Edit`, `MultiEdit`, `apply_patch`, `NotebookEdit`).
    Edit,
    /// Searches file contents (`Grep`).
    Search,
    /// Finds or lists files (`Glob`, `LS`).
    Glob,
    WebFetch,
    WebSearch,
    /// Updates the to-do list (`TodoWrite`, `update_plan`, `TaskCreate`,
    /// `TaskUpdate`, `TaskList`).
    Todo,
    /// Starts a native subagent (`Agent`, `Task`, `spawn_agent`).
    Subagent,
    /// Enters or leaves plan mode (`EnterPlanMode`, `ExitPlanMode`).
    PlanMode,
    /// Asks the user (`AskUserQuestion`, codeg-mcp `ask_user_question`).
    Question,
    Skill,
    Monitor,
    /// Shows an image file (`view_image`).
    ImageView,
    /// Sets or checks a goal.
    Goal,
    Lsp,
    /// A codeg-mcp tool (delegation, feedback, workbench); `name` says which.
    Codeg,
    /// Any other MCP tool.
    Mcp,
    #[serde(other)]
    Other,
}

/// The ACP tool kinds. Open: unknown reads as [`ToolKind::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[serde(other)]
    Other,
}

/// One file a tool call changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub op: FileOp,
    pub path: String,
    /// The old path of a move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_path: Option<String>,
    /// The whole file before / after, when the agent sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<DiffHunk>,
    /// A unified diff, when that is all the agent sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOp {
    Add,
    Update,
    Delete,
    Move,
}

/// One diff hunk; each line keeps its `' '`, `'+'` or `'-'` prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// The latest approval of a tool call: the request, and once answered, what
/// was chosen and by whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolApproval {
    pub request_id: RequestId,
    /// The chosen option's native id; absent while open or when withdrawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    /// The chosen option's label, in the agent's words; for a review
    /// ([`AnswerOrigin::AutoReview`]), why it decided so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<OptionIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AnswerOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
}

/// An image: inline base64 `data`, a `uri` (a saved file), or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoEntry {
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// Open: unknown reads as [`BackgroundTaskKind::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BackgroundTaskKind {
    Shell,
    Monitor,
    Workflow,
    /// A sub-agent.
    Agent,
    /// A turn the agent started itself (it keeps a hold open but is not one
    /// of the things waited for).
    Turn,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeSeverity {
    Info,
    Warning,
    Error,
}

/// Codeg's own notices. Open: unknown reads as [`NoticeCode::Other`] and the
/// UI shows `text`. The `params` each one fills are listed per variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NoticeCode {
    /// The conversation couldn't go on with another source and stayed where it
    /// was, though nobody asked for that. Params: `to` (an instance id),
    /// `error`.
    NotSwitched,
    /// The user had all of the conversation go along to another source, and only
    /// the latest did. Params: `to` (an instance id).
    NotKeptWhole,
    /// Requests that outlive the turn were withdrawn by a move (§5B).
    /// Params: `count`.
    RequestsWithdrawn,
    /// Background work was stopped for a move (§5B, §5C). Params: `tasks`
    /// (newline-separated names).
    BackgroundWorkStopped,
    /// An unattended run started without the folder's own config (§6).
    /// Params: `path`.
    FolderConfigSkipped,
    /// "Repair shared folder" moved conflicting entries aside (§5A).
    /// Params: `moved` (newline-separated paths).
    SharedFolderRepaired,
    /// The agent didn't respond to a stop, so its process was restarted under
    /// the conversation. Params: `instance`; `count`, the background tasks
    /// that ended with it, when there were any.
    AgentRestarted,
    /// A stop the agent hasn't answered, on a process other conversations
    /// use too: the turn stays open until it ends, and what is sent meanwhile
    /// waits for it. Params: `instance`.
    StopWaiting,
    /// The agent asked for something this version of Codeg doesn't know, and
    /// Codeg declined it. Params: `instance`; `name`, what the agent calls it.
    RequestDeclined,
    /// A session the conversation has left can't be read any more: what was said
    /// there is missing from here.
    HistoryUnreadable,
    #[serde(other)]
    Other,
}
