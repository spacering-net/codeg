//! What a client loads of a session's transcript (DESIGN §2.3 "State",
//! §16.8): the single reducer's items, turns, open requests and session
//! state, cut to the most recent turns, with older turns paged on demand. A
//! conversation is never sent whole on open, which matters most for phones
//! over the relay.
//!
//! The window counts logical turns (`turn.started` … `turn.completed`). Items
//! belong to the turn they name, or else to the turn that was running when
//! they first arrived; items from before the first turn count with it. An
//! [`OlderCursor`] names the turns before a window and a fingerprint of them,
//! so a cursor taken before the transcript was reset or cut back is detected
//! as stale rather than paging the wrong turns. Both carry the bulky payload
//! of finished tool calls only within a byte budget, and list the calls they
//! trimmed, which a client asks for by id ([`TranscriptItems`]).
//!
//! A client that lost touch with the events says how far it is
//! ([`SnapshotSince`]) and gets what changed after that instead of the window
//! ([`SnapshotChanges`]). Each side does without the other knowing of it: who
//! doesn't say gets the window, and so does who asks an older server.

use serde::{Deserialize, Serialize};

use super::capabilities::SessionCapabilities;
use super::event::{StopReason, TurnOrigin};
use super::failure::Failure;
use super::ids::{CredentialBinding, ItemId, TurnId};
use super::instance::AgentInstanceId;
use super::item::Item;
use super::option::ConfigOption;
use super::request::Request;
use super::session::{ContextUsage, RemoteControl, RetryStatus, SlashCommand};
use super::source::PickReason;

/// The most turns a [`TranscriptSnapshot`] carries of the most recent ones, or
/// an older page asked for without a number. A turn is a prompt with all that
/// was done for it, so either ends sooner once it holds a lot.
pub const TRANSCRIPT_TAIL_TURNS: usize = 120;

/// The turns a client asks for when it pages back to a place it knows, at
/// least.
pub const TRANSCRIPT_PAGE_TURNS: usize = 120;

/// A session's transcript as a client first loads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSnapshot {
    /// The `seq` of the last event applied: the client applies live events
    /// after it.
    pub seq: u64,
    /// The window's turns, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<TurnSummary>,
    /// The window's items in transcript order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Item>,
    /// Finished tool calls among `items` whose bulky payload (input, streamed
    /// input, output, file changes, locations, `extra`) was left out to keep
    /// the message within the wire budget; the newest calls are never among
    /// them. One that changed files or delegated keeps what the message
    /// navigator lists of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trimmed: Vec<ItemId>,
    /// Every open request, oldest first (not windowed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_requests: Vec<Request>,
    #[serde(default)]
    pub session: SessionView,
    /// Where the page before the window ends; absent when the window starts
    /// at the first turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<OlderCursor>,
    /// Present when `turns`, `items` and `trimmed` are only what changed after
    /// the client's [`SnapshotSince`], and the window starts where that says.
    /// Everything else is whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<SnapshotChanges>,
}

/// How far a client already has a connection's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSince {
    /// The `seq` of the last event it applied.
    pub seq: u64,
    /// Where what it has starts, the pages before the window included; absent
    /// at the first turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<OlderCursor>,
}

/// How the items and turns that changed fit into the window the client has:
/// its own without those and the `removed`, in the order they are in, and each
/// of those that changed at its place. A turn that is new comes last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotChanges {
    /// The place in the window of each of the snapshot's `items`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub at: Vec<u32>,
    /// How many items the window has. A client that comes to another number,
    /// here or of the turns, loads the whole window.
    pub items: u32,
    /// How many turns the window has.
    pub turns: u32,
    /// Items that are not in the window any more.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<ItemId>,
}

/// A page of turns before a window or an earlier page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptPage {
    /// The `seq` of the last event applied when the page was cut.
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<TurnSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Item>,
    /// As [`TranscriptSnapshot::trimmed`], for this page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trimmed: Vec<ItemId>,
    /// Where the page before this one ends; absent at the first turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<OlderCursor>,
}

/// The answer to asking for items by id, whole, as for the calls a snapshot or
/// a page `trimmed`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptItems {
    /// Those the answer has room for, in the order they were asked for: at
    /// least one, when any is there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Item>,
    /// Those it doesn't: to be asked for again. One that is in neither isn't in
    /// the transcript any more.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rest: Vec<ItemId>,
}

/// One logical turn and how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub turn_id: TurnId,
    /// The latest attempt (going on after its source stopped working starts the
    /// next one).
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "TurnOrigin::is_prompt")]
    pub origin: TurnOrigin,
    /// How the turn ended; absent while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<StopReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

impl TurnSummary {
    /// The turn has not completed yet.
    pub fn is_running(&self) -> bool {
        self.stop_reason.is_none()
    }
}

/// Session state outside the transcript: every `session.patch` applied in
/// order. Each field is the latest value; one never reported (or cleared) is
/// absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The option catalog; an empty list differs from never reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ConfigOption>>,
    /// The slash commands; an empty list differs from never reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<SlashCommand>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<SessionCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ContextUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_binding: Option<CredentialBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<AgentInstanceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<PickReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_control: Option<RemoteControl>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub config_stale: bool,
}

/// The turns before a window or page: how many there are, and a fingerprint
/// of their ids. Opaque to clients, which only pass it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OlderCursor {
    pub before: u32,
    pub prefix_hash: String,
    /// How many of the user's messages those turns show: the message
    /// navigator counts them, and numbers the loaded ones after them, without
    /// loading them. For the client only; not read when it comes back.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub user_messages: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}
