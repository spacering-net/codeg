//! Moving a conversation to another instance, or into another session of its
//! own: the plan, the facts it is computed from, and what comes of it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::failure::Failure;

/// How a move continues the conversation (a committed plan; also on
/// `segment_boundary` items and move rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveMethod {
    /// Same history group: resume natively under the target.
    ResumeInGroup,
    /// Copy the native files into the target's store, then resume natively.
    Transplant,
    /// A new native session under the target that holds the whole
    /// conversation: every message, tool call and result.
    FreshWithHistory,
    /// A new native session under the target that holds the latest of the
    /// conversation: as text ahead of its first message, or, of a history too
    /// long for the model, the part that fits.
    FreshWithHandoff,
    /// An earlier native session of the target's agent, resumed, and told as
    /// text ahead of its first message what the conversation did since it was
    /// left.
    ResumeWithHandoff,
}

impl MoveMethod {
    /// The conversation goes on in a new native session. The others resume
    /// one it had.
    pub fn is_fresh(self) -> bool {
        matches!(self, Self::FreshWithHistory | Self::FreshWithHandoff)
    }

    /// It opens a new transcript segment, and waits for the conversation's
    /// next message to commit: every method but those that go on in the
    /// session the conversation is in.
    pub fn opens_segment(self) -> bool {
        self.is_fresh() || self == Self::ResumeWithHandoff
    }
}

/// Why a conversation goes on somewhere else, or in another session (move
/// rows, `segment_boundary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReason {
    /// The user picked the source in the menu.
    Manual,
    /// By the rules: the one before couldn't be used any more.
    #[serde(alias = "usage_limit_auto", alias = "instance_removed")]
    Switched,
    /// The user answered the card of a stop.
    #[serde(alias = "usage_limit_manual")]
    Answered,
    /// By the rules: the one before can be used again.
    WentBack,
    /// The same source leads somewhere else now.
    SourceChanged,
    /// The same source couldn't go on with what it was given.
    HistoryRefused,
    /// The same session, opened again on the same source: no boundary.
    Reopened,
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
    FreshWithHistory { why: HandoffReason },
    FreshWithHandoff { why: HandoffReason },
    ResumeWithHandoff { why: HandoffReason },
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
    /// Only the user takes a conversation to another agent: no rule does, and
    /// a connection stays with its own.
    DifferentKind,
    /// Neither the session's own files nor a saved transcript is left to go
    /// on from.
    NoHistory,
    #[serde(other)]
    Other,
}

/// `move_eligibility`'s refusal: one rule for every move.
/// Open: unknown reads as [`Ineligible::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Ineligible {
    /// A turn other than the failed one is running.
    TurnRunning,
    /// Turn-scoped requests are still open.
    PendingRequests,
    /// Background work is running: the user is asked whether to stop it.
    BackgroundWork { tasks: Vec<String> },
    /// A delegated child: the parent owns it (moves by hand only).
    DelegatedChild,
    /// "Don't switch this conversation automatically" (moves by the rules
    /// only).
    Pinned,
    /// Archived (moves by the rules only).
    Archived,
    #[serde(other)]
    Other,
}

/// Why a plan starts a new session instead of resuming, or carries only the
/// latest into it. Open: unknown reads as [`HandoffReason::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HandoffReason {
    /// The target is another service, address or key than the session's.
    ProviderMismatch,
    /// The session was compacted under another login, which alone can read
    /// the summary.
    Compacted,
    /// The whole history doesn't fit the target's model.
    TooLong,
    /// A same-named destination file differs.
    DestinationDiffers,
    /// The target can't read this native history: an older CLI, another
    /// folder for an agent whose files Codeg doesn't copy, files that are
    /// gone, a `history_incompatible` failure.
    HistoryUnreadable,
    /// The target is another agent.
    OtherAgent,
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
    /// Who the session was written with, seen from the target.
    #[serde(default)]
    pub issuer: Issuer,
    /// The session holds a compaction's summary (Codex: encrypted).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted: bool,
    /// The CLI version that wrote the session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_written_by: Option<String>,
    /// The target's CLI version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    /// Every file a transplant would publish, and what is there now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destination_files: Vec<DestinationFile>,
    /// Another conversation on the target already holds the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_on_target: bool,
    /// The session's own files aren't where the source keeps them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_missing: bool,
    /// No saved transcript of the conversation either.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nothing_saved: bool,
    /// The whole history doesn't fit the target's model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub too_long: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_ready: bool,
    /// The native session file changed since the driver last saw it (an
    /// external writer, §16.8): reload from history before continuing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_file_changed: bool,
}

/// Who a session was written with, seen from the target of a move. What a
/// server encrypted into it (Codex's reasoning, a compaction's summary) is
/// only read back by the account that got it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Issuer {
    /// The same account, or the same key at the same address.
    Same,
    /// The same service, signed in with another account.
    OtherLogin,
    /// Another service, address or key.
    #[default]
    #[serde(other)]
    Other,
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
    /// Exists and is where the source file was once: its bytes are the start
    /// of the source's. Replaced by the whole file.
    Earlier,
    /// Exists and differs: a new session, never a replacement.
    Different,
}

/// What a move did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveOutcome {
    pub method: MoveMethod,
    /// A move into a new session waits for the conversation's next message
    /// before it commits; moving back before that costs nothing.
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
    /// The conversation or its turn changed since the request was made.
    #[error("the conversation changed since this was offered")]
    Stale,
    #[error("the move failed: {message}")]
    Failed { message: String },
    /// The new session didn't take its first message.
    #[error("{}", not_taken(.failure.as_deref()))]
    NotTaken {
        /// What it answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Box<Failure>>,
        /// It may have got the message.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sent: bool,
    },
}

fn not_taken(failure: Option<&Failure>) -> &str {
    failure.map_or("the new session didn't confirm the message", |failure| {
        failure.message.as_str()
    })
}
