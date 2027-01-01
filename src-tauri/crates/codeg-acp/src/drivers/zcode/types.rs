//! zcode driver: `types`. The parts of ZCode's app-server protocol that the
//! driver uses, each named after the schema it reads (`packages/shared`:
//! `zcode-protocol-v4`, and `zcode-protocol` for the older calls; runtime
//! 0.18.4).
//!
//! What ZCode sends is read leniently:
//!
//! - an unknown field is ignored, and an unknown word of a list of words is
//!   that enum's `Unknown`;
//! - a row, a request or a delta Codeg doesn't know, or one that doesn't fit,
//!   is `Unknown`: never an error, and never the end of a conversation;
//! - an entry of any other list that can't be read is left out ([`readable`]).
//!
//! What Codeg sends is checked strictly at the other end, where one field too
//! many is refused: these types write the fields ZCode names and no other.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::driver::McpServer;
use crate::drivers::{CODEG_MCP_CALL_LIMIT, CODEG_MCP_SERVER};

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// The entries of a list that can be read; the others are left out.
pub fn readable<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let entries = Option::<Vec<Value>>::deserialize(deserializer)?;
    Ok(entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

/// A value that may be missing, or of a shape Codeg doesn't know.
fn if_readable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// A count, which JavaScript may write as a fraction.
fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    // A cast from a float saturates, and is 0 for what is no number.
    Ok(f64::deserialize(deserializer)?.round() as u64)
}

fn some_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let number = Option::<f64>::deserialize(deserializer)?;
    Ok(number.map(|number| number.round() as u64))
}

/// A time as ZCode writes one: milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Millis(pub i64);

impl Millis {
    pub fn now() -> Self {
        Self(Utc::now().timestamp_millis())
    }

    pub fn at(self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp_millis(self.0)
    }
}

impl<'de> Deserialize<'de> for Millis {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(f64::deserialize(deserializer)?.round() as i64))
    }
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

/// The folder a call is about. Its key is its path: that of a worktree would be
/// another only for one ZCode manages itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub workspace_path: String,
    pub workspace_key: String,
}

impl Workspace {
    pub fn new(path: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            workspace_key: path.clone(),
            workspace_path: path,
        }
    }
}

/// `ModelSelection`: a model, and how hard it is to think.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub provider_id: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptions>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOptions {
    /// One of the model's [`ModelReasoning::levels`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_level: Option<String>,
}

/// A file that was uploaded, for a message to name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRef {
    #[serde(rename = "ref")]
    pub reference: String,
    pub file_name: String,
    pub mime: String,
    #[serde(deserialize_with = "count")]
    pub bytes: u64,
}

/// How a message is to be taken up, or was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Delivery {
    /// At once. As a wish it **breaks off the turn that runs** and pauses the
    /// goal; as an answer it says that none ran.
    StartNow,
    /// As a turn of its own, once the one that runs is over. At once when none
    /// does.
    Queue,
    /// In the turn that runs. As a turn of its own when none does, or when it is
    /// over before the message was taken up.
    Guide,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// A row's number in its conversation. Later rows have higher ones, and none is
/// used twice, also not by another process of the same conversation.
pub type RowId = u64;

/// `ConversationRow`: one line of a conversation as ZCode shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: RowId,
    /// The turn it belongs to: `msg_…`, or `turn_…` for one without a message.
    pub turn_id: String,
    /// What it is in ZCode's database: a message's id for what the user or the
    /// model wrote, the call's for a tool call, the agent's for a sub-agent.
    pub entity_id: Option<String>,
    pub created_at: Millis,
    pub actions: RowActions,
    pub body: RowBody,
}

/// What a row can be named for in a command ([`RowTarget`]) now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RowActions {
    pub can_fork: bool,
    pub can_edit: bool,
    pub can_rewind_files: bool,
}

impl<'de> Deserialize<'de> for Row {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Base {
            #[serde(deserialize_with = "count")]
            row_id: RowId,
            turn_id: String,
            #[serde(default)]
            entity_id: Option<String>,
            #[serde(default)]
            created_at: Millis,
            #[serde(default)]
            actions: RowActions,
        }
        let row = Value::deserialize(deserializer)?;
        let base = Base::deserialize(&row).map_err(D::Error::custom)?;
        Ok(Self {
            id: base.row_id,
            turn_id: base.turn_id,
            entity_id: base.entity_id,
            created_at: base.created_at,
            actions: base.actions,
            body: RowBody::read(row),
        })
    }
}

impl Row {
    /// Its turn, when it is the row a turn begins and ends with.
    pub fn header(&self) -> Option<&TurnHeader> {
        match &self.body {
            RowBody::TurnHeader(header) => Some(header),
            _ => None,
        }
    }

    /// Whether more is to come of it.
    pub fn is_open(&self) -> bool {
        match &self.body {
            RowBody::TurnHeader(header) => header.state == TurnState::Running,
            RowBody::AssistantText(text) => text.state == TextState::Streaming,
            RowBody::Reasoning(text) => text.state == TextState::Streaming,
            RowBody::ToolCall(call) => matches!(
                call.status,
                ToolStatus::InputStreaming | ToolStatus::PendingApproval | ToolStatus::Running
            ),
            RowBody::Subagent(agent) => agent.status == SubagentStatus::Running,
            RowBody::Marker(marker) => matches!(
                &marker.marker,
                Marker::Compact {
                    status: CompactStatus::Running,
                    ..
                } | Marker::GoalVerify {
                    outcome: GoalOutcome::Running,
                    ..
                }
            ),
            RowBody::UserInput(_) | RowBody::Unknown { .. } => false,
        }
    }

    /// The text a [`Delta::Grew`] with `path` adds to.
    pub fn text_mut(&mut self, path: TextPath) -> Option<&mut String> {
        match (&mut self.body, path) {
            (RowBody::AssistantText(row), TextPath::Text) => Some(&mut row.text),
            (RowBody::Reasoning(row), TextPath::Text) => Some(&mut row.text),
            (RowBody::ToolCall(row), TextPath::Input) => Some(&mut row.input_text),
            (RowBody::ToolCall(row), TextPath::Output) => {
                row.output.as_mut().map(|output| &mut output.text)
            }
            (RowBody::Subagent(row), TextPath::Summary) => Some(&mut row.summary_text),
            _ => None,
        }
    }
}

/// What a row says, by its `kind`.
#[derive(Debug, Clone, PartialEq)]
pub enum RowBody {
    TurnHeader(TurnHeader),
    UserInput(UserInput),
    AssistantText(AssistantText),
    Reasoning(Reasoning),
    ToolCall(Box<ToolCall>),
    Subagent(Subagent),
    /// `timelineMarker`.
    Marker(MarkerRow),
    /// `hookInvocation`, `artifact`, and whatever comes later: the row as it
    /// came.
    Unknown {
        kind: String,
        raw: Value,
    },
}

impl RowBody {
    fn read(row: Value) -> Self {
        let kind = row["kind"].as_str().unwrap_or_default().to_owned();
        let body = match kind.as_str() {
            "turnHeader" => TurnHeader::deserialize(&row).map(Self::TurnHeader),
            "userInput" => UserInput::deserialize(&row).map(Self::UserInput),
            "assistantText" => AssistantText::deserialize(&row).map(Self::AssistantText),
            "reasoning" => Reasoning::deserialize(&row).map(Self::Reasoning),
            "toolCall" => ToolCall::deserialize(&row).map(|call| Self::ToolCall(Box::new(call))),
            "subagent" => Subagent::deserialize(&row).map(Self::Subagent),
            "timelineMarker" => MarkerRow::deserialize(&row).map(Self::Marker),
            _ => return Self::Unknown { kind, raw: row },
        };
        body.unwrap_or(Self::Unknown { kind, raw: row })
    }
}

/// The row of a turn: it comes before what the turn says, but for a
/// [`Marker::ModelChange`], and its state is the turn's.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnHeader {
    pub origin: TurnOrigin,
    /// The command that started it. One ZCode started itself has none, or an id
    /// that isn't Codeg's.
    #[serde(default)]
    pub source_command_id: Option<String>,
    pub state: TurnState,
    #[serde(default)]
    pub started_at: Millis,
    #[serde(default)]
    pub ended_at: Option<Millis>,
    /// Without the time it waited for the user.
    #[serde(default, deserialize_with = "some_count")]
    pub active_ms: Option<u64>,
    #[serde(default, deserialize_with = "some_count")]
    pub output_tokens: Option<u64>,
    /// The background work whose end started it.
    #[serde(default, deserialize_with = "if_readable")]
    pub origin_meta: Option<OriginMeta>,
    /// What `Write` and `Edit` changed in it.
    #[serde(default, deserialize_with = "if_readable")]
    pub file_changes: Option<FileChanges>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnOrigin {
    UserInput,
    /// Background work ended, and the agent is told.
    BackgroundResult,
    /// The goal isn't reached yet.
    GoalContinuation,
    /// [`Command::EditUserQuery`].
    EditRerun,
    WorkflowLaunch,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnState {
    Running,
    CompletedSuccess,
    /// Stopped, or its process went away.
    CompletedInterrupted,
    /// Why is the conversation's [`Control::last_error`], until another turn runs
    /// or fails.
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OriginMeta {
    /// `bash`, `subagent` or `workflow`.
    pub background_source: Option<String>,
    pub title: Option<String>,
    /// [`BackgroundWork::work_id`].
    pub work_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileChanges {
    #[serde(deserialize_with = "count")]
    pub additions: u64,
    #[serde(deserialize_with = "count")]
    pub deletions: u64,
    #[serde(deserialize_with = "count")]
    pub files: u64,
    /// `active`, or `reverted` once [`Command::ApplyFileRewind`] took them back.
    pub state: Option<String>,
}

/// A message to the agent. A turn has none when what started it isn't shown.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInput {
    pub text: String,
    pub origin: InputOrigin,
    /// It joined a turn that ran ([`Delivery::Guide`]).
    #[serde(default)]
    pub guided: bool,
    /// The command it was sent with: for one that was sent anew that is
    /// [`Command::EditUserQuery`].
    #[serde(default)]
    pub source_command_id: Option<String>,
    /// The one it was first sent with, however often it was sent anew.
    #[serde(default)]
    pub root_source_command_id: Option<String>,
    /// `sendGoalCommand` for a goal: `text` is it without `/goal` then.
    #[serde(default)]
    pub input_kind: Option<String>,
    #[serde(default, deserialize_with = "readable")]
    pub attachments: Vec<AttachmentRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputOrigin {
    /// Whoever sent it: also a sub-agent's task has this one.
    RealUser,
    BackgroundResult,
    GoalContinuation,
    /// Another agent's message.
    Mailbox,
    Synthetic,
    WorkflowLaunch,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantText {
    /// The message it is a part of.
    #[serde(default)]
    pub assistant_response_id: Option<String>,
    pub text: String,
    /// One that is complete may stream again, when the model goes on where its
    /// output limit cut it off.
    pub state: TextState,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reasoning {
    /// The message it is a part of.
    #[serde(default)]
    pub assistant_response_id: Option<String>,
    pub text: String,
    pub state: TextState,
    #[serde(default, deserialize_with = "some_count")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextState {
    Streaming,
    Complete,
    Interrupted,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// The message it is a part of.
    #[serde(default)]
    pub assistant_response_id: Option<String>,
    pub tool_call_id: String,
    pub tool_name: String,
    pub status: ToolStatus,
    /// The input as the model writes it: JSON once it is whole.
    #[serde(default)]
    pub input_text: String,
    #[serde(default)]
    pub input: Option<Value>,
    /// What the agent got. A command in the background has two in turn: that it
    /// runs, as which work and where its output goes, then that it has ended.
    #[serde(default, deserialize_with = "if_readable")]
    pub output: Option<ToolOutput>,
    /// `mcp_tool` names the server and the tool; others are ZCode's own views.
    #[serde(default)]
    pub display: Option<Value>,
    #[serde(default, deserialize_with = "if_readable")]
    pub error: Option<ToolError>,
    /// What a command has written so far.
    #[serde(default, deserialize_with = "if_readable")]
    pub output_preview: Option<OutputPreview>,
    /// The [`PendingInteraction`] it waits for, or waited for.
    #[serde(default)]
    pub approval_interaction_id: Option<String>,
    #[serde(default)]
    pub backgrounded: bool,
    #[serde(default)]
    pub work_id: Option<String>,
    #[serde(default)]
    pub started_at: Option<Millis>,
    #[serde(default)]
    pub ended_at: Option<Millis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolStatus {
    InputStreaming,
    PendingApproval,
    Running,
    Success,
    Error,
    Cancelled,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolOutput {
    pub text: String,
    /// By its `kind`: `file_diff` holds a patch, `mcp_tool`, `task_stop`, ….
    #[serde(default)]
    pub display: Option<Value>,
    /// How long it was, when `text` is only its two ends.
    #[serde(default, deserialize_with = "if_readable")]
    pub truncated: Option<Truncated>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Truncated {
    #[serde(deserialize_with = "count")]
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolError {
    pub code: String,
    pub message: String,
}

/// The end of a running command's output, at most 4,096 characters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputPreview {
    /// The last lines of `full_text`.
    pub text: String,
    #[serde(default)]
    pub full_text: String,
    #[serde(default, deserialize_with = "count")]
    pub total_bytes: u64,
}

/// A sub-agent. The call that started it has a row of its own.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subagent {
    #[serde(default)]
    pub parent_tool_call_id: Option<String>,
    pub subagent_type: String,
    pub status: SubagentStatus,
    /// What it is doing, and in the end what it did.
    #[serde(default)]
    pub summary_text: String,
    /// Its conversation, which is followed like any other.
    #[serde(default)]
    pub child_session_id: Option<String>,
    #[serde(default)]
    pub backgrounded: bool,
    #[serde(default)]
    pub work_id: Option<String>,
    #[serde(default)]
    pub started_at: Option<Millis>,
    #[serde(default)]
    pub ended_at: Option<Millis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubagentStatus {
    Running,
    Success,
    Failed,
    Cancelled,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkerRow {
    #[serde(default)]
    pub source_command_id: Option<String>,
    pub marker: Marker,
}

/// `TimelineMarkerPayload`, by its `type`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Marker {
    Compact {
        origin: CompactOrigin,
        status: CompactStatus,
        #[serde(default, deserialize_with = "some_count")]
        tokens_before: Option<u64>,
        #[serde(default, deserialize_with = "some_count")]
        tokens_after: Option<u64>,
    },
    /// This conversation is a fork.
    ForkNotice {
        parent_session_id: String,
    },
    /// This one was forked.
    ForkCreated {
        child_session_id: String,
    },
    /// Before the header of the first turn on that model.
    ModelChange {
        to_provider: String,
        to_model: String,
        #[serde(default)]
        to_thought: Option<String>,
    },
    GoalSet {
        objective: String,
    },
    GoalVerify {
        #[serde(deserialize_with = "count")]
        iteration: u64,
        outcome: GoalOutcome,
        #[serde(default)]
        detail: Option<String>,
    },
    RetryNotice {
        #[serde(deserialize_with = "count")]
        attempt: u64,
        reason_code: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompactOrigin {
    Manual,
    Auto,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompactStatus {
    Running,
    Success,
    Failed,
    /// There was nothing to compact.
    Noop,
    Cancelled,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// What a conversation is besides its rows: the snapshot's other keys. Those
/// Codeg has no use for are left out, and `control.phase` is on purpose: it lags
/// behind the rows, which say when a turn begins and ends.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// What a command that depends on what the user saw is checked against
    /// ([`Base`]).
    pub revision: u64,
    pub meta: Meta,
    pub control: Control,
    pub config: Config,
    pub usage: Usage,
    pub queue: Queue,
    /// The messages it has taken that neither wait in the queue nor have a turn
    /// yet. The first one of a conversation is here until the `SessionStart`
    /// hooks have run, for as long as they take.
    pub accepted: Vec<PendingCommand>,
    /// What the user is asked, the oldest first. A sub-agent's, at any depth,
    /// are the main conversation's, and answered there.
    pub pending: Vec<PendingInteraction>,
    /// The work that goes on when a turn is over, and for a while what became of
    /// it.
    pub background: Vec<BackgroundWork>,
    pub subagents: Subagents,
    pub goal: Option<Goal>,
    /// The agent's list of things to do.
    pub plan: Option<Plan>,
}

impl State {
    /// Put in place what `patch` holds: each key wholly, never merged. A value
    /// that can't be read leaves what there was.
    pub fn patch(&mut self, patch: Map<String, Value>) {
        fn set<T: DeserializeOwned>(slot: &mut T, value: Value) {
            if let Ok(value) = serde_json::from_value(value) {
                *slot = value;
            }
        }
        fn set_list<T: DeserializeOwned>(slot: &mut Vec<T>, value: Value) {
            if let Ok(entries) = readable(value) {
                *slot = entries;
            }
        }
        for (key, value) in patch {
            match key.as_str() {
                "revision" => {
                    if let Some(revision) = value.as_f64() {
                        self.revision = revision.round() as u64;
                    }
                }
                "meta" => set(&mut self.meta, value),
                "control" => set(&mut self.control, value),
                "config" => set(&mut self.config, value),
                "usage" => set(&mut self.usage, value),
                "queue" => set(&mut self.queue, value),
                "pendingCommands" => set_list(&mut self.accepted, value),
                "pendingInteractions" => set_list(&mut self.pending, value),
                "backgroundWorks" => set_list(&mut self.background, value),
                "subagents" => set(&mut self.subagents, value),
                "goal" => set(&mut self.goal, value),
                "plan" => set(&mut self.plan, value),
                _ => {}
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Meta {
    pub title: String,
    /// `default`, `generated` or `custom`.
    pub title_source: String,
}

/// `SessionControl`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Control {
    /// What a stop would end.
    #[serde(deserialize_with = "readable")]
    pub active_works: Vec<ActiveWork>,
    /// Why the last turn failed. Gone when the next one begins.
    #[serde(deserialize_with = "if_readable")]
    pub last_error: Option<SessionError>,
    /// The model is asked again: the only sign of it.
    #[serde(deserialize_with = "if_readable")]
    pub api_retry: Option<ApiRetry>,
}

impl Control {
    /// Whether a turn runs. A goal's verification, a compaction and a sub-agent
    /// are works of their own.
    pub fn runs_turn(&self) -> bool {
        self.active_works.iter().any(|work| {
            matches!(
                work.kind,
                ActiveWorkKind::PrimaryTurn | ActiveWorkKind::GoalContinuation
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveWork {
    pub kind: ActiveWorkKind,
    /// For [`Command::Stop`], so that a late one ends nothing else.
    #[serde(default)]
    pub foreground_execution_id: Option<String>,
    #[serde(default)]
    pub source_command_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActiveWorkKind {
    PrimaryTurn,
    ForegroundSubagent,
    Compact,
    GoalVerifier,
    GoalContinuation,
    TurnSteer,
    #[serde(other)]
    Unknown,
}

/// `SessionErrorInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionError {
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub recoverable: bool,
    #[serde(default)]
    pub at: Millis,
    /// `provider`, `runtime`, `tool` or `network`.
    #[serde(default)]
    pub source: String,
    /// ZCode's words for its log.
    #[serde(default)]
    pub detail: Option<String>,
    /// The provider's own words.
    #[serde(default)]
    pub underlying_error_message: Option<String>,
    #[serde(default, deserialize_with = "if_readable")]
    pub attribution: Option<ErrorAttribution>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ErrorAttribution {
    /// `rate_limit`, `invalid_request`, …: an open list.
    pub reason: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    /// The provider's HTTP status.
    pub status_code: Option<u16>,
    pub provider_error_code: Option<String>,
    pub retryable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRetry {
    #[serde(deserialize_with = "count")]
    pub attempt: u64,
    #[serde(deserialize_with = "count")]
    pub max_attempts: u64,
    pub next_retry_at: Millis,
    /// `fault.provider.rateLimited`, ….
    pub reason_code: String,
}

/// `SessionConfigState`: what the conversation runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub provider: String,
    pub model: String,
    /// The reasoning level, one of `thought_levels`; empty when the model has
    /// none.
    pub thought: String,
    pub thought_levels: Vec<String>,
    /// `build`, `edit`, `guarded` or `yolo`.
    pub mode: String,
    /// Plan mode, which goes with any of them.
    pub plan_enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Usage {
    #[serde(deserialize_with = "if_readable")]
    pub context_window: Option<ContextWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextWindow {
    #[serde(deserialize_with = "count")]
    pub used_tokens: u64,
    #[serde(deserialize_with = "count")]
    pub max_tokens: u64,
}

/// `QueueState`: the messages the agent hasn't taken up.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Queue {
    #[serde(deserialize_with = "readable")]
    pub items: Vec<QueueItem>,
    /// Whether they start turns by themselves. Not after a stop: what waited
    /// then waits on, and holds up every message after it
    /// ([`HeldQueue`]).
    pub auto_drain: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            auto_drain: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    /// `queue_` and the command's id.
    pub queue_item_id: String,
    pub source_command_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, deserialize_with = "if_readable")]
    pub delivery: Option<QueuedAs>,
}

/// How a message waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct QueuedAs {
    /// [`Delivery::Guide`] for as long as it is to join the turn that runs.
    /// [`Delivery::Queue`] once it isn't, whatever was asked for: one with files
    /// never is.
    pub admitted: Delivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCommand {
    pub command_id: String,
}

/// `PendingInteraction`: a request to the user. It is gone once it has its
/// answer, whoever gave it, and when nobody needs one any more.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingInteraction {
    pub interaction_id: String,
    pub created_at: Millis,
    pub payload: InteractionPayload,
}

impl<'de> Deserialize<'de> for PendingInteraction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            interaction_id: String,
            #[serde(default)]
            created_at: Millis,
            #[serde(default)]
            payload: Value,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            interaction_id: raw.interaction_id,
            created_at: raw.created_at,
            payload: InteractionPayload::read(&raw.payload),
        })
    }
}

impl PendingInteraction {
    /// The sub-agent that asks.
    pub fn origin(&self) -> Option<&InteractionOrigin> {
        match &self.payload {
            InteractionPayload::Permission(ask) => ask.origin.as_ref(),
            InteractionPayload::UserInput(ask) => ask.origin.as_ref(),
            InteractionPayload::Unknown { .. } => None,
        }
    }
}

/// What the user is asked, by its `kind`.
#[derive(Debug, Clone, PartialEq)]
pub enum InteractionPayload {
    Permission(Box<PermissionAsk>),
    UserInput(Box<UserInputAsk>),
    /// `workspaceHookReview`, which nothing waits for, `pluginInstall`, and
    /// whatever comes later.
    Unknown {
        kind: String,
    },
}

impl InteractionPayload {
    fn read(payload: &Value) -> Self {
        let kind = payload["kind"].as_str().unwrap_or_default();
        let read = match kind {
            "permission" => {
                PermissionAsk::deserialize(payload).map(|ask| Self::Permission(Box::new(ask)))
            }
            "userInput" => {
                UserInputAsk::deserialize(payload).map(|ask| Self::UserInput(Box::new(ask)))
            }
            _ => {
                return Self::Unknown {
                    kind: kind.to_owned(),
                }
            }
        };
        read.unwrap_or(Self::Unknown {
            kind: kind.to_owned(),
        })
    }
}

/// `PermissionRequestPayload`: may this call run?
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionAsk {
    pub tool_call_id: String,
    pub tool_name: String,
    /// Why it is asked.
    #[serde(default)]
    pub summary: String,
    /// The call's input.
    #[serde(default)]
    pub detail: Value,
    /// Whether an answer may come with words for the agent.
    #[serde(default)]
    pub free_text: bool,
    #[serde(default, deserialize_with = "if_readable")]
    pub origin: Option<InteractionOrigin>,
    /// Offered beside `options`: allow this one and every later one.
    #[serde(default, deserialize_with = "if_readable")]
    pub full_access_option: Option<PermissionOption>,
    #[serde(default, deserialize_with = "readable")]
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub label: String,
    pub kind: PermissionOptionKind,
    /// What it does. The rules an "always" adds are in
    /// `permissionUpdates[].rules[]`, each `{toolName, ruleContent?}`.
    #[serde(default)]
    pub response: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    Deny,
    Custom,
    #[serde(other)]
    Unknown,
}

/// `UserInputRequestPayload`: a question of the agent's, or its plan, which is
/// one with `tool_name` `ExitPlanMode` and the plan in `input.plan`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputAsk {
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub free_text: bool,
    /// What is typed is a secret.
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub input: Option<Value>,
    #[serde(default, deserialize_with = "readable")]
    pub questions: Vec<AskedQuestion>,
    #[serde(default, deserialize_with = "if_readable")]
    pub origin: Option<InteractionOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskedQuestion {
    /// Its key in the answers, too.
    pub question: String,
    #[serde(default)]
    pub header: String,
    #[serde(default, deserialize_with = "readable")]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct QuestionOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
}

/// `ZCodeInteractionRequestOrigin`: which sub-agent asks, however deep.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionOrigin {
    pub agent_type: String,
    pub child_session_id: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// `BackgroundWorkSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundWork {
    /// `exec_…` for a command, the agent's id for a sub-agent.
    pub work_id: String,
    pub kind: WorkKind,
    #[serde(default)]
    pub title: String,
    pub status: WorkStatus,
    #[serde(default)]
    pub started_at: Millis,
    #[serde(default)]
    pub ended_at: Option<Millis>,
    /// Whether [`Command::CancelBackgroundWork`] can end it.
    #[serde(default)]
    pub cancellable: bool,
    /// A sub-agent's conversation.
    #[serde(default)]
    pub child_session_id: Option<String>,
    #[serde(default)]
    pub result_summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkKind {
    Bash,
    Subagent,
    Workflow,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkStatus {
    Running,
    /// It has ended, and the agent isn't told yet. The entry goes when it is.
    ResultPending,
    Failed,
    Cancelled,
    #[serde(other)]
    Unknown,
}

/// `SubagentProjectionState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Subagents {
    /// The conversations of all there were, the oldest first.
    pub child_session_ids: Vec<String>,
    #[serde(deserialize_with = "readable")]
    pub running: Vec<RunningSubagent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningSubagent {
    pub child_session_id: String,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub subagent_type: String,
    #[serde(default)]
    pub title: String,
    /// What it can be ended by, in the background or not.
    #[serde(default, deserialize_with = "if_readable")]
    pub stop_control: Option<StopControl>,
}

/// What [`Command::StopSubagent`] names a sub-agent by.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopControl {
    /// The agent's id: the `entity_id` of its [`Subagent`] row, and the
    /// [`BackgroundWork::work_id`] of one in the background.
    pub task_id: String,
    /// This run of it: after another message to it there is a new one.
    pub execution_id: String,
}

/// `GoalState`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Goal {
    #[serde(default)]
    pub target_id: String,
    pub objective: String,
    pub status: GoalStatus,
    #[serde(default, deserialize_with = "count")]
    pub iteration: u64,
    #[serde(default, deserialize_with = "readable")]
    pub verifications: Vec<GoalVerification>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoalStatus {
    Active,
    Paused,
    /// A model reads whether it is reached. No turn runs meanwhile.
    Verifying,
    Verified,
    NotSatisfied,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalVerification {
    #[serde(deserialize_with = "count")]
    pub iteration: u64,
    pub outcome: GoalOutcome,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub next_action: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoalOutcome {
    Running,
    Pass,
    NotSatisfied,
    Failed,
    #[serde(other)]
    Unknown,
}

/// `PlanState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Plan {
    #[serde(deserialize_with = "readable")]
    pub items: Vec<PlanItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PlanItem {
    pub id: String,
    pub content: String,
    pub status: PlanStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// The topic a conversation's frames come under.
pub fn topic_of(session: &str) -> String {
    format!("conversation/{session}")
}

/// The params of `v4/conversation/frame`: a frame, or a piece of a long one.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FrameEnvelope {
    Complete {
        /// One that isn't of the last subscription is stale.
        subscription_id: String,
        frame: Frame,
    },
    /// The pieces' data put together is the JSON of the `frame`. Each frame's
    /// come one after the other.
    Fragment {
        subscription_id: String,
        logical_frame_id: String,
        fragment_index: usize,
        fragment_count: usize,
        /// Of the whole.
        logical_bytes: usize,
        data_base64: String,
    },
}

/// What a followed conversation says next.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub session: String,
    /// It covers what came after `from`, up to and with `to`.
    pub from: u64,
    pub to: u64,
    pub payload: FramePayload,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FramePayload {
    /// All of it: first, and whenever ZCode can't tell what was missed. It may
    /// send one any time.
    Snapshot { snapshot: Box<Snapshot> },
    /// Maybe none, which only moves the count on.
    Deltas { deltas: Vec<Delta> },
}

impl<'de> Deserialize<'de> for Frame {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            topic: String,
            #[serde(deserialize_with = "count")]
            from_seq: u64,
            #[serde(deserialize_with = "count")]
            to_seq: u64,
            payload: FramePayload,
        }
        let raw = Raw::deserialize(deserializer)?;
        let session = raw.topic.strip_prefix("conversation/").ok_or_else(|| {
            D::Error::custom(format!("{} is no conversation's topic", raw.topic))
        })?;
        Ok(Self {
            session: session.to_owned(),
            from: raw.from_seq,
            to: raw.to_seq,
            payload: raw.payload,
        })
    }
}

/// `ConversationSnapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub session_id: String,
    /// The process's name for its count of this conversation: `seq`s of
    /// different ones have nothing to do with each other.
    pub log_epoch: String,
    pub seq: u64,
    pub rows: RowsWindow,
    pub state: State,
}

/// The last 60 rows of a conversation.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RowsWindow {
    #[serde(deserialize_with = "readable")]
    pub window: Vec<Row>,
    /// How many it has.
    #[serde(deserialize_with = "count")]
    pub total_count: u64,
    #[serde(deserialize_with = "some_count")]
    pub first_row_id: Option<RowId>,
}

impl<'de> Deserialize<'de> for Snapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            session_id: String,
            log_epoch: String,
            #[serde(deserialize_with = "count")]
            seq: u64,
            rows: RowsWindow,
            #[serde(flatten)]
            state: Map<String, Value>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let mut state = State::default();
        state.patch(raw.state);
        Ok(Self {
            session_id: raw.session_id,
            log_epoch: raw.log_epoch,
            seq: raw.seq,
            rows: raw.rows,
            state,
        })
    }
}

/// `ConversationDelta`: one change, by its `op`.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    /// `row.appended`.
    Appended(Row),
    /// `row.upserted`: the row as it is now, for one that is known.
    Upserted(Row),
    /// `row.removed`: this one and all after it are gone.
    Removed(RowId),
    /// `row.delta`: more of a text.
    Grew {
        row_id: RowId,
        path: TextPath,
        append: String,
    },
    /// `state.updated`, for [`State::patch`].
    State(Map<String, Value>),
    Unknown,
}

/// `StreamablePath`: which of a row's texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum TextPath {
    #[serde(rename = "text")]
    Text,
    #[serde(rename = "inputText")]
    Input,
    #[serde(rename = "output.text")]
    Output,
    #[serde(rename = "summaryText")]
    Summary,
    #[serde(other)]
    Unknown,
}

impl<'de> Deserialize<'de> for Delta {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "op", rename_all_fields = "camelCase")]
        enum Raw {
            #[serde(rename = "row.appended")]
            Appended { row: Row },
            #[serde(rename = "row.upserted")]
            Upserted { row: Row },
            #[serde(rename = "row.removed")]
            Removed {
                #[serde(deserialize_with = "count")]
                from_row_id: RowId,
            },
            #[serde(rename = "row.delta")]
            Grew {
                #[serde(deserialize_with = "count")]
                row_id: RowId,
                path: TextPath,
                append: String,
            },
            #[serde(rename = "state.updated")]
            State { patch: Map<String, Value> },
        }
        let raw = Value::deserialize(deserializer)?;
        Ok(match serde_json::from_value(raw) {
            Ok(Raw::Appended { row }) => Self::Appended(row),
            Ok(Raw::Upserted { row }) => Self::Upserted(row),
            Ok(Raw::Removed { from_row_id }) => Self::Removed(from_row_id),
            Ok(Raw::Grew {
                row_id,
                path,
                append,
            }) => Self::Grew {
                row_id,
                path,
                append,
            },
            Ok(Raw::State { patch }) => Self::State(patch),
            // `pluginUi.*`, `workflowRun.*`: none of them changes a row.
            Err(_) => Self::Unknown,
        })
    }
}

/// How far a conversation was read: what it is followed on from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub log_epoch: String,
    pub seq: u64,
}

/// `V4ConversationRowsRangeResult`: older rows, in order.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsPage {
    #[serde(deserialize_with = "readable")]
    pub rows: Vec<Row>,
    /// How far along the conversation was when it was read.
    #[serde(deserialize_with = "count")]
    pub at_seq: u64,
    pub at_log_epoch: String,
    /// Whether there are older ones still.
    pub has_more: bool,
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// The id of a command Codeg is about to send. ZCode does a command it knows by
/// its id once only, so sending it again is safe, and the turn or the message it
/// becomes names it.
pub fn new_command_id() -> String {
    format!("codeg_{}", uuid::Uuid::new_v4().simple())
}

/// The params of `v4/command`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEnvelope<'a> {
    pub workspace: &'a Workspace,
    pub command_id: &'a str,
    pub client_id: &'a str,
    /// `null` for [`Command::CreateSession`] alone.
    pub session_id: Option<&'a str>,
    #[serde(flatten)]
    pub command: &'a Command,
    pub issued_at: Millis,
    /// Needed where [`Command::needs_base`] says so.
    #[serde(flatten)]
    pub base: Option<&'a Base>,
}

/// What the sender knew of the conversation. ZCode refuses the command
/// (`stale`) when it isn't so any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Base {
    #[serde(rename = "baseRevision")]
    pub revision: u64,
    #[serde(rename = "baseLogEpoch")]
    pub log_epoch: String,
}

/// What the driver has ZCode do, by its `type` and with its `payload`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    content = "payload",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Command {
    CreateSession(Box<CreateSession>),
    SendText(SendText),
    /// A new goal, in the place of the one there is.
    SendGoalCommand(SendGoalCommand),
    /// Ends the turn that runs, or the compaction, pauses the goal, and holds
    /// what waits in the queue. Its answer doesn't say that the turn is over.
    Stop {
        /// [`ActiveWork::foreground_execution_id`]: when that isn't what runs,
        /// nothing is stopped.
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_foreground_execution_id: Option<String>,
    },
    /// Ends one [`BackgroundWork`]. Its agent is told, as of any other end.
    CancelBackgroundWork {
        work_id: String,
    },
    /// Ends one [`RunningSubagent`], by its [`StopControl`]. A turn that waits
    /// for it goes on, and the agent is told of one in the background.
    StopSubagent {
        task_id: String,
        execution_id: String,
    },
    /// A turn of its own, after those that wait.
    Compact {
        #[serde(skip_serializing_if = "Option::is_none")]
        model_selection: Option<ModelSelection>,
    },
    /// A new conversation up to a row with [`RowActions::can_fork`].
    ForkAssistant {
        target: RowTarget,
    },
    /// Takes back what `Write` and `Edit` changed in the turn of a header with
    /// [`RowActions::can_rewind_files`]: only from the last turn on.
    ApplyFileRewind {
        target: RowTarget,
    },
    /// Drops the last message and what came of it, and sends `new_text` in its
    /// place, at once. When ZCode then doesn't take the new one, it answers with
    /// a refusal of that, and the old one is gone all the same: the rows tell.
    EditUserQuery {
        target: RowTarget,
        new_text: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentRef>,
    },
    /// There is nothing to do (`queue.itemMissing`) when it was taken up
    /// already.
    DeleteQueueItem {
        queue_item_id: String,
    },
    SetAutoDrain {
        auto_drain: bool,
    },
    ResolveInteraction {
        interaction_id: String,
        answer: InteractionAnswer,
    },
    SwitchModelConfig {
        provider: String,
        model: String,
        thought: String,
    },
    SwitchCollaborationMode {
        /// `build`, `edit`, `guarded`, `yolo` or `plan`.
        mode: String,
    },
    // With braces, their payload is `{}` and not missing.
    /// Ends the goal's turn, too.
    PauseGoal {},
    ResumeGoal {},
    RenameSession {
        title: String,
    },
}

impl Command {
    /// Its `type`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::CreateSession(_) => "createSession",
            Self::SendText(_) => "sendText",
            Self::SendGoalCommand(_) => "sendGoalCommand",
            Self::Stop { .. } => "stop",
            Self::CancelBackgroundWork { .. } => "cancelBackgroundWork",
            Self::StopSubagent { .. } => "stopSubagent",
            Self::Compact { .. } => "compact",
            Self::ForkAssistant { .. } => "forkAssistant",
            Self::ApplyFileRewind { .. } => "applyFileRewind",
            Self::EditUserQuery { .. } => "editUserQuery",
            Self::DeleteQueueItem { .. } => "deleteQueueItem",
            Self::SetAutoDrain { .. } => "setAutoDrain",
            Self::ResolveInteraction { .. } => "resolveInteraction",
            Self::SwitchModelConfig { .. } => "switchModelConfig",
            Self::SwitchCollaborationMode { .. } => "switchCollaborationMode",
            Self::PauseGoal {} => "pauseGoal",
            Self::ResumeGoal {} => "resumeGoal",
            Self::RenameSession { .. } => "renameSession",
        }
    }

    /// Whether ZCode takes it only with a [`Base`].
    pub fn needs_base(&self) -> bool {
        matches!(
            self,
            Self::ForkAssistant { .. }
                | Self::ApplyFileRewind { .. }
                | Self::EditUserQuery { .. }
                | Self::DeleteQueueItem { .. }
                | Self::SetAutoDrain { .. }
                | Self::SwitchModelConfig { .. }
                | Self::SwitchCollaborationMode { .. }
                | Self::PauseGoal {}
                | Self::ResumeGoal {}
        )
    }
}

/// A row a command is about: both of its ids have to fit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowTarget {
    pub row_id: RowId,
    pub entity_id: String,
}

impl RowTarget {
    pub fn of(row: &Row) -> Option<Self> {
        Some(Self {
            row_id: row.id,
            entity_id: row.entity_id.clone()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSession {
    /// The folder's [`Workspace::workspace_key`].
    pub workspace_id: String,
    pub config: SessionConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfig {
    /// The user's default one when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    /// `build`, `edit`, `guarded` or `yolo`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_enabled: Option<bool>,
}

/// An MCP server of one conversation. `Debug` leaves out whatever may hold a
/// key: its arguments, its address, and the values of its environment and of its
/// headers.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum McpServerConfig {
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        #[serde(serialize_with = "entries")]
        env: BTreeMap<String, String>,
        /// Always `session`: no other conversation of the folder gets it.
        isolation: &'static str,
        /// How long one call may take.
        #[serde(rename = "timeoutMs", skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    Http {
        name: String,
        /// Always `http`.
        #[serde(rename = "type")]
        kind: &'static str,
        url: String,
        #[serde(serialize_with = "entries")]
        headers: BTreeMap<String, String>,
        /// Always `session`.
        isolation: &'static str,
    },
    /// One of the user's own in ZCode, as ZCode writes it in a command.
    Own(Map<String, Value>),
}

/// `[{name, value}]`, as ZCode writes a map in a command.
fn entries<S: Serializer>(
    map: &BTreeMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Entry<'a> {
        name: &'a str,
        value: &'a str,
    }
    serializer.collect_seq(map.iter().map(|(name, value)| Entry { name, value }))
}

impl McpServerConfig {
    pub fn of(server: &McpServer) -> Self {
        match server {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => Self::Stdio {
                name: name.clone(),
                command: command.to_string_lossy().into_owned(),
                args: args.clone(),
                env: env.clone(),
                isolation: "session",
                timeout_ms: (name == CODEG_MCP_SERVER)
                    .then_some(CODEG_MCP_CALL_LIMIT.as_millis() as u64),
            },
            McpServer::Http { name, url, headers } => Self::Http {
                name: name.clone(),
                kind: "http",
                url: url.clone(),
                headers: headers.clone(),
                isolation: "session",
            },
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Stdio { name, .. } | Self::Http { name, .. } => name,
            Self::Own(server) => server.get("name").and_then(Value::as_str).unwrap_or_default(),
        }
    }
}

impl fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio {
                name, command, env, ..
            } => f
                .debug_struct("Stdio")
                .field("name", name)
                .field("command", command)
                .field("env", &env.keys().collect::<Vec<_>>())
                .finish_non_exhaustive(),
            Self::Http { name, headers, .. } => f
                .debug_struct("Http")
                .field("name", name)
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish_non_exhaustive(),
            Self::Own(_) => {
                f.debug_struct("Own").field("name", &self.name()).finish_non_exhaustive()
            }
        }
    }
}

/// A message. It runs on the conversation's model and in its mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendText {
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
    /// [`Delivery::Queue`] for a prompt, [`Delivery::Guide`] for a steer; never
    /// [`Delivery::StartNow`]. Also with [`Delivery::Guide`] the answer says
    /// `queue`: the row tells what became of it ([`UserInput::guided`]).
    pub requested_delivery: Delivery,
    #[serde(flatten)]
    pub held_queue: Option<HeldQueue>,
}

/// The payload of `sendGoalCommand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SendGoalCommand {
    /// The objective, whatever it says: `clear` would be one.
    pub text: String,
    #[serde(flatten)]
    pub held_queue: Option<HeldQueue>,
}

/// What becomes of the messages a stop left in the queue
/// ([`Queue::auto_drain`]). While there are some, a message is refused that
/// doesn't say (`heldQueueDispositionRequired`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldQueue {
    #[serde(rename = "heldQueueDisposition")]
    pub disposition: HeldQueueDisposition,
    /// The [`QueueItem::queue_item_id`]s it is about, all there are.
    #[serde(rename = "expectedHeldQueueItemIds")]
    pub expected: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HeldQueueDisposition {
    ClearQueueAndSend,
    KeepQueueAndSend,
}

/// The answer to a [`PendingInteraction`]. `Debug` hides what was typed.
///
/// - A permission: `option_id`, and `free_text` for the agent. With words a
///   refusal lets it go on; without, too, but ZCode's own words tell it to stop.
/// - A question: `accept` with `content` `{"answers": {<question>: <value> or
///   [<value>, …]}}`, or `decline`.
/// - A plan: `option_id` `allowOnce`, `free_text` for what is to be different,
///   or `decline`, which ends the turn.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<InteractionAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InteractionAction {
    Accept,
    Decline,
    Cancel,
}

impl fmt::Debug for InteractionAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractionAnswer")
            .field("option_id", &self.option_id)
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// `CommandAck`: ZCode's answer to a command.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub status: AckStatus,
    /// Why not, by name: `guard.actionUnavailable`, `proto.staleRevision`, ….
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, deserialize_with = "if_readable")]
    pub result: Option<CommandResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AckStatus {
    Accepted,
    /// It was accepted before, and wasn't done again.
    Duplicate,
    /// There is nothing to do any more.
    Noop,
    Rejected,
    /// Its [`Base`] or its [`RowTarget`] isn't right any more.
    Stale,
    /// It was begun, and maybe half done.
    Failed,
    #[serde(other)]
    Unknown,
}

/// What came of a command, by its `type`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CommandResult {
    CreateSession {
        session_id: String,
    },
    /// The fork's.
    ForkAssistant {
        session_id: String,
    },
    /// Of a message, a goal or a compaction.
    InputAccepted {
        delivery: Delivery,
    },
    /// Of a message whose process went away before it was taken up.
    InputDisposition {
        delivery: Delivery,
    },
    ApplyFileRewind {
        applied: bool,
    },
    EditUserQuery {
        /// `rewind`, or `blocked`, and nothing was done then.
        disposition: String,
        #[serde(default)]
        reason_code: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

/// `CommandQueryItem`: what ZCode knows of a command.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct CommandRecord {
    /// `None`: it never got it, or has forgotten it.
    #[serde(rename = "result", deserialize_with = "if_readable")]
    pub ack: Option<Ack>,
    /// The turn it started, wherever in the conversation that is.
    #[serde(deserialize_with = "if_readable")]
    pub turn: Option<CommandTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandTurn {
    pub turn_id: String,
    pub state: TurnState,
}

/// `V4ConversationFileRewindPreviewResult`: what a file rewind would do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RewindPreview {
    pub can_apply: bool,
    #[serde(deserialize_with = "readable")]
    pub safe_files: Vec<RewindFile>,
    /// Those it would leave as they are, and so does nothing at all.
    #[serde(deserialize_with = "readable")]
    pub unsafe_files: Vec<RewindFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RewindFile {
    pub path: String,
    /// Why it isn't safe: `external_modified`, ….
    #[serde(default)]
    pub reason: Option<String>,
}

/// What a rewind to an earlier message (`/rewind cascade …`, an older call)
/// brings back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindScope {
    Conversation,
    /// The files too, also those later turns changed.
    Both,
}

impl RewindScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Both => "both",
        }
    }
}

/// What `session/resume` and `session/read` say of a conversation, besides its
/// messages, which are left out.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionInfo {
    pub settings: SessionSettings,
    #[serde(deserialize_with = "readable")]
    pub slash_commands: Vec<CommandInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionSettings {
    pub model: ModelSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ModelSettings {
    /// The models of all the providers that can be used.
    #[serde(deserialize_with = "readable")]
    pub available: Vec<ModelInfo>,
    #[serde(deserialize_with = "if_readable")]
    pub current: Option<ModelSelection>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// Without a reasoning level.
    #[serde(rename = "ref")]
    pub reference: ModelSelection,
    pub label: String,
    #[serde(default)]
    pub provider_label: String,
    #[serde(default, deserialize_with = "some_count")]
    pub context_window: Option<u64>,
    #[serde(default, deserialize_with = "if_readable")]
    pub reasoning: Option<ModelReasoning>,
    #[serde(default)]
    pub properties: ModelProperties,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelReasoning {
    #[serde(deserialize_with = "readable")]
    pub levels: Vec<ReasoningLevel>,
    pub default_level: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReasoningLevel {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelProperties {
    pub input_format: InputFormat,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InputFormat {
    pub supports_image: bool,
    pub supports_pdf: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_hint: Option<String>,
}

/// The params of `workspace/generateText`, without its workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateText {
    pub selection: ModelSelection,
    pub messages: Vec<TextMessage>,
    /// What it is for, by one of ZCode's own names.
    pub query_source: String,
    /// What it can be cancelled by.
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextMessage {
    /// `system` or `user`.
    pub role: &'static str,
    pub content: String,
}

// ---------------------------------------------------------------------------
// The account
// ---------------------------------------------------------------------------

/// The params of `provider/updateAccountConfig`: which of the plans in ZCode's
/// table (`account:…`) the account has. There is no key in it: ZCode asks for
/// that before each request ([`Ask::RuntimeHeaders`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountConfig {
    /// Another one each time.
    pub revision: String,
    /// `zcode-builtin:<revision of the table>:<sha256 of the path of its file>`.
    /// With another one it is taken, and has no effect.
    pub based_on_z_code_builtin_revision: String,
    /// By the provider's id: its models, and its access.
    pub providers: BTreeMap<String, Value>,
    pub states: BTreeMap<String, AccountState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountState {
    /// `available` or `unavailable`.
    pub availability: &'static str,
    pub entitled: bool,
    /// Whether it is the plan in use.
    pub current: bool,
}

// ---------------------------------------------------------------------------
// What ZCode asks its client
// ---------------------------------------------------------------------------

/// A request of ZCode's own, by its method. None is for the user: those are
/// [`State::pending`], and [`Self::Interaction`] is the same once more. `Debug`
/// hides the value of [`Self::CredentialCipher`].
#[derive(Clone, PartialEq)]
pub enum Ask {
    /// `session/requestRuntimePreferences`, answered with [`RuntimePreferences`].
    /// No conversation opens before it is.
    Preferences,
    /// `session/readReplyLanguage`: `{"language": null}`.
    ReplyLanguage,
    /// `interaction/requestProviderRuntimeHeaders`, answered with
    /// [`RuntimeHeaders`]. The model isn't asked before it is, for three
    /// minutes.
    RuntimeHeaders(Box<RuntimeHeadersAsk>),
    /// `interaction/requestCredentialCipher`: a value of ZCode's store that only
    /// the system's keyring can open.
    CredentialCipher(Value),
    /// `interaction/requestPermission` and `interaction/requestUserInput`, the
    /// older form of a [`PendingInteraction`]. It is left open: an answer to
    /// either is one to both.
    Interaction,
    /// What Codeg has no answer for, and says so.
    Unknown { method: String },
}

impl Ask {
    pub fn read(method: &str, params: Value) -> Self {
        let unknown = || Self::Unknown {
            method: method.to_owned(),
        };
        match method {
            "session/requestRuntimePreferences" => Self::Preferences,
            "session/readReplyLanguage" => Self::ReplyLanguage,
            "interaction/requestProviderRuntimeHeaders" => serde_json::from_value(params)
                .map_or_else(|_| unknown(), |ask| Self::RuntimeHeaders(Box::new(ask))),
            "interaction/requestCredentialCipher" => Self::CredentialCipher(params),
            "interaction/requestPermission" | "interaction/requestUserInput" => Self::Interaction,
            _ => unknown(),
        }
    }
}

impl fmt::Debug for Ask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preferences => f.write_str("Preferences"),
            Self::ReplyLanguage => f.write_str("ReplyLanguage"),
            Self::RuntimeHeaders(ask) => f.debug_tuple("RuntimeHeaders").field(ask).finish(),
            Self::CredentialCipher(_) => f.write_str("CredentialCipher(..)"),
            Self::Interaction => f.write_str("Interaction"),
            Self::Unknown { method } => write!(f, "Unknown {{ method: {method:?} }}"),
        }
    }
}

/// The answer to [`Ask::Preferences`]: everything ZCode's window would add is
/// off. Above all a question waits for the user for as long as it takes, and a
/// sub-agent runs in the background only when the agent says so.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePreferences {
    pub ask_user_question_auto_resolution_enabled: bool,
    pub agent_always_background_enabled: bool,
    pub memory_enabled: bool,
    pub native_search_enhancements_enabled: bool,
    pub total_tokens_reminder_enabled: bool,
}

/// `ZCodeProviderRuntimeHeadersRequestParams`: a request is about to go to an
/// `account:…` provider.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeHeadersAsk {
    pub session_id: String,
    pub provider_id: String,
    /// The login the last key was made for.
    #[serde(default)]
    pub expected_account_scope: Option<String>,
    /// The key (its sha256) the provider didn't take: another one is wanted.
    #[serde(default)]
    pub rejected_project_token_fingerprint: Option<String>,
}

/// `ZCodeProviderRuntimeHeadersResponse`. `Debug` hides the key.
#[derive(Clone, PartialEq, Eq)]
pub enum RuntimeHeaders {
    Applied {
        api_key: String,
        /// The login it was made for, as a sha256.
        account_scope: Option<String>,
    },
    /// The turn fails with this.
    Refused { message: String },
}

impl Serialize for RuntimeHeaders {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw<'a> {
            headers_applied: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            request_auth: Option<RequestAuth<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            error_message: Option<&'a str>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct RequestAuth<'a> {
            api_key: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            account_scope: Option<&'a str>,
        }
        let raw = match self {
            Self::Applied {
                api_key,
                account_scope,
            } => Raw {
                headers_applied: true,
                request_auth: Some(RequestAuth {
                    api_key,
                    account_scope: account_scope.as_deref(),
                }),
                error_message: None,
            },
            Self::Refused { message } => Raw {
                headers_applied: false,
                request_auth: None,
                error_message: Some(message),
            },
        };
        raw.serialize(serializer)
    }
}

impl fmt::Debug for RuntimeHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied { .. } => f.write_str("Applied { .. }"),
            Self::Refused { message } => write!(f, "Refused {{ message: {message:?} }}"),
        }
    }
}

/// The params of `session/lifecycle/changed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lifecycle {
    pub session_id: String,
    pub state: LifecycleState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LifecycleState {
    /// It isn't in memory. Opening it again is all it takes.
    Unloaded,
    Starting,
    Ready,
    Stopping,
    /// It couldn't be opened, or fell over.
    Faulted,
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::drivers::zcode::scripted::Recording;

    fn read<T: DeserializeOwned>(value: &Value) -> T {
        serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{error}: {value}"))
    }

    fn write(value: &impl Serialize) -> Value {
        serde_json::to_value(value).unwrap()
    }

    /// How long the list at `path` is.
    fn len(raw: &Value, path: &str) -> usize {
        let list = raw.pointer(path).and_then(Value::as_array);
        list.map_or(0, Vec::len)
    }

    fn is_set(raw: &Value, path: &str) -> bool {
        raw.pointer(path).is_some_and(|value| !value.is_null())
    }

    /// Nothing was left out of `state` because it couldn't be read.
    fn assert_whole_state(state: &State, raw: &Value) {
        assert!(!format!("{state:?}").contains("Unknown"), "{state:?}");
        for (path, read) in [
            ("/pendingInteractions", state.pending.len()),
            ("/backgroundWorks", state.background.len()),
            ("/control/activeWorks", state.control.active_works.len()),
            ("/queue/items", state.queue.items.len()),
            ("/subagents/childSessionIds", state.subagents.child_session_ids.len()),
            ("/subagents/running", state.subagents.running.len()),
        ] {
            assert_eq!(read, len(raw, path), "{path} of {raw}");
        }
        for (path, is_read) in [
            ("/control/lastError", state.control.last_error.is_some()),
            ("/control/apiRetry", state.control.api_retry.is_some()),
            ("/usage/contextWindow", state.usage.context_window.is_some()),
        ] {
            assert_eq!(is_read, is_set(raw, path), "{path} of {raw}");
        }
        for (at, agent) in state.subagents.running.iter().enumerate() {
            let path = format!("/subagents/running/{at}/stopControl");
            let is_read = agent.stop_control.is_some();
            assert_eq!(is_read, is_set(raw, &path), "{path} of {raw}");
        }
        for (path, read) in [
            ("/meta/title", &state.meta.title),
            ("/config/model", &state.config.model),
            ("/config/mode", &state.config.mode),
        ] {
            let there = raw.pointer(path).and_then(Value::as_str);
            assert_eq!(read, there.unwrap_or_default(), "{path} of {raw}");
        }
    }

    /// The same of a row.
    fn assert_whole_row(row: &Row, raw: &Value) {
        let parts = match &row.body {
            RowBody::TurnHeader(header) => vec![
                ("/originMeta", header.origin_meta.is_some()),
                ("/fileChanges", header.file_changes.is_some()),
                ("/activeMs", header.active_ms.is_some()),
                ("/outputTokens", header.output_tokens.is_some()),
            ],
            RowBody::UserInput(input) => vec![
                ("/sourceCommandId", input.source_command_id.is_some()),
                ("/rootSourceCommandId", input.root_source_command_id.is_some()),
            ],
            RowBody::ToolCall(call) => vec![
                ("/input", call.input.is_some()),
                ("/output", call.output.is_some()),
                ("/output/display", call.output.iter().any(|output| output.display.is_some())),
                ("/error", call.error.is_some()),
                ("/outputPreview", call.output_preview.is_some()),
                ("/workId", call.work_id.is_some()),
            ],
            RowBody::Unknown { kind, .. } => panic!("{kind} isn't known: {raw}"),
            _ => Vec::new(),
        };
        for (path, is_read) in parts {
            assert_eq!(is_read, is_set(raw, path), "{path} of {raw}");
        }
    }

    #[test]
    fn every_recorded_frame_is_read_whole() {
        let mut frames = 0;
        for recording in Recording::all() {
            let told = recording.told();
            let raw = told.filter(|(method, _)| *method == "v4/conversation/frame");
            for ((_, raw), frame) in raw.zip(recording.frames()) {
                frames += 1;
                // Also none of an enum's words.
                let text = format!("{frame:?}");
                assert!(!text.contains("Unknown"), "{}: {text}", recording.name);

                let raw = &raw["frame"]["payload"];
                match frame.payload {
                    FramePayload::Snapshot { snapshot } => {
                        let raw = &raw["snapshot"];
                        assert_whole_state(&snapshot.state, raw);
                        let window = snapshot.rows.window;
                        assert_eq!(window.len(), len(raw, "/rows/window"));
                        for (at, row) in window.iter().enumerate() {
                            assert_whole_row(row, &raw["rows"]["window"][at]);
                        }
                    }
                    FramePayload::Deltas { deltas } => {
                        for (at, delta) in deltas.into_iter().enumerate() {
                            let raw = &raw["deltas"][at];
                            match delta {
                                Delta::Appended(row) | Delta::Upserted(row) => {
                                    assert_whole_row(&row, &raw["row"]);
                                }
                                Delta::State(patch) => {
                                    let mut state = State::default();
                                    state.patch(patch);
                                    assert_whole_state(&state, &raw["patch"]);
                                }
                                Delta::Removed(_) | Delta::Grew { .. } | Delta::Unknown => {}
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(frames, 277);
    }

    #[test]
    fn every_recorded_answer_is_read_whole() {
        let (mut commands, mut pages, mut sessions) = (0, 0, 0);
        for recording in Recording::all() {
            for (method, params, answer) in recording.asked() {
                match method {
                    "v4/command" => {
                        commands += 1;
                        let ack: Ack = read(answer);
                        assert_ne!(ack.status, AckStatus::Unknown, "{answer}");
                        assert_ne!(ack.result, Some(CommandResult::Unknown), "{answer}");
                        assert_eq!(ack.result.is_some(), is_set(answer, "/result"), "{answer}");
                        if ack.status == AckStatus::Accepted && params["type"] == "sendText" {
                            let result = ack.result;
                            assert!(matches!(result, Some(CommandResult::InputAccepted { .. })));
                        }
                    }
                    "v4/conversation/rowsRange" => {
                        pages += 1;
                        let page: RowsPage = read(answer);
                        assert_eq!(page.rows.len(), len(answer, "/rows"));
                        for (at, row) in page.rows.iter().enumerate() {
                            assert_whole_row(row, &answer["rows"][at]);
                        }
                    }
                    "session/resume" => {
                        sessions += 1;
                        let info: SessionInfo = read(answer);
                        let model = &info.settings.model;
                        assert_eq!(model.available.len(), 2);
                        let first = &model.available[0];
                        assert_eq!(first.reference.model_id, "fake-1");
                        assert_eq!(first.context_window, Some(1_000_000));
                        assert_eq!(first.reasoning.as_ref().unwrap().levels.len(), 2);
                        assert!(!first.properties.input_format.supports_image);
                        assert!(model.current.is_some());
                        assert_eq!(info.slash_commands.len(), len(answer, "/slashCommands"));
                    }
                    _ => {}
                }
            }
        }
        assert_eq!((commands, pages, sessions), (118, 8, 2));
    }

    #[test]
    fn everything_zcode_says_by_itself_is_known() {
        for recording in Recording::all() {
            for (method, params) in recording.told() {
                if method == "session/lifecycle/changed" {
                    let changed: Lifecycle = read(params);
                    assert_ne!(changed.state, LifecycleState::Unknown, "{params}");
                }
                let is_ask = method.starts_with("interaction/") || method.starts_with("session/re");
                // The MCP servers of ZCode's own market sign in with this one.
                if is_ask && method != "interaction/requestOfficialMcpAuthHeaders" {
                    let ask = Ask::read(method, params.clone());
                    assert!(!matches!(ask, Ask::Unknown { .. }), "{method}");
                }
            }
        }
    }

    /// The command `id` as it went over the wire.
    fn recorded(recording: &str, id: &str) -> Value {
        let recording = Recording::load(recording);
        let asked = recording.asked();
        let command = asked
            .iter()
            .find(|(method, params, _)| *method == "v4/command" && params["commandId"] == id);
        command.unwrap().1.clone()
    }

    fn target(row_id: RowId, entity_id: &str) -> RowTarget {
        RowTarget {
            row_id,
            entity_id: entity_id.to_owned(),
        }
    }

    fn message(text: &str, requested_delivery: Delivery) -> SendText {
        SendText {
            text: text.to_owned(),
            attachments: Vec::new(),
            requested_delivery,
            held_queue: None,
        }
    }

    #[test]
    fn a_command_is_written_as_the_recorded_one_zcode_took() {
        let probe = McpServer::Stdio {
            name: "codeg-mcp".to_owned(),
            command: PathBuf::from("/usr/bin/python3"),
            args: vec!["-I".to_owned(), "/NDLIVE/tools/mcp_probe.py".to_owned()],
            env: BTreeMap::from([
                ("PROBE_LOG".to_owned(), "/NDLIVE/runs/mcp/mcp.log".to_owned()),
                ("PROBE_TOKEN".to_owned(), "conn-1".to_owned()),
            ]),
        };
        let create = CreateSession {
            workspace_id: "/NDLIVE/ws/mcp".to_owned(),
            config: SessionConfig {
                model_selection: Some(ModelSelection {
                    provider_id: "custom:codeg".to_owned(),
                    model_id: "fake-1".to_owned(),
                    options: None,
                }),
                mode: Some("build".to_owned()),
                plan_enabled: None,
            },
            mcp_servers: vec![McpServerConfig::of(&probe)],
        };
        let work = "exec_fc948e51-e9a2-4eb1-97bb-941aba9bd191";
        let asked = "perm_ad783ef1-a084-44bd-9340-aed23ae3c255";
        let answer = InteractionAnswer {
            option_id: Some("allowOnce".to_owned()),
            ..Default::default()
        };
        let reply = "msg_my6rn8uq_2ad5a1af-f157-4d50-8a8d-881cd277292b";
        let turn = "msg_my6roupr_584e15fd-17ac-4a24-b6bd-51079e860f57";
        let sent = "msg_my6rouuj_b26c8d72-db11-4a4f-9239-fec9725087a6";
        for (recording, id, command) in [
            ("mcp", "cmd-1", Command::CreateSession(Box::new(create))),
            (
                "guide",
                "cmd-3",
                Command::SendText(message("SAY steered", Delivery::Guide)),
            ),
            (
                "background",
                "cmd-4",
                Command::CancelBackgroundWork {
                    work_id: work.to_owned(),
                },
            ),
            (
                "subagent",
                "cmd-4",
                Command::StopSubagent {
                    task_id: "agent_9f1ad020-6e63-414f-8b6e-aaf2168d3982".to_owned(),
                    execution_id: "999a9b34-0b4d-40c8-a263-df58ba5d649c".to_owned(),
                },
            ),
            (
                "compact",
                "cmd-4",
                Command::Compact {
                    model_selection: None,
                },
            ),
            (
                "failure",
                "cmd-5",
                Command::Stop {
                    expected_foreground_execution_id: None,
                },
            ),
            (
                "mcp",
                "cmd-4",
                Command::ResolveInteraction {
                    interaction_id: asked.to_owned(),
                    answer,
                },
            ),
            (
                "plan",
                "cmd-2",
                Command::SwitchCollaborationMode {
                    mode: "plan".to_owned(),
                },
            ),
            (
                "fork",
                "cmd-5",
                Command::ForkAssistant {
                    target: target(4, reply),
                },
            ),
            (
                "rewind",
                "cmd-7",
                Command::ApplyFileRewind {
                    target: target(13, turn),
                },
            ),
            (
                "rewind",
                "cmd-8",
                Command::EditUserQuery {
                    target: target(18, sent),
                    new_text: "SAY edited".to_owned(),
                    attachments: Vec::new(),
                },
            ),
        ] {
            let recorded = recorded(&format!("{recording}/wire.ndjson"), id);
            let text = |key: &str| recorded[key].as_str();
            let base = recorded["baseRevision"].as_u64().map(|revision| Base {
                revision,
                log_epoch: text("baseLogEpoch").unwrap().to_owned(),
            });
            assert_eq!(command.needs_base(), base.is_some(), "{recorded}");
            assert_eq!(Some(command.name()), text("type"));
            let workspace: Workspace = read(&recorded["workspace"]);
            let envelope = CommandEnvelope {
                workspace: &workspace,
                command_id: id,
                client_id: "codeg",
                session_id: text("sessionId"),
                command: &command,
                issued_at: read(&recorded["issuedAt"]),
                base: base.as_ref(),
            };
            let mut written = write(&envelope);
            // The recorded one says nothing of how long a call may take.
            if let Some(server) = written.pointer_mut("/payload/mcpServers/0") {
                let limit = server.as_object_mut().unwrap().remove("timeoutMs");
                assert_eq!(limit, Some(json!(86_400_000)));
            }
            assert_eq!(written, recorded);
        }
    }

    #[test]
    fn a_command_no_recording_has_is_written_as_the_schema_wants_it() {
        let mut held = message("next", Delivery::Queue);
        held.attachments.push(AttachmentRef {
            reference: "attachment:1".to_owned(),
            file_name: "a.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: 3,
        });
        held.held_queue = Some(HeldQueue {
            disposition: HeldQueueDisposition::ClearQueueAndSend,
            expected: vec!["queue_c_1".to_owned()],
        });
        let answers = json!({ "answers": { "Which?": ["a", "b"] } });
        for (command, payload) in [
            (
                Command::SendText(held),
                json!({
                    "text": "next",
                    "attachments": [{
                        "ref": "attachment:1",
                        "fileName": "a.png",
                        "mime": "image/png",
                        "bytes": 3,
                    }],
                    "requestedDelivery": "queue",
                    "heldQueueDisposition": "clearQueueAndSend",
                    "expectedHeldQueueItemIds": ["queue_c_1"],
                }),
            ),
            (
                Command::SendGoalCommand(SendGoalCommand {
                    text: "all tests pass".to_owned(),
                    held_queue: None,
                }),
                json!({ "text": "all tests pass" }),
            ),
            (
                Command::Stop {
                    expected_foreground_execution_id: Some("exec_1".to_owned()),
                },
                json!({ "expectedForegroundExecutionId": "exec_1" }),
            ),
            (
                Command::DeleteQueueItem {
                    queue_item_id: "queue_c_1".to_owned(),
                },
                json!({ "queueItemId": "queue_c_1" }),
            ),
            (
                Command::SetAutoDrain { auto_drain: true },
                json!({ "autoDrain": true }),
            ),
            (
                Command::ResolveInteraction {
                    interaction_id: "ask_1".to_owned(),
                    answer: InteractionAnswer {
                        action: Some(InteractionAction::Accept),
                        content: answers.as_object().cloned(),
                        ..Default::default()
                    },
                },
                json!({
                    "interactionId": "ask_1",
                    "answer": { "action": "accept", "content": answers },
                }),
            ),
            (
                Command::SwitchModelConfig {
                    provider: "custom:codeg".to_owned(),
                    model: "fake-2".to_owned(),
                    thought: "high".to_owned(),
                },
                json!({ "provider": "custom:codeg", "model": "fake-2", "thought": "high" }),
            ),
            (Command::PauseGoal {}, json!({})),
            (Command::ResumeGoal {}, json!({})),
            (
                Command::RenameSession {
                    title: "Mine".to_owned(),
                },
                json!({ "title": "Mine" }),
            ),
        ] {
            let expected = json!({ "type": command.name(), "payload": payload });
            assert_eq!(write(&command), expected);
        }
    }

    #[test]
    fn what_codeg_answers_has_zcodes_field_names() {
        assert_eq!(
            write(&RuntimePreferences::default()),
            json!({
                "askUserQuestionAutoResolutionEnabled": false,
                "agentAlwaysBackgroundEnabled": false,
                "memoryEnabled": false,
                "nativeSearchEnhancementsEnabled": false,
                "totalTokensReminderEnabled": false,
            })
        );
        let applied = RuntimeHeaders::Applied {
            api_key: "sk-secret".to_owned(),
            account_scope: Some("scope".to_owned()),
        };
        assert_eq!(
            write(&applied),
            json!({
                "headersApplied": true,
                "requestAuth": { "apiKey": "sk-secret", "accountScope": "scope" },
            })
        );
        let refused = RuntimeHeaders::Refused {
            message: "signed out".to_owned(),
        };
        assert_eq!(
            write(&refused),
            json!({ "headersApplied": false, "errorMessage": "signed out" })
        );
        let account = AccountConfig {
            revision: "1".to_owned(),
            based_on_z_code_builtin_revision: "zcode-builtin:53:ab".to_owned(),
            providers: BTreeMap::new(),
            states: BTreeMap::from([(
                "account:zai-start-plan".to_owned(),
                AccountState {
                    availability: "available",
                    entitled: true,
                    current: true,
                },
            )]),
        };
        let state = json!({ "availability": "available", "entitled": true, "current": true });
        assert_eq!(
            write(&account),
            json!({
                "revision": "1",
                "basedOnZCodeBuiltinRevision": "zcode-builtin:53:ab",
                "providers": {},
                "states": { "account:zai-start-plan": state },
            })
        );
        let since = Position {
            log_epoch: "epoch".to_owned(),
            seq: 7,
        };
        assert_eq!(write(&since), json!({ "logEpoch": "epoch", "seq": 7 }));
    }

    #[test]
    fn no_debug_text_has_a_secret() {
        let secret = || BTreeMap::from([("TOKEN".to_owned(), "sk-secret".to_owned())]);
        let stdio = McpServerConfig::of(&McpServer::Stdio {
            name: "a".to_owned(),
            command: PathBuf::from("a"),
            args: vec!["--token".to_owned(), "sk-secret".to_owned()],
            env: secret(),
        });
        let http = McpServerConfig::of(&McpServer::Http {
            name: "b".to_owned(),
            url: "https://example.com/mcp?key=sk-secret".to_owned(),
            headers: secret(),
        });
        assert_eq!(
            write(&http),
            json!({
                "name": "b",
                "type": "http",
                "url": "https://example.com/mcp?key=sk-secret",
                "headers": [{ "name": "TOKEN", "value": "sk-secret" }],
                "isolation": "session",
            })
        );
        let answer = InteractionAnswer {
            free_text: Some("sk-secret".to_owned()),
            content: json!({ "answers": { "Key?": "sk-secret" } }).as_object().cloned(),
            ..Default::default()
        };
        let applied = RuntimeHeaders::Applied {
            api_key: "sk-secret".to_owned(),
            account_scope: None,
        };
        let cipher = json!({ "operation": "encrypt", "value": "sk-secret" });
        let cipher = Ask::read("interaction/requestCredentialCipher", cipher);
        let text = format!("{stdio:?} {http:?} {answer:?} {applied:?} {cipher:?}");
        assert!(text.contains("TOKEN"), "{text}");
        assert!(!text.contains("sk-secret"), "{text}");
    }

    #[test]
    fn what_codeg_does_not_know_is_no_error() {
        let row = json!({ "rowId": 3, "turnId": "msg_1", "kind": "hologram", "createdAt": 1.5 });
        let hologram: Row = read(&row);
        assert_eq!(hologram.created_at, Millis(2));
        let expected = RowBody::Unknown {
            kind: "hologram".to_owned(),
            raw: row,
        };
        assert_eq!(hologram.body, expected);
        // A known one that lacks what Codeg needs.
        let row = json!({ "rowId": 4, "turnId": "msg_1", "kind": "toolCall" });
        let call: Row = read(&row);
        assert!(matches!(call.body, RowBody::Unknown { .. }));

        let header: Row = read(&json!({
            "rowId": 5, "turnId": "msg_1", "kind": "turnHeader", "origin": "dream",
            "state": "asleep", "originMeta": 7,
        }));
        let header = header.header().unwrap();
        assert_eq!(header.origin, TurnOrigin::Unknown);
        assert_eq!(header.state, TurnState::Unknown);
        assert_eq!(header.origin_meta, None);

        let deltas: FramePayload = read(&json!({
            "kind": "deltas",
            "deltas": [
                { "op": "pluginUi.updated", "id": "a" },
                { "op": "row.delta", "rowId": 5, "path": "footnote", "append": "x" },
                { "op": "row.removed", "fromRowId": 5 },
            ],
        }));
        let grew = Delta::Grew {
            row_id: 5,
            path: TextPath::Unknown,
            append: "x".to_owned(),
        };
        let expected = FramePayload::Deltas {
            deltas: vec![Delta::Unknown, grew, Delta::Removed(5)],
        };
        assert_eq!(deltas, expected);
    }

    #[test]
    fn a_patch_puts_each_key_in_place_and_leaves_what_it_can_not_read() {
        let mut state = State::default();
        let patch = |state: &mut State, patch: Value| {
            state.patch(patch.as_object().unwrap().clone());
        };
        patch(
            &mut state,
            json!({
                "revision": 4,
                "meta": { "title": "One", "titleSource": "custom" },
                "goal": { "objective": "ship", "status": "active" },
                "pendingInteractions": [
                    { "interactionId": "ask_1", "payload": { "kind": "riddle" } },
                    { "without": "an id" },
                ],
                "somethingNew": true,
            }),
        );
        assert_eq!(state.revision, 4);
        assert_eq!(state.goal.as_ref().unwrap().status, GoalStatus::Active);
        let riddle = InteractionPayload::Unknown {
            kind: "riddle".to_owned(),
        };
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.pending[0].payload, riddle);

        patch(
            &mut state,
            json!({ "revision": 5, "meta": { "title": "Two" }, "config": 7, "goal": null }),
        );
        let expected = Meta {
            title: "Two".to_owned(),
            title_source: String::new(),
        };
        assert_eq!(state.meta, expected, "a key is never merged");
        assert_eq!(state.config, Config::default());
        assert_eq!(state.goal, None);
        assert_eq!(state.pending.len(), 1, "it wasn't in the patch");
    }
}
