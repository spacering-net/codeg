//! The phone UI's inbox (`get_inbox_summary`): what waits on the owner, what
//! runs, and which finished turns nobody has seen yet, one row per top-level
//! conversation.

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::db::entities::conversation::ConversationKind;
use crate::models::AgentType;

/// Where a row goes. Ordered by priority: a conversation that is in two
/// (running and waiting, say) is shown in the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxBucket {
    /// A session waits on the owner: a permission, an answer, a plan, what to
    /// go on with.
    NeedsYou,
    /// A live session runs a turn. Listed whether read or not.
    Running,
    /// The latest turn ended cancelled or failed (one bucket — they are not
    /// told apart), unread.
    Cancelled,
    /// The latest turn ended waiting for review, unread.
    Done,
}

/// What a needs-you row waits on.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxBlocking {
    /// `permission` | `question` | `plan` | `source`: the one the conversation
    /// runs on stopped working.
    pub kind: String,
    /// The command a permission would run, the question, the plan's first
    /// line, the source's name.
    pub preview: String,
    pub since: DateTime<Utc>,
    /// The delegation sub-session that waits, when it is not the row's own
    /// conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_conversation_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxItem {
    pub conversation_id: i32,
    pub folder_id: i32,
    pub agent_type: AgentType,
    pub kind: ConversationKind,
    pub title: Option<String>,
    pub bucket: InboxBucket,
    pub blocking: Option<InboxBlocking>,
    /// When the running turn started.
    pub running_since: Option<DateTime<Utc>>,
    /// Further waits behind the one in `blocking`: permissions queued behind
    /// it, and other sub-sessions waiting too.
    pub pending_count: u32,
    /// Its delegation sub-sessions that run or wait right now.
    pub child_count: u32,
    pub unread: bool,
    /// Why the turn that ended failed, in the agent's words — on a finished
    /// row, while its connection is still there to say.
    pub last_error: Option<String>,
    pub turn_ended_at: Option<i64>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct InboxCounts {
    pub needs_you: u32,
    pub running: u32,
    pub cancelled: u32,
    pub done: u32,
    /// The tab's badge: what needs the owner, and what was cancelled unseen.
    /// Finished turns are shown in bold, not counted.
    pub badge: u32,
}

/// The unseen finished turns there are in all, by how they ended — the
/// inbox lists only the latest of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnreadFinishedCounts {
    pub cancelled: u32,
    pub done: u32,
}

impl InboxCounts {
    /// `unlisted`: the unseen finished turns past the end of the list,
    /// counted as if they were listed.
    pub fn of(items: &[InboxItem], unlisted: UnreadFinishedCounts) -> Self {
        let mut counts = Self {
            cancelled: unlisted.cancelled,
            done: unlisted.done,
            ..Self::default()
        };
        for item in items {
            match item.bucket {
                InboxBucket::NeedsYou => counts.needs_you += 1,
                InboxBucket::Running => counts.running += 1,
                InboxBucket::Cancelled => counts.cancelled += 1,
                InboxBucket::Done => counts.done += 1,
            }
        }
        counts.badge = counts.needs_you + counts.cancelled;
        counts
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxSummary {
    pub items: Vec<InboxItem>,
    pub counts: InboxCounts,
}
