//! Moving a conversation to another instance, or into another session of its
//! own: the plan, the facts it is computed from, and what comes of it.

use serde::{Deserialize, Serialize};

use super::failure::Failure;

/// How a move continues the conversation (a committed plan; also on
/// `segment_boundary` items and move rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveMethod {
    /// Same history group: resume natively under the target.
    #[serde(alias = "transplant")]
    ResumeInGroup,
    /// Its files copied to where the target keeps its sessions, the same session
    /// resumed there whole.
    ResumeCopied,
    /// A new native session under the target, told the latest of the
    /// conversation as text ahead of its first message.
    #[serde(alias = "fresh_with_history")]
    FreshWithHandoff,
    /// A native session the conversation was in before, resumed, and told as text
    /// ahead of its first message what the conversation did since it was left.
    ResumeWithHandoff,
}

impl MoveMethod {
    /// The conversation goes on in a new native session. The others resume
    /// one it had.
    pub fn is_fresh(self) -> bool {
        self == Self::FreshWithHandoff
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
    CopyThenResume,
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
    /// The session can't go on there, and no saved transcript is left to go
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

/// Why a plan doesn't go on in the session the conversation is in. Open:
/// unknown reads as [`HandoffReason::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HandoffReason {
    /// The target is another service, address or key than the session's.
    ProviderMismatch,
    /// The session was compacted under another login, which alone can read
    /// the summary.
    Compacted,
    /// The target keeps its sessions in another folder.
    OtherFolder,
    /// Another conversation has the session on the target.
    SessionTaken,
    /// The session can't be opened again: its files are gone, or the agent
    /// never opens one twice.
    HistoryUnreadable,
    /// The target is another agent.
    OtherAgent,
    #[serde(other)]
    Other,
}

/// What a move's planning read (the session's files, the provider); re-checked
/// under the conversation lock before executing.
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
    /// Another conversation on the target already holds the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_on_target: bool,
    /// There is no session to go on in: its own files aren't where the source
    /// keeps them, or its agent never opens one again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_gone: bool,
    /// No saved transcript of the conversation either. Only looked at when the
    /// session can't go on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nothing_saved: bool,
    /// One of the sessions the conversation left goes on on the target. Only
    /// looked at when the session can't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub goes_back: bool,
    /// The session's files can be copied to where the target keeps its sessions,
    /// and the target reads what is in them. Only looked at when that is another
    /// folder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_copy: bool,
    /// All of it is to go along where it can: the user said so, or it came this
    /// way whole before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keeps_all: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_ready: bool,
    /// The native session file changed since the driver last saw it (an
    /// external writer, §16.8): reload from history before continuing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_file_changed: bool,
}

/// Who a session was written with, seen from the target of a move. What a
/// server encrypted into it (Codex's reasoning, a compaction's summary) is
/// only read back by the account that got it. One of an agent that hands its
/// sessions to anybody is always [`Issuer::Same`].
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
    /// All of the conversation was to go along, and only a part did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_whole: bool,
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
