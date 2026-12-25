//! The event stream a session publishes (DESIGN §2.3 "Transport"): drivers
//! emit item and session events through the event sink, the TurnController
//! publishes turn boundaries, the RequestBroker publishes request events, and
//! `SessionState` (the single reducer) applies all of them.

use serde::{Deserialize, Serialize};

use super::failure::Failure;
use super::ids::{ItemId, RequestId, TurnId};
use super::item::{Item, ItemStatus};
use super::request::{AnswerOrigin, CancelCause, Request, RequestAnswer};
use super::session::SessionPatch;

/// One event on the wire: the connection's sequence number, the connection,
/// and the event itself flattened beside them (`{"seq", "connection_id",
/// "type", …}`). Clients de-duplicate by `seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: u64,
    pub connection_id: String,
    #[serde(flatten)]
    pub event: AgentEvent,
}

/// What happened in a session. Open: an unknown `type` reads as
/// [`AgentEvent::Unknown`], which every consumer ignores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum AgentEvent {
    /// Create or replace an item, idempotent by `item.id` (§16.1): a delta or
    /// a completion may arrive with no earlier upsert (Codex rejoin replay).
    #[serde(rename = "item.upsert")]
    ItemUpsert { item: Item },
    /// Append `text` to one text channel of an item. `from` is the channel's
    /// length in UTF-8 bytes before this append; a reducer whose copy is a
    /// different length has missed or repeated a delta and waits for the next
    /// upsert instead of appending.
    #[serde(rename = "item.append_text")]
    ItemAppendText {
        item_id: ItemId,
        channel: TextChannel,
        from: u64,
        text: String,
    },
    /// A tool call's output chunk: appended, or replacing the output so far.
    #[serde(rename = "item.append_output")]
    ItemAppendOutput {
        item_id: ItemId,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
    },
    /// The item reached a terminal status. [`ItemStatus::Retracted`] removes
    /// the item and its dependents (§16.1).
    #[serde(rename = "item.close")]
    ItemClose { item_id: ItemId, status: ItemStatus },
    /// A provisional id was bound to its durable one; every reference to
    /// `from` (`parent_id`, `subagent_ref`, anchors) moves to `to` in the same
    /// step.
    #[serde(rename = "item.rebind")]
    ItemRebind { from: ItemId, to: ItemId },
    /// A logical turn (or a new attempt of it, after a usage-limit relay)
    /// started. Published by the TurnController only.
    #[serde(rename = "turn.started")]
    TurnStarted {
        turn_id: TurnId,
        attempt: u32,
        #[serde(default, skip_serializing_if = "TurnOrigin::is_prompt")]
        origin: TurnOrigin,
    },
    /// The logical turn ended: exactly one per `(turn_id, attempt)`, and with
    /// a relay only after the relay finished (§5C). This, not a process exit
    /// or a move, is what lifecycle, push, inbox and haptics react to.
    #[serde(rename = "turn.completed")]
    TurnCompleted {
        turn_id: TurnId,
        attempt: u32,
        #[serde(default, skip_serializing_if = "TurnOrigin::is_prompt")]
        origin: TurnOrigin,
        stop_reason: StopReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Failure>,
    },
    /// Session state outside the transcript changed (§2.3 "State").
    #[serde(rename = "session.patch")]
    SessionPatch { patch: Box<SessionPatch> },
    /// The transcript was cleared (a native `/clear`, a new native session in
    /// the same conversation): drop every item.
    #[serde(rename = "thread.reset")]
    ThreadReset,
    /// The transcript was cut back (rewind): drop `item_id` and every item
    /// after it.
    #[serde(rename = "thread.truncate")]
    ThreadTruncate { item_id: ItemId },
    /// A request is waiting for an answer. Published by the RequestBroker.
    #[serde(rename = "request.open")]
    RequestOpen { request: Request },
    /// The request's answer took effect (the broker's compare-and-swap winner).
    #[serde(rename = "request.resolved")]
    RequestResolved {
        request_id: RequestId,
        answer: RequestAnswer,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<AnswerOrigin>,
    },
    /// The request went away unanswered. Every pending request of a destroyed
    /// or replaced session ends this way (§2.3).
    #[serde(rename = "request.withdrawn")]
    RequestWithdrawn {
        request_id: RequestId,
        cause: CancelCause,
    },
    /// An event type this build does not know.
    #[serde(other)]
    #[serde(rename = "unknown")]
    Unknown,
}

/// Which text of an item an [`AgentEvent::ItemAppendText`] extends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextChannel {
    /// The item's `text`: assistant text, reasoning, plan.
    Text,
    /// A tool call's `input_streaming` (its arguments while they stream).
    Input,
}

/// Who started a turn. Omitted on the wire for [`TurnOrigin::Prompt`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOrigin {
    /// A prompt Codeg dispatched (user, assistant, work board, CLI, …).
    #[default]
    Prompt,
    /// The agent started it on its own: a wake/cron turn, a turn reading a
    /// finished background task's result.
    Agent,
}

impl TurnOrigin {
    pub fn is_prompt(&self) -> bool {
        *self == Self::Prompt
    }
}

/// Why a turn stopped. Open: an unknown value reads as [`StopReason::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopReason {
    /// Finished normally (Claude `conversation_ended` included, §16.1).
    EndTurn,
    /// Stopped by a cancel.
    Cancelled,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    /// Ended by a failure; `turn.completed.failure` says which.
    Error,
    /// Codeg closed an agent-started turn to make room for an admitted prompt.
    Superseded,
    #[serde(other)]
    Other,
}
