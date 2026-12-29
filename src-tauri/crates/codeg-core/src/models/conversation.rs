pub use codeg_history::models::conversation::*;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::BackgroundTaskKind;
use serde::{Deserialize, Serialize};

use super::agent::AgentType;
use super::message::MessageTurn;
use crate::db::entities::conversation::ConversationKind;

/// A conversation's own selector state, stored as JSON on
/// `conversation.selector_state` and replayed alone when the conversation
/// reconnects (the client's new-conversation default is never mixed in).
///
/// `mode_id` is the mode the session actually RUNS with; `composer_mode_id`
/// is a mode the user picked in a tab's composer that the tab applies at its
/// next send (a legacy-modes pick is deferred to send time). They are kept
/// apart so an engine rerun never runs a tab's unsent intent as the applied
/// mode. `config_values` round-trips what the preference replay consumes
/// (a select's value id; `"true"`/`"false"` for a boolean).
///
/// `picked_mode` is the mode the user last picked in Codeg, whatever the session
/// went to since: while it is in that mode, that is the user's own word, and not
/// what the agent's settings come to. `None`: nobody knows of a pick.
///
/// `unchosen` is what the agent's own settings came to where nobody chose: by
/// option id, the mode under [`Self::MODE`]. It is there to show and to go by
/// ([`Self::in_force`]) and is never replayed, so the settings decide again
/// each time the conversation is opened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSelection {
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub composer_mode_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked_mode: Option<String>,
    #[serde(default)]
    pub config_values: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub unchosen: std::collections::BTreeMap<String, String>,
}

impl ConversationSelection {
    /// The mode's id in `unchosen`.
    pub const MODE: &'static str = "mode";

    /// All that the session ran with, whoever decided it: to show or to go by,
    /// not to replay.
    pub fn in_force(mut self) -> Self {
        let chose_mode = self.mode_id.is_some() || self.config_values.contains_key(Self::MODE);
        for (id, value) in std::mem::take(&mut self.unchosen) {
            if id != Self::MODE {
                self.config_values.entry(id).or_insert(value);
            } else if !chose_mode {
                self.mode_id = Some(value);
            }
        }
        self
    }

    /// Parse the stored column. Malformed JSON is treated as absent (logged):
    /// the conversation then takes the legacy one-time fallback instead of
    /// failing to connect.
    pub fn parse(raw: Option<&str>) -> Option<Self> {
        let raw = raw?;
        match serde_json::from_str::<Self>(raw) {
            Ok(sel) => Some(sel),
            Err(e) => {
                tracing::warn!(target: "codeg_lib::models::conversation", "[conversation] unparsable selector_state ignored: {e}");
                None
            }
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// One thing that runs behind a conversation once its turn has ended, stored
/// in a JSON list on `conversation.background_work`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundWork {
    pub kind: BackgroundTaskKind,
    /// What it was asked to do or runs, on one line.
    pub name: String,
}

impl BackgroundWork {
    /// How much of it a conversation names.
    const MAX: usize = 10;
    const MAX_NAME_CHARS: usize = 160;

    pub fn new(kind: BackgroundTaskKind, name: &str) -> Self {
        let line = name.split_whitespace().collect::<Vec<_>>().join(" ");
        Self {
            kind,
            name: line.chars().take(Self::MAX_NAME_CHARS).collect(),
        }
    }

    /// Whether the conversation isn't done before this ends: the agent goes on
    /// with a sub-agent's or a workflow's result. A command or a monitor may
    /// run for good (a dev server), so nothing waits for one.
    pub fn is_awaited(&self) -> bool {
        matches!(
            self.kind,
            BackgroundTaskKind::Agent | BackgroundTaskKind::Workflow
        )
    }

    /// What a conversation keeps of `all`: what is awaited first.
    pub fn listed(mut all: Vec<Self>) -> Vec<Self> {
        all.sort_by_key(|work| !work.is_awaited());
        all.truncate(Self::MAX);
        all
    }

    /// Read the stored column. What can't be read is as good as nothing.
    pub fn parse(raw: Option<&str>) -> Vec<Self> {
        raw.and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default()
    }

    /// The column for `list`; `None` when nothing runs.
    pub fn to_json(list: &[Self]) -> Option<String> {
        if list.is_empty() {
            return None;
        }
        serde_json::to_string(list).ok()
    }
}

/// A conversation a quit or a crash cut off: `conversation.cut_off_at`, with
/// what ran behind it and is lost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CutOff {
    pub at: DateTime<Utc>,
    pub lost: Vec<BackgroundWork>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DbConversationSummary {
    pub id: i32,
    pub folder_id: i32,
    pub title: Option<String>,
    /// Mirror of `conversation.title_locked`: a user action named this row (a
    /// rename, or a fork's `[Fork] ` prefix), so the auto-title backfill must
    /// leave it alone.
    pub title_locked: bool,
    pub agent_type: AgentType,
    pub status: String,
    /// Mirrors `conversation.kind` — drives sidebar visibility/grouping
    /// (serialized as "regular" | "chat" | "loop" | "delegate" | "ask").
    pub kind: ConversationKind,
    pub model: Option<String>,
    pub git_branch: Option<String>,
    pub external_id: Option<String>,
    pub message_count: u32,
    /// Number of direct, non-deleted children (delegation sub-sessions and
    /// ask conversations). Drives the sidebar
    /// chevron: a row with `child_count > 0` is expandable into its sub-session
    /// subtree. Not stored on the row — computed by a single GROUP BY aggregate
    /// (`fill_child_counts`) over the returned set, so `child_count > 0` iff
    /// `list_children` would return rows. Always serialized (the frontend reads
    /// `child_count` to decide chevron visibility).
    pub child_count: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Mirror of `conversation.pinned_at`: when set, the sidebar shows this row in
    /// its "Pinned" section (sorted by this timestamp descending) instead of its
    /// folder group. Serialized as `null` when absent so the frontend's
    /// `pinned_at: string | null` always sees the field.
    pub pinned_at: Option<DateTime<Utc>>,
    /// Mirror of `conversation.turn_ended_at`: when the latest turn ended,
    /// Unix milliseconds. With `read_through_at` it decides [`is_unread`];
    /// the client reports this value back as what it saw. Always serialized
    /// (`null` before any turn ended).
    pub turn_ended_at: Option<i64>,
    /// Mirror of `conversation.read_through_at`: the read watermark. Always
    /// serialized.
    pub read_through_at: Option<i64>,
    /// Mirror of `conversation.cut_off_at`: codeg went away in the middle of
    /// the latest turn, so the conversation offers to continue. Always
    /// serialized.
    pub cut_off_at: Option<DateTime<Utc>>,
    /// Mirror of `conversation.turn_failed`: a `cancelled` row's turn failed;
    /// the user didn't stop it. Always serialized.
    pub turn_failed: bool,
    /// Mirror of `conversation.background_work`: what still runs behind the
    /// conversation, or what was lost if `cut_off_at` is set.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub background_work: Vec<BackgroundWork>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation_call_id: Option<String>,
    /// Mirror of `conversation.origin_cwd`: the working directory this
    /// conversation actually ran in when it differs from its current folder's
    /// path (set when a removed task worktree's conversations were re-parented,
    /// or the user moved the conversation to another project).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_cwd: Option<String>,
    /// Mirror of `conversation.assistant_id`: the assistant a delegation child
    /// ran as. Absent on every other row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_id: Option<i32>,
    /// That assistant's name when the delegation started, out of the row's
    /// `assistant_snapshot`. The UI prefers the assistant's current name and
    /// falls back to this one when the assistant row is unknown to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_name: Option<String>,
    /// Mirror of `conversation.bot_uid`: the owner's assistant a delegation
    /// child or a piece of its work ran as. Absent on every other row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_uid: Option<String>,
    /// Mirror of `conversation.source`: `"cli"` for a conversation a
    /// `codeg-cli` run started. Absent on every other row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Mirror of `conversation.agent_instance`: the account the conversation
    /// runs on. Absent on a row that names none of `agent_type`'s, which runs
    /// on that agent's default account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<codeg_protocol::agent::AgentInstanceId>,
    /// Ids of the tags on this conversation, ascending. Not stored on the row —
    /// backfilled from `conversation_tag_link` by one query over the returned
    /// set (`fill_summary_extras`), the same way `child_count` is. Omitted from
    /// the wire when empty, so the frontend reads an absent field as "no tags".
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tag_ids: Vec<i32>,
}

/// Whether a turn ended that the user has not seen: a turn end is on record
/// and the read watermark is unset or behind it. A conversation from before
/// read state has no turn end on record, so it reads as read. The frontend's
/// `isUnread` (`src/lib/conversation-read.ts`) is the same rule, held to the
/// same table of cases.
pub fn is_unread(turn_ended_at: Option<i64>, read_through_at: Option<i64>) -> bool {
    match (turn_ended_at, read_through_at) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(ended), Some(read)) => read < ended,
    }
}

impl DbConversationSummary {
    /// [`is_unread`] of this row.
    pub fn unread(&self) -> bool {
        is_unread(self.turn_ended_at, self.read_through_at)
    }

    /// Whether its last turn ended with a sub-agent or a workflow still running
    /// behind it: not finished yet. The frontend's `waitsForBackgroundWork`
    /// (`src/lib/background-work.ts`) is the same rule.
    pub fn waits_for_background_work(&self) -> bool {
        self.status == "pending_review"
            && self.cut_off_at.is_none()
            && self.background_work.iter().any(BackgroundWork::is_awaited)
    }
}

/// A conversation tag as the UI sees it. `folder_id` is the scope: `None` for
/// a global tag, otherwise the root folder whose conversations it is offered
/// on. `color` is always a normalized `#rrggbb`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationTagDetail {
    pub id: i32,
    pub folder_id: Option<i32>,
    pub name: String,
    pub color: String,
    pub sort_order: i32,
}

/// The branch tag: every conversation's git branch (the one it started on)
/// drawn as a chip beside its tags — whether at all, and in which colour. One
/// setting for the whole app; `color` is a normalized `#rrggbb`, like a tag's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationBranchTag {
    pub enabled: bool,
    pub color: String,
}

/// What one of the agents of a conversation used in it.
#[derive(Debug, Clone, Serialize)]
pub struct AgentSessionStats {
    pub agent_type: AgentType,
    /// `None`: its sessions don't say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<SessionStats>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DbConversationDetail {
    pub summary: DbConversationSummary,
    pub turns: Vec<MessageTurn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_stats: Option<SessionStats>,
    /// `session_stats` by agent, in the order they came in; empty while there
    /// has been only one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_stats: Vec<AgentSessionStats>,
    /// The agent of each of `turns`; empty when they are all the
    /// conversation's own (`summary.agent_type`) and no other used anything.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub turn_agents: Vec<AgentType>,
    /// See [`ConversationDetail::transcript_watermark`] — threaded through from
    /// the parser detail on the DB-backed fetch path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_watermark: Option<u64>,
    /// Id of the persisted user turn the live-correlation pass identified as the
    /// in-flight prompt (only present while a turn is running on this
    /// conversation's connection; `None` otherwise). The frontend uses it to
    /// locate — and, while the live reply is in hand, hide — the partial
    /// assistant turn some agents (OpenCode, Gemini) persist after the prompt
    /// mid-stream, which would otherwise double-render against the live reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_flight_user_turn_id: Option<String>,
    /// Turn-window metadata, present only when the request asked for a window
    /// (`tailTurns` / `fromIndex`). All four fields are set together; their
    /// absence tells the frontend this is a legacy full response and windowed
    /// merging must be disabled. `turns` then holds `full[turns_offset..]`
    /// while every OTHER field of this struct (summary counts, stats,
    /// watermark) still describes the full transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns_total: Option<usize>,
    /// Assistant turns in `full[0..turns_offset)` — lets the frontend convert
    /// its send-time history baseline between global and window coordinates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_turns_before_offset: Option<usize>,
    /// User turns in `full[0..turns_offset)`: the messages above the window.
    /// Absent from legacy full responses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_turns_before_offset: Option<usize>,
    /// Structural fingerprint of `full[0..turns_offset)` (see
    /// `commands::turn_window::prefix_fingerprint`), as a fixed-width 16-hex
    /// string — a u64 JSON number would be rounded past 2^53-1 by JS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_hash: Option<String>,
    /// Max `timestamp` across `full[0..turns_offset)`; `None` when the window
    /// covers the whole list (offset 0). The frontend retires a background
    /// overlay turn only when its timestamp is STRICTLY greater than this
    /// bound (i.e. its persisted twin is provably inside the window).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncovered_prefix_max_ts: Option<DateTime<Utc>>,
    /// Part of the history could not be read (a session's file is gone, its
    /// account's folder can't be found): `turns` and `session_stats` are what
    /// could. A caller that stores what it reads keeps what it had.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderInfo {
    pub path: String,
    pub name: String,
    pub agent_types: Vec<AgentType>,
    pub conversation_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStats {
    pub total_conversations: u32,
    pub total_messages: u32,
    pub by_agent: Vec<AgentConversationCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConversationCount {
    pub agent_type: AgentType,
    pub conversation_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidebarData {
    pub folders: Vec<FolderInfo>,
    pub stats: AgentStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub imported: u32,
    /// Already-imported conversations whose title was refreshed from the
    /// agent's session file (e.g. an AI-generated title that did not yet exist
    /// at first import). Manual renames are never touched.
    pub updated: u32,
    pub skipped: u32,
    /// Soft-deleted conversations brought back by this import. Only ever
    /// non-zero for a run whose caller opted into
    /// `DeletedPolicy::Restore` — i.e. the picker, where the user checked that
    /// specific deleted session. A whole-folder sweep never resurrects.
    #[serde(default)]
    pub restored: u32,
}

/// Reconciliation state of one locally-discovered session against the codeg DB,
/// keyed by `(external_id, agent_type)` — the same identity `import_one` uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanSessionStatus {
    /// Not in the DB — importable.
    New,
    /// At least one live (non-deleted) row exists — already imported. Also a
    /// Claude Code session whose usage a live conversation of a custom agent
    /// on the official Claude adapter counts: the import skips it.
    Imported,
    /// Only soft-deleted rows exist. Deletion is a soft delete, so the row (and
    /// its whole history) is still there: the picker offers such a session for
    /// RESTORE, and importing it un-deletes the existing row in place rather
    /// than inserting a second one. Never restored implicitly — only when the
    /// user checks that row (see `DeletedPolicy`).
    Deleted,
}

/// One locally-discovered agent session in the import-picker scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanSession {
    /// The agent's own session id (`ConversationSummary::id`).
    pub external_id: String,
    pub agent_type: AgentType,
    pub title: Option<String>,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub message_count: u32,
    pub model: Option<String>,
    pub git_branch: Option<String>,
    pub status: ScanSessionStatus,
}

/// One folder group in the import-picker scan: all sessions sharing a
/// normalize-matched cwd, plus how that path reconciles against the `folder`
/// table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanFolder {
    /// Display/import path. When a folder row normalize-matches the sessions'
    /// cwd this is the ROW's stored string (the unique key `add_folder` upserts
    /// on), so importing can never mint a near-duplicate row from a trailing-
    /// slash or separator variant.
    pub path: String,
    pub name: String,
    /// A live (non-deleted) folder row exists for this path. `false` with a
    /// `folder_id` means the row is soft-deleted and import will reopen it.
    pub exists_in_codeg: bool,
    pub folder_id: Option<i32>,
    pub agent_types: Vec<AgentType>,
    pub sessions: Vec<ScanSession>,
}

/// Result of scanning every local agent's sessions for the import picker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub folders: Vec<ScanFolder>,
    /// Sessions whose transcript carries no cwd — not importable (an import
    /// target folder cannot be derived), surfaced only as a count.
    pub no_folder_count: u32,
    pub total_sessions: u32,
    pub importable_count: u32,
}

/// Selection key sent back by the import picker: identifies one scanned
/// session by the same `(agent_type, external_id)` identity the DB dedups on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedSessionKey {
    pub agent_type: AgentType,
    pub external_id: String,
}

/// Per-folder tally of one batch import.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportFolderOutcome {
    pub path: String,
    pub folder_id: i32,
    /// No live folder row existed before this import (freshly created, or a
    /// soft-deleted row was reopened).
    pub created: bool,
    pub imported: u32,
    pub updated: u32,
    pub skipped: u32,
    /// Soft-deleted conversations restored in place under this folder.
    #[serde(default)]
    pub restored: u32,
}

/// Aggregate result of `import_selected_sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportSelectedResult {
    pub imported: u32,
    pub updated: u32,
    pub skipped: u32,
    /// Soft-deleted conversations the user re-selected and this run brought
    /// back (see [`ImportResult::restored`]).
    #[serde(default)]
    pub restored: u32,
    /// Selection keys that no longer resolved to a scanned session (deleted on
    /// disk between scan and import, or bogus input).
    pub not_found: u32,
    /// Sessions that failed because their folder group errored.
    pub failed: u32,
    pub created_folders: u32,
    pub folders: Vec<ImportFolderOutcome>,
    /// Human-readable per-folder failure messages, capped by the command.
    pub errors: Vec<String>,
}

#[cfg(test)]
mod selection_tests {
    use super::ConversationSelection;

    fn selection(stored: &str) -> ConversationSelection {
        ConversationSelection::parse(Some(stored)).expect("a selection")
    }

    #[test]
    fn what_nobody_chose_counts_where_nothing_was_chosen() {
        let stored = concat!(
            r#"{"modeId":null,"composerModeId":null,"configValues":{"model":"a"},"#,
            r#""unchosen":{"effort":"low","mode":"auto","model":"b"}}"#
        );
        let left = selection(stored);
        assert_eq!(left.to_json(), stored);
        assert_eq!(left.mode_id, None);
        let ran = left.in_force();
        assert_eq!(ran.mode_id.as_deref(), Some("auto"));
        assert_eq!(ran.config_values["effort"], "low");
        assert_eq!(ran.config_values["model"], "a");
        assert!(ran.unchosen.is_empty());

        // A mode chosen since, however it is kept.
        for chosen in [r#""modeId":"plan""#, r#""configValues":{"mode":"plan"}"#] {
            let stored = format!(r#"{{{chosen},"unchosen":{{"mode":"auto"}}}}"#);
            let ran = selection(&stored).in_force();
            let mode = ran.mode_id.as_ref().or(ran.config_values.get("mode"));
            assert_eq!(mode.map(String::as_str), Some("plan"));
        }
    }
}

#[cfg(test)]
mod background_work_tests {
    use super::*;

    #[test]
    fn a_list_reads_back_and_names_fit_a_line() {
        let work = BackgroundWork::new(BackgroundTaskKind::Shell, " pnpm\n   dev ");
        assert_eq!(work.name, "pnpm dev");
        let long = BackgroundWork::new(BackgroundTaskKind::Agent, &"é".repeat(500));
        assert_eq!(long.name.chars().count(), BackgroundWork::MAX_NAME_CHARS);

        let json = BackgroundWork::to_json(std::slice::from_ref(&work)).expect("a list");
        assert_eq!(json, r#"[{"kind":"shell","name":"pnpm dev"}]"#);
        assert_eq!(BackgroundWork::parse(Some(&json)), [work]);
        assert_eq!(BackgroundWork::to_json(&[]), None);
        assert!(BackgroundWork::parse(None).is_empty());
        assert!(BackgroundWork::parse(Some("{")).is_empty());
    }

    #[test]
    fn what_is_awaited_is_kept_first() {
        let shell = BackgroundWork::new(BackgroundTaskKind::Shell, "pnpm dev");
        let agent = BackgroundWork::new(BackgroundTaskKind::Agent, "Review");
        let mut all = vec![shell; BackgroundWork::MAX];
        all.push(agent.clone());
        let listed = BackgroundWork::listed(all);
        assert_eq!(listed.len(), BackgroundWork::MAX);
        assert_eq!(listed[0], agent);
    }
}

#[cfg(test)]
mod read_state_tests {
    use super::is_unread;

    /// Shared with `src/lib/conversation-read.test.ts`: the same cases, the
    /// same answers.
    #[test]
    fn is_unread_matches_the_shared_table() {
        let cases: &[(Option<i64>, Option<i64>, bool)] = &[
            (None, None, false),
            (None, Some(5), false),
            (Some(5), None, true),
            (Some(5), Some(4), true),
            (Some(5), Some(5), false),
            (Some(5), Some(6), false),
        ];
        for &(turn_ended_at, read_through_at, unread) in cases {
            assert_eq!(
                is_unread(turn_ended_at, read_through_at),
                unread,
                "{turn_ended_at:?} / {read_through_at:?}"
            );
        }
    }
}
