//! Moving a conversation to another instance (DESIGN §5B), shared by manual
//! moves, instance removal and usage-limit relays (§5C): the plan, the facts
//! it is computed from, and the `conversation_switch_instance` command.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::ids::TurnId;
use super::instance::AgentInstanceId;

/// How a move continues the conversation (a committed plan; also on
/// `segment_boundary` items and move rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveMethod {
    /// Same history group: resume natively under the target.
    ResumeInGroup,
    /// Copy the native files into the target's store, then resume natively.
    Transplant,
    /// A new native session under the target, its first message carrying the
    /// handoff. The only method that opens a new transcript segment.
    FreshWithHandoff,
}

/// Why a move happens (move rows, `session.patch.relay`,
/// `segment_boundary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReason {
    Manual,
    UsageLimitAuto,
    UsageLimitManual,
    InstanceRemoved,
}

/// Who is waiting on a move: a person can be asked, an unattended run can't.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveActor {
    Interactive,
    Unattended,
}

/// `plan_move`'s answer (a pure function of [`MoveFacts`]). Open: unknown
/// reads as [`MovePlan::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum MovePlan {
    Refuse { reason: RefuseReason },
    ResumeInGroup,
    Transplant,
    FreshWithHandoff { why: HandoffReason },
    #[serde(other)]
    Unknown,
}

/// Why a move is refused. Open: unknown reads as [`RefuseReason::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RefuseReason {
    /// `move_eligibility` said no.
    Ineligible { reason: Ineligible },
    TargetNotReady,
    /// Moving across kinds is refused this release (the contract allows
    /// segments of different kinds, §16.8).
    DifferentKind,
    /// A kind whose history is Codeg's own ACP transcript.
    CodegTranscript,
    /// Already on that instance.
    SameInstance,
    #[serde(other)]
    Other,
}

/// `move_eligibility`'s refusal: one rule for manual and automatic moves.
/// Open: unknown reads as [`Ineligible::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Ineligible {
    /// A turn other than the failed one is running.
    TurnRunning,
    /// Turn-scoped requests are still open.
    PendingRequests,
    /// Background work is running: a manual move asks "Stop background work
    /// and move?" and retries with `stop_background_work`.
    BackgroundWork { tasks: Vec<String> },
    /// A delegated child: the parent owns it (manual moves only).
    DelegatedChild,
    /// "Stay on this account" (automatic moves only).
    Pinned,
    /// Archived (automatic moves only).
    Archived,
    #[serde(other)]
    Other,
}

/// Why a plan starts fresh instead of resuming. Open: unknown reads as
/// [`HandoffReason::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HandoffReason {
    /// The model provider differs.
    ProviderMismatch,
    /// A same-named destination file differs.
    DestinationDiffers,
    /// The target can't read this native history (older CLI, a
    /// `history_incompatible` failure).
    HistoryUnreadable,
    #[serde(other)]
    Other,
}

/// What a move's planning read (stat, file headers, provider, versions);
/// re-checked under the conversation lock before executing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveFacts {
    /// Source and target share a history group (§5A).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_history_group: bool,
    /// The target's model provider matches the session's (Codex: the
    /// thread's `model_provider`; Pi: the provider).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provider_matches: bool,
    /// The CLI version that wrote the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_written_by: Option<String>,
    /// The target's CLI version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    /// Every file a transplant would publish, and what is there now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destination_files: Vec<DestinationFile>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_ready: bool,
    /// The native session file changed since the driver last saw it (an
    /// external writer, §16.8): reload from history before continuing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_file_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationFile {
    pub path: PathBuf,
    pub state: DestinationState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationState {
    Absent,
    /// Exists and is byte-identical: reused, never overwritten.
    Identical,
    /// Exists and differs: the plan becomes `FreshWithHandoff`.
    Different,
}

/// The `conversation_switch_instance` command, shared by manual moves and
/// the usage-limit card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchInstanceRequest {
    pub conversation_id: i32,
    pub instance_id: AgentInstanceId,
    pub action: SwitchAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SwitchAction {
    /// Move the conversation.
    Move {
        /// The user agreed to stop running background work first.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stop_background_work: bool,
    },
    /// "Continue on {to}" for a failed turn. Single-use: valid only while that
    /// attempt is still the conversation's most recent terminal turn.
    ContinueFailedTurn { turn_id: TurnId, attempt: u32 },
    /// "Start a new session here" (the `history_unreadable` notice): a new
    /// native session under `instance_id`, the account the conversation is
    /// on already. Like the one above, only while that attempt is the
    /// conversation's most recent turn.
    StartFresh { turn_id: TurnId, attempt: u32 },
}

/// What a move did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveOutcome {
    pub method: MoveMethod,
    /// A manual `FreshWithHandoff` waits for the user's next send before it
    /// commits (§16.8); moving back before that costs nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// How many requests that outlive the turn were withdrawn.
    pub withdrawn_requests: u32,
    /// The background work that was stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_tasks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MoveError {
    #[error("the conversation can't move now: {reason:?}")]
    Ineligible { reason: Ineligible },
    #[error("the move was refused: {reason:?}")]
    Refused { reason: RefuseReason },
    /// The facts or the failed turn changed since the request was made
    /// (`ContinueFailedTurn` is single-use).
    #[error("the conversation changed since this was offered")]
    Stale,
    #[error("the move failed: {message}")]
    Failed { message: String },
}
