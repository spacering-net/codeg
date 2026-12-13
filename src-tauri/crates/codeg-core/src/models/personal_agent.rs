//! The personal agent as the UI and its own engine see it.
//!
//! The owner's assistants, each with a brain (the agent it thinks and talks
//! on) and the agent its work runs on: the owner talks to one on its own
//! page, it hands work out (as a kanban task, a chat conversation, or a work
//! conversation in a project's checkout), and it keeps one continuous
//! timeline across the agent sessions ("segments") it runs on underneath.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::agent::AgentType;
use super::assistant::{AssistantAgentConfig, AssistantLabelSnapshot};
use super::personal_agent_bots::BotAvatar;
use super::system::AppLocale;
use codeg_protocol::acp::delegation::types::AgentDelegationDefaults;
use crate::db::entities::personal_agent_batch::BatchKind;
use crate::db::entities::personal_agent_check::{FactCheckState, FactVerdict};
use crate::db::entities::personal_agent_dispatch::{DispatchMode, DispatchState};
use crate::db::entities::personal_agent_item::{ItemKind, ItemStatus, WaitsFor};
use crate::db::entities::personal_agent_segment::SegmentReason;
use crate::db::entities::personal_agent_timeline::{OwnerStatus, TimelineKind};

/// The default auto-compaction threshold. Unlike the kanban's (off by
/// default), the personal agent's session is in use all the time, so without
/// compaction it fills up for certain.
///
/// It is low on purpose. The personal agent wakes between deliveries, and on
/// a large window (1M) the old 50 did not trip until 500k, so the segment
/// sat at 250–300k forever — and every wake whose prefix the provider had
/// dropped (wakes 30–60 minutes apart routinely read the whole context back
/// as a miss: 264 977 in / 768 cache-read on one measured turn) paid that
/// whole context again. At 20 the same window compacts at 200k, which is
/// still far more history than a delivery needs, and each wake re-reads a
/// prefix that fits the provider's cache far more often.
pub const DEFAULT_AUTO_COMPACT_PERCENT: i32 = 20;
/// The default size budget of a handoff card, in characters.
pub const DEFAULT_HANDOFF_BUDGET_CHARS: u32 = 32_000;
/// The default number of dispatched conversations running at once.
pub const DEFAULT_DISPATCH_CONCURRENCY: u32 = 3;

fn default_auto_compact_percent() -> i32 {
    DEFAULT_AUTO_COMPACT_PERCENT
}

fn default_handoff_budget() -> u32 {
    DEFAULT_HANDOFF_BUDGET_CHARS
}

fn default_dispatch_concurrency() -> u32 {
    DEFAULT_DISPATCH_CONCURRENCY
}

fn default_true() -> bool {
    true
}

/// An assistant's own settings, stored as JSON on its row. Every field
/// defaults, so a row written by an older build still reads.
///
/// `locale` is the account's, not the assistant's: it lives on the primary's
/// row only (see [`AccountSettings`]); a worker reads the primary's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalAgentSettings {
    /// Context occupancy, in percent, at or above which codeg compacts the
    /// session before the next delivery. `0` turns it off (the agent's own
    /// compaction is all that is left). When the window's size cannot be
    /// worked out, the count alone decides, at
    /// `personal_agent::compaction::ABSOLUTE_COMPACT_TOKENS`.
    #[serde(default = "default_auto_compact_percent")]
    pub auto_compact_percent: i32,
    /// The compact command, sent verbatim; `None` resolves it the way the
    /// kanban does (the session's advertised command, then a known default).
    #[serde(default)]
    pub compact_command: Option<String>,
    /// The agent type `compact_command` was written for. A command means
    /// something only to the agent it was written for, so switching the brain
    /// to another agent type clears it.
    #[serde(default)]
    pub compact_command_agent: Option<String>,
    /// Size budget of a handoff card, in characters.
    #[serde(default = "default_handoff_budget")]
    pub handoff_budget_chars: u32,
    /// Dispatched conversations (chat and session modes) running at once;
    /// `0` is no limit. Kanban tasks follow the board's own limit.
    #[serde(default = "default_dispatch_concurrency")]
    pub dispatch_concurrency: u32,
    /// Whether the built-in skill that teaches the agent its conventions is
    /// installed into the working directory.
    #[serde(default = "default_true")]
    pub skill_enabled: bool,
    /// The language of the UI the owner last saved these settings from — no
    /// field of the dialog: codeg keeps it so that what it writes for the
    /// owner without a request from the UI (the template files of a working
    /// directory made anew at the next session) is in their language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<AppLocale>,
}

impl Default for PersonalAgentSettings {
    fn default() -> Self {
        Self {
            auto_compact_percent: DEFAULT_AUTO_COMPACT_PERCENT,
            compact_command: None,
            compact_command_agent: None,
            handoff_budget_chars: DEFAULT_HANDOFF_BUDGET_CHARS,
            dispatch_concurrency: DEFAULT_DISPATCH_CONCURRENCY,
            skill_enabled: true,
            locale: None,
        }
    }
}

/// The keys of the settings JSON that are the account's — the same for every
/// assistant, kept on the primary's row only: the owner's language now, and
/// the preferences and the team's division of work as they come.
pub const ACCOUNT_KEYS: &[&str] = &["locale", "prefs", "team"];

/// The account's settings, as far as they are read in the engine: on the
/// primary's row, next to its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<AppLocale>,
}

impl AccountSettings {
    pub fn parse(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }
}

/// The keys of the settings JSON that are the assistant's own
/// (`PersonalAgentSettings`).
pub const OWN_KEYS: &[&str] = &[
    "auto_compact_percent",
    "compact_command",
    "compact_command_agent",
    "handoff_budget_chars",
    "dispatch_concurrency",
    "skill_enabled",
    "locale",
];

/// The same as [`merge_settings_json`], as a JSON merge patch the database
/// applies in one statement (`personal_agent_service::patch_settings`): a
/// save of the page never takes back an item another window changed
/// meanwhile.
pub fn settings_patch(own: &PersonalAgentSettings, primary: bool) -> serde_json::Value {
    let mut patch = serde_json::Map::new();
    for k in OWN_KEYS {
        patch.insert((*k).to_string(), serde_json::Value::Null);
    }
    if let Ok(serde_json::Value::Object(m)) = serde_json::to_value(own) {
        for (k, v) in m {
            patch.insert(k, v);
        }
    }
    if !primary {
        for k in ACCOUNT_KEYS {
            patch.insert((*k).to_string(), serde_json::Value::Null);
        }
    }
    serde_json::Value::Object(patch)
}

/// The settings JSON to store on an assistant's row: `own` for its own keys,
/// over what the row has. On the primary's row (`primary`), the account's
/// keys `own` does not speak for — those another part of codeg keeps — stay
/// as they are; a worker's row keeps none of them.
pub fn merge_settings_json(existing: &str, own: &PersonalAgentSettings, primary: bool) -> String {
    let mut map = match serde_json::from_str::<serde_json::Value>(existing) {
        Ok(serde_json::Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    let written = match serde_json::to_value(own) {
        Ok(serde_json::Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    // Its own keys are what `own` says — one it leaves out (an unset locale)
    // is gone.
    for k in OWN_KEYS {
        map.remove(*k);
    }
    for (k, v) in written {
        map.insert(k, v);
    }
    if !primary {
        for k in ACCOUNT_KEYS {
            map.remove(*k);
        }
    }
    serde_json::Value::Object(map).to_string()
}

impl PersonalAgentSettings {
    /// The explicit compact command, but only for the agent it was written for.
    pub fn compact_command_for(&self, agent_type: AgentType) -> Option<&str> {
        let command = self
            .compact_command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())?;
        match self.compact_command_agent.as_deref() {
            Some(agent) if agent != agent_type.as_wire().as_ref() => None,
            _ => Some(command),
        }
    }

    /// Clamp what a client sent into range.
    pub fn normalized(mut self) -> Self {
        self.auto_compact_percent = self.auto_compact_percent.clamp(0, 100);
        self.compact_command = self
            .compact_command
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        if self.compact_command.is_none() {
            self.compact_command_agent = None;
        }
        self.handoff_budget_chars = self.handoff_budget_chars.clamp(4_000, 200_000);
        self.dispatch_concurrency = self.dispatch_concurrency.min(64);
        self
    }
}

/// The personal agent's configuration, read back.
#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentInfo {
    pub id: i32,
    /// Empty means "use the localized default name".
    pub name: String,
    pub avatar: BotAvatar,
    /// Its brain; `None` (all three) for an assistant converted on upgrade
    /// before there was a primary to copy one from (it can be @-mentioned,
    /// not talked to).
    pub agent_type: Option<AgentType>,
    pub agent_options: Option<AgentDelegationDefaults>,
    pub label_snapshot: Option<AssistantLabelSnapshot>,
    /// The agent its work runs on, with every option picked; `None` when
    /// what is stored names no agent codeg knows.
    pub work: Option<AssistantAgentConfig>,
    /// What every session its work runs in is told first; "" for none.
    pub work_instructions: String,
    pub settings: PersonalAgentSettings,
    /// The working directory in effect.
    pub workdir: String,
    /// Whether the owner picked it (otherwise it is the data dir's default).
    pub workdir_custom: bool,
    pub folder_id: Option<i32>,
    pub revision: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The primary assistant, or a worker.
    pub kind: crate::db::entities::personal_agent::BotKind,
    pub uid: Option<String>,
    /// The assistant of the collaboration settings it was converted from.
    pub legacy_assistant_id: Option<i32>,
}

/// What the settings dialog saves. Absent fields stay as they are; the first
/// save must carry an agent config.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PersonalAgentDraft {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar: Option<BotAvatar>,
    #[serde(default)]
    pub agent_config: Option<AssistantAgentConfig>,
    #[serde(default)]
    pub settings: Option<PersonalAgentSettings>,
    /// The UI locale the dialog saves from (`zh-CN`, `ja`…): the language of
    /// the template files written into a new working directory, remembered
    /// in the settings (`PersonalAgentSettings::locale`).
    #[serde(default)]
    pub locale: Option<String>,
    /// The agent its work runs on. The first save of the primary needs it
    /// (the page sends `same_as_brain` by default); later ones send it only
    /// when it changes — a save of the brain alone leaves it as it is.
    #[serde(default)]
    pub work: Option<WorkChoice>,
    /// Its work's standing instructions; `Some("")` clears them.
    #[serde(default)]
    pub work_instructions: Option<String>,
}

/// The agent an assistant's work runs on, as a page picks it (D1): copied
/// from the brain when it is saved — every option the same, and its own
/// from then on — or one picked apart.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkChoice {
    SameAsBrain,
    Config { config: AssistantAgentConfig },
}

/// Longest standing instructions for an assistant's work, in characters
/// (what an assistant of the collaboration settings could have).
pub const MAX_WORK_INSTRUCTIONS_CHARS: usize = 20_000;

/// One timeline row.
#[derive(Debug, Clone, Serialize)]
pub struct TimelineRow {
    pub id: i32,
    pub segment_id: Option<i32>,
    pub batch_id: Option<i32>,
    pub kind: TimelineKind,
    pub status: Option<OwnerStatus>,
    pub body: String,
    pub data: Option<serde_json::Value>,
    pub dispatch_id: Option<i32>,
    pub ref_id: Option<String>,
    /// The row this one quotes.
    pub reply_to: Option<i32>,
    /// When the assistant started on it (owner messages and result cards);
    /// `None` is unread.
    pub read_at: Option<DateTime<Utc>>,
    /// The event a result card stands for.
    pub event_id: Option<i32>,
    /// When the owner saw it (an assistant reply once it settled, a result
    /// card); `None` is new to the owner.
    pub seen_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// A reply laid out by step: the rows written while its turn ran say
    /// where (`turn_at`). `false` on a reply from before, and on every other
    /// row.
    pub ordered: bool,
    /// Where it was written in a turn that was running: that turn's reply
    /// row and the step it was on. `None` outside one, and on rows from
    /// before.
    pub turn_at: Option<TurnAt>,
}

/// Where a row was written in a running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnAt {
    /// The turn's reply row.
    pub reply: i32,
    /// The step the turn was on: a text with this ordinal was written
    /// before the row, a step after it comes after.
    pub n: u32,
}

/// One page of the timeline, newest last.
#[derive(Debug, Clone, Serialize)]
pub struct TimelinePage {
    pub rows: Vec<TimelineRow>,
    /// Whether rows older than the first one exist.
    pub has_older: bool,
    /// A range read (`since_id`) spans more rows than it may return: none
    /// are returned.
    pub too_far: bool,
}

/// Where a read of changed rows goes on from: past this `(updated_at, id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineCursor {
    pub updated_at: DateTime<Utc>,
    pub id: i32,
}

/// Rows changed since a moment, in `(updated_at, id)` order.
#[derive(Debug, Clone, Serialize)]
pub struct TimelineChanges {
    pub rows: Vec<TimelineRow>,
    /// More changed than one read returns: read on from here.
    pub next: Option<TimelineCursor>,
}

/// The step the reply in flight is on, for the page that draws it.
#[derive(Debug, Clone, Serialize)]
pub struct LiveReply {
    pub row_id: i32,
    pub current: Option<crate::acp::reply_step::ReplyStep>,
    /// Every text run of the turn so far, the one being written last, and
    /// the version of this copy (`ver`: newer copies are greater).
    pub texts: Vec<crate::acp::reply_step::ReplyText>,
    pub ver: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SegmentInfo {
    pub id: i32,
    pub seq: i32,
    pub agent_type: AgentType,
    /// The agent's display name and option labels when the segment started.
    pub label_snapshot: AssistantLabelSnapshot,
    pub conversation_id: Option<i32>,
    pub agent_session_id: Option<String>,
    pub start_reason: SegmentReason,
    pub end_reason: Option<SegmentReason>,
    /// A switch waiting for the next delivery.
    pub pending_reason: Option<SegmentReason>,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub handoff_size: Option<i32>,
    /// Whether the last handoff card had to be cut to fit its budget.
    pub handoff_trimmed: bool,
    pub compactions_auto: i32,
    pub compactions_manual: i32,
    pub compactions_agent: i32,
    pub auto_compact_paused: bool,
}

/// The owner's "is this right?" on a message of an ordinary conversation
/// (10.3): the message (all of it — its fingerprint is of all of it), the
/// owner's message it answered, the sentence of it when they selected one.
/// `again`: check it anew when its last check is over.
#[derive(Debug, Clone, Deserialize)]
pub struct MessageCheckRequest {
    pub conversation_id: i32,
    pub message: String,
    #[serde(default)]
    pub asked: Option<String>,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub again: bool,
}

/// A check of a message, as the conversation's page and the card show it.
#[derive(Debug, Clone, Serialize)]
pub struct MessageCheckView {
    pub id: i32,
    pub bot_id: i32,
    pub conversation_id: i32,
    pub message_fp: String,
    /// "" when the whole message was checked.
    pub quote_fp: String,
    pub quote: Option<String>,
    pub state: FactCheckState,
    pub verdict: Option<FactVerdict>,
    pub evidence: Option<String>,
    pub note: Option<String>,
    pub dispatch_id: Option<i32>,
    /// The checker's session, once it has one.
    pub check_conversation_id: Option<i32>,
    pub notice_id: Option<i32>,
    /// Its card on the primary's timeline.
    pub row_id: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// What a dispatch's work runs on — its assistant's work agent, options and
/// standing instructions — frozen when it was handed out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchWorkSnapshot {
    /// Its assistant's name then: what the work's standing instructions are
    /// introduced as.
    #[serde(default)]
    pub name: String,
    /// Its assistant's uid: whose work it is, after a handover too (the
    /// dispatch's `bot_id` is then the one following it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_uid: Option<String>,
    pub agent_type: AgentType,
    #[serde(default)]
    pub agent_options: AgentDelegationDefaults,
    #[serde(default)]
    pub label_snapshot: Option<AssistantLabelSnapshot>,
    #[serde(default)]
    pub instructions: String,
    /// What the execution is told about the assistant that handed it out
    /// (4.4), frozen with the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatcher: Option<String>,
}

impl DispatchWorkSnapshot {
    /// The standing instructions the work gets: its assistant's, then who
    /// handed the work out.
    pub fn brief_text(&self) -> String {
        match self.dispatcher.as_deref().filter(|d| !d.trim().is_empty()) {
            Some(d) if self.instructions.trim().is_empty() => d.to_string(),
            Some(d) => format!("{}\n\n{d}", self.instructions.trim_end()),
            None => self.instructions.clone(),
        }
    }
}

/// One message of a thread between assistants, as the exchange sheet shows
/// it.
#[derive(Debug, Clone, Serialize)]
pub struct ThreadMessage {
    pub id: i32,
    pub from_bot_id: i32,
    pub to_bot_id: i32,
    pub body: String,
    pub reply_to: Option<i32>,
    pub wants_reply: bool,
    pub state: crate::db::entities::personal_agent_message::MessageState,
    pub created_at: DateTime<Utc>,
}

/// A dispatch made on a thread, as the exchange sheet links it.
#[derive(Debug, Clone, Serialize)]
pub struct ThreadDispatch {
    pub id: i32,
    pub bot_id: Option<i32>,
    pub title: String,
    pub mode: DispatchMode,
    pub state: DispatchState,
    pub work_task_id: Option<i32>,
    pub conversation_id: Option<i32>,
    /// What opens it from either end of the exchange: the folder its
    /// conversation sits in, and the agent that reads it.
    pub conversation_folder_id: Option<i32>,
    pub agent_type: AgentType,
    pub created_at: DateTime<Utc>,
}

/// A thread between assistants: every message on it, the assistants on it,
/// and the work handed out on it.
#[derive(Debug, Clone, Serialize)]
pub struct ThreadView {
    pub id: i32,
    pub state: crate::db::entities::personal_agent_thread::ThreadState,
    pub messages: Vec<ThreadMessage>,
    /// `{ id, name, avatar, kind }` of each assistant on it.
    pub bots: Vec<serde_json::Value>,
    pub dispatches: Vec<ThreadDispatch>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DispatchInfo {
    pub id: i32,
    pub mode: DispatchMode,
    pub work: DispatchWorkSnapshot,
    pub folder_id: Option<i32>,
    pub folder_name: Option<String>,
    pub deliverable: Option<String>,
    pub title: String,
    pub prompt: String,
    pub work_task_id: Option<i32>,
    pub conversation_id: Option<i32>,
    /// The folder the conversation sits in — a chat dispatch's own hidden
    /// chat folder, a session dispatch's project.
    pub conversation_folder_id: Option<i32>,
    /// The connection a chat or session dispatch's conversation runs on while
    /// it does, so a viewer can follow it live.
    pub connection_id: Option<String>,
    pub state: DispatchState,
    pub result_excerpt: Option<String>,
    pub error: Option<String>,
    pub on_done: Option<String>,
    pub turns: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Where it stands on the PR ladder (8.5).
    pub ladder: super::personal_agent_overview::Ladder,
    /// The kanban task behind a task dispatch, while it exists.
    pub task: Option<super::personal_agent_overview::TaskFacts>,
    /// How many of its work's questions and plan approvals its assistant
    /// answered for the owner (7.3.1).
    pub answered_for_you: u32,
    /// What it was handed: the owner's words, the notes, the version and
    /// how far its work has it.
    pub handoff: Option<serde_json::Value>,
    /// Its latest round of acceptance, when it has one (7.5).
    pub acceptance: Option<AcceptanceInfo>,
    /// For a check codeg sent out: the dispatch it checks, and which round.
    pub check_for: Option<i32>,
    pub check_round: Option<i32>,
    /// The routine whose run handed it out (6.9).
    pub routine_id: Option<i32>,
    /// Stopped: who stopped it (`owner`, `owner_in_session`,
    /// `owner_on_board`, `agent`), and the assistant's reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
}

/// A round of acceptance, as a dispatch card shows it (7.5).
#[derive(Debug, Clone, Serialize)]
pub struct AcceptanceInfo {
    pub round_id: i32,
    pub round: i32,
    pub state: crate::db::entities::personal_agent_verification::VerificationState,
    pub verdict: Option<crate::db::entities::personal_agent_verification::CheckVerdict>,
    pub unchecked: bool,
    pub decided_by: Option<crate::db::entities::personal_agent_verification::DecidedBy>,
    pub check_dispatch_id: Option<i32>,
    /// It is about the task's current run (not an earlier version's).
    pub current: bool,
}

/// Where a conversation opens: its project and the agent that reads it.
#[derive(Debug, Clone, Serialize)]
pub struct ConversationTarget {
    pub conversation_id: i32,
    pub folder_id: i32,
    pub agent_type: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemInfo {
    pub id: i32,
    pub kind: ItemKind,
    pub dispatch_id: Option<i32>,
    pub status: ItemStatus,
    pub waits_for: Option<WaitsFor>,
    pub summary: String,
    pub on_done: Option<String>,
    pub origin_timeline_id: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The dispatch's state, for a dispatch item.
    pub dispatch_state: Option<DispatchState>,
    /// When it is due (its current occurrence), how it repeats, what
    /// happens then (`notify` / `act`), what it is to do, and when the
    /// current occurrence fired (6.1).
    pub due_at: Option<DateTime<Utc>>,
    pub repeat: Option<serde_json::Value>,
    pub at_due: Option<String>,
    pub act_spec: Option<serde_json::Value>,
    pub fired_at: Option<DateTime<Utc>>,
    /// A `when_mentioned` matter's keywords and how it comes up (6.8):
    /// `{ keywords, cooldown_hours, max_times, expires_at, times, last_at? }`.
    pub mention: Option<serde_json::Value>,
    /// When it was settled, by whom (`owner` / `agent` / `codeg`) and how
    /// (`done`, `dropped`, `withdrawn`, `stopped_waiting`, `answered`,
    /// `replied`, ...): none while open, and for one settled before this was
    /// kept.
    pub closed_at: Option<DateTime<Utc>>,
    pub closed_by: Option<String>,
    pub closed_how: Option<String>,
    /// A question's: the owner's message answering it, and how that stands
    /// (`linked`: the assistant has it; `interrupted`: the turn that had it
    /// did not finish).
    pub answer_row_id: Option<i32>,
    pub answer_state: Option<String>,
    /// A message's: the assistant it waits on (`{ id, name, avatar, gone }`,
    /// the name it had when it was deleted).
    pub peer: Option<serde_json::Value>,
    /// A message's: what was written, as its line keeps it (not codeg's
    /// summary of it), and which way it went (`out`: this assistant sent
    /// it; `in`: it was written to it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

/// The owner's act on a matter (`personal_agent_item_act`): the matter as
/// it is now, and — for the panel's — what takes it back.
#[derive(Debug, Clone, Serialize)]
pub struct ItemActResult {
    pub item: ItemInfo,
    pub undo: Option<i32>,
    /// A message's matter dropped: whether the message was taken back.
    pub withdrawn: Option<bool>,
}

/// A context-occupancy reading.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct UsageReading {
    pub percent: f64,
    pub used: Option<u64>,
    pub size: Option<u64>,
    /// `live` (the connection's own report) or `transcript`.
    pub source: &'static str,
}

/// What the last pre-delivery check decided, for the status panel. Skips are
/// shown only here — writing each one to the timeline would leave a row on
/// every delivery.
#[derive(Debug, Clone, Serialize)]
pub struct CompactCheck {
    pub at: DateTime<Utc>,
    /// `below` | `compacted` | `disabled` | `usage_unknown` | `no_command` |
    /// `paused` | `skipped_after_attempt`
    pub outcome: &'static str,
    pub percent: Option<f64>,
}

/// The latest compaction of the open segment, for the status panel.
#[derive(Debug, Clone, Serialize)]
pub struct LastCompaction {
    pub at: DateTime<Utc>,
    /// `auto` | `owner`.
    pub initiator: Option<String>,
    /// `ok` | `failed` | `canceled` | `running`.
    pub status: String,
    pub before_percent: Option<f64>,
    pub after_percent: Option<f64>,
}

/// Who started a compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactInitiator {
    /// codeg, because the threshold was reached (or the context overflowed).
    Auto,
    /// The owner's compact button.
    Owner,
    /// The agent compacted on its own, inside a turn.
    Agent,
}

/// The turn in flight on the personal agent's connection.
#[derive(Debug, Clone, Serialize)]
pub struct TurnInfo {
    pub batch_id: i32,
    pub kind: BatchKind,
    pub started_at: DateTime<Utc>,
    pub compaction_initiator: Option<CompactInitiator>,
    /// It carries messages of the owner's (else it is about events only,
    /// and gives way when the owner writes: 4.7).
    pub for_owner: bool,
    /// The notes before a compaction (7.7).
    pub flush: bool,
}

/// Where the engine runs, as seen from this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineHost {
    /// In this process: the page is fully usable.
    Here,
    /// In another codeg process on the same data dir: the page is read-only.
    Elsewhere,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentStatus {
    pub engine: EngineHost,
    pub configured: bool,
    pub segment: Option<SegmentInfo>,
    pub connection_id: Option<String>,
    pub connected: bool,
    pub turn: Option<TurnInfo>,
    pub usage: Option<UsageReading>,
    pub auto_compact_percent: i32,
    /// The command a compaction would send now; `None` when none is known.
    pub compact_command: Option<String>,
    pub last_check: Option<CompactCheck>,
    pub last_compaction: Option<LastCompaction>,
    pub queued_messages: u32,
    pub pending_events: u32,
    /// The assistants' messages the owner has not seen yet (settled replies
    /// and result cards).
    pub unseen: u32,
    pub dispatch_running: u32,
    pub dispatch_queued: u32,
    pub dispatch_limit: u32,
    pub pending_permission: bool,
    pub pending_question: bool,
    pub last_error: Option<String>,
    pub workdir: Option<String>,
    /// The reply being written, so a page opened mid-turn draws it at once.
    pub live_reply: Option<LiveReply>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentSnapshot {
    pub agent: Option<PersonalAgentInfo>,
    pub status: PersonalAgentStatus,
    /// The account's preferences and team (on the primary's row), the same
    /// for every assistant.
    pub account: super::personal_agent_prefs::AccountView,
}

/// One of the owner's assistants, as the roster and the settings list it.
#[derive(Debug, Clone, Serialize)]
pub struct BotSummary {
    pub id: i32,
    pub kind: crate::db::entities::personal_agent::BotKind,
    pub uid: Option<String>,
    pub name: String,
    pub avatar: BotAvatar,
    pub hidden: bool,
    /// Whether it has a brain yet (D3).
    pub has_brain: bool,
    pub legacy_assistant_id: Option<i32>,
    /// The agent its work runs on; `None` when it names one codeg does not
    /// know. What an @-mention hands work to (the composer offers it while
    /// that agent is on).
    pub work_agent_type: Option<crate::models::AgentType>,
    pub created_at: DateTime<Utc>,
}

/// One of the persona/memory files of the working directory.
#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentFile {
    pub name: String,
    pub content: String,
    pub exists: bool,
    /// A process skill the owner turned off (7.8): kept, not loaded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PersonalAgentDayStat {
    /// `YYYY-MM-DD`, local time.
    pub date: String,
    pub owner_messages: u32,
    pub replies: u32,
    pub dispatches_task: u32,
    pub dispatches_chat: u32,
    pub dispatches_session: u32,
    pub dispatches_completed: u32,
    pub dispatches_failed: u32,
    /// Tokens spent that day by the personal agent's own sessions.
    pub agent_tokens: i64,
    /// Tokens spent that day by the work it dispatched.
    pub dispatch_tokens: i64,
}

/// The work handed out on one agent.
#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentWorkStat {
    pub agent_type: AgentType,
    /// The agent's name.
    pub name: String,
    pub dispatches: u32,
    pub completed: u32,
}

/// One point of the context-usage curve: a reading taken before a delivery,
/// or the two ends of a compaction.
#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentUsagePoint {
    pub at: DateTime<Utc>,
    pub percent: f64,
    /// `delivery` | `compaction_before` | `compaction_after` | `segment_start`
    pub kind: String,
    pub segment_seq: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersonalAgentStats {
    pub days: Vec<PersonalAgentDayStat>,
    pub agents: Vec<PersonalAgentWorkStat>,
    pub usage: Vec<PersonalAgentUsagePoint>,
    /// When the token figures were last synced from the agents' transcripts.
    pub tokens_synced_at: Option<DateTime<Utc>>,
}

/// Payload of `personal-agent://changed`. Timeline rows ride along whole, so
/// an open page appends them without a refetch, and so does the step the
/// reply in flight is on; everything else is a nudge to refetch.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersonalAgentChange {
    Timeline { rows: Vec<TimelineRow> },
    /// The step reply row `row_id` is on now — whole, so a lost one is
    /// made good by the next.
    Reply {
        row_id: i32,
        current: Option<crate::acp::reply_step::ReplyStep>,
        /// All the turn said so far — whole, not what changed: a run written
        /// between two pushes is in the next.
        texts: Vec<crate::acp::reply_step::ReplyText>,
        /// This copy's version: the page keeps the newest it saw.
        ver: u64,
    },
    Status,
    Agent,
    Dispatch { id: i32 },
    Item { id: i32 },
    /// A routine changed, or one of its runs (6.9).
    Routine { id: i32 },
    /// A check of a message of conversation `conversation_id` began or
    /// ended (10.3): its view marks the message.
    Check {
        conversation_id: i32,
    },
}
