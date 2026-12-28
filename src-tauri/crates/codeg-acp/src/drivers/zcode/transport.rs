//! zcode driver: `transport`. What the driver asks of ZCode's app-server, and
//! what it hears from it.
//!
//! [`ZCodeApi`] is everything the driver calls, for the one folder it has its
//! [`Lease`](super::pool::Lease) for. In tests `scripted::ScriptedServer` plays
//! the server.
//!
//! The protocol is JSON-RPC without its `jsonrpc` field, one message a line,
//! over the process's stdin and stdout. What the client behind the trait
//! keeps to:
//!
//! - It reads all the time, and answers what ZCode asks its client
//!   ([`Ask`](super::types::Ask)): the driver never sees one. What Codeg doesn't
//!   know it refuses with -32601.
//! - A frame in pieces is put together before it is passed on, and one of a
//!   subscription that has been replaced is dropped. One that can't be read is
//!   told of ([`Inbound::Missed`]): there may be none after it.
//! - ZCode does commands and subscriptions beside each other and everything else
//!   one after the other, so a slow call holds up only those of its kind.
//! - No error and no log line holds a key, a message, a file or an answer of the
//!   user's.

use async_trait::async_trait;

use super::pool::ExitReport;
use super::types::{
    AccountConfig, Ack, AckStatus, AttachmentRef, Base, Command, CommandRecord, Frame,
    GenerateText, Lifecycle, McpServerConfig, Position, RewindPreview, RewindScope, RowId,
    RowTarget, RowsPage, SessionInfo,
};
use crate::acp::stderr_tail::sanitize_diagnostic;

/// What became of a call.
pub type ApiResult<T> = Result<T, ApiError>;

/// Why a call wasn't done, or may not have been.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// ZCode said no, and did nothing.
    #[error("{message}")]
    Refused {
        /// By name (`guard.actionUnavailable`, `proto.staleRevision`), or the
        /// number of a JSON-RPC error.
        reason: String,
        /// ZCode's words, a credential in them masked ([`sanitize_diagnostic`]).
        message: String,
    },
    /// It never got to ZCode: its process is gone.
    #[error("ZCode can't be reached: {0}")]
    NotSent(String),
    /// Nobody knows whether it was done: no answer came, none that can be read,
    /// or one that says it went wrong on the way.
    #[error("ZCode did not say whether it did it: {0}")]
    Unclear(String),
}

impl ApiError {
    /// Whether it is certain that nothing came of the call.
    pub fn did_nothing(&self) -> bool {
        !matches!(self, Self::Unclear(_))
    }

    /// [`Self::Refused`]'s reason.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Refused { reason, .. } => Some(reason),
            Self::NotSent(_) | Self::Unclear(_) => None,
        }
    }
}

/// The reason a message is refused for while a stop holds others back
/// ([`HeldQueue`](super::types::HeldQueue)).
pub const HELD_QUEUE: &str = "heldQueueDispositionRequired";

/// The reasons for which one of these [`Command`]s fails before ZCode has done
/// anything of it. What it fails for otherwise went wrong on the way.
const REFUSALS: &[&str] = &[
    HELD_QUEUE,
    "guard.heldQueueConfirmationStale",
    // A message that waited when its process went away.
    "fault.command.inputDiscardedOnRestart",
    "fault.command.inputRejected",
    "fault.command.capabilityUnsupported",
    "fault.command.notImplemented",
    "proto.invalidPayload",
    "proto.payloadTooLarge",
    "activePrompt",
    "activeTurn",
    "compactOperationLock",
    "emptyObjective",
    "modelUnavailable",
    "provider.notInRegistry",
    "restoreWarning",
    "guard.forkTargetAmbiguous",
    "guard.forkTargetNotStable",
    "guard.latestQueryEditOnly",
    "guard.planGoalMutuallyExclusive",
    "guard.queueItemEditLocked",
    "guard.subagentReadOnly",
];

/// Those that go on with why: `not_found`, `not_running`.
const REJECTIONS: &[&str] = &[
    "fault.command.backgroundWorkCancelRejected.",
    "fault.command.subagentStopRejected.",
];

/// Whether a command that failed with `reason` has certainly done nothing.
fn is_refusal(reason: &str) -> bool {
    let is_rejection = |family: &&str| reason.starts_with(*family);
    REFUSALS.contains(&reason) || REJECTIONS.iter().any(is_rejection)
}

/// What ZCode's answer to a command means: `Ok` when it has it, now or since
/// before, and when there is nothing to do any more ([`AckStatus::Noop`]). A
/// command that failed for a reason Codeg doesn't know may have been done.
pub fn read_ack(ack: Ack) -> ApiResult<Ack> {
    let is_refused = match ack.status {
        AckStatus::Accepted | AckStatus::Duplicate | AckStatus::Noop => return Ok(ack),
        AckStatus::Rejected | AckStatus::Stale => true,
        AckStatus::Failed => ack.reason_code.as_deref().is_some_and(is_refusal),
        AckStatus::Unknown => false,
    };
    let reason = ack.reason_code.unwrap_or_default();
    let said = ack.message.as_deref();
    let message = said.map_or_else(|| reason.clone(), sanitize_diagnostic);
    Err(if is_refused {
        ApiError::Refused { reason, message }
    } else {
        ApiError::Unclear(message)
    })
}

/// ZCode's app-server, as far as the driver uses it.
#[async_trait]
pub trait ZCodeApi: Send + Sync {
    /// Have the conversation `session` do `command`; `None` is for
    /// [`Command::CreateSession`] alone. `base` ([`Rows::base`]) goes with those
    /// that [need](Command::needs_base) one.
    ///
    /// `Ok` says that ZCode has it ([`read_ack`]), not that it is done: that is
    /// in the rows and in the state. ZCode does what is sent under one `id` once
    /// only, so one that ended as [`ApiError::Unclear`] may be sent again under
    /// the same, for as long as its process lives; after that, and to find out
    /// without sending it, there is [`Self::command_record`].
    ///
    /// [`Rows::base`]: super::rows::Rows::base
    async fn command(
        &self,
        session: Option<&str>,
        id: &str,
        command: &Command,
        base: Option<&Base>,
    ) -> ApiResult<Ack>;

    /// What has become of the command `id`, also of one that an earlier process
    /// got.
    async fn command_record(&self, session: &str, id: &str) -> ApiResult<CommandRecord>;

    /// Hear of `session`, a sub-agent's too: an [`Inbound::Frame`] with a
    /// snapshot, then its deltas. `since` is how far it was read
    /// ([`Applied::Gap`]): ZCode sends what came after it, if it still can.
    /// Following a session again replaces what there was.
    ///
    /// The snapshot may come before this returns. ZCode opens a session for it
    /// that isn't in memory, but without the MCP servers of a connection: that
    /// is [`Self::resume_session`]'s to do first.
    ///
    /// [`Applied::Gap`]: super::rows::Applied::Gap
    async fn follow(&self, session: &str, since: Option<&Position>) -> ApiResult<()>;

    /// Hear of it no more.
    async fn unfollow(&self, session: &str) -> ApiResult<()>;

    /// The last `limit` rows before `before`, at most [`PAGE_ROWS`]: for an
    /// [`Applied::Hole`], or to find an older message ([`Rows::older_before`]).
    /// Changes nothing at ZCode, so it can be asked again.
    ///
    /// [`Applied::Hole`]: super::rows::Applied::Hole
    /// [`Rows::older_before`]: super::rows::Rows::older_before
    /// [`PAGE_ROWS`]: super::rows::PAGE_ROWS
    async fn rows_page(&self, session: &str, before: RowId, limit: u32) -> ApiResult<RowsPage>;

    /// Bring a saved session into memory, with these MCP servers. One that is
    /// there already, as a fork is, keeps those it has: [close] it first.
    ///
    /// [close]: Self::close_session
    async fn resume_session(
        &self,
        session: &str,
        mcp_servers: &[McpServerConfig],
    ) -> ApiResult<SessionInfo>;

    /// What a session in memory offers: its models and its commands.
    async fn read_session(&self, session: &str) -> ApiResult<SessionInfo>;

    /// End whatever goes on in a session (its turn, its sub-agents, its
    /// background work, what waits in its queue), pause its goal, and take it out
    /// of memory with its MCP servers. Returns once all of that is over, and at
    /// once when it isn't in memory, or there is no such session. It stays saved,
    /// and nothing more is heard of it.
    ///
    /// `session/lifecycle/stop`: `session/close` would wait its turn behind
    /// whatever ZCode writes for another conversation.
    async fn close_session(&self, session: &str) -> ApiResult<()>;

    /// Drop the goal, which no command does. Refused while a turn runs: a goal
    /// that is worked on is [paused](Command::PauseGoal) first.
    async fn clear_goal(&self, session: &str) -> ApiResult<()>;

    /// What [`Command::ApplyFileRewind`] of `target` would do.
    async fn rewind_preview(
        &self,
        session: &str,
        target: &RowTarget,
        base: &Base,
    ) -> ApiResult<RewindPreview>;

    /// Rewind to just before the message `message` (its row's `entity_id`),
    /// however far back it is. That is done when its rows are gone.
    async fn rewind(&self, session: &str, message: &str, scope: RewindScope) -> ApiResult<()>;

    /// Hand over a file for a message of `session`: 20 MiB at most.
    async fn upload(
        &self,
        session: &str,
        file_name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> ApiResult<AttachmentRef>;

    /// Have a model write a text, without a session. It takes as long as the
    /// model does.
    async fn generate_text(&self, ask: &GenerateText) -> ApiResult<String>;

    /// Give up on the text with this [`GenerateText::operation_id`].
    async fn cancel_generate_text(&self, operation_id: &str) -> ApiResult<()>;

    /// Say which of ZCode's own plans the account has. Before a session opens:
    /// it offers their models only from then on.
    async fn update_account(&self, account: &AccountConfig) -> ApiResult<()>;
}

/// What the driver hears, in the order ZCode said it.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// Of a session it [follows](ZCodeApi::follow).
    Frame(Frame),
    /// The next frame of a session it follows can't be read, or didn't come
    /// whole. What it said is told again to whoever
    /// [follows](ZCodeApi::follow) the session on from where it was read to.
    Missed { session: String },
    /// Of a session it follows.
    Lifecycle(Lifecycle),
    /// The process is gone, and nothing more comes. Not after the driver let go
    /// of it ([`Hold::release`](super::pool::Hold::release)).
    Exited(ExitReport),
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn read(ack: Value) -> ApiResult<Ack> {
        read_ack(serde_json::from_value(ack).unwrap())
    }

    #[test]
    fn an_answer_says_done_refused_or_nobody_knows() {
        for status in ["accepted", "duplicate", "noop"] {
            assert!(read(json!({ "status": status })).is_ok(), "{status}");
        }

        for (status, reason) in [
            ("rejected", "guard.actionUnavailable"),
            ("stale", "proto.staleRevision"),
            ("failed", HELD_QUEUE),
            ("failed", "modelUnavailable"),
            ("failed", "fault.command.backgroundWorkCancelRejected.not_found"),
            ("failed", "fault.command.subagentStopRejected.not_running"),
            ("failed", "fault.command.inputDiscardedOnRestart"),
        ] {
            let error = read(json!({ "status": status, "reasonCode": reason })).unwrap_err();
            assert_eq!(error.reason(), Some(reason));
            assert_eq!(error.to_string(), reason, "for want of better words");
            assert!(error.did_nothing());
        }

        for ack in [
            json!({ "status": "failed", "reasonCode": "fault.command.executionFailed" }),
            json!({ "status": "failed", "reasonCode": "guard.somethingNew" }),
            json!({ "status": "failed" }),
            json!({ "status": "postponed" }),
        ] {
            let error = read(ack.clone()).unwrap_err();
            assert!(!error.did_nothing(), "{ack}");
            assert_eq!(error.reason(), None);
        }
    }

    #[test]
    fn an_error_has_no_key_in_it() {
        for status in ["rejected", "failed"] {
            let said = "no model for Authorization: Bearer sk-0123456789abcdef";
            let error = read(json!({ "status": status, "message": said })).unwrap_err();
            assert!(error.to_string().contains("no model for"), "{error}");
            assert!(!format!("{error:?}").contains("0123456789"), "{error:?}");
        }
    }
}
