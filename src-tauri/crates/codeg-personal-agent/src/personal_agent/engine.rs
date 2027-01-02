//! The personal agent's engine: the one place that decides when its session
//! starts, what each delivery carries, when to compact, and what lands on the
//! timeline.
//!
//! ## Turns
//!
//! The engine sends one prompt at a time and settles it from the event bus.
//! A prompt is either a **delivery** (the queued owner messages and events, as
//! one batch) or a **compaction** (the agent's compact command on its own).
//! Each is recorded as a `personal_agent_batch` row, so after a restart the
//! engine can tell an interrupted delivery (its owner messages are offered for
//! resending, its events put back once) from an interrupted compaction (its
//! batch was never sent: the messages stay queued).
//!
//! A turn's `TurnComplete` is recognized by its envelope `seq`: above the
//! connection's `event_seq` at the moment the prompt was sent, and above the
//! fence left by the last settled turn. The fence is what keeps a second
//! `TurnComplete` of the same turn (the cancel path emits its own) or one that
//! arrived after the liveness tick already settled the turn from the
//! connection's state from settling the NEXT turn.
//!
//! ## Liveness
//!
//! The bus is lossy, and a dying connection may emit no `TurnComplete` at all,
//! so a tick also checks the connection itself: gone means interrupted, and a
//! turn that is no longer in flight means its end was missed.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_acp::sources::picker::{PickFor, PickRequest};
use codeg_acp::sources::start::{self, Start};
use codeg_acp::sources::stops;
use codeg_protocol::agent::{AgentInstanceId, Picked};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};
use tokio::time::MissedTickBehavior;

use super::cards::{self, ItemLine, OwnerLine, RecentLine};
use super::compaction::{self, PreDelivery, Streaks};
use super::dispatch::{work_words, DispatchConn};
use super::workdir;
use super::{DISPATCH_OWNER_LABEL, OWNER_LABEL};
use crate::acp::connection::is_setter_failure;
use crate::acp::delegation::types::AgentDelegationDefaults;
use crate::acp::error::AcpError;
use crate::acp::kept_questions::settled_as;
use crate::acp::manager::ConnectionManager;
use crate::acp::reply_turn::{ReplySnapshot, ReplyStep};
use crate::acp::types::TurnCompletionOrigin;
use crate::acp::types::{AcpEvent, ConnectionStatus, EventEnvelope, PromptInputBlock};
use crate::db::entities::collab_message::{Channel, MessageState};
use crate::db::entities::personal_agent::{self as agent_entity, BotKind};
use crate::db::entities::personal_agent_batch::{BatchKind, BatchStatus, BatchTrigger};
use crate::db::entities::personal_agent_item::ItemStatus;
use crate::db::entities::personal_agent_segment::{self as segment_entity, SegmentReason};
use crate::db::entities::personal_agent_timeline::{OwnerStatus, TimelineKind};
use crate::db::service::collab_service;
use crate::db::service::pending_question_service::{self as kept, QuestionState};
use crate::db::service::personal_agent_matter_service as matter_svc;
use crate::db::service::personal_agent_message_service as msvc;
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_service::{NewRow, ReadMark};
use crate::db::AppDatabase;
use crate::models::personal_agent::{
    CompactCheck, CompactInitiator, EngineHost, LiveReply, PersonalAgentChange, PersonalAgentInfo,
    PersonalAgentSettings, PersonalAgentSnapshot, PersonalAgentStatus, SegmentInfo, TimelineRow,
    TurnAt, TurnInfo, UsageReading,
};
use crate::models::system::{AppLocale, LanguageMode};
use crate::models::personal_agent_bots::{BotAvatar, BotAvatarExt};
use crate::models::personal_agent_prefs::TidyMode;
use crate::models::{AgentPick, AgentType, AssistantAgentConfig, AssistantLabelSnapshot};
use crate::web::event_bridge::{emit_event, EventEmitter};
use crate::work_task::compact;

/// Channel of [`PersonalAgentChange`].
pub const PERSONAL_AGENT_CHANGED_EVENT: &str = "personal-agent://changed";

/// How often the liveness check looks at the turn in flight.
const LIVENESS_TICK: Duration = Duration::from_secs(5);
/// How often dispatched work is reconciled against its session or task.
const RECONCILE_TICK: Duration = Duration::from_secs(30);
/// How long a turn may look idle before the tick settles it: a prompt sent
/// into a connection still shaking hands sits in a channel for a moment.
const IDLE_GRACE: chrono::Duration = chrono::Duration::seconds(3);
/// How long the agent may take to say whether it took an option.
const OPTION_ANSWER_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// When a delivery held back by options that wait is tried again.
const OPTIONS_RETRY: Duration = Duration::from_secs(2);
/// Recent timeline rows a handoff card quotes.
const HANDOFF_RECENT_ROWS: u64 = 24;
/// Open matters a card lists.
const CARD_ITEMS: u64 = 40;
/// The least time between two pushes of the reply in flight.
const REPLY_PUSH_GAP: Duration = Duration::from_millis(100);
/// How often the reply in flight is written to its row while one step goes
/// on (every new step is written at once).
const REPLY_CHECKPOINT_EVERY: Duration = Duration::from_secs(2);
/// How much of a quoted row a delivery repeats.
const QUOTE_EXCERPT_CHARS: usize = 200;

/// Why the agent refused the note `note_id` steered into its turn, if it did
/// within the time a refusal takes
/// ([`crate::acp::feedback::STEER_REFUSAL_WAIT`]).
async fn steer_refusal(
    state: &tokio::sync::RwLock<crate::acp::session_state::SessionState>,
    note_id: &str,
) -> Option<String> {
    use crate::acp::feedback::{FeedbackStatus, STEER_REFUSAL_WAIT};
    const POLL: Duration = Duration::from_millis(25);
    let deadline = tokio::time::Instant::now() + STEER_REFUSAL_WAIT;
    loop {
        {
            let s = state.read().await;
            // Gone: the next turn cleared the notes of this one.
            let note = s.feedback.iter().find(|n| n.id == note_id)?;
            match note.status {
                FeedbackStatus::Failed => {
                    return Some(note.delivery_error.clone().unwrap_or_default())
                }
                FeedbackStatus::Delivered => return None,
                FeedbackStatus::Pending | FeedbackStatus::Sent => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The primary assistant's engine, when this process runs the assistants (it
/// holds the work-task engine). `None` everywhere else: the page is then
/// read-only.
pub fn engine() -> Option<Arc<PersonalAgentEngine>> {
    super::host::host().map(|h| h.primary())
}

/// The engine running the assistant `bot` (`None`: the primary) in this
/// process, when one does. A worker's engine is made the first time it is
/// asked for, when its row exists.
pub async fn engine_for(bot: Option<i32>) -> Option<Arc<PersonalAgentEngine>> {
    let host = super::host::host()?;
    host.engine_for(bot).await
}

/// Where a row written now into assistant `bot`'s timeline stands in the
/// turn it is running ([`PersonalAgentEngine::turn_at`]): for a row one
/// assistant writes into another's (a mirror card, a message received).
/// `None` when no engine of it is running, or none of its turns.
pub async fn turn_at_of(bot: i32, cut: bool) -> Option<TurnAt> {
    let host = super::host::host()?;
    host.running_engine(bot).await?.turn_at(cut).await
}

/// What a segment owes the agent and how its compactions have gone. JSON on
/// the segment row, so a restart keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SegmentState {
    /// The handoff card has not been delivered yet (a delivery carrying it was
    /// interrupted, or none was sent).
    #[serde(default)]
    pub handoff_pending: bool,
    /// The context was compacted; the next delivery carries the state card.
    #[serde(default)]
    pub needs_state_card: bool,
    /// The owner saved the persona or rules from the page.
    #[serde(default)]
    pub persona_resend: bool,
    /// The last delivery overflowed the context: compact before the next one,
    /// whatever the reading says.
    #[serde(default)]
    pub force_compact: bool,
    /// The forced compaction ran: one more overflow starts a new segment.
    #[serde(default)]
    pub overflow_compacted: bool,
    #[serde(default)]
    pub streaks: Streaks,
    #[serde(default)]
    pub handoff_trimmed: bool,
    /// For a worker: the fingerprint of the owner's profile (the primary's
    /// `USER.md`) it was last given; a change is sent at the next delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_digest: Option<String>,
    /// The fingerprint of codeg's skill for it (`SKILL.md`, as installed)
    /// when this segment's agent last started from it or was told to read
    /// it again; a change — codeg updated — is told at the next delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide_digest: Option<String>,
    /// The owner's preferences as this segment's agent was last given them
    /// (`<codeg-prefs>`); a change is sent at the next delivery, with what
    /// changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefs_given: Option<crate::models::personal_agent_prefs::Prefs>,
    /// What the agent knows them to be since: what it was given, with what
    /// it changed itself (`prefs_update`) on top. The next delivery also
    /// says what differs from this — one the owner put back meanwhile,
    /// which against `prefs_given` is no change at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefs_believed: Option<crate::models::personal_agent_prefs::Prefs>,
}

impl SegmentState {
    pub fn parse(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }
}

/// A compaction in flight.
#[derive(Debug, Clone)]
struct CompactionRun {
    initiator: CompactInitiator,
    command: String,
    before: Option<UsageReading>,
    forced: bool,
    /// How the notes before it went (7.7): `ok`, `failed`, `timeout`;
    /// `None` when none were taken.
    notes: Option<&'static str>,
}

/// Notes before compacting in flight (7.7): the compaction it comes ahead
/// of, and whether codeg stopped it for running too long.
#[derive(Debug, Clone, Copy)]
struct FlushRun {
    then: CompactInitiator,
    timed_out: bool,
}

/// How long the notes before a compaction may take: then codeg stops them,
/// and compacts.
pub const FLUSH_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Which cards a delivery carried, cleared from the segment only when it
/// completes.
#[derive(Debug, Clone, Copy, Default)]
struct Carried {
    handoff: bool,
    state_card: bool,
    persona: bool,
}

/// The owner's messages handed to a turn whose agent gives no receipt for them
/// (Antigravity).
#[derive(Debug, Clone, Default)]
struct Steers {
    /// Those sent, by the note each went as: a refusal can still come.
    sent: Vec<(String, i32)>,
    /// Those the agent refused, once for each time.
    refused: Vec<i32>,
    /// Those not tried again (too long, refused by an extension, or by the
    /// agent [`Steers::TRIES`] times): they wait for the turn's end.
    held: Vec<i32>,
}

impl Steers {
    /// How often a message is handed to an agent that refuses it: a permission
    /// that was up passes, an attachment it cannot read does not.
    const TRIES: usize = 3;

    fn refuse(&mut self, row: i32) {
        self.sent.retain(|(_, id)| *id != row);
        self.refused.push(row);
        if self.refused.iter().filter(|id| **id == row).count() >= Self::TRIES {
            self.held.push(row);
        }
    }
}

/// The turn in flight a message of the owner's is handed to.
struct SteerInto {
    batch_id: i32,
    segment_id: i32,
    conn_id: String,
    /// Which of its connection's turns it is.
    turns_completed: u64,
}

/// The prompt in flight on the personal agent's connection.
#[derive(Debug, Clone)]
struct ActiveTurn {
    batch_id: i32,
    segment_id: i32,
    kind: BatchKind,
    conn_id: String,
    /// The connection's `event_seq` when the prompt was sent: its completion
    /// is above it.
    start_seq: u64,
    started_at: DateTime<Utc>,
    owner_row_ids: Vec<i32>,
    compaction: Option<CompactionRun>,
    carried: Carried,
    /// The team list this delivery carried (its digest): the session's once
    /// the turn completes, not before — one that never reached the agent is
    /// carried again.
    team_digest: Option<String>,
    /// The agent reported a full context during the turn.
    overflow: bool,
    /// The last (non-terminal) error reported during the turn.
    error: Option<String>,
    /// For a compaction: the first live reading reported after it started —
    /// the only after-value that describes the compacted session (the
    /// transcript is written behind, and would still read the old figure).
    usage_after: Option<UsageReading>,
    /// For a compaction: whether the agent's own compaction report (a
    /// `contextCompaction` tool call) said it worked, when it sent one.
    compaction_reported: Option<bool>,
    /// For a delivery: the agent compacted its own context during it, after
    /// this delivery's cards went in — what they carried may be gone again.
    agent_compacted: bool,
    /// For a delivery: its reply row, made when the turn started.
    reply_row_id: Option<i32>,
    /// For a delivery: the tag its prompt carried. The connection builds the
    /// turn's reply under it; it is how this turn's end is told from any
    /// other's.
    reply_token: Option<String>,
    /// For a delivery of one event and no message: the event's result card,
    /// which the reply quotes unless it names another row itself.
    auto_quote: Option<i32>,
    /// For a delivery: the result cards its reply may report (A1).
    covers_from: Covers,
    /// For a delivery: the result cards `dispatch_wait` handed it while it
    /// ran, news that landed after its prompt went out. Its reply may report
    /// them as it may its events; their events are settled with it only when
    /// it said in full that it did — otherwise they go out as ever.
    waited: Vec<i32>,
    /// For a delivery carrying the owner's message: how many more they
    /// wrote while it ran (folded into it, or left waiting for it to end) —
    /// a `dispatch_wait` under way stops for them.
    owner_writes: u32,
    /// For a delivery: what was handed to it with no receipt.
    steers: Steers,
    /// For a delivery: the batches whose ledger entries count as its own —
    /// itself, and those it re-delivers what they carried of.
    ledger_scope: Vec<i32>,
    /// For a delivery: the owner wrote while it ran and it carried no
    /// message of theirs, so it was told to stop and give way. When it
    /// stops, its events ride with the owner's message, not as a failure.
    preempted: bool,
    /// It waited for a usage limit to reset when the owner had the assistant
    /// moved to another agent or source, so it was told to stop
    /// ([`PersonalAgentEngine::leave_limit`]). When it stops, what it carried
    /// goes out again in the new session.
    moved: bool,
    /// For a delivery: the notes before a compaction (7.7) — no reply; it
    /// gives way to the owner's message like any turn without one (4.7).
    flush: Option<FlushRun>,
    /// For a delivery: an internal turn of the assistant's own — the nightly
    /// tidy-up (7.7) or a look back at work (7.8) — with no reply shown;
    /// what it is says what its commit is and which card it brings.
    internal: Option<Internal>,
}

/// The result cards a delivery's reply may report (A1): what it put in the
/// prompt, so a reply is never taken to report a card it was not given.
#[derive(Debug, Clone, Default, PartialEq)]
struct Covers {
    /// The cards its events were numbered with, and the check result of a
    /// round of acceptance it carried.
    rows: Vec<i32>,
    /// The one card that was all it carried — no other event, block or
    /// message: a reply to it reports it, marker or not.
    sole: Option<i32>,
}

impl Covers {
    /// What a reply whose body names `named` reports: what it names and was
    /// given, and the sole card it was given.
    fn of(&self, named: &[i64]) -> Vec<i32> {
        let mut out: Vec<i32> = Vec::new();
        for id in named
            .iter()
            .filter_map(|q| i32::try_from(*q).ok())
            .chain(self.sole)
        {
            if self.rows.contains(&id) && !out.contains(&id) {
                out.push(id);
            }
        }
        out
    }
}

/// The delivery a `dispatch_wait` call waits in, as it stands now.
pub(super) struct WaitingTurn {
    pub(super) batch_id: i32,
    /// Told to give way to the owner's message (a turn without one).
    pub(super) preempted: bool,
    /// How many messages the owner wrote while it ran (a turn with one).
    pub(super) owner_writes: u32,
}

/// What an internal turn is for (7.7, 7.8).
#[derive(Debug, Clone, PartialEq)]
enum Internal {
    /// The nightly tidy-up of the owner's day `day`.
    Tidy { day: String },
    /// A look back at the work for the owner's request `origin_row`.
    Reflect { origin_row: Option<i32> },
}

/// Held while a segment's state is read, changed and written.
static SEGMENT_STATE_WRITE: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Where an owner's message comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// They typed it (the input box, their own answer on a question card).
    Typed,
    /// codeg wrote it for them: a card's button, a hand-over.
    Written,
    /// It sends this interrupted message again, as that one was.
    Resent(i32),
}

/// How a turn ended.
#[derive(Debug, Clone)]
enum TurnEnd {
    /// The agent answered `TurnComplete` with this stop reason (or the
    /// liveness tick found the turn over, `None`).
    Completed(Option<String>),
    /// The connection went away mid-turn.
    Lost(String),
}

/// How a question or plan approval of the brain's was settled, for its row.
#[derive(Debug, Clone, PartialEq)]
enum Settled {
    /// The answer that took effect — this one, or whichever came first.
    Answer(serde_json::Value),
    /// Withdrawn before any answer (the tool call ended, the connection went).
    Withdrawn,
    /// No longer pending, and the event does not say how (an older client).
    Unknown,
}

impl Settled {
    /// From a resolved event's resolution.
    fn of(resolution: Option<&crate::acp::types::AnswerResolution>) -> Self {
        match resolution {
            Some(r) => match &r.answer {
                Some(a) => Self::Answer(a.clone()),
                None => Self::Withdrawn,
            },
            None => Self::Unknown,
        }
    }

    /// From what an answer came to: the answer that took effect either way.
    fn by(outcome: &crate::acp::types::AnswerOutcome) -> Self {
        use crate::acp::types::AnswerOutcome;
        match outcome {
            AnswerOutcome::Answered(r) | AnswerOutcome::AlreadyAnswered(r) => Self::of(Some(r)),
            AnswerOutcome::Withdrawn => Self::Withdrawn,
        }
    }
}

/// A delivery's reply as it stood when its end was decided — taken then, not
/// when it is settled: by then the next turn may have started on the
/// connection.
#[derive(Debug, Clone)]
enum ReplyCapture {
    /// The connection's own copy (every event applied, the last ones the
    /// engine had not read yet included).
    Live(Box<ReplySnapshot>),
    /// None to be had (the connection's state is gone): the last checkpoint
    /// on the reply row stands.
    Checkpoint,
}

/// What a settled reply is made of.
#[derive(Debug, Clone, Default)]
struct ReplyContent {
    text: String,
    last_text_n: Option<u32>,
    step_count: u32,
    quotes: Vec<i64>,
    /// The markers of its body alone (the last text run), not of the runs
    /// before it: what it reports (A1).
    body_quotes: Vec<i64>,
    /// The paths its `read` calls named (7.7).
    reads: Vec<String>,
    /// Every text run of the turn, the body's last — what the page shows of
    /// it. `None` from a checkpoint an older codeg wrote, which kept only
    /// the last: the page then reads the earlier runs off the turn's lines
    /// (`turn.said`), and a list of the last alone would hide them.
    texts: Option<Vec<crate::acp::reply_turn::ReplyText>>,
}

impl ReplyContent {
    fn from_snapshot(s: &ReplySnapshot) -> Self {
        Self {
            text: s.last_text.as_ref().map(|t| t.text.clone()).unwrap_or_default(),
            last_text_n: s.last_text.as_ref().map(|t| t.n),
            step_count: s.step_count,
            quotes: s.quotes.clone(),
            body_quotes: s.last_text.as_ref().map(|t| t.quotes.clone()).unwrap_or_default(),
            reads: s.reads.clone(),
            texts: Some(s.texts.clone()),
        }
    }

    /// What a running reply row last recorded.
    fn from_checkpoint(data: Option<&str>) -> Self {
        let data = data
            .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .unwrap_or_default();
        let last = data.get("last_text");
        Self {
            text: last
                .and_then(|t| t.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_string(),
            last_text_n: last
                .and_then(|t| t.get("n"))
                .and_then(|n| n.as_u64())
                .and_then(|n| u32::try_from(n).ok()),
            step_count: data
                .get("step_count")
                .and_then(|n| n.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
            quotes: data
                .get("quotes")
                .and_then(|q| q.as_array())
                .map(|q| q.iter().filter_map(|v| v.as_i64()).collect())
                .unwrap_or_default(),
            // The checkpoint's body has its markers taken out: the ids it
            // wrote are kept beside it.
            body_quotes: last
                .and_then(|t| t.get("quotes"))
                .and_then(|q| q.as_array())
                .map(|q| q.iter().filter_map(|v| v.as_i64()).collect())
                .unwrap_or_default(),
            reads: data
                .get("reads")
                .and_then(|q| q.as_array())
                .map(|q| {
                    q.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            texts: data
                .get("texts")
                .and_then(|t| serde_json::from_value(t.clone()).ok()),
        }
    }
}

/// How a reply ended, as its row records it.
#[derive(Debug, Clone)]
struct ReplyOutcome {
    /// `done` | `canceled` | `interrupted`.
    state: &'static str,
    /// Why an interrupted one did not finish: `connection`, `overflow`,
    /// `rejected`, `error`, `restart`.
    why: Option<&'static str>,
    stop_reason: Option<String>,
    error: Option<String>,
}

/// The pushes and checkpoints of the reply in flight.
#[derive(Default)]
struct ReplyPush {
    last_push: Option<tokio::time::Instant>,
    /// The row, step and moment of the last checkpoint.
    checkpoint_row: Option<i32>,
    checkpoint_n: Option<u32>,
    checkpoint_at: Option<tokio::time::Instant>,
    /// A checkpoint is due later for what the last push did not write.
    trailing: bool,
}

#[derive(Default)]
pub(super) struct EngineState {
    /// The personal agent's live connection, and the segment it belongs to.
    pub(super) connection_id: Option<String>,
    pub(super) connection_segment: Option<i32>,
    /// The options that connection was opened with or asked for since, by its
    /// id: where the brain's differ, they are yet to be set on it
    /// (`set_options`).
    pub(super) connection_options: Option<(String, AgentDelegationDefaults)>,
    turn: Option<ActiveTurn>,
    /// `connection_id -> seq`: completions at or below are a settled turn's.
    fence: HashMap<String, u64>,
    last_check: Option<CompactCheck>,
    pub(super) last_error: Option<String>,
    /// When a delivery that found every connection used up is tried again.
    pub(super) pump_at: Option<DateTime<Utc>>,
    /// Deliver the next batch without another compaction attempt.
    skip_compaction_once: bool,
    /// The segment whose notes were just taken, for the compaction they
    /// precede: the next decision compacts without taking them again.
    flushed: Option<i32>,
    /// How those notes went, for that compaction's record.
    flush_outcome: Option<&'static str>,
    /// The owner's compaction, due once its notes are taken.
    owner_compact: bool,
    /// How long notes may take ([`FLUSH_LIMIT`]; shorter in tests).
    flush_limit: Option<std::time::Duration>,
    /// Agent compactions already recorded, by tool-call id.
    seen_compactions: HashSet<String>,
    /// Dispatched conversations, by `connection_id`.
    pub(super) dispatch_conns: HashMap<String, DispatchConn>,
    /// Ledger operations running in this process: a follow-up being sent,
    /// until the executor confirms it or its round ends (`ledger`).
    pub(super) live_ops: HashSet<String>,
    /// A check's whole last message, by its dispatch, from the end of its
    /// turn until its verdict is read (7.5): the excerpt a dispatch keeps is
    /// cut from the front, and the verdict comes last.
    pub(super) check_texts: HashMap<i32, String>,
}

pub struct PersonalAgentEngine {
    /// The assistant this engine runs: a worker's id, or `None` for the
    /// primary — looked up, as it may not be set up yet.
    fixed_bot: Option<i32>,
    /// The host running it, and the other assistants (a message wakes its
    /// receiver). Empty for an engine of its own (tests).
    host: std::sync::Weak<super::host::EngineHost>,
    /// The primary's id once known (0 until then; minus the deleted one's
    /// after it is deleted, until another is read: `forget_primary`).
    bot_cache: AtomicI32,
    pub(super) db: AppDatabase,
    pub(super) manager: ConnectionManager,
    pub(super) emitter: EventEmitter,
    pub(super) data_dir: PathBuf,
    pub(super) state: Mutex<EngineState>,
    /// Serializes deliveries.
    pump_lock: Mutex<()>,
    /// Serializes setting the brain's options on its connection.
    options_lock: Mutex<()>,
    /// Serializes handing the owner's messages to a turn whose agent gives no
    /// receipt: in the order they were written.
    steer_lock: Mutex<()>,
    /// Serializes starting queued dispatches.
    pub(super) dispatch_lock: Mutex<()>,
    /// Serializes writing the ask cards (7.3.1): raised once, settled once.
    pub(super) asks_lock: Mutex<()>,
    /// Serializes keeping what the owner pressed on the cards (9.2).
    pub(super) card_lock: Mutex<()>,
    /// Serializes the owner's answers on reminder cards (6.1).
    pub(super) reminder_lock: Mutex<()>,
    /// Serializes opening, moving and concluding rounds of acceptance (7.5).
    pub(super) accept_lock: Mutex<()>,
    /// Serializes sending additions to the work's bundles: one pass at a
    /// time, so an addition is never sent twice at once.
    pub(super) handoff_lock: Mutex<()>,
    /// Serializes answering the owner's checks of messages (10.3): the
    /// same message is checked once at a time.
    pub(super) check_lock: Mutex<()>,
    /// Serializes reading the pull requests it watches (7.4): one read of
    /// one at a time, so what changed is told once.
    pub(super) watch_lock: Mutex<()>,
    /// One board sync of a task dispatch at a time (B6): two looks at once
    /// would each tell the run they read, the older one last.
    pub(super) task_sync_lock: Mutex<()>,
    /// The task dispatches to look at again, asked for while a look was
    /// under way: the look under way does them before it lets go.
    /// By id, how many times asked (a look asked for again while it runs
    /// is done again).
    pub(super) task_sync_pending: std::sync::Mutex<std::collections::BTreeMap<i32, u64>>,
    /// The clock's read of the watches is running (`spawn_watch_tick`).
    pub(super) watch_busy: AtomicBool,
    /// Serializes carrying out the plans (7.6): one look at a plan at a
    /// time, so a step is started once and its news told once.
    pub(super) plan_lock: Mutex<()>,
    /// Serializes bringing the installed process skills in line with the
    /// settings: read, decided and written in one hold, so an older read of
    /// a skill turned on never installs it after the owner turned it off.
    pub(super) skill_sync_lock: Mutex<()>,
    /// Serializes approving a process skill's version: a turn's approval,
    /// checked against the history and written in one hold, never lands
    /// after the owner's newer one.
    pub(super) skill_approve_lock: Mutex<()>,
    /// Its assistant was deleted: nothing more is read or told.
    pub(super) retired: AtomicBool,
    /// The owner's zone at the clock's last look: a change moves the
    /// repeating matters with it (1.12).
    pub(super) clock_zone: std::sync::Mutex<Option<chrono_tz::Tz>>,
    /// When the agents the routines' work runs on were last looked at (6.9).
    pub(super) routine_check_at: std::sync::Mutex<Option<DateTime<Utc>>>,
    /// The clock's look at the routines is running (`spawn_routine_tick`).
    pub(super) routine_busy: AtomicBool,
    /// A delivery was asked for while one ran: run again after it.
    pump_again: AtomicBool,
    wake: Notify,
    booted: AtomicBool,
    /// A push of the reply in flight is scheduled.
    reply_push_pending: AtomicBool,
    reply_push: Mutex<ReplyPush>,
    /// Tests: a `quote` counts as the owner's typed words without a turn
    /// in flight carrying them (the tests of the check itself turn it off).
    #[cfg(test)]
    pub quotes_trusted_for_test: AtomicBool,
    /// Tests: a project's folder is taken as fit for any dispatch without
    /// looking at it (the tests of the folder check itself turn it off).
    #[cfg(test)]
    pub folders_trusted_for_test: AtomicBool,
    /// This engine, for what a `&self` path hands to a task of its own (a
    /// merge's later look, a dispatch it starts).
    me: std::sync::Weak<PersonalAgentEngine>,
}

impl PersonalAgentEngine {
    /// One assistant's runtime: a worker's (`fixed_bot`) or the primary's
    /// (`None`). Not booted: the host boots it (`boot`) and drives it
    /// (`drive`), and hands it the bus events that are its (`on_event`).
    pub(super) fn new(
        db: AppDatabase,
        manager: ConnectionManager,
        emitter: EventEmitter,
        data_dir: PathBuf,
        fixed_bot: Option<i32>,
        host: std::sync::Weak<super::host::EngineHost>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            fixed_bot,
            host,
            bot_cache: AtomicI32::new(0),
            db,
            manager,
            emitter,
            data_dir,
            state: Mutex::new(EngineState::default()),
            pump_lock: Mutex::new(()),
            steer_lock: Mutex::new(()),
            dispatch_lock: Mutex::new(()),
            asks_lock: Mutex::new(()),
            card_lock: Mutex::new(()),
            reminder_lock: Mutex::new(()),
            accept_lock: Mutex::new(()),
            handoff_lock: Mutex::new(()),
            check_lock: Mutex::new(()),
            options_lock: Mutex::new(()),
            watch_lock: Mutex::new(()),
            task_sync_lock: Mutex::new(()),
            task_sync_pending: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            watch_busy: AtomicBool::new(false),
            plan_lock: Mutex::new(()),
            skill_sync_lock: Mutex::new(()),
            skill_approve_lock: Mutex::new(()),
            retired: AtomicBool::new(false),
            clock_zone: std::sync::Mutex::new(None),
            routine_check_at: std::sync::Mutex::new(None),
            routine_busy: AtomicBool::new(false),
            pump_again: AtomicBool::new(false),
            wake: Notify::new(),
            booted: AtomicBool::new(false),
            reply_push_pending: AtomicBool::new(false),
            reply_push: Mutex::new(ReplyPush::default()),
            #[cfg(test)]
            quotes_trusted_for_test: AtomicBool::new(true),
            #[cfg(test)]
            folders_trusted_for_test: AtomicBool::new(true),
        })
    }

    /// An engine for tests: not published as the process global, already past
    /// boot.
    #[cfg(test)]
    pub fn new_for_test(db: AppDatabase, data_dir: PathBuf) -> Arc<Self> {
        Self::new_for_bot_test(db, data_dir, None)
    }

    /// An engine for tests running one given assistant (`None`: the primary).
    #[cfg(test)]
    pub fn new_for_bot_test(
        db: AppDatabase,
        data_dir: PathBuf,
        bot: Option<i32>,
    ) -> Arc<Self> {
        let engine = Self::new(
            db,
            ConnectionManager::new(),
            EventEmitter::Noop,
            data_dir,
            bot,
            std::sync::Weak::new(),
        );
        engine.booted.store(true, Ordering::SeqCst);
        engine
    }

    /// The handoff card the open segment would start with.
    #[cfg(test)]
    pub async fn handoff_for_test(&self) -> String {
        let row = self.agent_row().await.expect("configured");
        let config = brain_of(&row).expect("a brain");
        let seg = svc::open_segment(&self.db.conn, self.bot().await)
            .await
            .unwrap()
            .expect("an open segment");
        let team = super::team::team_text(&self.team().await, row.id);
        self.handoff_card(&row, &config, &seg, &[], 32_000, &team)
            .await
            .text
    }

    /// Run boot recovery, as `run` does first.
    #[cfg(test)]
    pub async fn boot_for_test(&self) {
        self.boot_reconcile().await;
        self.reconcile_briefs().await;
    }

    /// End segment `id` as a delivery does when it starts the next one.
    #[cfg(test)]
    pub async fn end_segment_for_test(&self, id: i32, reason: SegmentReason) {
        let seg = svc::get_segment(&self.db.conn, id).await.unwrap().unwrap();
        self.end_segment(&seg, reason).await;
    }

    /// Whether the turn in flight was asked to give way to the owner's
    /// message.
    #[cfg(test)]
    pub async fn preempting_for_test(&self) -> bool {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .is_some_and(|t| t.preempted)
    }

    /// Hold the delivery lock, as a pump does while it delivers.
    #[cfg(test)]
    pub async fn hold_pump_for_test(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.pump_lock.lock().await
    }

    /// The owner messages the turn in flight carries.
    #[cfg(test)]
    pub async fn turn_owner_rows_for_test(&self) -> Vec<i32> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .map(|t| t.owner_row_ids.clone())
            .unwrap_or_default()
    }

    /// Hand the owner's message `row` to the turn in flight, as sending it
    /// does.
    #[cfg(test)]
    pub async fn give_way_for_test(&self, row: TimelineRow) -> TimelineRow {
        self.give_way_to(row, &[]).await
    }

    /// Put `rows` on the turn in flight as the owner messages it carries.
    #[cfg(test)]
    pub async fn set_turn_owner_rows_for_test(&self, rows: Vec<i32>) {
        if let Some(t) = self.state.lock().await.turn.as_mut() {
            t.owner_row_ids = rows;
        }
    }

    /// Put a turn on record on `conn`, as if its prompt had just gone out:
    /// a delivery (carrying the state card when `state_card`) or an
    /// automatic compaction (`forced` after an overflow).
    #[cfg(test)]
    pub async fn begin_turn_for_test(
        &self,
        conn: &str,
        segment_id: i32,
        batch_id: i32,
        kind: BatchKind,
        state_card: bool,
        forced: bool,
    ) {
        let mut st = self.state.lock().await;
        st.connection_id = Some(conn.to_string());
        st.connection_segment = Some(segment_id);
        st.turn = Some(ActiveTurn {
            batch_id,
            segment_id,
            kind,
            conn_id: conn.to_string(),
            start_seq: 0,
            started_at: Utc::now(),
            owner_row_ids: Vec::new(),
            compaction: (kind == BatchKind::Compaction).then(|| CompactionRun {
                initiator: CompactInitiator::Auto,
                command: "/compact".into(),
                before: None,
                forced,
                notes: None,
            }),
            carried: Carried {
                state_card,
                ..Default::default()
            },
            team_digest: None,
            overflow: false,
            error: None,
            usage_after: None,
            compaction_reported: None,
            agent_compacted: false,
            reply_row_id: None,
            reply_token: None,
            auto_quote: None,
            covers_from: Covers::default(),
            waited: Vec::new(),
            owner_writes: 0,
            steers: Steers::default(),
            ledger_scope: vec![batch_id],
            preempted: false,
            moved: false,
            flush: None,
            internal: None,
        });
    }

    /// Put a delivery on record on `conn` as `deliver` would after sending:
    /// its reply row made, its prompt tagged `token`.
    #[cfg(test)]
    pub async fn begin_delivery_for_test(
        &self,
        conn: &str,
        segment_id: i32,
        batch_id: i32,
        token: &str,
        start_seq: u64,
    ) -> i32 {
        let mut row = NewRow::new(TimelineKind::Reply, "");
        row.segment_id = Some(segment_id);
        row.batch_id = Some(batch_id);
        row.data = Some(serde_json::json!({ "state": "running", "started_at": Utc::now() }));
        let row = svc::insert_reply_row(&self.db.conn, self.bot().await, row)
            .await
            .expect("reply row");
        let mut st = self.state.lock().await;
        st.connection_id = Some(conn.to_string());
        st.connection_segment = Some(segment_id);
        st.turn = Some(ActiveTurn {
            batch_id,
            segment_id,
            kind: BatchKind::Delivery,
            conn_id: conn.to_string(),
            start_seq,
            started_at: Utc::now(),
            owner_row_ids: Vec::new(),
            compaction: None,
            carried: Carried::default(),
            team_digest: None,
            overflow: false,
            error: None,
            usage_after: None,
            compaction_reported: None,
            agent_compacted: false,
            reply_row_id: Some(row.id),
            reply_token: Some(token.to_string()),
            auto_quote: None,
            covers_from: Covers::default(),
            waited: Vec::new(),
            owner_writes: 0,
            steers: Steers::default(),
            ledger_scope: vec![batch_id],
            preempted: false,
            moved: false,
            flush: None,
            internal: None,
        });
        row.id
    }

    /// Apply a change of the brain's options as saving it would.
    #[cfg(test)]
    pub async fn apply_brain_change_for_test(
        &self,
        old: &AssistantAgentConfig,
        new: &AssistantAgentConfig,
    ) {
        self.apply_brain_change(old, new).await;
    }

    /// The batches a delivery re-delivering `direct` inherits the ledger of.
    #[cfg(test)]
    pub async fn ledger_ancestry_for_test(&self, direct: &[i32]) -> Vec<i32> {
        self.ledger_ancestry(direct).await
    }

    /// Make the turn in flight's ledger cover `scope` — a delivery that
    /// re-delivers those batches, say.
    #[cfg(test)]
    pub async fn set_ledger_scope_for_test(&self, scope: Vec<i32>) {
        if let Some(t) = self.state.lock().await.turn.as_mut() {
            t.ledger_scope = scope;
        }
    }

    /// Run one liveness check, as the tick does.
    #[cfg(test)]
    pub async fn liveness_for_test(&self) {
        self.liveness_tick().await;
    }

    /// Deliver what was read as waiting a moment ago (`events`), as a pump
    /// that read them before something changed does.
    #[cfg(test)]
    pub async fn deliver_read_earlier_for_test(
        &self,
        events: Vec<crate::db::entities::personal_agent_event::Model>,
    ) -> Result<(), String> {
        let row = self.agent_row().await.ok_or("no assistant")?;
        let session = self.ensure_session(&row).await?;
        self.deliver(&row, &session, Vec::new(), events).await
    }

    /// Whether a delivery asked to be built again.
    #[cfg(test)]
    pub fn pump_again_for_test(&self) -> bool {
        self.pump_again.load(Ordering::SeqCst)
    }

    /// Forget the turn in flight, as if it ended and was settled.
    #[cfg(test)]
    pub async fn clear_turn_for_test(&self) {
        self.state.lock().await.turn = None;
    }

    /// Whether a turn is on record.
    /// How long the notes before a compaction may run here (7.7).
    #[cfg(test)]
    pub async fn set_flush_limit_for_test(&self, limit: std::time::Duration) {
        self.state.lock().await.flush_limit = Some(limit);
    }

    #[cfg(test)]
    pub async fn turn_in_flight_for_test(&self) -> bool {
        self.state.lock().await.turn.is_some()
    }

    /// Move the turn in flight's start back, past the liveness grace.
    #[cfg(test)]
    pub async fn backdate_turn_for_test(&self, secs: i64) {
        if let Some(t) = self.state.lock().await.turn.as_mut() {
            t.started_at -= chrono::Duration::seconds(secs);
        }
    }

    /// Hand one bus event to the engine, as its loop would.
    #[cfg(test)]
    pub async fn feed_for_test(self: &Arc<Self>, conn: &str, seq: u64, payload: AcpEvent) {
        self.on_event(&EventEnvelope {
            seq,
            connection_id: conn.to_string(),
            payload,
        })
        .await;
    }
}

impl PersonalAgentEngine {
    /// Boot recovery, once, before the engine is driven: a fresh process has
    /// no live connection, so whatever was running was interrupted.
    pub(super) async fn boot(&self) {
        // What was recorded before this moment is a gone process's (B1) —
        // set when the host was built, here for an engine without one.
        super::dispatch::booted_at();
        self.boot_reconcile().await;
        // A brief whose turn codeg went down in (6.4).
        self.reconcile_briefs().await;
        self.booted.store(true, Ordering::SeqCst);
        self.nudge();
    }

    /// This engine's own loop: the wake signal and the ticks. The bus is the
    /// host's: it hands this engine the events that are its (`on_event`).
    pub(super) async fn drive(self: Arc<Self>) {
        let mut liveness = tokio::time::interval(LIVENESS_TICK);
        liveness.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut reconcile = tokio::time::interval(RECONCILE_TICK);
        reconcile.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The clock (6.1): what is due fires, what was missed while codeg
        // was not running or the computer slept fires once, late.
        let mut due = tokio::time::interval(super::reminders::DUE_TICK);
        due.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = self.wake.notified() => {
                    let e = self.clone();
                    tokio::spawn(async move { e.pump().await });
                }
                _ = liveness.tick() => {
                    if self.bot().await == 0 {
                        continue;
                    }
                    self.liveness_tick().await;
                    self.reconcile_handed_over().await;
                    self.poll_task_dispatches().await;
                    // Off the loop: a send can wait on a session resuming.
                    let e = self.clone();
                    tokio::spawn(async move { e.handoff_tick().await });
                    // As is this: a refusal is waited for.
                    let e = self.clone();
                    tokio::spawn(async move { e.steer_tick().await });
                    self.acceptance_tick().await;
                }
                _ = reconcile.tick() => {
                    if self.bot().await == 0 {
                        continue;
                    }
                    self.reconcile_dispatches().await;
                    self.ask_tick().await;
                    self.look_at_kept_questions().await;
                    self.spawn_watch_tick();
                    // The plans (7.6): what a hook missed, and a failure
                    // left waiting on a turn that never came.
                    self.plan_tick().await;
                    // Checks of messages whose end nothing heard (10.3).
                    self.check_tick().await;
                }
                _ = due.tick() => {
                    if self.bot().await == 0 {
                        continue;
                    }
                    self.due_tick().await;
                }
            }
        }
    }

    /// The bus dropped events: the reply is read from the connection's
    /// state, which missed nothing, and the liveness check settles a turn
    /// whose end went by.
    pub(super) async fn on_lagged(self: &Arc<Self>) {
        self.schedule_reply_push();
        self.liveness_tick().await;
        // A question raised or settled in what was dropped (7.3.1).
        self.scan_live_asks().await;
        self.sweep_asks().await;
    }

    /// Whether `conn_id` is this assistant's own connection or one of its
    /// dispatched conversations — the host asks before handing an event over.
    pub(super) async fn owns_connection(&self, conn_id: &str) -> bool {
        let st = self.state.lock().await;
        st.connection_id.as_deref() == Some(conn_id) || st.dispatch_conns.contains_key(conn_id)
    }

    /// The engine is retired (its assistant deleted): stop the turn in
    /// flight and end its connection. Its dispatched work is the runtime's
    /// and goes on.
    pub(super) async fn shutdown(&self) {
        // A read of its pull requests in flight finishes before its watches
        // go to another (7.4); none starts after.
        self.retired.store(true, Ordering::SeqCst);
        drop(self.watch_lock.lock().await);
        let _ = self.cancel_turn().await;
        let conn = self.state.lock().await.connection_id.take();
        if let Some(c) = conn {
            let _ = self.manager.disconnect(&c).await;
        }
    }

    /// The primary was deleted (4.14), its engine shut down meanwhile
    /// (`shutdown`): what it held of it is let go — the state of its turn
    /// and session, the conversations it followed, its id — and it runs on
    /// as before the primary was set up, for one set up next. A turn's
    /// settlement in flight is done first: it finds no turn after. Until
    /// one is set up, what is still told of the old one (a write that began
    /// before) goes out under `-id`, no one's — never under 0, which a page
    /// takes for the primary's.
    pub(super) async fn forget_primary(&self, id: i32) {
        if self.fixed_bot.is_some() {
            return;
        }
        let _settled = self.pump_lock.lock().await;
        let conn = {
            let mut st = self.state.lock().await;
            let conn = st.connection_id.take();
            let flush_limit = st.flush_limit;
            *st = EngineState::default();
            st.flush_limit = flush_limit;
            conn
        };
        if let Some(c) = conn {
            let _ = self.manager.disconnect(&c).await;
        }
        self.bot_cache.store(-id, Ordering::SeqCst);
        self.retired.store(false, Ordering::SeqCst);
    }

    /// Wait for a turn's settlement in flight (its commit, its cards) and
    /// hold off the next while the guard lives.
    pub(super) async fn settling(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.pump_lock.lock().await
    }

    /// Ask for a delivery attempt. Cheap and idempotent.
    pub fn nudge(&self) {
        self.wake.notify_one();
    }

    // ── configuration ───────────────────────────────────────────────────────

    /// This engine's assistant's row, when it is set up (and not deleted).
    pub(super) async fn agent_row(&self) -> Option<agent_entity::Model> {
        let row = match self.fixed_bot {
            Some(id) => svc::get_bot(&self.db.conn, id).await,
            None => svc::primary_bot(&self.db.conn).await,
        }
        .ok()
        .flatten();
        if let (None, Some(r)) = (self.fixed_bot, row.as_ref()) {
            self.bot_cache.store(r.id, Ordering::SeqCst);
        }
        row
    }

    /// The id of this engine's assistant — what every one of its records is
    /// filed under. 0 while the primary is not set up: it has no records,
    /// and a write under 0 is refused.
    pub(super) async fn bot(&self) -> i32 {
        if let Some(id) = self.fixed_bot {
            return id;
        }
        let cached = self.bot_cache.load(Ordering::SeqCst);
        if cached > 0 {
            return cached;
        }
        self.agent_row().await.map(|r| r.id).unwrap_or(0)
    }

    /// The owner's latest message the turn in flight carries: where a
    /// matter it records came from.
    pub(super) async fn turn_owner_row(&self) -> Option<i32> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .and_then(|t| t.owner_row_ids.last().copied())
    }

    /// Every message of the owner's the turn in flight carries.
    pub(super) async fn turn_owner_rows(&self) -> Vec<i32> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .map(|t| t.owner_row_ids.clone())
            .unwrap_or_default()
    }

    /// The reply row of the turn in flight.
    pub(super) async fn turn_reply_row(&self) -> Option<i32> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .and_then(|t| t.reply_row_id)
    }

    /// The worker this engine runs; `None` for the primary's.
    pub(super) fn fixed_bot_id(&self) -> Option<i32> {
        self.fixed_bot
    }

    /// Whether a turn is running.
    pub(super) async fn busy(&self) -> bool {
        self.state.lock().await.turn.is_some()
    }

    /// The host running this engine, when one does.
    /// This engine as an `Arc`; `None` only while it is being dropped.
    pub(super) fn arc(&self) -> Option<Arc<PersonalAgentEngine>> {
        self.me.upgrade()
    }

    pub(super) fn host_ref(&self) -> Option<Arc<super::host::EngineHost>> {
        self.host.upgrade()
    }

    /// Whether this engine runs the assistant `bot`.
    pub async fn serves(&self, bot: i32) -> bool {
        bot > 0 && self.bot().await == bot
    }

    pub(super) fn workdir_of(&self, row: &agent_entity::Model) -> PathBuf {
        workdir::workdir_of_bot(&self.data_dir, row)
    }

    pub(super) fn info_of(&self, row: &agent_entity::Model) -> Option<PersonalAgentInfo> {
        to_info(row, &self.workdir_of(row))
    }

    /// The id of this engine's assistant as far as it is known without
    /// asking the database: 0 before the primary is first read, negative
    /// once it is deleted (`forget_primary`).
    fn bot_now(&self) -> i32 {
        self.fixed_bot
            .unwrap_or_else(|| self.bot_cache.load(Ordering::SeqCst))
    }

    /// Broadcast a change, naming the assistant it is about (`bot_id`; 0 is
    /// the primary before it is set up), so a page shows only its own.
    pub(super) fn emit(&self, change: PersonalAgentChange) {
        let bot = self.bot_now();
        emit_event(
            &self.emitter,
            PERSONAL_AGENT_CHANGED_EVENT,
            change_payload(bot, &change),
        );
        if bot >= 0 {
            self.touch_live(bot);
        }
    }

    /// The owner settled one of its matters from the page.
    pub fn emit_item(&self, id: i32) {
        self.emit(PersonalAgentChange::Item { id });
    }

    pub(super) fn emit_rows(&self, rows: Vec<TimelineRow>) {
        if !rows.is_empty() {
            self.emit(PersonalAgentChange::Timeline { rows });
        }
    }

    /// Write one timeline row and broadcast it.
    /// Record `row`, owner row `from` sent again, and show it: `None` when
    /// `from` was sent again already ([`svc::insert_resent_row`]).
    async fn push_resent_row(
        &self,
        row: NewRow,
        from: i32,
    ) -> Result<Option<TimelineRow>, super::refusal::Refusal> {
        let inserted = svc::insert_resent_row(&self.db.conn, self.bot().await, row, from)
            .await
            .map_err(|e| e.to_string())?
            .map(svc::to_row);
        if let Some(r) = &inserted {
            self.emit_rows(vec![r.clone()]);
            if let Ok(Some(first)) = svc::get_row(&self.db.conn, from).await {
                self.emit_rows(vec![svc::to_row(first)]);
            }
        }
        Ok(inserted)
    }

    /// The copy owner row `from` was sent again as.
    async fn copy_of(&self, from: Option<i32>) -> Result<TimelineRow, String> {
        let first = match from {
            Some(id) => svc::get_row(&self.db.conn, id).await.map_err(|e| e.to_string())?,
            None => None,
        };
        let copy = first
            .as_ref()
            .and_then(|r| matter_svc::row_data(r)["resent_as"].as_i64())
            .and_then(|id| i32::try_from(id).ok())
            .ok_or("could not record the message")?;
        svc::get_row(&self.db.conn, copy)
            .await
            .map_err(|e| e.to_string())?
            .map(svc::to_row)
            .ok_or_else(|| "could not record the message".to_string())
    }

    pub(super) async fn push_row(&self, row: NewRow) -> Option<TimelineRow> {
        match svc::insert_row(&self.db.conn, self.bot().await, row).await {
            Ok(m) => {
                let r = svc::to_row(m);
                self.emit_rows(vec![r.clone()]);
                Some(r)
            }
            Err(e) => {
                tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] timeline write failed: {e}");
                None
            }
        }
    }

    /// A marker row: segment boundaries, option changes, reconnects,
    /// compactions, turn outcomes. `marker` names it for the page; `body` is
    /// the English fallback.
    pub(super) async fn marker(
        &self,
        segment_id: Option<i32>,
        marker: &str,
        body: impl Into<String>,
        mut data: serde_json::Value,
    ) -> Option<TimelineRow> {
        if let Some(map) = data.as_object_mut() {
            map.insert("marker".into(), marker.into());
        } else {
            data = serde_json::json!({ "marker": marker });
        }
        let mut row = NewRow::new(TimelineKind::Marker, body);
        row.segment_id = segment_id;
        row.data = Some(data);
        self.push_row(row).await
    }

    // ── boot ────────────────────────────────────────────────────────────────

    /// A fresh process has no live connection, so every batch still running
    /// was interrupted. A delivery's owner messages are offered for resending
    /// and its events put back once; a compaction's batch was never sent, so
    /// nothing else changes.
    async fn boot_reconcile(&self) {
        let running = svc::running_batches(&self.db.conn, self.bot().await)
            .await
            .unwrap_or_default();
        for batch in running {
            let _ = svc::finish_batch(
                &self.db.conn,
                batch.id,
                BatchStatus::Interrupted,
                None,
                Some("interrupted by a restart".into()),
                None,
            )
            .await;
            if batch.kind == BatchKind::Delivery {
                self.interrupt_delivery(batch.id, Some(batch.segment_id), "restart")
                    .await;
            }
        }
        // Owner rows a crash left between their turn's end and their own
        // settling, and the questions they answer (§5.3).
        match matter_svc::settle_stranded_owner_rows(&self.db.conn, self.bot().await).await {
            Ok(moved) => self.emit_moved(moved),
            Err(e) => tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] stranded owner messages not settled: {e}"),
        }
        // The ledger first: a send that never went out puts its round back
        // before the dispatches still running are marked interrupted.
        self.boot_ledger().await;
        self.boot_failures().await;
        self.boot_dispatches().await;
        self.boot_handovers().await;
        // The sessions that were asking died with the process (7.3.1).
        self.sweep_asks().await;
        // Its own session too: what it was asking the owner is gone.
        self.withdraw_dead_requests(None).await;
        // Its messages are delivered again: a turn that waited for its
        // connection doesn't go on besides.
        let own = svc::open_segment(&self.db.conn, self.bot().await).await;
        if let Some(conversation) = own.ok().flatten().and_then(|seg| seg.conversation_id) {
            stops::moved_on(conversation).await;
        }
    }

    /// Mark a delivery's owner messages interrupted — or, when the assistant
    /// was moved while the delivery waited for a usage limit (`"switch"`),
    /// back in the queue — and put its events back (unread again). Its reply
    /// row, still running when nothing settled it first (a restart), keeps
    /// what it last recorded.
    async fn interrupt_delivery(&self, batch_id: i32, segment_id: Option<i32>, why: &'static str) {
        if let Ok(Some(reply)) = svc::reply_row_of_batch(&self.db.conn, batch_id).await {
            if svc::reply_state(&reply) == Some("running") {
                let content = ReplyContent::from_checkpoint(reply.data.as_deref());
                self.settle_reply(
                    reply.id,
                    reply.created_at,
                    ReplyOutcome {
                        state: "interrupted",
                        why: Some(why),
                        stop_reason: None,
                        error: None,
                    },
                    content,
                    None,
                    &Covers::default(),
                )
                .await;
            }
        }
        let owners = svc::owner_rows_of_batch(&self.db.conn, batch_id)
            .await
            .unwrap_or_default();
        let ids: Vec<i32> = owners.iter().map(|r| r.id).collect();
        // A question they answered goes back to the owner: the turn that
        // had the answer did not finish. In the queue again, they are the
        // answer still.
        let (to, read, answers) = if why == "switch" {
            (OwnerStatus::Queued, ReadMark::Unread, matter_svc::AnswerMove::Keep)
        } else {
            (OwnerStatus::Interrupted, ReadMark::Keep, matter_svc::AnswerMove::Revert)
        };
        let moved = matter_svc::move_owner_rows_settling(
            &self.db.conn,
            &ids,
            &[OwnerStatus::Delivered],
            to,
            None,
            None,
            read,
            answers,
            Some(batch_id),
        )
        .await
        .unwrap_or_default();
        self.emit_moved(moved);
        // Put back means not handled: the cards of exactly those are unread
        // again; an event already put back once is settled, and stays read.
        // A turn that gave way to the owner's message, or left a limit for
        // another session, put everything back, with no requeue counted:
        // neither is the failure that rule is about.
        let back = if matches!(why, "preempted" | "switch") {
            svc::yield_batch_events(&self.db.conn, batch_id).await
        } else {
            svc::requeue_batch_events(&self.db.conn, batch_id).await
        }
        .unwrap_or_default();
        let unread = svc::set_result_rows_read(&self.db.conn, self.bot().await, &back, None)
            .await
            .unwrap_or_default();
        self.emit_rows(unread.into_iter().map(svc::to_row).collect());
        self.marker(
            segment_id,
            "turn_interrupted",
            "The turn did not finish.",
            serde_json::json!({ "batch_id": batch_id, "why": why }),
        )
        .await;
    }

    // ── events ──────────────────────────────────────────────────────────────

    pub(super) async fn on_event(self: &Arc<Self>, env: &EventEnvelope) {
        let (is_mine, dispatch_id) = {
            let st = self.state.lock().await;
            (
                st.connection_id.as_deref() == Some(env.connection_id.as_str()),
                st.dispatch_conns.get(&env.connection_id).map(|c| c.id),
            )
        };
        if is_mine {
            self.schedule_reply_push();
            self.on_own_event(env).await;
        } else if let Some(id) = dispatch_id {
            self.on_dispatch_event(id, env).await;
        }
    }

    async fn on_own_event(&self, env: &EventEnvelope) {
        match &env.payload {
            AcpEvent::TurnComplete {
                origin: TurnCompletionOrigin::Prompt,
                stop_reason,
                ..
            } => {
                let (ours, token) = {
                    let st = self.state.lock().await;
                    let fenced = st
                        .fence
                        .get(&env.connection_id)
                        .is_some_and(|mark| env.seq <= *mark);
                    let ours = matches!(&st.turn, Some(t) if t.conn_id == env.connection_id
                        && env.seq > t.start_seq)
                        && !fenced;
                    (ours, st.turn.as_ref().and_then(|t| t.reply_token.clone()))
                };
                if !ours {
                    return;
                }
                let end = TurnEnd::Completed(Some(stop_reason.clone()));
                let Some(token) = token else {
                    // A compaction: its prompt carries no tag, and the seq
                    // and the fence tell its end.
                    self.finish_turn(end, Some(env.seq), ReplyCapture::Checkpoint)
                        .await;
                    return;
                };
                // A delivery ends with ITS prompt's turn only: the reply the
                // connection built under its tag was sealed by this very
                // event. A completion the connection emitted for another turn
                // — Grok's own, closed just before this prompt started — is
                // not it, nor one of a prompt sent from elsewhere.
                let Some(state) = self.manager.get_state(&env.connection_id).await else {
                    // Gone: the liveness check settles it as lost.
                    return;
                };
                let snapshot = state.read().await.reply_turns.snapshot(&token);
                match snapshot {
                    Some(s) if s.completed_seq == Some(env.seq) => {
                        self.finish_turn(end, Some(env.seq), ReplyCapture::Live(Box::new(s)))
                            .await;
                    }
                    // Sealed by an earlier completion the bus dropped: the
                    // turn is over all the same, and its own completion
                    // said how.
                    Some(s) if s.completed_seq.is_some_and(|sealed| sealed < env.seq) => {
                        let end = TurnEnd::Completed(s.stop_reason.clone());
                        self.finish_turn(end, Some(env.seq), ReplyCapture::Live(Box::new(s)))
                            .await;
                    }
                    _ => {}
                }
            }
            AcpEvent::Error {
                message,
                code,
                terminal,
                ..
            } => {
                // A change of its options the agent refused, not the turn that
                // may run by now. The next delivery clears `last_error`, so the
                // run log keeps it.
                if !*terminal && is_setter_failure(code.as_deref()) {
                    let segment = {
                        let mut st = self.state.lock().await;
                        st.last_error = Some(message.clone());
                        st.connection_segment
                    };
                    self.marker(
                        segment,
                        "options_refused",
                        message.clone(),
                        serde_json::json!({ "error": message }),
                    )
                    .await;
                    self.emit(PersonalAgentChange::Status);
                    return;
                }
                let overflow = compaction::looks_like_context_overflow(message, code.as_deref());
                {
                    let mut st = self.state.lock().await;
                    if let Some(turn) = st.turn.as_mut() {
                        turn.error = Some(message.clone());
                        turn.overflow |= overflow;
                    }
                    st.last_error = Some(message.clone());
                }
                if *terminal {
                    let capture = self.capture_reply(&env.connection_id).await;
                    self.finish_turn(TurnEnd::Lost(message.clone()), None, capture)
                        .await;
                    self.drop_connection(&env.connection_id).await;
                }
                self.emit(PersonalAgentChange::Status);
            }
            // How a natively hosted turn tells why it failed; its end follows.
            AcpEvent::SessionFailure { record }
                if record.severity == "error" && !record.resolved =>
            {
                let Some(message) = crate::cli_run::events::error_text(&env.payload) else {
                    return;
                };
                let overflow = compaction::looks_like_context_overflow(&message, None);
                {
                    let mut st = self.state.lock().await;
                    if let Some(turn) = st.turn.as_mut() {
                        turn.error = Some(message.clone());
                        turn.overflow |= overflow;
                    }
                    st.last_error = Some(message);
                }
                self.emit(PersonalAgentChange::Status);
            }
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected | ConnectionStatus::Error,
            } => {
                let capture = self.capture_reply(&env.connection_id).await;
                self.finish_turn(
                    TurnEnd::Lost("the connection was lost".into()),
                    None,
                    capture,
                )
                .await;
                self.drop_connection(&env.connection_id).await;
                self.emit(PersonalAgentChange::Status);
            }
            AcpEvent::UsageUpdate { used, size } => {
                let reading = compact::occupancy_percent(Some(*used), Some(*size)).map(|percent| {
                    UsageReading {
                        percent,
                        used: Some(*used),
                        size: Some(*size),
                        source: "live",
                    }
                });
                let mut st = self.state.lock().await;
                if let Some(turn) = st.turn.as_mut() {
                    if turn.kind == BatchKind::Compaction && turn.usage_after.is_none() {
                        turn.usage_after = reading;
                    }
                }
            }
            AcpEvent::ToolCall {
                tool_call_id,
                status,
                meta,
                ..
            } => {
                self.maybe_agent_compaction(tool_call_id, Some(status.as_str()), meta.as_ref())
                    .await;
            }
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                status,
                meta,
                ..
            } => {
                self.maybe_agent_compaction(tool_call_id, status.as_deref(), meta.as_ref())
                    .await;
            }
            AcpEvent::PermissionRequest {
                request_id,
                tool_call,
                options,
                ..
            } => {
                self.record_permission_request(
                    &env.connection_id,
                    request_id,
                    tool_call,
                    options,
                )
                .await;
            }
            AcpEvent::PermissionResolved {
                request_id,
                option_id,
                origin,
            } => {
                self.record_permission_resolved(request_id, option_id.as_deref(), origin.as_ref())
                    .await;
            }
            AcpEvent::QuestionRequest {
                question_id,
                questions,
            } => {
                self.record_question_request(question_id, questions).await;
            }
            AcpEvent::QuestionResolved {
                question_id,
                resolution,
            } => {
                self.settle_question_row(question_id, Settled::of(resolution.as_ref()))
                    .await;
                self.look_at_kept_questions().await;
            }
            AcpEvent::PlanApprovalRequest {
                approval_id,
                plan_markdown,
                ..
            } => {
                self.record_plan_request(approval_id, plan_markdown).await;
            }
            AcpEvent::PlanApprovalResolved {
                approval_id,
                resolution,
            } => {
                self.settle_question_row(approval_id, Settled::of(resolution.as_ref()))
                    .await;
            }
            AcpEvent::SessionConfigStale { stale: true, .. } => {
                // The running process keeps its launch-time settings; a change
                // to them takes a new process, which the plan makes a new
                // segment (at the next delivery, never mid-turn).
                if let Ok(Some(seg)) = svc::open_segment(&self.db.conn, self.bot().await).await {
                    if seg.pending_reason.is_none() {
                        let _ = svc::set_pending_reason(
                            &self.db.conn,
                            seg.id,
                            Some(SegmentReason::OptionRestart),
                        )
                        .await;
                        self.marker(
                            Some(seg.id),
                            "pending_switch",
                            "Launch settings changed: a new session starts with the next message.",
                            serde_json::json!({ "reason": "option_restart" }),
                        )
                        .await;
                        self.emit(PersonalAgentChange::Status);
                    }
                }
            }
            _ => {}
        }
    }

    /// The connection is gone: forget it, so the next delivery reconnects.
    /// What it was asking the owner goes with it.
    async fn drop_connection(&self, conn_id: &str) {
        let dropped = {
            let mut st = self.state.lock().await;
            if st.connection_id.as_deref() == Some(conn_id) {
                st.connection_id = None;
                st.connection_segment.take()
            } else {
                None
            }
        };
        if let Some(seg) = dropped {
            self.withdraw_dead_requests(Some(seg)).await;
        }
    }

    /// The agent compacted its context inside a turn: note it, and let the
    /// next delivery carry the state card. A compaction during codeg's own
    /// compaction turn is that turn's, recorded when it settles.
    async fn maybe_agent_compaction(
        &self,
        tool_call_id: &str,
        status: Option<&str>,
        meta: Option<&serde_json::Value>,
    ) {
        let Some(meta) = meta else {
            return;
        };
        let Some(info) = meta.get("contextCompaction") else {
            return;
        };
        if info.is_null() || info == &serde_json::Value::Bool(false) {
            return;
        }
        let finished = matches!(status, Some("completed") | Some("failed"));
        if !finished {
            return;
        }
        let failed = status == Some("failed") || info.get("error").is_some_and(|e| !e.is_null());
        let (segment_id, during_own) = {
            let mut st = self.state.lock().await;
            if !st.seen_compactions.insert(tool_call_id.to_string()) {
                return;
            }
            let segment_id = st.connection_segment;
            match st.turn.as_mut() {
                // codeg's own compaction: the report is that turn's outcome.
                Some(t) if t.kind == BatchKind::Compaction => {
                    t.compaction_reported = Some(!failed);
                    (segment_id, true)
                }
                // Inside a delivery: whatever its cards carried may be in
                // the summary now, so they are owed again afterwards.
                Some(t) => {
                    t.agent_compacted |= !failed;
                    (segment_id, false)
                }
                None => (segment_id, false),
            }
        };
        if during_own {
            return;
        }
        let Some(segment_id) = segment_id else {
            return;
        };
        let before = info
            .get("preTokens")
            .or_else(|| meta.get("tokensBefore"))
            .and_then(|v| v.as_u64());
        let after = info
            .get("postTokens")
            .or_else(|| meta.get("tokensAfter"))
            .and_then(|v| v.as_u64());
        if !failed {
            let _ = svc::bump_compactions(&self.db.conn, segment_id, CompactInitiator::Agent).await;
            self.update_segment_state(segment_id, |s| s.needs_state_card = true)
                .await;
        }
        self.marker(
            Some(segment_id),
            "compaction",
            if failed {
                "The agent's own compaction failed."
            } else {
                "The agent compacted its context."
            },
            serde_json::json!({
                "initiator": "agent",
                "status": if failed { "failed" } else { "ok" },
                "before_tokens": before,
                "after_tokens": after,
            }),
        )
        .await;
        self.emit(PersonalAgentChange::Status);
    }

    // ── questions and permissions ───────────────────────────────────────────

    async fn current_segment_id(&self) -> Option<i32> {
        self.state.lock().await.connection_segment
    }

    /// The preferences it changed itself (`prefs_update`, applied at once)
    /// it knows them to be: if the owner puts one back before the next
    /// delivery, that delivery says so (against what it was given, it
    /// would be no change at all).
    pub(super) async fn note_prefs_believed(&self, applied: &[super::prefs::Applied]) {
        let Some(seg) = self.current_segment_id().await else {
            return;
        };
        self.update_segment_state(seg, |s| {
            let Some(base) = s.prefs_believed.as_ref().or(s.prefs_given.as_ref()) else {
                return;
            };
            let mut map = base.to_map();
            for a in applied {
                if let Some(item) = a.key.strip_prefix("prefs.") {
                    map.insert(item.to_string(), a.to.clone());
                }
            }
            s.prefs_believed = Some(crate::models::personal_agent_prefs::Prefs::parse(Some(
                &serde_json::Value::Object(map),
            )));
        })
        .await;
    }

    async fn record_permission_request(
        &self,
        connection_id: &str,
        request_id: &str,
        tool_call: &serde_json::Value,
        options: &[crate::acp::types::PermissionOptionInfo],
    ) {
        if let Ok(Some(_)) =
            svc::row_by_ref(&self.db.conn, self.bot().await, TimelineKind::Permission, request_id).await
        {
            return;
        }
        let title = tool_call
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut row = NewRow::new(TimelineKind::Permission, title);
        row.segment_id = self.current_segment_id().await;
        row.batch_id = self.state.lock().await.turn.as_ref().map(|t| t.batch_id);
        row.ref_id = Some(request_id.to_string());
        row.data = Some(serde_json::json!({
            "state": "pending",
            "tool_call": codeg_acp::driver::shell::asked_call(connection_id, request_id)
                .unwrap_or_else(|| serde_json::json!({ "title": tool_call.get("title") })),
            "options": options,
        }));
        self.place_in_turn(&mut row).await;
        // The agent's own request names no input: it belongs to the turn's
        // only source, when there is one (4.11).
        if let Some(row) = self.push_row(row).await {
            let attributed = self.request_input(None).await;
            self.mirror_request(&row, attributed).await;
        }
        self.emit(PersonalAgentChange::Status);
    }

    async fn record_permission_resolved(
        &self,
        request_id: &str,
        option_id: Option<&str>,
        origin: Option<&crate::acp::types::PermissionAnswerOrigin>,
    ) {
        let Ok(Some(row)) =
            svc::row_by_ref(&self.db.conn, self.bot().await, TimelineKind::Permission, request_id).await
        else {
            return;
        };
        let mut data = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(map) = data.as_object_mut() {
            map.insert(
                "state".into(),
                if option_id.is_some() { "answered" } else { "withdrawn" }.into(),
            );
            map.insert("option_id".into(), option_id.into());
            map.insert(
                "origin".into(),
                origin.map(|o| o.kind()).unwrap_or("none").into(),
            );
        }
        let _ = svc::update_row_data(&self.db.conn, row.id, None, Some(data)).await;
        if let Ok(Some(updated)) = svc::get_row(&self.db.conn, row.id).await {
            self.sync_mirrors(&updated).await;
            self.emit_rows(vec![svc::to_row(updated)]);
        }
        self.emit(PersonalAgentChange::Status);
    }

    async fn record_question_request(
        &self,
        question_id: &str,
        questions: &[crate::acp::question::QuestionSpec],
    ) {
        if let Ok(Some(_)) =
            svc::row_by_ref(&self.db.conn, self.bot().await, TimelineKind::Question, question_id).await
        {
            return;
        }
        let body = questions
            .first()
            .map(|q| q.question.clone())
            .unwrap_or_default();
        let mut row = NewRow::new(TimelineKind::Question, body);
        row.segment_id = self.current_segment_id().await;
        row.batch_id = self.state.lock().await.turn.as_ref().map(|t| t.batch_id);
        row.ref_id = Some(question_id.to_string());
        row.data = Some(serde_json::json!({
            "kind": "ask",
            "state": "pending",
            "questions": questions,
        }));
        self.place_in_turn(&mut row).await;
        // The input the brain said it asks for, when it said (`for` on
        // `ask_user_question`, 4.11): kept with the question.
        let asked = match kept::is_kept(question_id) {
            true => kept::get(&self.db.conn, question_id).await.ok().flatten(),
            false => None,
        };
        let named = asked.and_then(|asked| asked.for_input);
        if let Some(row) = self.push_row(row).await {
            let attributed = self.request_input(named.as_deref()).await;
            self.mirror_request(&row, attributed).await;
        }
        self.emit(PersonalAgentChange::Status);
    }

    async fn record_plan_request(&self, approval_id: &str, plan_markdown: &str) {
        if let Ok(Some(_)) =
            svc::row_by_ref(&self.db.conn, self.bot().await, TimelineKind::Question, approval_id).await
        {
            return;
        }
        let mut row = NewRow::new(TimelineKind::Question, plan_markdown.to_string());
        row.segment_id = self.current_segment_id().await;
        row.batch_id = self.state.lock().await.turn.as_ref().map(|t| t.batch_id);
        row.ref_id = Some(approval_id.to_string());
        row.data = Some(serde_json::json!({ "kind": "plan_approval", "state": "pending" }));
        self.place_in_turn(&mut row).await;
        self.push_row(row).await;
        self.emit(PersonalAgentChange::Status);
    }

    /// The agent's own permissions, questions and plan approvals still
    /// pending once the connection they were asked on is gone (a restart,
    /// its segment ended, the connection lost) are withdrawn: nothing can
    /// answer them any more, and no resolution of theirs will come — the
    /// manager's withdrawal is told after the connection was forgotten here,
    /// or never, with the process gone. `segment`: those of that segment;
    /// `None`: every one (boot). A mirror follows its own request.
    async fn withdraw_dead_requests(&self, segment: Option<i32>) {
        let rows = svc::pending_own_prompt_rows(&self.db.conn, self.bot().await, segment)
            .await
            .unwrap_or_default();
        let mut settled = Vec::new();
        for r in rows {
            // A kept question doesn't go with its connection.
            if r.ref_id.as_deref().is_some_and(kept::is_kept) {
                continue;
            }
            if !matches!(
                svc::settle_row_if(&self.db.conn, r.id, "pending", "withdrawn", None).await,
                Ok(true)
            ) {
                continue;
            }
            if let Ok(Some(updated)) = svc::get_row(&self.db.conn, r.id).await {
                self.sync_mirrors(&updated).await;
                settled.push(svc::to_row(updated));
            }
        }
        if !settled.is_empty() {
            self.emit_rows(settled);
            self.emit(PersonalAgentChange::Status);
        }
        self.look_at_kept_questions().await;
    }

    /// The assistant's own kept questions (`pending_question_service`): one that
    /// was settled reads so, wherever that was, and an answer that came after
    /// the call that asked was gone reaches the assistant with its next
    /// delivery. Its session is written to by nobody else (`acp::collab`).
    pub(super) async fn look_at_kept_questions(&self) {
        let (conn, bot) = (&self.db.conn, self.bot().await);
        let rows = svc::pending_own_prompt_rows(conn, bot, None).await;
        for row in rows.unwrap_or_default() {
            let Some(id) = row.ref_id.filter(|id| kept::is_kept(id)) else {
                continue;
            };
            let Ok(Some(question)) = kept::get(conn, &id).await else {
                continue;
            };
            if !QuestionState::OPEN.contains(&question.state) {
                let how = Settled::of(Some(&settled_as(&question)));
                self.settle_question_row(&id, how).await;
            }
        }

        let mut waiting = collab_service::with_mail(conn).await.unwrap_or_default();
        waiting.retain(|mail| mail.state == MessageState::Pending && mail.question_id.is_some());
        if waiting.is_empty() {
            return;
        }
        // Of any session it had: a question outlives the one it was asked in.
        let segments = svc::list_segments(conn, bot).await.unwrap_or_default();
        let own: HashSet<i32> = segments.iter().filter_map(|s| s.conversation_id).collect();
        for answer in waiting {
            let conversation = answer.to_id;
            let Some(question) = answer.question_id.as_deref().filter(|_| own.contains(&conversation))
            else {
                continue;
            };
            // Queued first: its key makes it once, however often it gets here.
            let queued = svc::insert_event(
                conn,
                bot,
                "owner_answer",
                &format!("owner_answer:{question}"),
                None,
                answer.body.clone(),
                Some(serde_json::json!({ "question_id": question })),
                true,
            )
            .await;
            if let Err(e) = queued {
                tracing::warn!(target: "codeg_lib::personal_agent::engine",
                    "[personal_agent] the owner's answer was not queued: {e}");
                continue;
            }
            self.nudge();
            let taken = async {
                let epoch = collab_service::stop_epoch(conn, conversation).await?;
                let message = std::slice::from_ref(&answer);
                let claimed = collab_service::claim(conn, message, Channel::Turn, epoch).await?;
                if let Some(claimed) = claimed {
                    collab_service::confirm(conn, &claimed.delivery_id).await?;
                }
                Ok::<_, crate::db::error::DbError>(())
            };
            if let Err(e) = taken.await {
                tracing::warn!(target: "codeg_lib::personal_agent::engine",
                    "[personal_agent] the owner's answer was not taken off its queue: {e}");
            }
        }
    }

    /// Record how a question or plan approval was settled — only while its
    /// row is still pending, in one conditional write: the first settlement
    /// stays, and a duplicate answer, a second window's, or a late event
    /// never writes over it.
    async fn settle_question_row(&self, ref_id: &str, how: Settled) {
        let Ok(Some(row)) = svc::row_by_ref(&self.db.conn, self.bot().await, TimelineKind::Question, ref_id).await
        else {
            return;
        };
        let pending = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .is_some_and(|d| d.get("state").and_then(|v| v.as_str()) == Some("pending"));
        if !pending {
            return;
        }
        let (state, answer) = match &how {
            Settled::Answer(a) => {
                let skipped = a.get("declined").and_then(|v| v.as_bool()).unwrap_or(false);
                (if skipped { "skipped" } else { "answered" }, Some(a))
            }
            Settled::Withdrawn => ("withdrawn", None),
            Settled::Unknown => ("resolved", None),
        };
        if !matches!(
            svc::settle_row_if(&self.db.conn, row.id, "pending", state, answer).await,
            Ok(true)
        ) {
            return;
        }
        if let Ok(Some(updated)) = svc::get_row(&self.db.conn, row.id).await {
            self.sync_mirrors(&updated).await;
            self.emit_rows(vec![svc::to_row(updated)]);
        }
        self.emit(PersonalAgentChange::Status);
    }

    /// The owner answered the agent's question on the page. The manager
    /// takes it first — the first answer there wins — and the row then
    /// records the answer that took effect (this one, or the one before it),
    /// never this one over an earlier one.
    pub async fn answer_question(
        &self,
        question_id: &str,
        answer: crate::acp::question::QuestionAnswer,
    ) -> Result<crate::acp::types::AnswerOutcome, String> {
        // Asked by another assistant, shown here too: answered there.
        if let Some(source) = self.mirror_source(TimelineKind::Question, question_id).await {
            return Box::pin(source.answer_question(question_id, answer)).await;
        }
        // One that is kept takes no session.
        if kept::is_kept(question_id) {
            let origin = crate::acp::types::AnswerOrigin::User;
            let outcome = self
                .manager
                .answer_kept(question_id, &answer, origin)
                .await
                .map_err(|e| e.to_string())?;
            self.settle_question_row(question_id, Settled::by(&outcome)).await;
            // With nobody waiting for it, the answer goes with the next
            // delivery.
            self.look_at_kept_questions().await;
            return Ok(outcome);
        }
        let conn_id = self.require_connection().await?;
        // The manager records it redacted: a secret goes to the agent, not
        // into the timeline.
        let outcome = self
            .manager
            .answer_question_from(
                &conn_id,
                question_id,
                answer,
                crate::acp::types::AnswerOrigin::User,
            )
            .await;
        self.settle_question_row(question_id, Settled::by(&outcome)).await;
        Ok(outcome)
    }

    /// As [`Self::answer_question`], for a plan approval.
    pub async fn answer_plan_approval(
        &self,
        approval_id: &str,
        answer: crate::acp::plan_approval::PlanApprovalAnswer,
    ) -> Result<crate::acp::types::AnswerOutcome, String> {
        if let Some(source) = self.mirror_source(TimelineKind::Question, approval_id).await {
            return Box::pin(source.answer_plan_approval(approval_id, answer)).await;
        }
        let conn_id = self.require_connection().await?;
        let outcome = self
            .manager
            .answer_plan_approval_from(
                &conn_id,
                approval_id,
                answer,
                crate::acp::types::AnswerOrigin::User,
            )
            .await;
        self.settle_question_row(approval_id, Settled::by(&outcome)).await;
        Ok(outcome)
    }

    /// Answers a permission card on the assistant's page, and says how it
    /// settled (`ConnectionManager::respond_permission`): the page clears the
    /// card only when it settled, or when the resolution event arrives.
    pub async fn respond_permission(
        &self,
        request_id: &str,
        option_id: &str,
    ) -> Result<crate::acp::ext_permission::PermissionSettlement, String> {
        if let Some(source) = self.mirror_source(TimelineKind::Permission, request_id).await {
            return Box::pin(source.respond_permission(request_id, option_id)).await;
        }
        let conn_id = self.require_connection().await?;
        self.manager
            .respond_permission(&conn_id, request_id, option_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn require_connection(&self) -> Result<String, String> {
        self.state
            .lock()
            .await
            .connection_id
            .clone()
            .ok_or_else(|| "the personal agent has no live session".to_string())
    }

    // ── liveness ────────────────────────────────────────────────────────────

    async fn liveness_tick(&self) {
        let turn = self.state.lock().await.turn.clone();
        let Some(turn) = turn else {
            return;
        };
        let Some(state) = self.manager.get_state(&turn.conn_id).await else {
            self.finish_turn(
                TurnEnd::Lost("the connection was lost".into()),
                None,
                ReplyCapture::Checkpoint,
            )
            .await;
            self.drop_connection(&turn.conn_id).await;
            return;
        };
        // Decided and copied under one read: the reply then is the turn's
        // whole reply, whatever starts on the connection after.
        let (in_flight, dead, seq, capture) = {
            let s = state.read().await;
            let capture = match turn.reply_token.as_deref() {
                Some(token) => s
                    .reply_turns
                    .snapshot(token)
                    .map(|r| ReplyCapture::Live(Box::new(r)))
                    .unwrap_or(ReplyCapture::Checkpoint),
                None => ReplyCapture::Checkpoint,
            };
            (
                s.turn_in_flight,
                matches!(s.status, ConnectionStatus::Disconnected | ConnectionStatus::Error),
                s.event_seq,
                capture,
            )
        };
        if dead {
            self.finish_turn(
                TurnEnd::Lost("the connection was lost".into()),
                Some(seq),
                capture,
            )
            .await;
            self.drop_connection(&turn.conn_id).await;
            return;
        }
        if !in_flight && Utc::now() - turn.started_at > IDLE_GRACE {
            // Ended without our seeing it: settle from the state, and fence
            // everything already emitted so the late event settles nothing.
            // A sealed reply knows how its turn stopped.
            let stop = match &capture {
                ReplyCapture::Live(s) => s.stop_reason.clone(),
                ReplyCapture::Checkpoint => None,
            };
            self.finish_turn(TurnEnd::Completed(stop), Some(seq), capture)
                .await;
            return;
        }
        // The assistant was moved before the turn came to wait for a limit.
        self.leave_limit().await;
    }

    /// Whether the turn in flight waits for a usage limit to reset.
    async fn turn_waits_at_limit(&self) -> bool {
        let conn = self.state.lock().await.turn.as_ref().map(|t| t.conn_id.clone());
        conn.is_some_and(|conn| waits_at_limit(&conn))
    }

    /// Stop the turn in flight while it waits for a usage limit to reset, when
    /// its session is to be left for one on another agent or source: that one
    /// starts now, with what the turn carried, instead of after the reset.
    async fn leave_limit(&self) {
        let turn = self
            .state
            .lock()
            .await
            .turn
            .as_ref()
            .filter(|t| !t.moved)
            .map(|t| (t.batch_id, t.segment_id, t.conn_id.clone()));
        let Some((batch_id, segment_id, conn_id)) = turn else {
            return;
        };
        if !waits_at_limit(&conn_id) {
            return;
        }
        let seg = svc::get_segment(&self.db.conn, segment_id).await.ok().flatten();
        if seg.and_then(|s| s.pending_reason) != Some(SegmentReason::Switch) {
            return;
        }
        match self.state.lock().await.turn.as_mut() {
            Some(t) if t.batch_id == batch_id => t.moved = true,
            _ => return,
        }
        if let Err(e) = self.manager.cancel(&self.db.conn, &conn_id).await {
            // Gone already: the liveness check settles the turn.
            tracing::info!(target: "codeg_lib::personal_agent::engine", "[personal_agent] could not stop the turn waiting for its limit: {e}");
        }
    }

    /// The reply of the delivery in flight on `conn_id`, from the connection's
    /// state while it still exists.
    async fn capture_reply(&self, conn_id: &str) -> ReplyCapture {
        let token = {
            let st = self.state.lock().await;
            match &st.turn {
                Some(t) if t.conn_id == conn_id => t.reply_token.clone(),
                _ => None,
            }
        };
        let Some(token) = token else {
            return ReplyCapture::Checkpoint;
        };
        match self.manager.get_state(conn_id).await {
            Some(state) => state
                .read()
                .await
                .reply_turns
                .snapshot(&token)
                .map(|r| ReplyCapture::Live(Box::new(r)))
                .unwrap_or(ReplyCapture::Checkpoint),
            None => ReplyCapture::Checkpoint,
        }
    }

    // ── the reply in flight ─────────────────────────────────────────────────

    /// Push the step the reply in flight is on, at most every
    /// [`REPLY_PUSH_GAP`]; the last push of a burst always goes out. Read
    /// from the connection's state when it goes, so an event the bus dropped
    /// costs nothing.
    pub(super) fn schedule_reply_push(self: &Arc<Self>) {
        if self.reply_push_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let engine = self.clone();
        tokio::spawn(async move {
            let wait = {
                let p = engine.reply_push.lock().await;
                p.last_push
                    .map(|t| (t + REPLY_PUSH_GAP).saturating_duration_since(tokio::time::Instant::now()))
            };
            if let Some(wait) = wait.filter(|w| !w.is_zero()) {
                tokio::time::sleep(wait).await;
            }
            // Cleared before reading: an event applied from here on schedules
            // the next push, which reads it.
            engine.reply_push_pending.store(false, Ordering::SeqCst);
            engine.push_reply().await;
        });
    }

    /// The delivery in flight's reply row and tag, on its connection.
    async fn reply_in_flight(&self) -> Option<(i32, String, String)> {
        let st = self.state.lock().await;
        let t = st.turn.as_ref()?;
        Some((t.reply_row_id?, t.reply_token.clone()?, t.conn_id.clone()))
    }

    /// Where the delivery `batch_id` in flight is, for a line it writes now
    /// (a message to another assistant): the step it is on, and the last
    /// text it wrote. The page draws the line after that text, which it keeps
    /// showing there — the reply's body is only the turn's last text — rather
    /// than above everything the turn said. `None` outside that delivery, or
    /// with no reply being built.
    pub(super) async fn turn_mark(&self, batch_id: i32) -> Option<serde_json::Value> {
        let (token, conn_id) = {
            let st = self.state.lock().await;
            let t = st.turn.as_ref().filter(|t| t.batch_id == batch_id)?;
            (t.reply_token.clone()?, t.conn_id.clone())
        };
        let state = self.manager.get_state(&conn_id).await?;
        let snap = state.read().await.reply_turns.snapshot(&token)?;
        Some(serde_json::json!({ "n": snap.step_count, "said": snap.last_text }))
    }

    /// Where a row written now stands in the turn running (§ turn order):
    /// the turn's reply row and the step it is on; `None` outside a turn
    /// with a reply. `cut`: the row is drawn between what the turn says (a
    /// card, a message), not inside a run of it — the run being written
    /// ends here, so what the turn says next comes after the row.
    pub async fn turn_at(&self, cut: bool) -> Option<TurnAt> {
        let (reply, token, conn_id) = self.reply_in_flight().await?;
        let state = self.manager.get_state(&conn_id).await?;
        let n = if cut {
            state.write().await.reply_turns.cut(&token)?
        } else {
            state.read().await.reply_turns.snapshot(&token)?.step_count
        };
        Some(TurnAt { reply, n })
    }

    /// [`turn_at`](Self::turn_at) for `row`: a cut unless it is drawn in its
    /// turn's bubble ([`NewRow::cuts`]).
    pub async fn place_in_turn(&self, row: &mut NewRow) {
        row.turn_at = self.turn_at(row.cuts()).await;
    }

    /// [`place_in_turn`](Self::place_in_turn) for a row written into
    /// assistant `bot`'s timeline: in the turn that one is running.
    pub async fn place_in_turn_on(&self, bot: i32, row: &mut NewRow) {
        row.turn_at = if self.serves(bot).await {
            self.turn_at(row.cuts()).await
        } else {
            turn_at_of(bot, row.cuts()).await
        };
    }

    /// The reply in flight's row and the connection's copy of it now.
    async fn reply_snapshot(&self) -> Option<(i32, ReplySnapshot)> {
        let (row_id, token, conn_id) = self.reply_in_flight().await?;
        let state = self.manager.get_state(&conn_id).await?;
        let snap = state.read().await.reply_turns.snapshot(&token)?;
        Some((row_id, snap))
    }

    async fn push_reply(self: &Arc<Self>) {
        let Some((row_id, snap)) = self.reply_snapshot().await else {
            return;
        };
        let n = snap.current.as_ref().map(ReplyStep::n);
        let now = tokio::time::Instant::now();
        let checkpoint = {
            let mut p = self.reply_push.lock().await;
            p.last_push = Some(now);
            let due = p.checkpoint_row != Some(row_id)
                || p.checkpoint_n != n
                || p.checkpoint_at
                    .is_none_or(|t| now.duration_since(t) >= REPLY_CHECKPOINT_EVERY);
            if due {
                p.checkpoint_row = Some(row_id);
                p.checkpoint_n = n;
                p.checkpoint_at = Some(now);
            } else if !p.trailing {
                // What this push did not write lands with the next due
                // checkpoint, even if nothing else happens until then.
                p.trailing = true;
                let at = p.checkpoint_at.map(|t| t + REPLY_CHECKPOINT_EVERY);
                let engine = self.clone();
                tokio::spawn(async move {
                    if let Some(at) = at {
                        tokio::time::sleep_until(at).await;
                    }
                    engine.trailing_checkpoint().await;
                });
            }
            due
        };
        self.emit(PersonalAgentChange::Reply {
            row_id,
            current: snap.current.clone(),
            texts: snap.texts.clone(),
            ver: snap.ver,
        });
        if checkpoint {
            self.checkpoint_reply(row_id, &snap).await;
        }
    }

    /// Push the reply in flight now, not after the push's usual gather: a
    /// row the turn writes next (a message, a piece of work) is shown after
    /// the text it was written after, never before it. (Its checkpoint is
    /// the usual push's to write.)
    pub(super) async fn push_reply_now(&self) {
        let Some((row_id, snap)) = self.reply_snapshot().await else {
            return;
        };
        self.emit(PersonalAgentChange::Reply {
            row_id,
            current: snap.current,
            texts: snap.texts,
            ver: snap.ver,
        });
    }

    /// The checkpoint a push left for later.
    async fn trailing_checkpoint(&self) {
        let Some((row_id, snap)) = self.reply_snapshot().await else {
            self.reply_push.lock().await.trailing = false;
            return;
        };
        {
            let mut p = self.reply_push.lock().await;
            p.trailing = false;
            p.checkpoint_row = Some(row_id);
            p.checkpoint_n = snap.current.as_ref().map(ReplyStep::n);
            p.checkpoint_at = Some(tokio::time::Instant::now());
        }
        self.checkpoint_reply(row_id, &snap).await;
    }

    /// Write the reply in flight's progress to its row (still `running`).
    async fn checkpoint_reply(&self, row_id: i32, snap: &ReplySnapshot) {
        let Ok(Some(row)) = svc::get_row(&self.db.conn, row_id).await else {
            return;
        };
        let mut data = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .unwrap_or_else(|| serde_json::json!({ "state": "running" }));
        if let Some(map) = data.as_object_mut() {
            map.insert("current".into(), serde_json::to_value(&snap.current).unwrap_or_default());
            map.insert(
                "last_text".into(),
                serde_json::to_value(&snap.last_text).unwrap_or_default(),
            );
            map.insert("step_count".into(), snap.step_count.into());
            map.insert(
                "texts".into(),
                serde_json::to_value(&snap.texts).unwrap_or_default(),
            );
            map.insert("ver".into(), snap.ver.into());
            map.insert(
                "quotes".into(),
                serde_json::to_value(&snap.quotes).unwrap_or_default(),
            );
            map.insert(
                "reads".into(),
                serde_json::to_value(&snap.reads).unwrap_or_default(),
            );
        }
        // Written in tasks of their own, an older checkpoint may come after a
        // newer one: it is not written over it.
        if let Ok(true) = svc::checkpoint_reply_row(&self.db.conn, row_id, data, snap.ver).await {
            if let Ok(Some(updated)) = svc::get_row(&self.db.conn, row_id).await {
                self.emit_rows(vec![svc::to_row(updated)]);
            }
        }
    }

    /// Settle a reply row: its last text becomes the body, its quote is
    /// resolved, and it records how the turn ended. A row settled already is
    /// left alone. Returns the result cards it was recorded to report.
    async fn settle_reply(
        &self,
        row_id: i32,
        started_at: DateTime<Utc>,
        outcome: ReplyOutcome,
        content: ReplyContent,
        auto_quote: Option<i32>,
        covers: &Covers,
    ) -> Vec<i32> {
        // The result cards it reports (A1): only a reply that was said in
        // full, to the cards it was given.
        let covers = (outcome.state == "done" && !content.text.trim().is_empty())
            .then(|| covers.of(&content.body_quotes));
        let reply_to = match self.resolve_quote(row_id, &content.quotes).await {
            Some(id) => Some(id),
            None => auto_quote,
        };
        let finished_at = Utc::now();
        // What it reports for stays on it (6.9), and the brief or wrap-up
        // it is (6.4) — as the brief records it, should a checkpoint have
        // written over the tag.
        let had = svc::get_row(&self.db.conn, row_id)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.data)
            .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
            .unwrap_or(serde_json::Value::Null);
        let routine = had["routine"].clone();
        let brief = match had["brief"].clone() {
            serde_json::Value::Null => super::brief::tag_of_row(&self.db, row_id).await,
            tag => tag,
        };
        // The memory it used: the entries its reads named (7.7).
        let memories: Vec<serde_json::Value> = match self.agent_row().await {
            Some(agent) if !content.reads.is_empty() => {
                workdir::used_entries(&self.workdir_of(&agent), &content.reads)
                    .into_iter()
                    .map(|(name, title)| serde_json::json!({ "name": name, "title": title }))
                    .collect()
            }
            _ => Vec::new(),
        };
        let data = serde_json::json!({
            "routine": routine,
            "brief": brief,
            "memories": memories,
            "state": outcome.state,
            "why": outcome.why,
            "stop_reason": outcome.stop_reason,
            "error": outcome.error,
            "step_count": content.step_count,
            "last_text_n": content.last_text_n,
            "started_at": started_at,
            "finished_at": finished_at,
            "duration_ms": (finished_at - started_at).num_milliseconds().max(0),
        });
        let mut data = data;
        if let (Some(covers), Some(map)) = (covers.as_ref(), data.as_object_mut()) {
            map.insert("covers".into(), serde_json::json!(covers));
        }
        // Every run it said — not from a checkpoint an older codeg wrote: the
        // page reads those runs off the turn's lines, as it did.
        if let (Some(texts), Some(map)) = (content.texts.as_ref(), data.as_object_mut()) {
            map.insert(
                "texts".into(),
                serde_json::to_value(texts).unwrap_or_default(),
            );
        }
        match svc::settle_reply_row(&self.db.conn, row_id, content.text, data, reply_to).await {
            Ok(Some(row)) => {
                self.emit_rows(vec![svc::to_row(row)]);
                covers.unwrap_or_default()
            }
            // Settled already, or not written: it reports nothing now.
            _ => Vec::new(),
        }
    }

    /// The first row the reply's markers name that it may quote: one that
    /// exists, came before it, and has something to show.
    async fn resolve_quote(&self, row_id: i32, quotes: &[i64]) -> Option<i32> {
        for id in quotes.iter().filter_map(|q| i32::try_from(*q).ok()) {
            if id <= 0 || id >= row_id {
                continue;
            }
            if let Ok(Some(target)) = svc::get_row_of(&self.db.conn, self.bot().await, id).await {
                if !svc::is_unwritten_reply(&target) && target.kind != TimelineKind::Marker {
                    return Some(id);
                }
            }
        }
        None
    }

    // ── segment state ───────────────────────────────────────────────────────

    pub(super) async fn update_segment_state(&self, segment_id: i32, f: impl FnOnce(&mut SegmentState)) {
        // One read-and-write at a time, whichever assistant's engine makes
        // it: a flag another engine sets (a persona changed from outside) is
        // never written over by an older copy.
        let _held = SEGMENT_STATE_WRITE.lock().await;
        let Ok(Some(seg)) = svc::get_segment(&self.db.conn, segment_id).await else {
            return;
        };
        let mut state = SegmentState::parse(&seg.state);
        f(&mut state);
        if let Ok(json) = serde_json::to_string(&state) {
            let _ = svc::set_segment_state(&self.db.conn, segment_id, json).await;
        }
    }

    // ── readings ────────────────────────────────────────────────────────────

    async fn live_reading(&self, conn_id: &str) -> Option<UsageReading> {
        let state = self.manager.get_state(conn_id).await?;
        let usage = state.read().await.usage.clone()?;
        let percent = compact::occupancy_percent(Some(usage.used), Some(usage.size))?;
        Some(UsageReading {
            percent,
            used: Some(usage.used),
            size: Some(usage.size),
            source: "live",
        })
    }

    /// Occupancy of the session about to be prompted: the live report first,
    /// the transcript second — and the transcript only when it describes the
    /// session the connection actually holds (see the kanban's
    /// `context_reading` for why "close enough" is never good enough).
    async fn context_reading(&self, conn_id: &str, conversation_id: Option<i32>) -> Option<UsageReading> {
        if let Some(live) = self.live_reading(conn_id).await {
            return Some(live);
        }
        let conversation_id = conversation_id?;
        let live_session = self
            .manager
            .get_state(conn_id)
            .await?
            .read()
            .await
            .external_id
            .clone()?;
        let row = crate::db::service::conversation_service::get_by_id(&self.db.conn, conversation_id)
            .await
            .ok()?;
        if !compact::transcript_describes_live_session(
            row.external_id.as_deref(),
            Some(live_session.as_str()),
        ) {
            return None;
        }
        let (detail, _) =
            crate::commands::conversation_ops::get_current_session_conversation_core(
                &self.db.conn,
                conversation_id,
            )
            .await
            .ok()?;
        let stats = detail.session_stats?;
        let percent = stats
            .context_window_usage_percent
            .filter(|p| p.is_finite() && *p > 0.0)
            .or_else(|| {
                compact::occupancy_percent(
                    stats.context_window_used_tokens,
                    stats.context_window_max_tokens,
                )
            })?;
        Some(UsageReading {
            percent,
            used: stats.context_window_used_tokens,
            size: stats.context_window_max_tokens,
            source: "transcript",
        })
    }

    // ── delivery ────────────────────────────────────────────────────────────

    /// Deliver whatever waits, when nothing is in flight. Serialized; a call
    /// that arrives while one runs makes it run once more.
    pub(super) async fn pump(self: &Arc<Self>) {
        if !self.booted.load(Ordering::SeqCst) {
            return;
        }
        let Ok(_guard) = self.pump_lock.try_lock() else {
            self.pump_again.store(true, Ordering::SeqCst);
            return;
        };
        loop {
            self.pump_again.store(false, Ordering::SeqCst);
            if let Err(e) = self.pump_once().await {
                tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] delivery: {e}");
                self.state.lock().await.last_error = Some(e);
                // No turn to answer them: the executors' questions waiting
                // on this assistant are the owner's (7.3.1).
                self.forward_all_asking("turn_failed").await;
                // Nor to conclude its rounds of acceptance: their checks'
                // verdicts do (7.5).
                self.conclude_all_undecided().await;
                // Nor to write the morning brief: codeg writes it (6.4).
                self.briefs_unreachable().await;
                self.emit(PersonalAgentChange::Status);
            }
            if !self.pump_again.load(Ordering::SeqCst) {
                break;
            }
        }
    }

    async fn pump_once(self: &Arc<Self>) -> Result<(), String> {
        if self.state.lock().await.turn.is_some() {
            return Ok(());
        }
        let Some(row) = self.agent_row().await else {
            return Ok(());
        };
        // The compaction the owner asked for, now that its notes are taken
        // (7.7).
        if std::mem::take(&mut self.state.lock().await.owner_compact) {
            let session = self.ensure_session(&row).await?;
            if !session.fresh {
                let reading = self
                    .context_reading(&session.conn_id, session.segment.conversation_id)
                    .await;
                if let CompactionStart::Started = self
                    .start_compaction(&row, &session, CompactInitiator::Owner, reading, false)
                    .await?
                {
                    return Ok(());
                }
            }
        }
        let owners = svc::queued_owner_rows(&self.db.conn, self.bot().await)
            .await
            .map_err(|e| e.to_string())?;
        let mut events = svc::pending_events(&self.db.conn, self.bot().await)
            .await
            .map_err(|e| e.to_string())?;
        // The owner switched codeg's own tidy-ups and looks back off since
        // one was queued: it is let go, not sent (7.7, 7.8).
        if self.prefs().await.tidy == TidyMode::Off {
            let gone: Vec<i32> = events
                .iter()
                .filter(|e| super::tidy::is_tidy_event(e) || super::skills::is_reflect_event(e))
                .map(|e| e.id)
                .collect();
            if !gone.is_empty() {
                let _ = svc::drop_events(&self.db.conn, &gone).await;
                events.retain(|e| !gone.contains(&e.id));
            }
        }
        // The morning brief and the wrap-up go in a delivery of their own,
        // after the owner's messages (6.4).
        let events = super::brief::solo(events, !owners.is_empty());
        if owners.is_empty() && !events.iter().any(|e| e.wake) {
            return Ok(());
        }
        let session = self.ensure_session(&row).await?;
        if session.options_wait {
            // The agent runs a turn of its own, and takes the options the
            // owner chose only after it: the messages go out on those.
            let engine = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(OPTIONS_RETRY).await;
                if let Some(engine) = engine.upgrade() {
                    engine.nudge();
                }
            });
            return Ok(());
        }

        if !session.fresh {
            let seg_state = SegmentState::parse(&session.segment.state);
            let settings = settings_of(&row);
            let skip_once = std::mem::take(&mut self.state.lock().await.skip_compaction_once);
            let reading = self
                .context_reading(&session.conn_id, session.segment.conversation_id)
                .await;
            let decision = compaction::decide(
                seg_state.force_compact,
                settings.auto_compact_percent,
                session.segment.auto_compact_paused,
                skip_once,
                reading.map(|r| r.percent),
            );
            // Notes were just taken for this compaction (7.7): not again.
            let flushed = self.state.lock().await.flushed.take() == Some(session.segment.id);
            match decision {
                PreDelivery::Compact { forced } => {
                    // Notes before compacting, first (7.7) — not after an
                    // overflow: a full context has no room for them either.
                    if !forced
                        && !flushed
                        && self.prefs().await.flushes()
                        && self.compact_command(&row, &session).await?.is_some()
                        && self.start_flush(&session, CompactInitiator::Auto).await
                    {
                        return Ok(());
                    }
                    match self
                        .start_compaction(&row, &session, CompactInitiator::Auto, reading, forced)
                        .await?
                    {
                        CompactionStart::Started => return Ok(()),
                        CompactionStart::NoCommand if forced => {
                            // An overflow no command can fix: the only way left is a
                            // new segment.
                            self.request_new_segment(SegmentReason::Overflow).await;
                            return Box::pin(self.pump_once()).await;
                        }
                        CompactionStart::NoCommand => {
                            self.note_check("no_command", reading).await;
                        }
                    }
                }
                PreDelivery::Deliver(outcome) => self.note_check(outcome, reading).await,
            }
        }
        self.deliver(&row, &session, owners, events).await
    }

    async fn note_check(&self, outcome: &'static str, reading: Option<UsageReading>) {
        self.state.lock().await.last_check = Some(CompactCheck {
            at: Utc::now(),
            outcome,
            percent: reading.map(|r| r.percent),
        });
    }

    /// Mark the open segment to be replaced at the next delivery.
    pub(super) async fn request_new_segment(&self, reason: SegmentReason) {
        if let Ok(Some(seg)) = svc::open_segment(&self.db.conn, self.bot().await).await {
            let _ = svc::set_pending_reason(&self.db.conn, seg.id, Some(reason)).await;
        }
    }

    /// The open segment, with a live connection ([`Self::open_session`]) that
    /// runs on the brain's options as they are now: what changed while a turn
    /// ran, or while it was being connected, is set on it here.
    async fn ensure_session(&self, row: &agent_entity::Model) -> Result<Session, String> {
        let mut session = self.open_session(row).await?;
        let config = self.agent_row().await.as_ref().and_then(brain_of);
        if let Some(config) = config.filter(|c| runs_as(&session.segment, c)) {
            session.options_wait = self
                .set_options(&session.conn_id, &config.agent_options, None)
                .await;
        }
        Ok(session)
    }

    /// Set on `conn_id` what `options` differ in from those it runs on —
    /// `was`, when that is not known. Whether some have to wait: the agent
    /// takes them between turns only, and one runs. The next delivery asks
    /// again; one the agent refused is told (`options_refused`) and not asked
    /// for again.
    async fn set_options(
        &self,
        conn_id: &str,
        options: &AgentDelegationDefaults,
        was: Option<&AgentDelegationDefaults>,
    ) -> bool {
        let _one = self.options_lock.lock().await;
        let known = match &self.state.lock().await.connection_options {
            Some((conn, on)) if conn == conn_id => Some(on.clone()),
            _ => None,
        };
        let Some(mut on) = known.or_else(|| was.cloned()) else {
            return false;
        };
        let mut wait = false;
        if let Some(mode) = options.mode_id.as_ref() {
            if on.mode_id.as_ref() != Some(mode) {
                let asked = self.manager.set_mode_taken(conn_id, mode.clone());
                match tokio::time::timeout(OPTION_ANSWER_LIMIT, asked).await {
                    Ok(Ok(true)) => on.mode_id = Some(mode.clone()),
                    Ok(Ok(false)) => wait = true,
                    // Gone, or silent: it may be set yet or not, so whatever
                    // is wanted by the next delivery is asked for then.
                    Ok(Err(_)) | Err(_) => on.mode_id = None,
                }
            }
        }
        for (id, value) in &options.config_values {
            if on.config_values.get(id) == Some(value) {
                continue;
            }
            let asked =
                self.manager
                    .set_config_option_once(None, conn_id, id.clone(), value.clone());
            match tokio::time::timeout(OPTION_ANSWER_LIMIT, asked).await {
                Ok(Ok(true)) => {
                    on.config_values.insert(id.clone(), value.clone());
                }
                Ok(Ok(false)) => wait = true,
                Ok(Err(_)) | Err(_) => {
                    on.config_values.remove(id);
                }
            }
        }
        let mut st = self.state.lock().await;
        if st.connection_id.as_deref() == Some(conn_id) {
            st.connection_options = Some((conn_id.to_string(), on));
        }
        wait
    }

    /// The open segment, with a live connection — starting a new segment when
    /// one is due, and resuming the old session after an idle sweep or a
    /// restart.
    async fn open_session(&self, row: &agent_entity::Model) -> Result<Session, String> {
        let config = brain_of(row).ok_or("the personal agent's agent is not readable")?;
        // Its directory made (when it is not there) in a hold of the claim,
        // its row read again in it: an assistant deleted meanwhile — its
        // directory removed in the same hold — never gets it made again.
        // Its folder taken in the same hold, from the row as it is now — never
        // a directory it was on before, which another may have since.
        // A worker converted on upgrade or imported has its own made first,
        // with the persona it came with.
        super::ready::ensure_worker_ready(&self.db, &self.data_dir, self.bot().await).await?;
        let (workdir, folder_id) = {
            let _claim = workdir::WORKDIR_CLAIM.lock().await;
            let now = self.agent_row().await.ok_or("this assistant was deleted")?;
            let workdir = self.workdir_of(&now);
            workdir::ensure_bot_workdir(
                &workdir,
                self.owner_locale(&now, None).await,
                now.kind == BotKind::Worker,
            )
            .await
            .map_err(|e| e.to_string())?;
            let folder_id = self.ensure_folder(&now, &workdir).await?;
            (workdir, folder_id)
        };
        // Only codeg commits here: whatever of the guard went missing since
        // is put back before the assistant runs.
        workdir::ensure_guard(&workdir).await;

        let seg = svc::open_segment(&self.db.conn, self.bot().await)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(open) = seg.as_ref() {
            if let Some(reason) = open.pending_reason {
                let on = self.new_source(&config, folder_id).await?;
                self.end_segment(open, reason).await;
                let new = self.start_segment(&config, &on.instance, reason, Some(open)).await?;
                return self.connect_fresh(row, &config, on, new, &workdir, folder_id).await;
            }
        }
        let Some(seg) = seg else {
            let on = self.new_source(&config, folder_id).await?;
            let new = self.start_segment(&config, &on.instance, SegmentReason::First, None).await?;
            return self.connect_fresh(row, &config, on, new, &workdir, folder_id).await;
        };

        // The live connection of this segment, if there is one.
        let live = {
            let st = self.state.lock().await;
            match (&st.connection_id, st.connection_segment) {
                (Some(c), Some(s)) if s == seg.id => Some(c.clone()),
                _ => None,
            }
        };
        if let Some(conn_id) = live {
            if self.manager.touch(&conn_id).await {
                return Ok(Session {
                    segment: seg,
                    conn_id,
                    folder_id,
                    fresh: false,
                    options_wait: false,
                });
            }
            self.drop_connection(&conn_id).await;
        }
        match seg.agent_session_id.clone() {
            Some(session_id) => {
                match self
                    .resume(row, &seg, &session_id, &workdir)
                    .await
                {
                    Ok(conn_id) => {
                        self.marker(
                            Some(seg.id),
                            "reconnected",
                            "Reconnected to the same session.",
                            serde_json::json!({}),
                        )
                        .await;
                        Ok(Session {
                            segment: seg,
                            conn_id,
                            folder_id,
                            fresh: false,
                            options_wait: false,
                        })
                    }
                    Err(e) => {
                        tracing::info!(target: "codeg_lib::personal_agent::engine", "[personal_agent] resume failed, new segment: {e}");
                        let on = self.new_source(&config, folder_id).await?;
                        self.end_segment(&seg, SegmentReason::Recovery).await;
                        let reason = SegmentReason::Recovery;
                        let new = self
                            .start_segment(&config, &on.instance, reason, Some(&seg))
                            .await?;
                        self.connect_fresh(row, &config, on, new, &workdir, folder_id).await
                    }
                }
            }
            // Never got as far as a session (its first delivery failed before
            // the agent answered): start this same segment's session afresh,
            // on what can be used now.
            None => {
                let on = self.new_source(&config, folder_id).await?;
                self.connect_fresh(row, &config, on, seg, &workdir, folder_id).await
            }
        }
    }

    /// The source a new session of the brain runs on, or why there is none.
    /// While every one it may use is used up its messages stay queued, and go
    /// out once one is back (`due_tick`).
    async fn new_source(
        &self,
        config: &AssistantAgentConfig,
        folder_id: i32,
    ) -> Result<Picked, String> {
        let pick = config.pick();
        let request = PickRequest {
            kind: pick.agent,
            folder_id: Some(folder_id),
            for_whom: PickFor::Background,
            fixed: pick.fixed.as_ref(),
        };
        match start::start(&self.db, &self.data_dir, request).await {
            Start::On(picked) => Ok(picked),
            Start::Not { why } => Err(why),
            Start::Later { at, why } => {
                self.state.lock().await.pump_at = Some(at);
                Err(why)
            }
        }
    }

    /// The hidden folder backing the working directory, created on demand.
    async fn ensure_folder(
        &self,
        row: &agent_entity::Model,
        workdir: &std::path::Path,
    ) -> Result<i32, String> {
        let path = workdir.to_string_lossy().to_string();
        let folder = crate::db::service::folder_service::ensure_personal_folder(&self.db.conn, &path)
            .await
            .map_err(|e| e.to_string())?;
        if row.folder_id != Some(folder.id) {
            let _ = svc::set_workdir(&self.db.conn, row.id, row.workdir.clone(), Some(folder.id)).await;
        }
        Ok(folder.id)
    }

    async fn end_segment(&self, seg: &segment_entity::Model, reason: SegmentReason) {
        let conn = {
            let mut st = self.state.lock().await;
            let conn = if st.connection_segment == Some(seg.id) {
                st.connection_segment = None;
                st.connection_id.take()
            } else {
                None
            };
            st.seen_compactions.clear();
            conn
        };
        let usage = match conn.as_deref() {
            Some(c) => self.live_reading(c).await,
            None => None,
        };
        if let Some(c) = conn {
            // Not its work's end: what it still asks the owner stays.
            let _ = self.manager.let_go(&c).await;
        }
        self.withdraw_dead_requests(Some(seg.id)).await;
        let usage_json = usage.map(|u| serde_json::json!({ "used": u.used, "size": u.size }).to_string());
        let _ = svc::end_segment(&self.db.conn, seg.id, reason, usage_json).await;
    }

    async fn start_segment(
        &self,
        config: &AssistantAgentConfig,
        instance: &AgentInstanceId,
        reason: SegmentReason,
        previous: Option<&segment_entity::Model>,
    ) -> Result<segment_entity::Model, String> {
        let snapshot = serde_json::to_string(config).map_err(|e| e.to_string())?;
        // The segment keeps the source: its session is resumed on that one,
        // whatever the brain is set to since.
        let seg = svc::create_segment(
            &self.db.conn,
            self.bot().await,
            &instance.to_string(),
            snapshot,
            reason,
        )
        .await
        .map_err(|e| e.to_string())?;
        let state = SegmentState {
            handoff_pending: true,
            ..Default::default()
        };
        if let Ok(json) = serde_json::to_string(&state) {
            let _ = svc::set_segment_state(&self.db.conn, seg.id, json).await;
        }
        let previous_agent = previous
            .and_then(|p| serde_json::from_str::<AssistantAgentConfig>(&p.agent_options).ok())
            .map(|c| c.label_snapshot.agent);
        self.marker(
            Some(seg.id),
            "segment_start",
            format!("Session {} started on {}.", seg.seq, config.label_snapshot.agent),
            serde_json::json!({
                "seq": seg.seq,
                "reason": reason,
                "agent_type": config.agent_type,
                "agent": config.label_snapshot.agent,
                "previous_agent": previous_agent,
                "options": config.label_snapshot.options,
            }),
        )
        .await;
        svc::get_segment(&self.db.conn, seg.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "segment vanished".to_string())
    }

    /// A new session for `seg` on `on`: spawn, and give it its conversation
    /// row.
    async fn connect_fresh(
        &self,
        row: &agent_entity::Model,
        config: &AssistantAgentConfig,
        on: Picked,
        seg: segment_entity::Model,
        workdir: &std::path::Path,
        folder_id: i32,
    ) -> Result<Session, String> {
        let agent_type = config.agent_type;
        let settings = settings_of(row);
        workdir::sync_bot_skill(
            workdir,
            agent_type,
            settings.skill_enabled,
            row.kind == BotKind::Worker,
            self.prefs().await.cards,
            &skill_switches(row),
        );
        let instance = on.instance;
        if segment_source(&seg, agent_type) != instance {
            svc::set_segment_source(&self.db.conn, seg.id, &instance)
                .await
                .map_err(|e| e.to_string())?;
        }
        let launch = crate::commands::acp::resolve_for_spawn(
            &self.db,
            &instance,
            None,
            &self.data_dir,
        )
        .await
        .map_err(|e| e.to_string())?;
        crate::commands::acp::verify_agent_installed(agent_type)
            .await
            .map_err(|e| e.to_string())?;
        let outcome = self
            .manager
            .spawn_personal_agent(
                crate::acp::ext_launch::LaunchPurpose::Session,
                instance.clone(),
                Some(workdir.to_string_lossy().to_string()),
                None,
                launch,
                OWNER_LABEL.to_string(),
                self.emitter.clone(),
                config.agent_options.mode_id.clone(),
                config.agent_options.config_values.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let conn_id = outcome.connection_id;
        let title = format!("Personal agent · {}", seg.seq);
        // A new conversation for extensions too (`conversation.created`, from
        // the assistant), on the segment's source: its session is resumed
        // there.
        let conversation = crate::commands::conversation_ops::create_personal_conversation_core(
            &self.db.conn,
            folder_id,
            agent_type,
            Some(&instance),
            Some(title),
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ =
            crate::db::service::conversation_service::lock_title(&self.db.conn, conversation.id).await;
        let _ = crate::db::service::conversation_source_service::set_reason(
            &self.db.conn,
            conversation.id,
            Some(&on.reason),
        )
        .await;
        let _ = svc::set_segment_session(&self.db.conn, seg.id, Some(conversation.id), None).await;
        {
            let mut st = self.state.lock().await;
            st.connection_id = Some(conn_id.clone());
            st.connection_segment = Some(seg.id);
            st.connection_options = Some((conn_id.clone(), config.agent_options.clone()));
        }
        let seg = svc::get_segment(&self.db.conn, seg.id)
            .await
            .map_err(|e| e.to_string())?
            .unwrap_or(seg);
        self.emit(PersonalAgentChange::Status);
        Ok(Session {
            segment: seg,
            conn_id,
            folder_id,
            fresh: true,
            options_wait: false,
        })
    }

    /// Reconnect to the segment's own session. `Err` when the agent no
    /// longer has it — including the case where it quietly started a fresh
    /// session instead, which `spawn` still reports as success.
    async fn resume(
        &self,
        row: &agent_entity::Model,
        seg: &segment_entity::Model,
        session_id: &str,
        workdir: &std::path::Path,
    ) -> Result<String, String> {
        let config = brain_of(row).ok_or("the personal agent's agent is not readable")?;
        let agent_type = AgentType::from_wire(&seg.agent_type).unwrap_or(config.agent_type);
        // Its skill as this codeg writes it, before the first delivery after
        // a restart (an update) tells it whether it changed — as the
        // settings stand now, under the lock their changes take.
        self.resync_skill().await;
        // The segment's own agent, with the brain's current options: a change
        // that applies within a session is meant to survive a reconnect. A
        // segment of another source than the one fixed for the brain since
        // runs on its own snapshot, as one of another agent does.
        let (mode_id, values) = if runs_as(seg, &config) {
            (
                config.agent_options.mode_id.clone(),
                config.agent_options.config_values.clone(),
            )
        } else {
            let snap = serde_json::from_str::<AssistantAgentConfig>(&seg.agent_options).ok();
            (
                snap.as_ref().and_then(|s| s.agent_options.mode_id.clone()),
                snap.map(|s| s.agent_options.config_values).unwrap_or_default(),
            )
        };
        let opened_with = AgentDelegationDefaults {
            mode_id: mode_id.clone(),
            config_values: values.clone(),
        };
        let instance = segment_source(seg, agent_type);
        let launch = crate::commands::acp::resolve_for_spawn(
            &self.db,
            &instance,
            Some(session_id),
            &self.data_dir,
        )
        .await
        .map_err(|e| e.to_string())?;
        crate::commands::acp::verify_agent_installed(agent_type)
            .await
            .map_err(|e| e.to_string())?;
        let outcome = self
            .manager
            .spawn_personal_agent(
                crate::acp::ext_launch::LaunchPurpose::Session,
                instance,
                Some(workdir.to_string_lossy().to_string()),
                Some(session_id.to_string()),
                launch,
                OWNER_LABEL.to_string(),
                self.emitter.clone(),
                mode_id,
                values,
            )
            .await
            .map_err(|e| e.to_string())?;
        let conn_id = outcome.connection_id;
        let held = match self.manager.get_state(&conn_id).await {
            Some(state) => state.read().await.external_id.clone(),
            None => return Err("the session ended while resuming".into()),
        };
        if held.as_deref() != Some(session_id) {
            let _ = self.manager.disconnect(&conn_id).await;
            return Err(format!(
                "the agent did not resume session {session_id} (holds {held:?})"
            ));
        }
        let mut st = self.state.lock().await;
        st.connection_id = Some(conn_id.clone());
        st.connection_segment = Some(seg.id);
        st.connection_options = Some((conn_id.clone(), opened_with));
        Ok(conn_id)
    }

    /// The command that compacts this session's agent; `None` when none is
    /// known (it is never compacted then).
    async fn compact_command(
        &self,
        row: &agent_entity::Model,
        session: &Session,
    ) -> Result<Option<String>, String> {
        let config = brain_of(row).ok_or("the personal agent's agent is not readable")?;
        let agent_type = AgentType::from_wire(&session.segment.agent_type).unwrap_or(config.agent_type);
        let settings = settings_of(row);
        let advertised = match self.manager.get_state(&session.conn_id).await {
            Some(state) => state.read().await.available_commands.clone(),
            None => Vec::new(),
        };
        Ok(compact::resolve_compact_command(
            settings.compact_command_for(agent_type),
            agent_type,
            &advertised,
        ))
    }

    /// Notes before compacting (7.7): an internal turn, ahead of the
    /// compaction `then` is — the assistant appends the day's points so far
    /// to its log, and says nothing. No reply row: the owner sees no turn
    /// in the conversation, only that it is busy. A message of the owner's
    /// cuts it short (4.7) and goes first; codeg stops it after
    /// [`FLUSH_LIMIT`]. Otherwise, however it ends, the compaction follows.
    /// False when it could not be sent: compact at once.
    async fn start_flush(self: &Arc<Self>, session: &Session, then: CompactInitiator) -> bool {
        let prefs = self.prefs().await;
        let tz = super::clock::zone_of(&prefs.time_zone);
        let day = super::brief::day_key(super::clock::now(), tz);
        let text = format!(
            "{}\n\n{}",
            self.now_line(None, "your context is about to be compacted")
                .await,
            cards::flush_text(&day, super::routines::SILENT)
        );
        let reading = self
            .context_reading(&session.conn_id, session.segment.conversation_id)
            .await;
        let Ok(batch) = svc::create_batch_with(
            &self.db.conn,
            self.bot().await,
            session.segment.id,
            BatchKind::Delivery,
            Some(serde_json::json!({
                "flush": true,
                "then": then,
                "day": day,
                "usage_before": reading.map(|r| r.percent),
            })),
            Some(BatchTrigger::Flush),
        )
        .await
        else {
            return false;
        };
        let start_seq = self.current_seq(&session.conn_id).await;
        // Registered before the send, for the reason `start_compaction` gives.
        {
            let mut st = self.state.lock().await;
            st.turn = Some(ActiveTurn {
                batch_id: batch.id,
                segment_id: session.segment.id,
                kind: BatchKind::Delivery,
                conn_id: session.conn_id.clone(),
                start_seq,
                started_at: Utc::now(),
                owner_row_ids: Vec::new(),
                compaction: None,
                carried: Carried::default(),
                team_digest: None,
                overflow: false,
                error: None,
                usage_after: None,
                compaction_reported: None,
                agent_compacted: false,
                reply_row_id: None,
                reply_token: None,
                auto_quote: None,
                covers_from: Covers::default(),
                waited: Vec::new(),
                owner_writes: 0,
                steers: Steers::default(),
                ledger_scope: vec![batch.id],
                preempted: false,
                moved: false,
                flush: Some(FlushRun {
                    then,
                    timed_out: false,
                }),
                internal: None,
            });
            // Taken once per compaction, however it ends.
            st.flushed = Some(session.segment.id);
            st.flush_outcome = None;
            st.last_error = None;
        }
        self.end_face_flash().await;
        let sent = self
            .manager
            .send_personal_agent_prompt(
                &self.db,
                &session.conn_id,
                vec![PromptInputBlock::Text { text }],
                Some(session.folder_id),
                session.segment.conversation_id,
                None,
            )
            .await
            .and_then(crate::acp::types::PromptSendOutcome::into_result);
        if let Err(e) = sent {
            self.clear_turn(batch.id).await;
            let _ = svc::finish_batch(
                &self.db.conn,
                batch.id,
                BatchStatus::Failed,
                None,
                Some(e.to_string()),
                None,
            )
            .await;
            self.state.lock().await.flush_outcome = Some("failed");
            return false;
        }
        let limit = self.state.lock().await.flush_limit.unwrap_or(FLUSH_LIMIT);
        let me = Arc::clone(self);
        let batch_id = batch.id;
        tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            me.flush_overdue(batch_id).await;
        });
        self.emit(PersonalAgentChange::Status);
        true
    }

    /// The notes of `batch_id` ran past their time: stopped, and the
    /// compaction goes on.
    async fn flush_overdue(&self, batch_id: i32) {
        let conn = {
            let mut st = self.state.lock().await;
            match st.turn.as_mut() {
                Some(t) if t.batch_id == batch_id => match t.flush.as_mut() {
                    Some(f) => {
                        f.timed_out = true;
                        t.conn_id.clone()
                    }
                    None => return,
                },
                _ => return,
            }
        };
        tracing::info!(target: "codeg_lib::personal_agent::engine", "[personal_agent] the notes before compacting ran too long: stopped");
        if let Err(e) = self.manager.cancel(&self.db.conn, &conn).await {
            tracing::info!(target: "codeg_lib::personal_agent::engine", "[personal_agent] could not stop the notes: {e}");
        }
    }

    /// The notes before a compaction ended (7.7): recorded, committed — a
    /// memory card when they changed memory — and the compaction is next.
    /// The owner stopping them stops the compaction too; the owner writing
    /// meanwhile has their message go first, uncompacted, and the notes are
    /// taken again before the next compaction.
    async fn finish_flush(&self, turn: ActiveTurn, end: TurnEnd) {
        let Some(run) = turn.flush else {
            return;
        };
        let stop = match &end {
            TurnEnd::Completed(stop) => stop.clone(),
            TurnEnd::Lost(_) => None,
        };
        let canceled = matches!(stop.as_deref(), Some("cancelled" | "canceled"));
        let (status, outcome) = match &end {
            TurnEnd::Lost(_) => (BatchStatus::Interrupted, "failed"),
            _ if turn.overflow => (BatchStatus::Interrupted, "failed"),
            _ if canceled && turn.preempted => (BatchStatus::Canceled, "preempted"),
            _ if canceled && run.timed_out => (BatchStatus::Canceled, "timeout"),
            _ if canceled => (BatchStatus::Canceled, "stopped"),
            _ if stop.as_deref() == Some("rejected") => (BatchStatus::Failed, "failed"),
            _ => (BatchStatus::Completed, "ok"),
        };
        let error = match &end {
            TurnEnd::Lost(why) => Some(why.clone()),
            TurnEnd::Completed(_) => turn.error.clone(),
        };
        let _ = svc::finish_batch(
            &self.db.conn,
            turn.batch_id,
            status,
            stop,
            error,
            Some(serde_json::json!({ "flush": true, "then": run.then, "outcome": outcome })),
        )
        .await;
        if turn.overflow {
            self.on_overflow(turn.segment_id).await;
        }
        self.after_turn_bookkeeping(&turn).await;
        let mut st = self.state.lock().await;
        st.flush_outcome = Some(outcome);
        match (run.then, outcome) {
            // The owner wrote (4.7): their message goes next, uncompacted —
            // the notes were not taken, so they are asked for again before
            // the next compaction.
            (_, "preempted") => {
                st.skip_compaction_once = true;
                st.flushed = None;
                st.flush_outcome = None;
            }
            // The owner stopped it: no compaction now — theirs, nor codeg's
            // before the batch waiting, as stopping a compaction does.
            (_, "stopped") => st.skip_compaction_once = true,
            (CompactInitiator::Owner, _) => st.owner_compact = true,
            _ => {}
        }
    }

    /// Send the compact command, when there is one. Never fails the delivery
    /// it precedes: a compaction that cannot start says so and lets it go.
    async fn start_compaction(
        &self,
        row: &agent_entity::Model,
        session: &Session,
        initiator: CompactInitiator,
        before: Option<UsageReading>,
        forced: bool,
    ) -> Result<CompactionStart, String> {
        let Some(command) = self.compact_command(row, session).await? else {
            return Ok(CompactionStart::NoCommand);
        };
        // The notes taken for it, if any (7.7).
        let notes = {
            let mut st = self.state.lock().await;
            st.flushed = None;
            st.flush_outcome.take()
        };
        let batch = svc::create_batch(
            &self.db.conn,
            self.bot().await,
            session.segment.id,
            BatchKind::Compaction,
            Some(serde_json::json!({
                "command": command,
                "initiator": initiator,
                "forced": forced,
                "notes": notes,
                "before": before.map(|b| serde_json::json!({
                    "percent": b.percent, "used": b.used, "size": b.size, "source": b.source,
                })),
            })),
        )
        .await
        .map_err(|e| e.to_string())?;
        // Registered BEFORE the send: the agent can answer the instant the
        // prompt is enqueued, and a completion arriving with no turn on record
        // would be dropped as a stranger's.
        let start_seq = self.current_seq(&session.conn_id).await;
        {
            let mut st = self.state.lock().await;
            st.turn = Some(ActiveTurn {
                batch_id: batch.id,
                segment_id: session.segment.id,
                kind: BatchKind::Compaction,
                conn_id: session.conn_id.clone(),
                start_seq,
                started_at: Utc::now(),
                owner_row_ids: Vec::new(),
                compaction: Some(CompactionRun {
                    initiator,
                    command: command.clone(),
                    before,
                    forced,
                    notes,
                }),
                carried: Carried::default(),
                team_digest: None,
                overflow: false,
                error: None,
                usage_after: None,
                compaction_reported: None,
                agent_compacted: false,
                reply_row_id: None,
                reply_token: None,
                auto_quote: None,
                covers_from: Covers::default(),
                waited: Vec::new(),
                owner_writes: 0,
                steers: Steers::default(),
                ledger_scope: Vec::new(),
                preempted: false,
                moved: false,
                flush: None,
                internal: None,
            });
            st.last_check = Some(CompactCheck {
                at: Utc::now(),
                outcome: "compacted",
                percent: before.map(|b| b.percent),
            });
        }
        self.end_face_flash().await;
        let sent = self
            .manager
            .send_prompt_linked_with_message_id(
                &self.db,
                &session.conn_id,
                // The bare command, nothing appended: a trailing frame turns
                // some agents' command into a command with arguments, and
                // others' into plain prose.
                vec![PromptInputBlock::Text {
                    text: command.clone(),
                }],
                Some(session.folder_id),
                session.segment.conversation_id,
                None,
                crate::acp::prompt_admission::PromptSource::assistant(),
            )
            .await
            .and_then(crate::acp::types::PromptSendOutcome::into_result);
        if let Err(e) = sent {
            self.clear_turn(batch.id).await;
            let _ = svc::finish_batch(
                &self.db.conn,
                batch.id,
                BatchStatus::Failed,
                None,
                Some(e.to_string()),
                None,
            )
            .await;
            self.marker(
                Some(session.segment.id),
                "compaction",
                "The compaction could not be sent.",
                serde_json::json!({
                    "initiator": initiator,
                    "status": "failed",
                    "command": command,
                    "error": e.to_string(),
                }),
            )
            .await;
            self.state.lock().await.skip_compaction_once = true;
            return Err(format!("compaction not sent: {e}"));
        }
        self.emit(PersonalAgentChange::Status);
        Ok(CompactionStart::Started)
    }

    /// Forget the turn of `batch_id` (its prompt never went out).
    async fn clear_turn(&self, batch_id: i32) {
        let mut st = self.state.lock().await;
        if st.turn.as_ref().is_some_and(|t| t.batch_id == batch_id) {
            st.turn = None;
        }
    }

    pub(super) async fn current_seq(&self, conn_id: &str) -> u64 {
        match self.manager.get_state(conn_id).await {
            Some(state) => state.read().await.event_seq,
            None => 0,
        }
    }

    /// The events block's lines. Several updates of the same dispatch since
    /// the last delivery: only the newest is news — the older ones still
    /// ride in the batch (and are settled with it), they just are not
    /// repeated. Each carries the agent's plan for when the work is done as
    /// it stands on the dispatch's entry now: the agent may have changed it
    /// since the event was written.
    pub(super) async fn event_lines(
        &self,
        events: &[crate::db::entities::personal_agent_event::Model],
    ) -> Vec<cards::EventLine> {
        let newest: HashMap<&str, i32> = events
            .iter()
            .filter_map(|e| e.coalesce_key.as_deref().map(|k| (k, e.id)))
            .fold(HashMap::new(), |mut m, (k, id)| {
                let slot = m.entry(k).or_insert(id);
                *slot = (*slot).max(id);
                m
            });
        // Each line is numbered with its result card: the agent quotes it by
        // that number, the way the owner's messages are numbered.
        let cards: HashMap<i32, i32> = svc::result_rows_of_events(
            &self.db.conn,
            &events.iter().map(|e| e.id).collect::<Vec<_>>(),
        )
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| Some((r.event_id?, r.id)))
        .collect();
        let mut lines = Vec::new();
        for e in events.iter().filter(|e| match e.coalesce_key.as_deref() {
            Some(k) => newest.get(k) == Some(&e.id),
            None => true,
        }) {
            let payload = e
                .payload
                .as_deref()
                .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok());
            let item = match payload
                .as_ref()
                .and_then(|p| p.get("dispatch_id"))
                .and_then(|v| v.as_i64())
                .and_then(|id| i32::try_from(id).ok())
            {
                Some(id) => svc::item_of_dispatch(&self.db.conn, id).await.ok().flatten(),
                None => None,
            };
            let on_done = match item {
                Some(item) => item.on_done,
                None => payload
                    .as_ref()
                    .and_then(|p| p.get("on_done").and_then(|v| v.as_str()).map(str::to_string)),
            };
            lines.push(cards::EventLine {
                row_id: cards.get(&e.id).copied(),
                summary: e.summary.clone(),
                on_done,
            });
        }
        lines
    }

    /// The note for events an interrupted turn had already been handed: say
    /// so, and list what that turn dispatched, so it is not done twice.
    pub(super) async fn interrupted_note(
        &self,
        events: &[crate::db::entities::personal_agent_event::Model],
        resent_from: &[i32],
    ) -> Option<String> {
        // An event with a batch behind it was handed out before: that turn
        // failed (`requeues` counted) or gave way to the owner's message.
        if !events.iter().any(|e| e.requeued_from.is_some()) && resent_from.is_empty() {
            return None;
        }
        let mut batches: Vec<i32> = events
            .iter()
            .filter_map(|e| e.requeued_from)
            .chain(resent_from.iter().copied())
            .collect();
        batches.sort_unstable();
        batches.dedup();
        let mut dispatched = Vec::new();
        // Every turn behind it gave way to the owner's message — none
        // failed, and no message of the owner's is sent again: what it was
        // handling is to be carried on.
        let mut gave_way = resent_from.is_empty();
        for b in &batches {
            for d in svc::dispatches_of_batch(&self.db.conn, *b).await.unwrap_or_default() {
                dispatched.push(format!("d{} \"{}\" ({:?}, {:?})", d.id, d.title, d.mode, d.state));
            }
            if gave_way && !self.gave_way(*b).await {
                gave_way = false;
            }
        }
        Some(cards::interrupted_note(&dispatched, gave_way))
    }

    /// How many of `events` were put back by a turn that gave way to the
    /// owner's message: none, some (the rest came in since, or were put
    /// back by a turn that failed), or all. Counted as the delivery shows
    /// them: updates under one `coalesce_key` are one line (the newest,
    /// [`Self::event_lines`]), which that turn was handling when any of
    /// them was put back by it.
    pub(super) async fn yielded(
        &self,
        events: &[crate::db::entities::personal_agent_event::Model],
    ) -> cards::Yielded {
        let mut verdicts: Vec<(i32, bool)> = Vec::new();
        // Each shown line, and whether that turn was handling it.
        let mut lines: Vec<(Option<&str>, bool)> = Vec::new();
        for e in events {
            let gave_way = match e.requeued_from {
                Some(b) => match verdicts.iter().find(|(seen, _)| *seen == b) {
                    Some((_, v)) => *v,
                    None => {
                        let v = self.gave_way(b).await;
                        verdicts.push((b, v));
                        v
                    }
                },
                None => false,
            };
            let key = e.coalesce_key.as_deref();
            match lines.iter_mut().find(|(k, _)| key.is_some() && *k == key) {
                Some((_, line)) => *line |= gave_way,
                None => lines.push((key, gave_way)),
            }
        }
        let any = lines.iter().any(|(_, v)| *v);
        let all = !lines.is_empty() && lines.iter().all(|(_, v)| *v);
        match (any, all) {
            (false, _) => cards::Yielded::No,
            (true, false) => cards::Yielded::Partly,
            (true, true) => cards::Yielded::All,
        }
    }

    /// Whether batch `b` ended by giving way to the owner's message.
    async fn gave_way(&self, b: i32) -> bool {
        self.ended_for(b, "preempted").await
    }

    /// Whether batch `b` ended for `why`.
    async fn ended_for(&self, b: i32, why: &str) -> bool {
        svc::get_batch(&self.db.conn, b)
            .await
            .ok()
            .flatten()
            .and_then(|batch| svc::batch_why(&batch))
            .as_deref()
            == Some(why)
    }

    /// The batches whose ledger a delivery re-delivering `direct` inherits:
    /// those, and what each of them re-delivered, all the way back.
    async fn ledger_ancestry(&self, direct: &[i32]) -> Vec<i32> {
        /// Enough for any chain of resends a person makes; a bound all the
        /// same.
        const MAX: usize = 64;
        let mut seen: Vec<i32> = Vec::new();
        let mut queue: std::collections::VecDeque<i32> = direct.iter().copied().collect();
        while let Some(b) = queue.pop_front() {
            if seen.contains(&b) {
                continue;
            }
            if seen.len() >= MAX {
                break;
            }
            seen.push(b);
            let earlier = svc::get_batch(&self.db.conn, b)
                .await
                .ok()
                .flatten()
                .and_then(|batch| batch.detail)
                .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
                .and_then(|d| d.get("ledger_from").cloned())
                .and_then(|v| serde_json::from_value::<Vec<i32>>(v).ok())
                .unwrap_or_default();
            queue.extend(earlier);
        }
        seen.sort_unstable();
        seen
    }

    /// Build and send one delivery.
    async fn deliver(
        &self,
        row: &agent_entity::Model,
        session: &Session,
        owners: Vec<crate::db::entities::personal_agent_timeline::Model>,
        events: Vec<crate::db::entities::personal_agent_event::Model>,
    ) -> Result<(), String> {
        let workdir = self.workdir_of(row);
        let settings = settings_of(row);
        let config = brain_of(row).ok_or("the personal agent's agent is not readable")?;
        let seg_state = SegmentState::parse(&session.segment.state);
        let digest = workdir::persona_digest(&workdir, &row.name);
        let soul = workdir::read_text(&workdir, workdir::SOUL_FILE);
        let rules = workdir::read_text(&workdir, workdir::RULES_FILE);
        // A worker's facts about the owner: the primary's profile.
        let owner = self.owner_profile(row).await;
        let owner_digest = owner.as_deref().map(text_digest);
        // codeg's skill for it as installed now: none when it has none.
        let guide_text = workdir::skill_dir(&workdir, config.agent_type)
            .filter(|_| settings.skill_enabled)
            .map(|dir| workdir::read_text(&dir, workdir::SKILL_FILE))
            .filter(|t| !t.trim().is_empty());
        let guide_digest = guide_text.as_deref().map(text_digest);

        let mut cards_text: Vec<String> = Vec::new();
        let mut carried = Carried::default();
        let mut owner_given = false;
        let items = self.item_lines().await;
        // The team, as this delivery gives it, and what it is to this
        // assistant.
        let members = self.team().await;
        let team_text = super::team::team_text(&members, row.id);
        let team_digest = super::team::team_digest(&members, row.id);
        if seg_state.handoff_pending {
            let card = self
                .handoff_card(
                    row,
                    &config,
                    &session.segment,
                    &items,
                    settings.handoff_budget_chars,
                    &team_text,
                )
                .await;
            let size = card.text.chars().count() as i32;
            let _ = svc::set_segment_handoff_size(&self.db.conn, session.segment.id, size).await;
            let trimmed = card.trimmed;
            self.update_segment_state(session.segment.id, |s| s.handoff_trimmed = trimmed)
                .await;
            cards_text.push(card.text);
            carried.handoff = true;
            owner_given = true;
        } else if seg_state.needs_state_card {
            let user = match owner.as_deref() {
                Some(o) => o.to_string(),
                None => workdir::read_text(&workdir, workdir::USER_FILE),
            };
            let memory = workdir::read_text(&workdir, workdir::MEMORY_FILE);
            let identity = cards::Identity {
                name: &row.name,
                soul: &soul,
                rules: &rules,
                user: &user,
                memory: &memory,
                worker: owner.is_some(),
            };
            cards_text.push(cards::state_card(&identity, &items, &team_text));
            carried.state_card = true;
            owner_given = true;
        } else if seg_state.persona_resend || session.segment.persona_digest.as_deref() != Some(&digest)
        {
            // Changed between turns, not by the agent itself: its own edits
            // are folded into the digest at the end of each of its turns.
            if session.segment.persona_digest.is_some() || seg_state.persona_resend {
                cards_text.push(cards::persona_update(&row.name, &soul, &rules));
                carried.persona = true;
            }
        }
        // codeg's skill changed since the agent read it (codeg was updated):
        // it is told what changed. A new session starts from it as it is; a
        // compacted one keeps what it knew, so it is told too.
        let guide_given = carried.handoff;
        let guide_told = !guide_given
            && guide_digest.is_some()
            && seg_state.guide_digest != guide_digest;
        if guide_told {
            // What changed since the one it was given, when that is kept.
            let changes = seg_state
                .guide_digest
                .as_deref()
                .and_then(|given| {
                    workdir::given_guide(&self.data_dir, row.id)
                        .filter(|old| text_digest(old) == given)
                })
                .zip(guide_text.as_deref())
                .and_then(|(old, new)| cards::guide_changes(&old, new));
            cards_text.push(cards::guide_update(changes.as_deref()));
        }
        // The team changed since this session was last given it: the list
        // anew, whole. (A handoff and a state card carry it.)
        let team_given = carried.handoff
            || carried.state_card
            || session.segment.team_digest.as_deref() != Some(team_digest.as_str());
        if team_given && !carried.handoff && !carried.state_card {
            cards_text.push(super::team::team_update(&team_text));
        }
        // The primary changed the owner's profile since this worker last got
        // it: the new one, whole.
        if let (Some(o), false) = (owner.as_deref(), owner_given) {
            if seg_state.owner_digest.as_deref() != owner_digest.as_deref() {
                cards_text.push(cards::owner_update(o));
                owner_given = true;
            }
        }
        // The owner's preferences: whole with a handoff or a state card;
        // otherwise, when they changed since the agent was last given them,
        // what changed and the whole set anew (13.2).
        let prefs_now = self.prefs().await;
        let worker_bot = row.kind == BotKind::Worker;
        let mut prefs_handed = false;
        if carried.handoff || carried.state_card {
            cards_text.push(crate::models::personal_agent_prefs::prefs_block(&prefs_now, worker_bot));
            prefs_handed = true;
        } else if seg_state.prefs_given.as_ref() != Some(&prefs_now)
            || seg_state
                .prefs_believed
                .as_ref()
                .is_some_and(|b| *b != prefs_now)
        {
            use crate::models::personal_agent_prefs as p;
            match &seg_state.prefs_given {
                Some(old) => {
                    let mut changes = p::prefs_changes(old, &prefs_now);
                    // What it changed itself and the owner put back since.
                    if let Some(believed) = &seg_state.prefs_believed {
                        for c in p::prefs_changes(believed, &prefs_now) {
                            if !changes.contains(&c) {
                                changes.push(c);
                            }
                        }
                    }
                    if !changes.is_empty() {
                        cards_text.push(p::prefs_update_card(&changes, &prefs_now, worker_bot));
                    }
                }
                // A segment from before codeg passed them on.
                None => cards_text.push(format!(
                    "<codeg-context kind=\"prefs\">\n{}\n</codeg-context>",
                    p::prefs_block(&prefs_now, worker_bot)
                )),
            }
            prefs_handed = true;
        }
        // What this delivery re-delivers: events an interrupted turn had
        // been handed, messages the owner sent again after one, or that a
        // turn had when the assistant was moved. Their batches' ledger
        // entries count as this one's.
        let mut resent_from_batches = Vec::new();
        for o in &owners {
            if let Some(b) = o.batch_id {
                if self.ended_for(b, "switch").await {
                    resent_from_batches.push(b);
                }
            }
            let from = o
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|d| d.get("resent_from").and_then(|v| v.as_i64()))
                .and_then(|id| i32::try_from(id).ok());
            if let Some(from) = from {
                if let Ok(Some(old)) = svc::get_row(&self.db.conn, from).await {
                    if let Some(b) = old.batch_id {
                        resent_from_batches.push(b);
                    }
                }
            }
        }
        if let Some(note) = self.interrupted_note(&events, &resent_from_batches).await {
            cards_text.push(note);
        }
        // Inputs of more than one source: each action says which it is for.
        {
            let mut inputs = Vec::new();
            for o in &owners {
                inputs.push(self.owner_input(o.id).await);
            }
            for e in &events {
                if let Some(i) = self.event_input(e).await {
                    inputs.push(i);
                }
            }
            if let Some(note) = Self::sources_note(&inputs) {
                cards_text.push(note);
            }
        }
        // Other assistants' messages read as theirs, apart from the news of
        // dispatched work.
        let messages = self.messages_of(&events).await;
        let news: Vec<_> = events
            .iter()
            .filter(|e| {
                e.kind != msvc::MESSAGE_EVENT
                    && e.kind != svc::ASK_EVENT
                    && e.kind != super::acceptance::ACCEPT_EVENT
                    && !super::bots::is_intro_event(e)
                    && !super::brief::is_solo_event(e)
            })
            .cloned()
            .collect();
        // A new assistant's introduction (§1.3): what it was made on, and
        // what to do — after the owner's messages, which come first.
        let mut asks = Vec::new();
        for e in events.iter().filter(|e| super::bots::is_intro_event(e)) {
            asks.push(self.intro_block(e).await);
        }
        // The executors' questions and plan approvals, each in full (7.3.1).
        for e in events.iter().filter(|e| e.kind == svc::ASK_EVENT) {
            asks.push(self.ask_block(e).await);
        }
        // The rounds of acceptance to conclude, each with its materials (7.5).
        let mut check_rows = Vec::new();
        for e in events
            .iter()
            .filter(|e| e.kind == super::acceptance::ACCEPT_EVENT)
        {
            let (block, check_row) = self.acceptance_block_with(e).await;
            asks.push(block);
            check_rows.extend(check_row);
        }
        // The morning brief or the wrap-up: its materials, and what to
        // write (6.4, 6.5).
        for e in events.iter().filter(|e| super::brief::is_brief_event(e)) {
            asks.push(self.brief_block(e).await);
        }
        // The nightly tidy-up (7.7), and a look back at work that went well
        // (7.8): the materials, and what to do.
        for e in events.iter().filter(|e| super::tidy::is_tidy_event(e)) {
            asks.push(self.tidy_block(e).await);
        }
        for e in events.iter().filter(|e| super::skills::is_reflect_event(e)) {
            asks.push(self.reflect_block(e).await);
        }
        // What started it — recorded only, for the status, the statistics
        // and the `<codeg-now>` line.
        let trigger = if !owners.is_empty() {
            BatchTrigger::Owner
        } else if !messages.is_empty() {
            BatchTrigger::Message
        } else if events
            .iter()
            .any(|e| e.kind == super::reminders::REMINDER_EVENT)
        {
            BatchTrigger::Reminder
        } else if events
            .iter()
            .any(|e| e.kind == super::routines::ROUTINE_EVENT)
        {
            BatchTrigger::Routine
        } else if events.iter().any(|e| e.kind == super::brief::BRIEF_EVENT) {
            BatchTrigger::Brief
        } else if events.iter().any(|e| e.kind == super::brief::WRAP_EVENT) {
            BatchTrigger::Wrap
        } else if events.iter().any(super::tidy::is_tidy_event) {
            BatchTrigger::Consolidate
        } else if events.iter().any(super::skills::is_reflect_event) {
            BatchTrigger::Reflect
        } else {
            BatchTrigger::Event
        };
        // Every delivery starts with the owner's time now (6.1).
        {
            let before = owners.iter().map(|o| o.id).min();
            let started_by = match trigger {
                BatchTrigger::Owner => "the owner's message",
                BatchTrigger::Message => "another assistant's message",
                BatchTrigger::Reminder => "a matter came due that you are to do",
                BatchTrigger::Routine => "a routine of yours came round",
                BatchTrigger::Brief => "the owner's morning brief is due",
                BatchTrigger::Wrap => "the owner's wrap-up of the day is due",
                BatchTrigger::Consolidate => "it is night: your memory is to be tidied up",
                BatchTrigger::Reflect => {
                    "work you were responsible for went well: a look back at it"
                }
                _ if events.iter().any(super::bots::is_intro_event) => {
                    "you were just made: introduce yourself to the owner"
                }
                _ => "news of work you dispatched or of your matters",
            };
            cards_text.insert(0, self.now_line(before, started_by).await);
        }
        let event_lines = self.event_lines(&news).await;
        let events_text = {
            let parts: Vec<String> = cards::events_block(&event_lines)
                .into_iter()
                .chain(cards::messages_block(&self.message_lines(&messages).await))
                .chain((!asks.is_empty()).then(|| asks.join("\n\n")))
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        };
        let mut owner_lines = Vec::with_capacity(owners.len());
        let me = self.bot().await;
        // The assistants they @-mentioned, by name and number (D8).
        let team = if owners.iter().any(|o| o.body.contains("codeg://bot/")) {
            svc::list_bots(&self.db.conn).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let owner_data: Vec<Option<serde_json::Value>> = owners
            .iter()
            .map(|o| {
                o.data
                    .as_deref()
                    .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            })
            .collect();
        let linked = linked_answers(
            &self.db.conn,
            owners.iter().zip(&owner_data).map(|(o, d)| (o.id, d.as_ref())),
        )
        .await;
        for (o, data) in owners.iter().zip(owner_data) {
            owner_lines.push(OwnerLine {
                id: o.id,
                quote: match o.reply_to {
                    Some(id) => self.quote_excerpt(id).await.map(|text| (id, text)),
                    None => None,
                },
                clicked: super::card_acts::clicked_of(o),
                text: super::messages::owner_text_for_brain(&o.body, &team),
                notes: owner_notes(data.as_ref(), me, o.id, &linked),
            });
        }
        // Events that gave way to the owner's message follow it: the message
        // is what cut in, the events are what it cut into.
        let yielded = self.yielded(&events).await;
        let text = cards::delivery_text(&cards_text, events_text.as_deref(), &owner_lines, yielded);
        // An event alone, no message: the reply answers that event.
        let auto_quote = if owners.is_empty() && messages.is_empty() && event_lines.len() == 1 {
            event_lines[0].row_id
        } else {
            None
        };
        // The cards its reply may report (A1): those the prompt numbered.
        // One that is all it carried is reported by any reply to it.
        let covers_from = Covers {
            rows: event_lines
                .iter()
                .filter_map(|l| l.row_id)
                .chain(check_rows.iter().copied())
                .collect(),
            sole: auto_quote.filter(|_| asks.is_empty()),
        };

        // Attachments ride after the text, in message order.
        let mut blocks = vec![PromptInputBlock::Text { text }];
        for o in &owners {
            if let Some(extra) = o
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|d| d.get("blocks").cloned())
            {
                if let Ok(more) = serde_json::from_value::<Vec<PromptInputBlock>>(extra) {
                    blocks.extend(more);
                }
            }
        }
        // And those of the owner's words other assistants hand on — each
        // once, within a budget: one turn too big to send would be tried
        // again as big, and everything waiting with it.
        let mut budget = super::handoff::budget_after(&blocks).await;
        let mut left_out = 0;
        for m in &messages {
            if let Some((_, more)) = self.message_handoff(m).await {
                left_out += super::handoff::read_along(&mut blocks, more, &mut budget).await;
            }
        }
        // A result no check judges comes with what its work was asked, as
        // of the version it was made on.
        for e in &events {
            if let Some(more) = self.unchecked_result_bundle(e).await {
                left_out += super::handoff::read_along(&mut blocks, more, &mut budget).await;
            }
        }
        if left_out > 0 {
            blocks.push(PromptInputBlock::Text {
                text: format!(
                    "({left_out} attachment(s) of the inputs above are not here: too large to \
                     take along this turn, or their files are gone.)"
                ),
            });
        }

        let reading = self
            .context_reading(&session.conn_id, session.segment.conversation_id)
            .await;
        let direct: Vec<i32> = events
            .iter()
            .filter_map(|e| e.requeued_from)
            .chain(resent_from_batches.iter().copied())
            .collect();
        // What those batches re-delivered in turn counts too: a message
        // resent twice must still find what its first turn made.
        let ledger_from = self.ledger_ancestry(&direct).await;
        let batch = svc::create_batch_with(
            &self.db.conn,
            self.bot().await,
            session.segment.id,
            BatchKind::Delivery,
            Some(serde_json::json!({
                "owner_rows": owners.iter().map(|o| o.id).collect::<Vec<_>>(),
                "events": events.iter().map(|e| e.id).collect::<Vec<_>>(),
                "handoff": carried.handoff,
                "state_card": carried.state_card,
                "persona": carried.persona,
                "usage_before": reading.map(|r| r.percent),
                "ledger_from": ledger_from,
            })),
            Some(trigger),
        )
        .await
        .map_err(|e| e.to_string())?;
        let mut ledger_scope = vec![batch.id];
        ledger_scope.extend(ledger_from.iter().copied());
        let owner_ids: Vec<i32> = owners.iter().map(|o| o.id).collect();
        let event_ids: Vec<i32> = events.iter().map(|e| e.id).collect();
        // The assistant starts on them now: read.
        let moved = svc::move_owner_rows(
            &self.db.conn,
            &owner_ids,
            &[OwnerStatus::Queued],
            OwnerStatus::Delivered,
            Some(batch.id),
            Some(session.segment.id),
            ReadMark::Read,
        )
        .await
        .map_err(|e| e.to_string())?;
        let taken = svc::mark_events_delivered(&self.db.conn, &event_ids, batch.id)
            .await
            .unwrap_or_default();
        // Something read for this delivery was taken back meanwhile (a
        // message its sender stopped): the text says what is no longer
        // this batch's. Nothing went out — undo, and build it again from
        // what is still waiting.
        if event_ids.iter().any(|id| !taken.contains(id)) {
            let _ = svc::move_owner_rows(
                &self.db.conn,
                &owner_ids,
                &[OwnerStatus::Delivered],
                OwnerStatus::Queued,
                None,
                None,
                ReadMark::Unread,
            )
            .await;
            let _ = svc::revert_batch_events(&self.db.conn, batch.id).await;
            let _ = svc::finish_batch(
                &self.db.conn,
                batch.id,
                BatchStatus::Canceled,
                None,
                Some("its inputs changed before it was sent".into()),
                None,
            )
            .await;
            self.pump_again.store(true, Ordering::SeqCst);
            return Ok(());
        }
        let read_cards = svc::set_result_rows_read(&self.db.conn, self.bot().await, &taken, Some(Utc::now()))
            .await
            .unwrap_or_default();
        self.note_routine_batch(&events, batch.id).await;
        self.note_brief_batch(&events, batch.id).await;
        // An internal turn — the nightly tidy-up, a look back at work — has
        // nothing of the owner's to answer, and shows no reply (7.7, 7.8).
        let internal = if owners.is_empty() && messages.is_empty() {
            if let Some(e) = events.iter().find(|e| super::tidy::is_tidy_event(e)) {
                Some(Internal::Tidy {
                    day: super::tidy::day_of_event(e).unwrap_or_default(),
                })
            } else {
                events
                    .iter()
                    .find(|e| super::skills::is_reflect_event(e))
                    .map(|e| Internal::Reflect {
                        origin_row: super::skills::origin_of_event(e),
                    })
            }
        } else {
            None
        };
        // The reply exists from the start: it streams in place and settles
        // in place.
        let started_at = Utc::now();
        let mut reply = NewRow::new(TimelineKind::Reply, "");
        reply.segment_id = Some(session.segment.id);
        reply.batch_id = Some(batch.id);
        // A routine's run, with nothing of the owner's: its reply is the
        // routine's report (6.9).
        // A run the owner started first, should one ride with a run that
        // came round by itself: its report shows even when it found
        // nothing new.
        let routine = if owners.is_empty() && messages.is_empty() {
            let runs: Vec<serde_json::Value> = events
                .iter()
                .filter(|e| e.kind == super::routines::ROUTINE_EVENT)
                .filter_map(|e| e.payload.as_deref())
                .filter_map(|p| serde_json::from_str::<serde_json::Value>(p).ok())
                .collect();
            runs.iter()
                .find(|p| super::routines::owner_started(p["trigger"].as_str().unwrap_or("")))
                .or_else(|| runs.first())
                .map(|p| {
                    serde_json::json!({
                        "id": p["routine_id"],
                        "title": p["title"],
                        "seq": p["seq"],
                        // Whether the owner started it (`trial`, `now`): its
                        // report shows even when it found nothing new.
                        "trigger": p["trigger"],
                    })
                })
        } else {
            None
        };
        // The morning brief or the wrap-up it writes (6.4, 6.5).
        let brief = if owners.is_empty() && messages.is_empty() {
            self.brief_tag(&events).await
        } else {
            None
        };
        reply.data = Some(serde_json::json!({
            "state": "running",
            "started_at": started_at,
            "routine": routine,
            "brief": brief,
        }));
        let reply = if internal.is_some() {
            None
        } else {
            svc::insert_reply_row(&self.db.conn, self.bot().await, reply)
                .await
                .ok()
        };
        let token = format!("pa-{}-{}", batch.id, uuid::Uuid::new_v4().simple());
        let start_seq = self.current_seq(&session.conn_id).await;
        // Registered before the send, for the reason `start_compaction` gives.
        {
            let mut st = self.state.lock().await;
            st.turn = Some(ActiveTurn {
                batch_id: batch.id,
                segment_id: session.segment.id,
                kind: BatchKind::Delivery,
                conn_id: session.conn_id.clone(),
                start_seq,
                started_at,
                owner_row_ids: owner_ids.clone(),
                compaction: None,
                carried,
                team_digest: team_given.then(|| team_digest.clone()),
                overflow: false,
                error: None,
                usage_after: None,
                compaction_reported: None,
                agent_compacted: false,
                reply_row_id: reply.as_ref().map(|r| r.id),
                // An internal turn's too: its tag tells its end from any
                // other's, though no row shows its reply.
                reply_token: (reply.is_some() || internal.is_some()).then(|| token.clone()),
                auto_quote,
                covers_from,
                waited: Vec::new(),
                owner_writes: 0,
                steers: Steers::default(),
                ledger_scope,
                preempted: false,
                moved: false,
                flush: None,
                internal: internal.clone(),
            });
            st.last_error = None;
        }
        self.end_face_flash().await;
        let mut shown: Vec<TimelineRow> = moved.iter().cloned().map(svc::to_row).collect();
        shown.extend(read_cards.into_iter().map(svc::to_row));
        if let Some(r) = reply.as_ref() {
            shown.push(svc::to_row(r.clone()));
        }
        self.emit_rows(shown);
        let sent = self
            .manager
            .send_personal_agent_prompt(
                &self.db,
                &session.conn_id,
                blocks,
                Some(session.folder_id),
                session.segment.conversation_id,
                (reply.is_some() || internal.is_some()).then(|| token.clone()),
            )
            .await
            .and_then(crate::acp::types::PromptSendOutcome::into_result);
        if let Err(e) = sent {
            self.clear_turn(batch.id).await;
            // Nothing reached the agent: everything goes back as it was —
            // unread — and the reply that never started is void.
            let back = svc::move_owner_rows(
                &self.db.conn,
                &owner_ids,
                &[OwnerStatus::Delivered],
                OwnerStatus::Queued,
                None,
                None,
                ReadMark::Unread,
            )
            .await
            .unwrap_or_default();
            let returned = svc::revert_batch_events(&self.db.conn, batch.id)
                .await
                .unwrap_or_default();
            let unread = svc::set_result_rows_read(&self.db.conn, self.bot().await, &returned, None)
                .await
                .unwrap_or_default();
            if let Some(r) = reply.as_ref() {
                self.discard_reply(r.id).await;
            }
            self.emit_rows(unread.into_iter().map(svc::to_row).collect());
            let _ = svc::finish_batch(
                &self.db.conn,
                batch.id,
                BatchStatus::Failed,
                None,
                Some(e.to_string()),
                None,
            )
            .await;
            self.emit_rows(back.into_iter().map(svc::to_row).collect());
            if matches!(e, crate::acp::error::AcpError::ProcessExited | crate::acp::error::AcpError::ConnectionNotFound(_)) {
                self.drop_connection(&session.conn_id).await;
            }
            return Err(format!("delivery not sent: {e}"));
        }
        // The messages it carries are their receiver's now; the owner
        // speaking is progress on every exchange this assistant is in.
        self.messages_taken(&messages, batch.id).await;
        if !owners.is_empty() {
            self.owner_spoke().await;
        }
        // The persona this delivery hands over is what the agent now has.
        if carried.persona || carried.handoff || carried.state_card {
            self.update_segment_state(session.segment.id, |s| s.persona_resend = false)
                .await;
        }
        let _ = svc::set_segment_persona_digest(&self.db.conn, session.segment.id, Some(digest)).await;
        if owner_given {
            self.update_segment_state(session.segment.id, |s| s.owner_digest = owner_digest.clone())
                .await;
        }
        if guide_given || guide_told {
            if let Some(text) = guide_text.as_deref() {
                workdir::keep_given_guide(&self.data_dir, row.id, text);
            }
            self.update_segment_state(session.segment.id, |s| s.guide_digest = guide_digest.clone())
                .await;
        }
        if prefs_handed {
            self.update_segment_state(session.segment.id, |s| {
                s.prefs_given = Some(prefs_now.clone());
                s.prefs_believed = None;
            })
            .await;
        }
        self.emit(PersonalAgentChange::Status);
        Ok(())
    }

    /// For a worker, the owner's profile: the primary assistant's `USER.md`,
    /// the one copy there is. `None` for the primary, which keeps its own.
    pub(super) async fn owner_profile(&self, row: &agent_entity::Model) -> Option<String> {
        if row.kind != BotKind::Worker {
            return None;
        }
        let primary = svc::primary_bot(&self.db.conn).await.ok().flatten();
        Some(match primary {
            Some(p) => workdir::read_text(&workdir::workdir_of_bot(&self.data_dir, &p), workdir::USER_FILE),
            None => String::new(),
        })
    }

    /// A reply whose prompt never reached the agent: kept, void.
    async fn discard_reply(&self, row_id: i32) {
        let data = serde_json::json!({ "state": "discarded", "finished_at": Utc::now() });
        if let Ok(Some(row)) =
            svc::settle_reply_row(&self.db.conn, row_id, String::new(), data, None).await
        {
            self.emit_rows(vec![svc::to_row(row)]);
        }
    }

    /// What a delivery repeats of a quoted row, so the agent knows what is
    /// meant even when it is no longer in its context.
    async fn quote_excerpt(&self, id: i32) -> Option<String> {
        let row = svc::get_row_of(&self.db.conn, self.bot().await, id)
            .await
            .ok()
            .flatten()?;
        if svc::is_unwritten_reply(&row) {
            return None;
        }
        let text = match row.kind {
            TimelineKind::Result => row
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|d| d.get("title").and_then(|t| t.as_str()).map(str::to_string))
                .map(|title| format!("{title}: {}", row.body))
                .unwrap_or(row.body),
            _ => row.body,
        };
        let text = super::spec_text::cards_as_text(&text);
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut excerpt: String = line.chars().take(QUOTE_EXCERPT_CHARS).collect();
        if line.chars().count() > QUOTE_EXCERPT_CHARS {
            excerpt.push('…');
        }
        Some(excerpt)
    }

    /// The open matters, as cards list them.
    pub(super) async fn item_lines(&self) -> Vec<ItemLine> {
        let items = svc::list_items(
            &self.db.conn,
            self.bot().await,
            &[ItemStatus::Open, ItemStatus::Waiting],
            CARD_ITEMS,
        )
        .await
        .unwrap_or_default();
        let mut lines = Vec::with_capacity(items.len());
        let tz = self.owner_tz().await;
        let now = super::clock::now();
        for i in items.into_iter().rev() {
            let dispatch = match i.dispatch_id {
                Some(id) => svc::get_dispatch(&self.db.conn, id)
                    .await
                    .ok()
                    .flatten()
                    .map(|d| (enum_str(&d.mode), enum_str(&d.state))),
                None => None,
            };
            lines.push(ItemLine {
                id: i.id,
                kind: enum_str(&i.kind),
                status: enum_str(&i.status),
                waits_for: i.waits_for.as_ref().map(enum_str),
                time: super::reminders::time_words(&i, tz, now)
                    .or_else(|| super::mentions::Mention::of(&i).map(|m| m.describe(now))),
                summary: i.summary,
                dispatch,
            });
        }
        lines
    }

    async fn handoff_card(
        &self,
        row: &agent_entity::Model,
        config: &AssistantAgentConfig,
        seg: &segment_entity::Model,
        items: &[ItemLine],
        budget: u32,
        team: &str,
    ) -> cards::Card {
        let workdir = &self.workdir_of(row);
        let recent_rows = svc::recent_rows(
            &self.db.conn,
            self.bot().await,
            &[
                TimelineKind::Owner,
                TimelineKind::Reply,
                TimelineKind::Question,
                TimelineKind::Dispatch,
                TimelineKind::Result,
            ],
            HANDOFF_RECENT_ROWS,
        )
        .await
        .unwrap_or_default();
        let recent: Vec<RecentLine> = recent_rows
            .into_iter()
            // The messages this very delivery carries are in it already.
            .filter(|r| !(r.kind == TimelineKind::Owner && r.status == Some(OwnerStatus::Queued)))
            // A reply still being written, or one that never started.
            .filter(|r| !svc::is_unwritten_reply(r))
            .map(|r| RecentLine {
                id: r.id,
                who: match r.kind {
                    TimelineKind::Owner => "Owner",
                    TimelineKind::Reply => "You",
                    _ => "codeg",
                },
                text: match r.kind {
                    TimelineKind::Question => {
                        let answer = r
                            .data
                            .as_deref()
                            .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                            .and_then(|d| d.get("answer").cloned());
                        match answer {
                            Some(a) => format!("You asked: {} — answer: {}", r.body, a),
                            None => format!("You asked: {}", r.body),
                        }
                    }
                    // A card as its words: the JSON lines would fill the
                    // card's budget (9.5).
                    _ => super::spec_text::cards_as_text(&r.body).into_owned(),
                },
            })
            .collect();
        // What it works with when it does a thing itself, in words.
        let own_work = self.work_snapshot().await.ok().map(|w| work_words(&w));
        let previous = svc::list_segments(&self.db.conn, self.bot().await)
            .await
            .unwrap_or_default()
            .into_iter()
            .rfind(|s| s.id < seg.id)
            .and_then(|s| serde_json::from_str::<AssistantAgentConfig>(&s.agent_options).ok())
            .map(|c| c.label_snapshot.agent);
        let soul = workdir::read_text(workdir, workdir::SOUL_FILE);
        let rules = workdir::read_text(workdir, workdir::RULES_FILE);
        let owner = self.owner_profile(row).await;
        let user = match owner.as_deref() {
            Some(o) => o.to_string(),
            None => workdir::read_text(workdir, workdir::USER_FILE),
        };
        let memory = workdir::read_text(workdir, workdir::MEMORY_FILE);
        cards::handoff_card(&cards::HandoffInput {
            segment_seq: seg.seq,
            reason: seg.start_reason,
            previous_agent: previous.as_deref(),
            current_agent: &config.label_snapshot.agent,
            identity: cards::Identity {
                name: &row.name,
                soul: &soul,
                rules: &rules,
                user: &user,
                memory: &memory,
                worker: owner.is_some(),
            },
            items,
            recent: &recent,
            own_work: own_work.as_deref(),
            team,
            budget_chars: budget as usize,
            cards: self.prefs().await.cards,
            skill: settings_of(row).skill_enabled
                && workdir::skill_dir(workdir, config.agent_type).is_some(),
            skills: &super::skills::skills_lines(
                &workdir::process_skills(workdir),
                &workdir::loadable_skills(workdir, &skill_switches(row)),
            ),
        })
    }

    // ── a turn ends ─────────────────────────────────────────────────────────

    async fn finish_turn(&self, end: TurnEnd, seq: Option<u64>, capture: ReplyCapture) {
        let Some(expected) = self.state.lock().await.turn.as_ref().map(|t| t.batch_id) else {
            return;
        };
        // Settling is a delivery's turn too: no delivery starts while a
        // turn's messages and events are still being settled or put back
        // (a message that cut in would otherwise go out without the events
        // it cut into, which arrive a turn late). A pump finding the lock
        // taken runs again when this is done (`nudge` below) — so the lock
        // is let go of BEFORE the nudge, or a pump woken by it would find
        // the lock still taken and nobody to run it again.
        {
            let _settling = self.pump_lock.lock().await;
            let turn = {
                let mut st = self.state.lock().await;
                // Still the turn this end was decided for.
                if st.turn.as_ref().is_none_or(|t| t.batch_id != expected) {
                    return;
                }
                let Some(turn) = st.turn.take() else {
                    return;
                };
                // Fence everything up to here: a second completion of this turn
                // must not settle the next one.
                let mark = seq.unwrap_or(u64::MAX).max(turn.start_seq);
                st.fence.insert(turn.conn_id.clone(), mark);
                turn
            };
            match turn.kind {
                BatchKind::Delivery if turn.flush.is_some() => self.finish_flush(turn, end).await,
                BatchKind::Delivery => self.finish_delivery(turn, end, capture).await,
                BatchKind::Compaction => self.finish_compaction(turn, end).await,
            }
        }
        self.emit(PersonalAgentChange::Status);
        self.nudge();
    }

    async fn finish_delivery(&self, mut turn: ActiveTurn, end: TurnEnd, capture: ReplyCapture) {
        // A message the agent refused is not this turn's to answer.
        let refused = self.take_back_refused(&turn.conn_id, turn.batch_id, &turn.steers.sent).await;
        turn.owner_row_ids.retain(|id| !refused.contains(id));
        // The executors' questions it carried, read before its events are
        // settled or put back (7.3.1).
        let asks = self.asks_of_batch(turn.batch_id).await;
        let (stop, lost) = match &end {
            TurnEnd::Completed(stop) => (stop.clone(), None),
            TurnEnd::Lost(why) => (None, Some(why.clone())),
        };
        // The reply as it was when the end was decided; when that could not
        // be read, what its row last recorded (at most a checkpoint behind).
        let reply_row = match turn.reply_row_id {
            Some(id) => svc::get_row(&self.db.conn, id).await.ok().flatten(),
            None => None,
        };
        let content = match &capture {
            ReplyCapture::Live(snap) => ReplyContent::from_snapshot(snap),
            ReplyCapture::Checkpoint => {
                if turn.reply_token.is_some() {
                    tracing::info!(target: "codeg_lib::personal_agent::engine", 
                        "[personal_agent] the reply of batch {} is settled from its last checkpoint",
                        turn.batch_id
                    );
                }
                ReplyContent::from_checkpoint(reply_row.as_ref().and_then(|r| r.data.as_deref()))
            }
        };
        let has_text = !content.text.trim().is_empty();
        let said_in_full =
            matches!(stop.as_deref(), None | Some("end_turn")) && turn.error.is_none();
        let reply_words = super::reach::reply_glimpse(&content.text);
        // Nothing worth saying, and nothing of the owner's to answer: the
        // reply is not shown (6.9).
        let silent = turn.owner_row_ids.is_empty() && super::routines::is_silent(&content.text);
        let canceled = matches!(stop.as_deref(), Some("cancelled" | "canceled"));
        // It was told to stop for the owner's message and did: not a
        // failure, and not the owner's own stop either — its events ride
        // with that message. A turn that ran to its end before the stop
        // landed finished as any other.
        let preempted = turn.preempted && canceled;
        // Or it was told to stop because the assistant was moved while it
        // waited for a limit: all it carried goes out again there.
        let put_back = preempted || (turn.moved && canceled);
        let rejected = stop.as_deref() == Some("rejected");
        let interrupted = put_back || lost.is_some() || turn.overflow || rejected
            || (turn.error.is_some() && !has_text && !canceled);
        let why = if preempted {
            "preempted"
        } else if put_back {
            "switch"
        } else if turn.overflow {
            "overflow"
        } else if lost.is_some() {
            "connection"
        } else if rejected {
            "rejected"
        } else {
            "error"
        };
        // The face says how it went for a few seconds (10.6): a stop the
        // owner asked for, or one to give way to them, is neither.
        if interrupted && !put_back {
            self.flash_face(crate::models::personal_agent_roster::FaceState::Failed).await;
        } else if !canceled {
            self.flash_face(crate::models::personal_agent_roster::FaceState::Done).await;
        }

        // The reply settles in place: the page saw it stream there. Pushed
        // once more as it stood, then the row with its body.
        // The result cards the reply was recorded to report: those it was
        // handed by `dispatch_wait` are what its events are settled by.
        let mut reported: Vec<i32> = Vec::new();
        if let Some(row) = reply_row {
            if let (ReplyCapture::Live(snap), Some(row_id)) = (&capture, turn.reply_row_id) {
                self.emit(PersonalAgentChange::Reply {
                    row_id,
                    current: snap.current.clone(),
                    texts: snap.texts.clone(),
                    ver: snap.ver,
                });
            }
            reported = self.settle_reply(
                row.id,
                turn.started_at,
                ReplyOutcome {
                    state: if interrupted {
                        "interrupted"
                    } else if canceled {
                        "canceled"
                    } else if silent {
                        "silent"
                    } else {
                        "done"
                    },
                    why: interrupted.then_some(why),
                    stop_reason: stop.clone(),
                    error: if put_back { None } else { turn.error.clone().or(lost.clone()) },
                },
                content,
                turn.auto_quote,
                // Only a reply the agent ended itself, with no error on the
                // way, said what it meant to (a turn cut off at its request
                // or token limit, or refused, may have said only "I'll look").
                // A message the owner steered in is answered too: the card
                // is no longer all it was given — nor is it once
                // `dispatch_wait` handed it another: only its marker says
                // then.
                &if said_in_full {
                    Covers {
                        sole: turn
                            .covers_from
                            .sole
                            .filter(|_| turn.owner_row_ids.is_empty() && turn.waited.is_empty()),
                        rows: turn
                            .covers_from
                            .rows
                            .iter()
                            .chain(&turn.waited)
                            .copied()
                            .collect(),
                    }
                } else {
                    Covers::default()
                },
            )
            .await;
        }
        if let Some(token) = turn.reply_token.as_deref() {
            if let Some(state) = self.manager.get_state(&turn.conn_id).await {
                state.write().await.reply_turns.release(token);
            }
        }

        // A team list it carried and did not see through: what the agent
        // holds of the team is not known now — the next delivery gives it
        // whole, whatever the team is by then.
        // The events this turn took, read before an interruption puts them
        // back: a failure held for it is decided now that the turn is over,
        // however it ended (B6).
        let took: Vec<i32> = svc::events_of_batch(&self.db.conn, turn.batch_id)
            .await
            .map(|es| es.into_iter().map(|e| e.id).collect())
            .unwrap_or_default();
        if let Some(host) = self.host_ref() {
            host.turn_over(&took);
        }
                if turn.team_digest.is_some() && (interrupted || turn.agent_compacted) {
            let _ = svc::set_segment_team_digest(&self.db.conn, turn.segment_id, None).await;
        }
        if interrupted {
            let _ = svc::finish_batch(
                &self.db.conn,
                turn.batch_id,
                BatchStatus::Interrupted,
                stop.clone(),
                turn.error.clone().or(lost.clone()),
                None,
            )
            .await;
            if put_back {
                let _ = svc::set_batch_why(&self.db.conn, turn.batch_id, why).await;
            }
            self.interrupt_delivery(turn.batch_id, Some(turn.segment_id), why).await;
            if turn.overflow {
                self.on_overflow(turn.segment_id).await;
            } else if put_back {
                // Nothing failed: the message that cut in, or what it carried
                // itself, is delivered next.
            } else if let Some(err) = turn.error.as_ref().or(lost.as_ref()) {
                self.marker(
                    Some(turn.segment_id),
                    "turn_failed",
                    format!("The turn failed: {err}"),
                    serde_json::json!({ "error": err }),
                )
                .await;
            }
        } else {
            let _ = svc::finish_batch(
                &self.db.conn,
                turn.batch_id,
                if canceled { BatchStatus::Canceled } else { BatchStatus::Completed },
                stop.clone(),
                turn.error.clone(),
                None,
            )
            .await;
            // A question they answered closes — the assistant read the
            // answer — unless the owner stopped the turn: not known to
            // have, it goes back to them.
            let moved = matter_svc::move_owner_rows_settling(
                &self.db.conn,
                &turn.owner_row_ids,
                &[OwnerStatus::Delivered],
                OwnerStatus::Answered,
                None,
                None,
                ReadMark::Keep,
                if canceled {
                    matter_svc::AnswerMove::Revert
                } else {
                    matter_svc::AnswerMove::Close
                },
                Some(turn.batch_id),
            )
            .await
            .unwrap_or_default();
            self.emit_moved(moved);
            // A new assistant introduced itself: codeg's card of what it
            // should mostly help with follows its words (§1.3) — not after
            // an introduction the owner stopped.
            if !canceled {
                if let Ok(events) = svc::events_of_batch(&self.db.conn, turn.batch_id).await {
                    for e in events.iter().filter(|e| super::bots::is_intro_event(e)) {
                        self.raise_intro_card(e).await;
                    }
                }
            }
            let _ = svc::finish_batch_events(&self.db.conn, turn.batch_id).await;
            // News `dispatch_wait` handed the turn, which its reply said in
            // full it reported: settled with this turn, not delivered again.
            // Anything else it was handed goes out as ever.
            if !canceled {
                self.settle_waited(&turn, &reported).await;
            }
            self.messages_handled(turn.batch_id).await;
            // It answered what the owner asked: they hear of it (1.13).
            if !canceled && !turn.owner_row_ids.is_empty() {
                if let Some(host) = self.host_ref() {
                    let bot = self.bot().await;
                    host.tell(super::reach::News {
                        key: format!("reply:{bot}:{}", turn.batch_id),
                        bot_id: bot,
                        kind: "reply",
                        what: super::reach::What::Reply {
                            text: reply_words.clone(),
                        },
                        link: Some(super::reach::NotifyLink::Bot {
                            bot_id: bot,
                            row_id: turn.reply_row_id,
                        }),
                        need: None,
                    })
                    .await;
                }
            }
            if canceled {
                self.marker(
                    Some(turn.segment_id),
                    "turn_canceled",
                    "The turn was canceled.",
                    serde_json::json!({}),
                )
                .await;
            }
            // What this delivery handed over is now the agent's — unless the
            // agent compacted it away again during the turn, which owes the
            // state card anew.
            let carried = turn.carried;
            let kept = !turn.agent_compacted;
            // The team list it carried is the session's now (kept, as the
            // cards it rode with are).
            if let (Some(d), true) = (turn.team_digest.clone(), kept) {
                let _ = svc::set_segment_team_digest(&self.db.conn, turn.segment_id, Some(d)).await;
            }
            self.update_segment_state(turn.segment_id, |s| {
                if carried.handoff {
                    s.handoff_pending = false;
                }
                if (carried.state_card || carried.handoff) && kept {
                    s.needs_state_card = false;
                }
                // A turn that came back whole after the forced compaction:
                // the overflow is behind us.
                s.overflow_compacted = false;
            })
            .await;
        }
        // An executor's question this turn carried and did not answer is
        // the owner's now (7.3.1) — unless the turn gave way to the owner's
        // message, and its events ride with that one, or they go out again
        // where the assistant was moved.
        if !put_back {
            self.forward_unanswered(&asks, interrupted).await;
        }
        // The routine runs it carried come to what it came to (6.9).
        self.settle_routine_batch(
            turn.batch_id,
            interrupted,
            canceled,
            silent && !interrupted && !canceled,
            turn.reply_row_id,
            reply_words.clone(),
        )
        .await;
        // The brief or wrap-up it wrote is the owner's to have (6.4).
        self.settle_brief_batch(turn.batch_id, interrupted, canceled, turn.reply_row_id)
            .await;
        // A plan's step it was woken for is stuck once its turn is over,
        // unless the turn picked it up (7.6).
        self.plans_after_turn(turn.batch_id).await;
        self.after_turn_bookkeeping(&turn).await;
    }

    /// A delivery overflowed the context. Compact before the next one,
    /// whatever the reading says — unless that already happened once, in
    /// which case compaction cannot fix it and a new segment starts.
    async fn on_overflow(&self, segment_id: i32) {
        let Ok(Some(seg)) = svc::get_segment(&self.db.conn, segment_id).await else {
            return;
        };
        let state = SegmentState::parse(&seg.state);
        if state.overflow_compacted {
            let _ = svc::set_pending_reason(&self.db.conn, segment_id, Some(SegmentReason::Overflow)).await;
            self.marker(
                Some(segment_id),
                "overflow",
                "The context overflowed again after compacting: a new session starts.",
                serde_json::json!({ "action": "new_segment" }),
            )
            .await;
        } else {
            self.update_segment_state(segment_id, |s| s.force_compact = true).await;
            self.marker(
                Some(segment_id),
                "overflow",
                "The context overflowed: compacting before the next message.",
                serde_json::json!({ "action": "compact" }),
            )
            .await;
        }
    }

    /// After every delivery: commit the working directory, fold the agent's
    /// own edits of the persona into the digest, record the session id, and
    /// judge the last auto-compaction by this turn's reading.
    async fn after_turn_bookkeeping(&self, turn: &ActiveTurn) {
        let Some(row) = self.agent_row().await else {
            return;
        };
        let workdir = self.workdir_of(&row);
        let digest = workdir::persona_digest(&workdir, &row.name);
        let _ = svc::set_segment_persona_digest(&self.db.conn, turn.segment_id, Some(digest)).await;
        let seg = svc::get_segment(&self.db.conn, turn.segment_id).await.ok().flatten();
        if let Some(seg) = seg.as_ref() {
            if seg.agent_session_id.is_none() {
                let held = match self.manager.get_state(&turn.conn_id).await {
                    Some(state) => state.read().await.external_id.clone(),
                    None => None,
                };
                if held.is_some() {
                    let _ = svc::set_segment_session(&self.db.conn, seg.id, None, held).await;
                }
            }
            let settings = settings_of(&row);
            let reading = self.context_reading(&turn.conn_id, seg.conversation_id).await;
            // Read and written in one hold: what changed in the state
            // meanwhile stays.
            let mut paused = false;
            self.update_segment_state(seg.id, |state| {
                paused = state
                    .streaks
                    .after_turn(settings.auto_compact_percent, reading.map(|r| r.percent));
            })
            .await;
            if paused {
                let _ = svc::set_segment_paused(&self.db.conn, seg.id, true).await;
                self.marker(
                    Some(seg.id),
                    "compaction_paused",
                    "Compaction did not bring the context below the threshold twice in a row: \
                     auto-compaction is paused for this session.",
                    serde_json::json!({ "why": "ineffective" }),
                )
                .await;
            }
            // Committed here, as the turn settles: the commit is this turn's
            // alone, and its memory card says what of it was memory (7.7) —
            // a tidy-up's card, for the nightly tidy-up — and a card for
            // each process skill it wrote or changed (7.8).
            let message = match &turn.internal {
                Some(Internal::Tidy { day }) => format!("personal agent: tidy {day}"),
                Some(Internal::Reflect {
                    origin_row: Some(row),
                }) => format!("personal agent: look back at request #{row}"),
                _ => format!("personal agent: session {} turn {}", seg.seq, turn.batch_id),
            };
            // What the owner sees first (7.7, 7.8): with "show me first", a
            // tidy-up's memory files and any turn's process skills are set
            // aside in the same hold of the lock as the commit, nothing
            // between — and so is an internal turn the owner switched off
            // while it ran: kept, not taken in.
            let mode = self.prefs().await.tidy;
            let first =
                mode == TidyMode::Draft || (turn.internal.is_some() && mode == TidyMode::Off);
            let tidy = matches!(turn.internal, Some(Internal::Tidy { .. }));
            let aside_message = match &turn.internal {
                Some(Internal::Tidy { day }) => {
                    format!("personal agent: tidy {day}, kept as a draft")
                }
                _ => "personal agent: process skills, kept as drafts".to_string(),
            };
            let done = workdir::commit_turn(
                &workdir,
                &message,
                |f| first && (tidy || f.kind == "skill"),
                &aside_message,
            )
            .await;
            if let Some(done) = done {
                match &turn.internal {
                    Some(Internal::Tidy { day }) => {
                        self.tidy_card(&workdir, &done, turn.batch_id, seg.id, day)
                            .await;
                    }
                    _ => {
                        self.memory_card(&workdir, &done.rev, turn.batch_id, seg.id)
                            .await;
                    }
                }
                self.skill_cards(&workdir, &done, Some(turn.batch_id), Some(seg.id))
                    .await;
            }
            // Brought in line after every turn, changed skill or not: a skill
            // approved while the turn had it changed loads once the turn's
            // change is gone — set aside, or dropped by the assistant.
            self.resync_skill().await;
        }
    }

    async fn finish_compaction(&self, turn: ActiveTurn, end: TurnEnd) {
        let Some(run) = turn.compaction.clone() else {
            return;
        };
        // The turn ending is not the compaction working. The agent's own
        // report decides when it sent one; without it, an error during the
        // turn or any stop but a normal end means it did not.
        let stop = match &end {
            TurnEnd::Completed(stop) => stop.as_deref(),
            TurnEnd::Lost(_) => None,
        };
        let status = match &end {
            TurnEnd::Lost(_) => "failed",
            TurnEnd::Completed(_) if matches!(stop, Some("cancelled" | "canceled")) => "canceled",
            TurnEnd::Completed(_) => match turn.compaction_reported {
                Some(true) => "ok",
                Some(false) => "failed",
                None if turn.error.is_some() => "failed",
                None if matches!(stop, None | Some("end_turn" | "")) => "ok",
                None => "failed",
            },
        };
        let ok = status == "ok";
        let error = match &end {
            TurnEnd::Lost(why) => Some(why.clone()),
            TurnEnd::Completed(_) if status == "failed" => turn.error.clone().or_else(|| {
                Some(match (turn.compaction_reported, stop) {
                    (Some(false), _) => "the agent reported the compaction failed".to_string(),
                    (_, Some(stop)) => format!("the compaction turn stopped: {stop}"),
                    _ => "the compaction did not complete".to_string(),
                })
            }),
            TurnEnd::Completed(_) => turn.error.clone(),
        };
        let after = turn.usage_after;
        let _ = svc::finish_batch(
            &self.db.conn,
            turn.batch_id,
            match status {
                "ok" => BatchStatus::Completed,
                "canceled" => BatchStatus::Canceled,
                _ => BatchStatus::Failed,
            },
            stop.map(str::to_string),
            error.clone(),
            Some(serde_json::json!({
                "command": run.command,
                "initiator": run.initiator,
                "forced": run.forced,
                "notes": run.notes,
                "status": status,
                "before": run.before.map(|b| b.percent),
                "after": after.map(|a| a.percent),
            })),
        )
        .await;
        if ok {
            let _ = svc::bump_compactions(&self.db.conn, turn.segment_id, run.initiator).await;
        }
        let mut pause = false;
        self.update_segment_state(turn.segment_id, |s| {
            if ok {
                s.needs_state_card = true;
            }
            if run.forced {
                s.force_compact = false;
                if ok {
                    s.overflow_compacted = true;
                }
            }
            if run.initiator == CompactInitiator::Auto && !run.forced {
                pause = s.streaks.after_compaction(ok);
            }
        })
        .await;
        self.marker(
            Some(turn.segment_id),
            "compaction",
            match status {
                "ok" => "Context compacted.",
                "canceled" => "Compaction canceled.",
                _ => "Compaction failed.",
            },
            serde_json::json!({
                "initiator": run.initiator,
                "status": status,
                "command": run.command,
                "forced": run.forced,
                "notes": run.notes,
                "before_percent": run.before.map(|b| (b.percent * 10.0).round() / 10.0),
                "before_tokens": run.before.and_then(|b| b.used),
                "after_percent": after.map(|a| (a.percent * 10.0).round() / 10.0),
                "after_tokens": after.and_then(|a| a.used),
                "error": error,
            }),
        )
        .await;
        if pause {
            let _ = svc::set_segment_paused(&self.db.conn, turn.segment_id, true).await;
            self.marker(
                Some(turn.segment_id),
                "compaction_paused",
                "Two compactions in a row did not succeed: auto-compaction is paused for this session.",
                serde_json::json!({ "why": "failures" }),
            )
            .await;
        }
        if run.forced && !ok {
            // The forced compaction did not take: a new segment is the only
            // way past the overflow.
            let _ = svc::set_pending_reason(
                &self.db.conn,
                turn.segment_id,
                Some(SegmentReason::Overflow),
            )
            .await;
        }
        // Whatever happened, the batch that was waiting goes out next.
        self.state.lock().await.skip_compaction_once = true;
    }

    // ── what the page does ──────────────────────────────────────────────────

    /// Queue one owner message, unread until a delivery carries it.
    /// `reply_to` quotes an earlier row.
    pub async fn send_owner_message(
        &self,
        text: String,
        blocks: Vec<PromptInputBlock>,
        reply_to: Option<i32>,
    ) -> Result<TimelineRow, String> {
        self.queue_owner_message(text, blocks, reply_to, Origin::Typed, None, None).await
    }

    /// The page's send: [`Self::send_owner_message`], answering question
    /// `answers` when given (§5.3). The command runs it on a task of its
    /// own: a page that goes away midway (a closed tab drops its request)
    /// does not cut a hand-over to the turn in flight short between its
    /// claim and its outcome.
    pub async fn send_from_page(
        &self,
        text: String,
        blocks: Vec<PromptInputBlock>,
        reply_to: Option<i32>,
        answers: Option<i32>,
    ) -> Result<TimelineRow, super::refusal::Refusal> {
        self.queue_owner_message_answering(
            text,
            blocks,
            reply_to,
            Origin::Typed,
            None,
            None,
            answers,
            None,
        )
        .await
    }

    /// Show what moving owner rows wrote: the rows, and the questions
    /// their answers settled.
    pub(super) fn emit_moved(&self, moved: matter_svc::RowsMoved) {
        self.emit_rows(moved.rows.into_iter().map(svc::to_row).collect());
        for id in moved.items {
            self.emit_item(id);
        }
        self.emit(PersonalAgentChange::Status);
    }

    /// An owner message from a button on the card in `reply_to` (9.2);
    /// `card_click` names the button, and `reply_data` — the card's row
    /// with the press kept — is written in the same transaction as the
    /// message: both, or neither.
    pub(super) async fn queue_card_message(
        &self,
        text: String,
        reply_to: i32,
        card_click: serde_json::Value,
        reply_data: serde_json::Value,
    ) -> Result<TimelineRow, String> {
        self.queue_owner_message(
            text,
            Vec::new(),
            Some(reply_to),
            Origin::Written,
            Some(card_click),
            Some(reply_data),
        )
        .await
    }

    /// Queue an owner message; `origin` says whether they typed it, codeg
    /// wrote it for them, or it sends an interrupted message again (whose
    /// turn's ledger the delivery inherits). From a card's button,
    /// `card_click` names the button and `reply_data` is the quoted card's
    /// row with the press kept, written with the message in one
    /// transaction.
    pub(super) async fn queue_owner_message(
        &self,
        text: String,
        blocks: Vec<PromptInputBlock>,
        reply_to: Option<i32>,
        origin: Origin,
        card_click: Option<serde_json::Value>,
        reply_data: Option<serde_json::Value>,
    ) -> Result<TimelineRow, String> {
        self.queue_owner_message_answering(
            text, blocks, reply_to, origin, card_click, reply_data, None, None,
        )
        .await
        .map_err(String::from)
    }

    /// The owner's message handing reminder card `card_row` over to the
    /// assistant: written in one transaction with the card's `data`, the
    /// message's id on it, the card answered and its matter waiting on the
    /// assistant (M0-4). A card answered meanwhile refuses it, as
    /// [`keys::REMINDER_ANSWERED`](super::refusal::keys::REMINDER_ANSWERED);
    /// its matter written since it was read, as
    /// [`keys::CHANGED`](super::refusal::keys::CHANGED).
    /// Returns the card as it was written.
    pub(super) async fn queue_owner_hand_over(
        &self,
        text: String,
        card_row: i32,
        data: serde_json::Value,
        guard: svc::CardGuard,
    ) -> Result<TimelineRow, super::refusal::Refusal> {
        let (_, card) = self
            .queue_owner_message_writing(
                text,
                Vec::new(),
                Some(card_row),
                Origin::Written,
                None,
                Some(data),
                None,
                Some(guard),
            )
            .await?;
        card.ok_or_else(|| "the card's row is missing".into())
    }

    /// [`Self::queue_owner_message`], answering the assistant's question
    /// `answers` (§5.3): linked to it in the same transaction, the question
    /// waiting then on the assistant to read it. One sent again answers
    /// what its first copy did, while that can still be answered — and is
    /// a plain copy when it cannot: the owner asked for the words again.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn queue_owner_message_answering(
        &self,
        text: String,
        blocks: Vec<PromptInputBlock>,
        reply_to: Option<i32>,
        origin: Origin,
        card_click: Option<serde_json::Value>,
        reply_data: Option<serde_json::Value>,
        answers: Option<i32>,
        guard: Option<svc::CardGuard>,
    ) -> Result<TimelineRow, super::refusal::Refusal> {
        self.queue_owner_message_writing(
            text, blocks, reply_to, origin, card_click, reply_data, answers, guard,
        )
        .await
        .map(|(row, _)| row)
    }

    /// [`Self::queue_owner_message_answering`], with the card row
    /// `reply_data` was written to as its transaction read it back (none
    /// for a message from no card).
    #[allow(clippy::too_many_arguments)]
    async fn queue_owner_message_writing(
        &self,
        text: String,
        blocks: Vec<PromptInputBlock>,
        reply_to: Option<i32>,
        origin: Origin,
        card_click: Option<serde_json::Value>,
        reply_data: Option<serde_json::Value>,
        answers: Option<i32>,
        guard: Option<svc::CardGuard>,
    ) -> Result<(TimelineRow, Option<TimelineRow>), super::refusal::Refusal> {
        let mut written_card: Option<TimelineRow> = None;
        if answers.is_some() && (card_click.is_some() || reply_data.is_some()) {
            return Err("an answer to a question is not a card's button".into());
        }
        if guard.is_some() && (reply_to.is_none() || reply_data.is_none()) {
            return Err("a hand-over is written with its card".into());
        }
        let Some(me) = self.agent_row().await else {
            return Err("configure the personal agent first".into());
        };
        // One with no brain yet (converted on upgrade before the primary
        // was set up) is not talked to: nothing would read it (D3).
        if brain_of(&me).is_none() {
            return Err(
                "set the primary assistant up first: this assistant has no brain to read it yet"
                    .into(),
            );
        }
        let text = text.trim().to_string();
        if text.is_empty() && blocks.is_empty() {
            return Err("the message is empty".into());
        }
        if let Some(id) = reply_to {
            let target = svc::get_row_of(&self.db.conn, self.bot().await, id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("the quoted message does not exist")?;
            if svc::is_unwritten_reply(&target) || target.kind == TimelineKind::Marker {
                return Err("that message cannot be quoted".into());
            }
        }
        let resent_from = match origin {
            Origin::Resent(from) => Some(from),
            _ => None,
        };
        // Sent again: what its first copy answered.
        let answers = match (answers, resent_from) {
            (Some(a), _) => Some(a),
            (None, Some(from)) => svc::get_row(&self.db.conn, from)
                .await
                .ok()
                .flatten()
                .as_ref()
                .and_then(matter_svc::answers_item_of),
            (None, None) => None,
        };
        // Not a card's button nor a message sent again.
        let typed = card_click.is_none() && resent_from.is_none();
        // What the owner typed themselves, recorded on the row: the words an
        // assistant may quote as theirs to change something at once. One
        // sent again is what its first copy was.
        let typed_mark = match origin {
            Origin::Typed => true,
            Origin::Written => false,
            Origin::Resent(from) => svc::get_row(&self.db.conn, from)
                .await
                .ok()
                .flatten()
                .is_some_and(|first| super::messages::typed_row(&first)),
        };
        // What it brings up (6.8): only the owner's own words — not a
        // hand-over a card wrote for them. One sent again carries what its
        // first copy brought up, counted then.
        let mentioned = if let Some(from) = resent_from {
            match svc::get_row(&self.db.conn, from).await.ok().flatten() {
                Some(first) => super::mentions::hits_in(
                    first
                        .data
                        .as_deref()
                        .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                        .as_ref(),
                ),
                None => Vec::new(),
            }
        } else if typed && reply_data.is_none() {
            self.mentions_in(&text).await
        } else {
            Vec::new()
        };
        let mut row = NewRow::new(TimelineKind::Owner, text);
        row.status = Some(OwnerStatus::Queued);
        row.reply_to = reply_to;
        let mut data = serde_json::Map::new();
        if !blocks.is_empty() {
            data.insert("blocks".into(), serde_json::json!(blocks));
        }
        if let Some(from) = resent_from {
            data.insert("resent_from".into(), from.into());
        }
        if let Some(click) = card_click {
            data.insert("card_click".into(), click);
        }
        if typed_mark {
            data.insert(super::messages::TYPED_KEY.into(), true.into());
        }
        if !mentioned.is_empty() {
            data.insert(
                super::mentions::ROW_KEY.into(),
                serde_json::json!(mentioned),
            );
        }
        if !data.is_empty() {
            row.data = Some(serde_json::Value::Object(data));
        }
        self.place_in_turn(&mut row).await;
        let written = match (reply_to, reply_data) {
            // An answer to one of the assistant's questions.
            (_, None) if answers.is_some() => {
                self.write_answer(row, answers.unwrap_or_default(), resent_from)
                    .await?
            }
            // From a card's button: the press is kept with the message.
            (Some(card), Some(reply_data)) => {
                let (inserted, card) = svc::insert_row_writing(
                    &self.db.conn,
                    self.bot().await,
                    row,
                    card,
                    reply_data,
                    guard.as_ref(),
                )
                .await
                .map_err(|e| match e {
                    crate::db::error::DbError::Conflict(why)
                        if guard.is_some() && why == svc::HAND_CARD_ANSWERED =>
                    {
                        super::refusal::Refusal::new(
                            super::refusal::keys::REMINDER_ANSWERED,
                            "this reminder was answered already",
                        )
                    }
                    crate::db::error::DbError::Conflict(why)
                        if guard.is_some() && why == svc::HAND_MATTER_CHANGED =>
                    {
                        super::refusal::Refusal::new(
                            super::refusal::keys::CHANGED,
                            "the matter changed since it was shown: look at it again",
                        )
                    }
                    crate::db::error::DbError::Conflict(why)
                        if guard.is_some() && why == svc::CARD_MOVED =>
                    {
                        super::refusal::Refusal::new(
                            super::refusal::keys::CHANGED,
                            "it changed since it was shown: look at it again",
                        )
                    }
                    e => e.to_string().into(),
                })?;
                let inserted = svc::to_row(inserted);
                let mut rows = vec![inserted.clone()];
                written_card = card.map(svc::to_row);
                rows.extend(written_card.clone());
                self.emit_rows(rows);
                Some(inserted)
            }
            _ => match resent_from {
                Some(from) => self.push_resent_row(row, from).await?,
                None => Some(self.push_row(row).await.ok_or("could not record the message")?),
            },
        };
        let Some(row) = written else {
            // Handed again from its reminder meanwhile (6.5): that message
            // has it.
            if let Some(from) = resent_from {
                if let Ok(Some(first)) = svc::get_row(&self.db.conn, from).await {
                    if matter_svc::row_data(&first)
                        .get("rehanded_as")
                        .is_some_and(|v| !v.is_null())
                    {
                        return Err(
                            "its reminder was handed over again since: that message stands for it"
                                .into(),
                        );
                    }
                }
            }
            // Sent again already, by another send at once: that copy is the
            // one, and it went its way — not handed over a second time.
            return Ok((self.copy_of(resent_from).await?, None));
        };
        self.emit(PersonalAgentChange::Status);
        // The third request like it in a month: offered as a routine (6.7).
        if typed {
            self.offer_routine_for_message(row.id, &row.body).await;
        }
        let row = self.give_way_to(row, &blocks).await;
        self.nudge();
        Ok((row, written_card))
    }

    /// Write the owner's message `row` answering question `item_id`: linked
    /// to it (§5.3 [L]) — with the reminder cards' lock held, so a card's
    /// stale [Done] never closes a question just answered — or, the
    /// question past answering, refused for a new message and written as a
    /// plain copy for one sent again (once, not tried again).
    async fn write_answer(
        &self,
        row: NewRow,
        item_id: i32,
        resent_from: Option<i32>,
    ) -> Result<Option<TimelineRow>, super::refusal::Refusal> {
        use super::refusal::{keys, Refusal};
        let bot = self.bot().await;
        let tz = self.owner_tz().await;
        let _guard = self.reminder_lock.lock().await;
        let item = svc::get_item_of(&self.db.conn, bot, item_id)
            .await
            .map_err(|e| e.to_string())?;
        let summary = item.as_ref().map(|i| i.summary.clone()).unwrap_or_default();
        let linked = match item {
            Some(_) => matter_svc::insert_owner_row_answering(
                &self.db.conn,
                bot,
                row.clone(),
                item_id,
                &summary,
                tz,
                resent_from,
            )
            .await
            .map_err(|e| e.to_string())?,
            None => None,
        };
        if let Some(a) = linked {
            let inserted = svc::to_row(a.row);
            let mut rows = vec![inserted.clone()];
            rows.extend(a.cards.into_iter().map(svc::to_row));
            self.emit_rows(rows);
            self.emit_item(item_id);
            return Ok(Some(inserted));
        }
        if let Some(from) = resent_from {
            return self.push_resent_row(row, from).await;
        }
        // Not answerable now. The clock handed it to the assistant to do
        // meanwhile (an `act` matter fired): it is queued for them.
        let now = svc::get_item_of(&self.db.conn, bot, item_id)
            .await
            .map_err(|e| e.to_string())?;
        let woke = now.as_ref().is_some_and(|i| {
            i.waits_for == Some(crate::db::entities::personal_agent_item::WaitsFor::Agent)
                && i.at_due.as_deref() == Some("act")
                && i.due_at.is_some_and(|d| i.fired_at.is_some_and(|f| f >= d))
                && i.answer_state.is_none()
        });
        Err(if woke {
            Refusal::new(
                keys::ANSWER_QUEUED,
                "the question was handed to the assistant to do at its time; send it without \"answer\" to add to it",
            )
            .with("bot", self.bot_name_of(bot).await)
        } else {
            Refusal::new(
                keys::ANSWER_CHANGED,
                "the question changed meanwhile: the message was not sent",
            )
        })
    }

    /// The owner's message comes first. With nothing in flight it is
    /// delivered at once. A turn carrying no message of theirs (events, a
    /// routine, a due item) is told to stop: when it does, it is recorded
    /// as having given way and its events ride behind the message. A
    /// compaction is never cut into. A turn carrying their earlier message
    /// takes this one in while it runs, when the agent folds steered input
    /// into the turn in flight; otherwise — and while that turn waits for a
    /// usage limit to reset — the message waits its turn.
    async fn give_way_to(&self, row: TimelineRow, blocks: &[PromptInputBlock]) -> TimelineRow {
        // The turn chosen, and — read while it is still the engine's turn —
        // which of its connection's turns it is: what a steer is aimed at,
        // so one that goes out after this turn gave way to the next lands
        // in neither (it is delivered as the next message instead).
        let turn = {
            let st = self.state.lock().await;
            match st.turn.as_ref() {
                Some(t) => {
                    let running = match self.manager.get_state(&t.conn_id).await {
                        Some(s) => {
                            let s = s.read().await;
                            s.turn_in_flight.then_some(s.turns_completed)
                        }
                        None => None,
                    };
                    Some((
                        t.kind,
                        t.conn_id.clone(),
                        t.owner_row_ids.is_empty(),
                        t.preempted,
                        t.batch_id,
                        t.segment_id,
                        running,
                    ))
                }
                None => None,
            }
        };
        let Some((kind, conn_id, no_owner, preempted, batch_id, segment_id, running)) = turn
        else {
            return row;
        };
        if kind != BatchKind::Delivery {
            return row;
        }
        if no_owner {
            if preempted {
                return row;
            }
            {
                let mut st = self.state.lock().await;
                match st.turn.as_mut() {
                    Some(t) if t.batch_id == batch_id => t.preempted = true,
                    _ => return row,
                }
            }
            if let Err(e) = self.manager.cancel(&self.db.conn, &conn_id).await {
                // Gone already: the liveness check settles the turn, and
                // the message goes out after it.
                tracing::info!(target: "codeg_lib::personal_agent::engine", "[personal_agent] could not stop the turn for the owner's message: {e}");
            }
            return row;
        }
        // The connection's turn is over already (the engine has not heard
        // yet): the message goes out after it, as the next.
        let Some(turns_completed) = running else {
            return row;
        };
        // Nobody reads what is folded into a turn that waits: the message
        // goes out after it, and gets an answer of its own.
        if waits_at_limit(&conn_id) {
            return row;
        }
        {
            let mut st = self.state.lock().await;
            match st.turn.as_mut() {
                // A `dispatch_wait` under way stops for it, folded in or not
                // (then it waits for the turn to end).
                Some(t) if t.batch_id == batch_id => t.owner_writes += 1,
                _ => return row,
            }
        }
        // They asked for another session from the next message on: this is
        // it, and the turn in flight is the old session's.
        if self.new_session_asked(segment_id).await {
            return row;
        }
        let into = SteerInto { batch_id, segment_id, conn_id, turns_completed };
        if self.steers_unreceipted(&into.conn_id).await {
            // What was refused before and still waits goes in ahead of it. A
            // question raised while that took its time is not one the owner
            // wrote past: it stays, and the message waits for it.
            let asked = self.question_up(&into.conn_id).await;
            let _one = self.steer_lock.lock().await;
            if self.steer_waiting(&into, Some((row.id, asked.as_deref()))).await
                && !self.asks_anew(&into.conn_id, asked.as_deref()).await
            {
                let _ = self.steer_row(&row, blocks, &into).await;
            }
        } else {
            let _ = self.steer_row(&row, blocks, &into).await;
        }
        match svc::get_row(&self.db.conn, row.id).await.ok().flatten() {
            Some(m) => svc::to_row(m),
            None => row,
        }
    }

    /// Whether the owner asked for another session (a new one, another agent
    /// or directory) while `segment_id` was the one running.
    async fn new_session_asked(&self, segment_id: i32) -> bool {
        svc::open_segment(&self.db.conn, self.bot().await)
            .await
            .ok()
            .flatten()
            .filter(|seg| seg.id == segment_id)
            .and_then(|seg| seg.pending_reason)
            .is_some_and(|why| {
                matches!(why, SegmentReason::Switch | SegmentReason::Manual | SegmentReason::Workdir)
            })
    }

    /// The question the agent on `conn_id` waits for the owner's answer to.
    /// Not one that is only kept: the turn goes on without it.
    async fn question_up(&self, conn_id: &str) -> Option<String> {
        let state = self.manager.get_state(conn_id).await?;
        let up = state.read().await.pending_question.as_ref()?.question_id.clone();
        if !kept::is_kept(&up) {
            return Some(up);
        }
        let asked = kept::get(&self.db.conn, &up).await.ok()??;
        (asked.state == QuestionState::Attached).then_some(up)
    }

    /// Whether the agent on `conn_id` is asking the owner something other than
    /// the question `asked`.
    async fn asks_anew(&self, conn_id: &str, asked: Option<&str>) -> bool {
        self.question_up(conn_id).await.is_some_and(|now| Some(now.as_str()) != asked)
    }

    /// Whether `conn_id`'s agent takes messages into its turn without saying
    /// so (Antigravity).
    async fn steers_unreceipted(&self, conn_id: &str) -> bool {
        match self.manager.get_state(conn_id).await {
            Some(s) => s.read().await.native_steering.is_some_and(|n| !n.confirms_on_send()),
            None => false,
        }
    }

    /// Hand the owner's messages still queued to the turn in flight, oldest
    /// first: those before row `before`, which the owner just wrote (with the
    /// question that was up then), or — on the engine's own account — all of
    /// them, as long as nothing speaks against it
    /// ([`Self::may_steer_waiting`]). Whether the next may follow:
    /// not once one is refused, unless it is not tried again. With
    /// `steer_lock` held.
    async fn steer_waiting(&self, into: &SteerInto, before: Option<(i32, Option<&str>)>) -> bool {
        let sent = {
            let st = self.state.lock().await;
            match st.turn.as_ref().filter(|t| t.batch_id == into.batch_id) {
                Some(t) => t.steers.sent.clone(),
                None => return false,
            }
        };
        // Refused since they were taken for folded: queued again.
        let refused = self.take_back_refused(&into.conn_id, into.batch_id, &sent).await;
        // As in `fold_into_turn`: not counted while a permission is up.
        let permission = match self.manager.get_state(&into.conn_id).await {
            Some(s) => s.read().await.pending_permission.is_some(),
            None => false,
        };
        let held = {
            let mut st = self.state.lock().await;
            let Some(t) = st.turn.as_mut().filter(|t| t.batch_id == into.batch_id) else {
                return false;
            };
            t.owner_row_ids.retain(|id| !refused.contains(id));
            for row in refused {
                if permission {
                    t.steers.sent.retain(|(_, id)| *id != row);
                } else {
                    t.steers.refuse(row);
                }
            }
            t.steers.held.clone()
        };
        let Ok(queued) = svc::queued_owner_rows(&self.db.conn, self.bot().await).await else {
            return false;
        };
        for m in queued {
            if before.is_some_and(|(b, _)| m.id >= b) || held.contains(&m.id) {
                continue;
            }
            // Before each: the one before it took a moment.
            let may = match before {
                Some((_, asked)) => !self.asks_anew(&into.conn_id, asked).await,
                None => self.may_steer_waiting(into).await,
            };
            if !may {
                return false;
            }
            let blocks = matter_svc::row_data(&m)
                .get("blocks")
                .and_then(|b| serde_json::from_value::<Vec<PromptInputBlock>>(b.clone()).ok())
                .unwrap_or_default();
            if let Err(AcpError::NoActiveTurn | AcpError::Protocol(_)) =
                self.steer_row(&svc::to_row(m), &blocks, into).await
            {
                return false;
            }
        }
        true
    }

    /// Whether a message that waits may go into the turn with the owner doing
    /// nothing: not while they are asked something (it would skip their
    /// question), nor once they asked for another session.
    async fn may_steer_waiting(&self, into: &SteerInto) -> bool {
        let Some(state) = self.manager.get_state(&into.conn_id).await else {
            return false;
        };
        let free = {
            let s = state.read().await;
            s.turn_in_flight
                && s.pending_permission.is_none()
                && s.pending_plan_approval.is_none()
        };
        free && self.question_up(&into.conn_id).await.is_none()
            && !waits_at_limit(&into.conn_id)
            && !self.new_session_asked(into.segment_id).await
    }

    /// A turn whose agent gives no receipt can stay open for hours, for its
    /// background tasks: a message refused at first (a permission was up, a
    /// stop unwinding) is handed to it again, and one refused late goes back
    /// to the queue.
    pub(super) async fn steer_tick(&self) {
        // A hand-over under way does the same.
        let Ok(_one) = self.steer_lock.try_lock() else {
            return;
        };
        let (batch_id, segment_id, conn_id) = {
            let st = self.state.lock().await;
            match st.turn.as_ref() {
                Some(t) if t.kind == BatchKind::Delivery && !t.owner_row_ids.is_empty() => {
                    (t.batch_id, t.segment_id, t.conn_id.clone())
                }
                _ => return,
            }
        };
        let turns_completed = match self.manager.get_state(&conn_id).await {
            Some(s) => {
                let s = s.read().await;
                if s.native_steering.is_none_or(|n| n.confirms_on_send()) {
                    return;
                }
                s.turns_completed
            }
            None => return,
        };
        let into = SteerInto { batch_id, segment_id, conn_id, turns_completed };
        self.steer_waiting(&into, None).await;
        // The turn may have ended meanwhile, with a message still claimed for
        // it that is queued again now: nothing else would send it.
        self.nudge();
    }

    /// The rows of `sent` the agent refused after all, put back in the queue:
    /// nothing of them reached it.
    async fn take_back_refused(
        &self,
        conn_id: &str,
        batch_id: i32,
        sent: &[(String, i32)],
    ) -> Vec<i32> {
        if sent.is_empty() {
            return Vec::new();
        }
        let Some(state) = self.manager.get_state(conn_id).await else {
            return Vec::new();
        };
        let refused: Vec<i32> = {
            let s = state.read().await;
            sent.iter()
                .filter(|(note, _)| {
                    s.feedback.iter().any(|f| {
                        f.id == *note && f.status == crate::acp::feedback::FeedbackStatus::Failed
                    })
                })
                .map(|(_, row)| *row)
                .collect()
        };
        for row in &refused {
            match matter_svc::settle_steer(&self.db.conn, *row, batch_id, false).await {
                Ok(moved) => self.emit_moved(moved),
                Err(e) => tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] refused message not put back: {e}"),
            }
        }
        refused
    }

    /// Hand the owner's queued message `row` to the turn in flight. `Ok` once
    /// it is that turn's, or another delivery's; refused, it is back in the
    /// queue.
    async fn steer_row(
        &self,
        row: &TimelineRow,
        blocks: &[PromptInputBlock],
        into: &SteerInto,
    ) -> Result<(), AcpError> {
        let batch_id = into.batch_id;
        // Claimed for the turn BEFORE it is handed over: should the turn end
        // while the hand-over is under way, its settlement finds the row
        // among its own (answered with it), and no pump finds it queued and
        // sends it a second time. A hand-over that fails gives it back.
        // One the turn has among its own already (the delivery that started
        // it took it) is the turn's as it is: neither counted twice nor
        // claimed.
        {
            let mut st = self.state.lock().await;
            match st.turn.as_mut() {
                Some(t) if t.batch_id == batch_id => {
                    if t.owner_row_ids.contains(&row.id) {
                        return Ok(());
                    }
                    t.owner_row_ids.push(row.id);
                }
                _ => return Err(AcpError::NoActiveTurn),
            }
        }
        // Marked as claimed in the same write: until the fold is known to
        // have worked, the turn's end does not take it as read (§5.2). Not
        // claimed — taken by another delivery meanwhile, or the write
        // failed — it is not this turn's: its count among the turn's own
        // goes, and the delivery that has it, or the next, sends it.
        let claimed = matter_svc::claim_owner_row_for_steering(
            &self.db.conn,
            row.id,
            batch_id,
            into.segment_id,
        )
        .await;
        if !matches!(claimed, Ok(true)) {
            if let Err(e) = claimed {
                tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] message not claimed for the turn: {e}");
            }
            let mut st = self.state.lock().await;
            if let Some(t) = st.turn.as_mut().filter(|t| t.batch_id == batch_id) {
                if let Some(at) = t.owner_row_ids.iter().rposition(|id| *id == row.id) {
                    t.owner_row_ids.remove(at);
                }
            }
            return Ok(());
        }
        let handed = self.hand_to_turn(row, blocks, into).await;
        match &handed {
            Ok(()) => {
                // It is the running turn's now, marked as folded in for
                // the page — and a question it answers settles as the turn
                // did, if it ended meanwhile.
                match matter_svc::settle_steer(&self.db.conn, row.id, batch_id, true).await {
                    Ok(moved) => self.emit_moved(moved),
                    Err(e) => tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] folded message not marked: {e}"),
                }
            }
            Err(e) => {
                tracing::debug!(target: "codeg_lib::personal_agent::engine", "[personal_agent] the message waits for the turn: {e}");
                {
                    let mut st = self.state.lock().await;
                    if let Some(t) = st.turn.as_mut().filter(|t| t.batch_id == batch_id) {
                        t.owner_row_ids.retain(|id| *id != row.id);
                        t.steers.sent.retain(|(_, id)| *id != row.id);
                        match e {
                            AcpError::NoActiveTurn => {}
                            AcpError::Protocol(_) => t.steers.refuse(row.id),
                            _ => t.steers.held.push(row.id),
                        }
                    }
                }
                // Back in the queue, unread — from "answered" too, when the
                // turn ended well meanwhile and settled the claim with its
                // own rows: nothing of this one reached the agent, so it
                // simply goes next. A turn that was INTERRUPTED meanwhile
                // left it "interrupted" with the turn's other messages, to
                // be sent again from the page like them: that stays — the
                // owner may already have sent it again, and a copy queued
                // here as well would reach the agent twice.
                match matter_svc::settle_steer(&self.db.conn, row.id, batch_id, false).await {
                    Ok(moved) => self.emit_moved(moved),
                    Err(e) => tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] message not put back: {e}"),
                }
            }
        }
        if let Some(m) = svc::get_row(&self.db.conn, row.id).await.ok().flatten() {
            self.emit_rows(vec![svc::to_row(m)]);
        }
        handed
    }

    /// Hand `row` to the turn in flight `into`, folded in as steered input —
    /// and, when the turn is parked on the brain's own question, that
    /// question skipped: the turn reads nothing else until it is
    /// settled, so the message would otherwise wait on it for ever. One that
    /// is kept stays, and only its call returns. Folded
    /// in first, so the agent reads the message with the skip; not taken,
    /// it goes next, after the turn the skip lets end.
    async fn hand_to_turn(
        &self,
        row: &TimelineRow,
        blocks: &[PromptInputBlock],
        into: &SteerInto,
    ) -> Result<(), AcpError> {
        let conn_id = into.conn_id.as_str();
        // The question up when the message came: a later one is not skipped.
        let pending = self.question_up(conn_id).await;
        let folded = self.fold_into_turn(row, blocks, into).await;
        if pending.as_deref().is_some_and(kept::is_kept) {
            self.manager.let_calls_go(conn_id).await;
        } else if let Some(question_id) = pending {
            let outcome = self
                .manager
                .answer_question_from(
                    conn_id,
                    &question_id,
                    crate::acp::question::QuestionAnswer { answers: Vec::new(), declined: true },
                    crate::acp::types::AnswerOrigin::User,
                )
                .await;
            self.settle_question_row(&question_id, Settled::by(&outcome)).await;
        }
        folded
    }

    /// Hand `row` to the turn in flight `into` as steered input, when the agent
    /// takes it: its connection reports native steering. Only into the
    /// connection's turn `turns_completed` names (the one the claim is for):
    /// once that is over, it is refused. An agent that gives no receipt
    /// (Antigravity) is given a moment to refuse it: its turn stays open while
    /// its background tasks run, so the message cannot wait for the turn's end.
    async fn fold_into_turn(
        &self,
        row: &TimelineRow,
        blocks: &[PromptInputBlock],
        into: &SteerInto,
    ) -> Result<(), AcpError> {
        let conn_id = into.conn_id.as_str();
        let state = self
            .manager
            .get_state(conn_id)
            .await
            .ok_or_else(|| AcpError::ConnectionNotFound(conn_id.to_string()))?;
        let (native, in_flight) = {
            let s = state.read().await;
            (s.native_steering, s.turn_in_flight)
        };
        let Some(native) = native.filter(|_| in_flight) else {
            return Err(AcpError::FeedbackDisabled);
        };
        let quote = match row.reply_to {
            Some(id) => self.quote_excerpt(id).await.map(|text| (id, text)),
            None => None,
        };
        let me = self.bot().await;
        let team = if row.body.contains("codeg://bot/") {
            svc::list_bots(&self.db.conn).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let linked = linked_answers(&self.db.conn, [(row.id, row.data.as_ref())]).await;
        let line = OwnerLine {
            id: row.id,
            quote,
            clicked: row.data.as_ref().and_then(super::card_acts::clicked_in),
            text: super::messages::owner_text_for_brain(&row.body, &team),
            notes: owner_notes(row.data.as_ref(), me, row.id, &linked),
        };
        // Its own time, as a delivery's: the turn may have begun before
        // midnight (6.1).
        let text = format!(
            "{}\n\n{}",
            self.now_line(Some(row.id), "the owner's message, sent while your turn ran")
                .await,
            cards::owner_message(&line)
        );
        // With attachments, the blocks ARE the wire payload: the text leads
        // them, as it does in a delivery.
        let more = (!blocks.is_empty()).then(|| {
            let mut all = vec![PromptInputBlock::Text { text: text.clone() }];
            all.extend(blocks.iter().cloned());
            all
        });
        let note = self
            .manager
            .submit_feedback_for_turn(
                conn_id,
                text,
                more,
                Some(into.turns_completed),
                crate::acp::prompt_admission::PromptSource::assistant(),
            )
            .await
            .and_then(crate::acp::feedback::FeedbackSubmitOutcome::into_item)?;
        if native.confirms_on_send() {
            return Ok(());
        }
        // Kept until the turn ends: a refusal later than the wait below still
        // puts the message back (`take_back_refused`).
        {
            let mut st = self.state.lock().await;
            if let Some(t) = st.turn.as_mut().filter(|t| t.batch_id == into.batch_id) {
                t.steers.sent.push((note.id.clone(), row.id));
            }
        }
        let Some(why) = steer_refusal(&state, &note.id).await else {
            return Ok(());
        };
        // It takes none while a permission is up: that says nothing of the
        // message.
        if state.read().await.pending_permission.is_some() {
            return Err(AcpError::NoActiveTurn);
        }
        Err(AcpError::Protocol(why))
    }

    /// The owner stops what the assistant is at: what it still asks them is
    /// closed, whether its session is open or not. Before its turn is
    /// cancelled, so that nothing it asks meanwhile stays.
    pub(super) async fn owner_stops(&self) {
        let Some(collab) = self.manager.collab() else {
            return;
        };
        // What they answered before goes with the next delivery all the same.
        self.look_at_kept_questions().await;
        let (conn, bot) = (&self.db.conn, self.bot().await);
        let own = svc::open_segment(conn, bot).await.ok().flatten();
        let mut stopped: HashSet<i32> = own.and_then(|s| s.conversation_id).into_iter().collect();
        // An earlier session's questions are the assistant's as well.
        let asks = svc::pending_own_prompt_rows(conn, bot, None).await;
        for id in asks.unwrap_or_default().into_iter().filter_map(|row| row.ref_id) {
            if !kept::is_kept(&id) {
                continue;
            }
            if let Ok(Some(question)) = kept::get(conn, &id).await {
                stopped.insert(question.conversation_id);
            }
        }
        for conversation in stopped {
            collab.user_stops(conversation).await;
        }
        self.look_at_kept_questions().await;
    }

    /// Stop the turn in flight, delivery or compaction.
    pub async fn cancel_turn(&self) -> Result<(), String> {
        let conn = self.state.lock().await.turn.as_ref().map(|t| t.conn_id.clone());
        let Some(conn) = conn else {
            return Ok(());
        };
        self.manager
            .cancel(&self.db.conn, &conn)
            .await
            .map_err(|e| e.to_string())
    }

    /// [`Self::cancel_turn`] by the owner, only while the turn in flight is batch
    /// `batch`'s — looked at and cancelled with the delivery lock held, so
    /// no other turn begins between the two (the cancel only asks; it does
    /// not wait for the turn's end, which takes that lock). `Ok(false)`:
    /// that turn is not the one in flight.
    pub(super) async fn cancel_turn_of(&self, batch: i32) -> Result<bool, String> {
        let done = {
            let _held = self.pump_lock.lock().await;
            let conn = self
                .state
                .lock()
                .await
                .turn
                .as_ref()
                .filter(|t| t.batch_id == batch)
                .map(|t| t.conn_id.clone());
            match conn {
                Some(conn) => {
                    self.owner_stops().await;
                    self.manager
                        .cancel(&self.db.conn, &conn)
                        .await
                        .map(|_| true)
                        .map_err(|e| e.to_string())
                }
                None => Ok(false),
            }
        };
        // A delivery asked for while the lock was held here gave way to it:
        // asked for again now.
        self.nudge();
        done
    }

    /// The owner's compact button: between turns only, not counted toward the
    /// pause.
    pub async fn compact_now(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.pump_lock.lock().await;
        if self.state.lock().await.turn.is_some() {
            return Err("a turn is in flight".into());
        }
        let row = self.agent_row().await.ok_or("configure the personal agent first")?;
        let session = self.ensure_session(&row).await?;
        if session.fresh {
            return Err("the session is new; there is nothing to compact".into());
        }
        if self.compact_command(&row, &session).await?.is_none() {
            return Err("no compact command is known for this agent".into());
        }
        // Notes first (7.7); the compaction follows when they are taken.
        if self.prefs().await.flushes() && self.start_flush(&session, CompactInitiator::Owner).await
        {
            return Ok(());
        }
        let reading = self
            .context_reading(&session.conn_id, session.segment.conversation_id)
            .await;
        match self
            .start_compaction(&row, &session, CompactInitiator::Owner, reading, false)
            .await?
        {
            CompactionStart::Started => Ok(()),
            CompactionStart::NoCommand => Err("no compact command is known for this agent".into()),
        }
    }

    /// The owner's "new session": takes effect at the next delivery.
    pub async fn new_session(&self) -> Result<(), String> {
        let Some(seg) = svc::open_segment(&self.db.conn, self.bot().await).await.map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let _ = svc::set_pending_reason(&self.db.conn, seg.id, Some(SegmentReason::Manual)).await;
        self.marker(
            Some(seg.id),
            "pending_switch",
            "A new session starts with the next message.",
            serde_json::json!({ "reason": "manual" }),
        )
        .await;
        self.emit(PersonalAgentChange::Status);
        Ok(())
    }

    /// Lift a paused auto-compaction.
    pub async fn resume_auto_compact(&self) -> Result<(), String> {
        let Some(seg) = svc::open_segment(&self.db.conn, self.bot().await).await.map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let _ = svc::set_segment_paused(&self.db.conn, seg.id, false).await;
        self.update_segment_state(seg.id, |s| s.streaks.reset()).await;
        self.emit(PersonalAgentChange::Status);
        Ok(())
    }

    /// Keep the session warm while the page is open: the idle sweep otherwise
    /// ends it between messages (the next one would then wait for a resume).
    pub async fn keepalive(&self) {
        let conn = self.state.lock().await.connection_id.clone();
        if let Some(conn) = conn {
            self.manager.touch(&conn).await;
        }
    }

    /// The owner has seen the page up to row `up_to`: what of it was new to
    /// them stops counting, every page hears it.
    pub async fn mark_seen(&self, up_to: i32) -> Result<(), String> {
        let marked = svc::mark_seen(&self.db.conn, self.bot().await, up_to)
            .await
            .map_err(|e| e.to_string())?;
        if !marked.is_empty() {
            self.emit_rows(marked.into_iter().map(svc::to_row).collect());
            self.emit(PersonalAgentChange::Status);
        }
        Ok(())
    }

    /// Offer an interrupted message again, as a new message at the end.
    pub async fn resend(&self, row_id: i32) -> Result<TimelineRow, String> {
        let row = svc::get_row_of(&self.db.conn, self.bot().await, row_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no such message")?;
        if row.kind != TimelineKind::Owner || row.status != Some(OwnerStatus::Interrupted) {
            return Err("only an interrupted message can be sent again".into());
        }
        // Sent again already (a second click): that copy.
        if matter_svc::row_data(&row).get("resent_as").is_some_and(|v| !v.is_null()) {
            return self.copy_of(Some(row.id)).await;
        }
        // Handed again from its reminder (6.5): that message has it.
        if matter_svc::row_data(&row).get("rehanded_as").is_some_and(|v| !v.is_null()) {
            return Err("its reminder was handed over again since: that message stands for it".into());
        }
        let blocks = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .and_then(|d| d.get("blocks").cloned())
            .and_then(|b| serde_json::from_value::<Vec<PromptInputBlock>>(b).ok())
            .unwrap_or_default();
        // The quote goes with it — unless what it quoted cannot be any more.
        let reply_to = match row.reply_to {
            Some(id) => match svc::get_row(&self.db.conn, id).await {
                Ok(Some(t)) if !svc::is_unwritten_reply(&t) => Some(id),
                _ => None,
            },
            None => None,
        };
        // Sent from a card's button, it still says which.
        let card_click = reply_to.and(
            row.data
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|d| d.get("card_click").cloned()),
        );
        // Marked sent again in the same write as the copy (two sends at
        // once write one copy, handed over once).
        let new = self
            .queue_owner_message(row.body.clone(), blocks, reply_to, Origin::Resent(row.id), card_click, None)
            .await?;
        if let Ok(Some(updated)) = svc::get_row(&self.db.conn, row.id).await {
            self.emit_rows(vec![svc::to_row(updated)]);
        }
        Ok(new)
    }

    /// Save the configuration. A new agent type is a switch (a new segment at
    /// the next delivery); a change of options within the same agent applies
    /// to the running session where it can, with a marker.
    pub async fn save(&self, draft: crate::models::personal_agent::PersonalAgentDraft) -> Result<PersonalAgentInfo, String> {
        let existing = self.agent_row().await;
        let mut write = svc::AgentWrite::default();
        if let Some(name) = draft.name.as_deref() {
            let name: String = name.trim().chars().filter(|c| !c.is_control()).take(40).collect();
            write.name = Some(name);
        }
        if let Some(avatar) = draft.avatar.as_ref() {
            avatar.validate()?;
            write.avatar_json = Some(serde_json::to_string(avatar).map_err(|e| e.to_string())?);
        }
        let old_config = existing.as_ref().and_then(brain_of);
        let mut settings = existing.as_ref().map(settings_of).unwrap_or_default();
        let remembered = settings.locale;
        if let Some(s) = draft.settings.clone() {
            settings = s.normalized();
        }
        // The owner's language is no field of the dialog: the one this save
        // came from, else the one remembered.
        settings.locale = draft
            .locale
            .as_deref()
            .map(super::templates::template_locale)
            .or(remembered);
        let mut new_config = draft.agent_config.clone();
        if let Some(config) = new_config.as_mut() {
            self.let_go_if_removed(config).await?;
        }
        let mut compact_cleared = false;
        if let Some(config) = new_config.as_ref() {
            crate::db::service::assistant_service::validate_agent_config(config)
                .map_err(|e| e.to_string())?;
            // The one requirement of a brain: its tools come from codeg-mcp,
            // so the agent must take MCP servers over the wire.
            if !crate::acp::registry::get_agent_meta(config.agent_type).supports_mcp
                || !crate::acp::connection::agent_delivers_wire_mcp(config.agent_type)
            {
                return Err(format!(
                    "{} cannot be the personal agent's brain: it does not take codeg's MCP tools",
                    config.label_snapshot.agent
                ));
            }
            write.brain = Some(svc::AgentColumns::of(config));
            // A compact command belongs to the agent it was written for.
            if old_config.as_ref().is_some_and(|o| o.agent_type != config.agent_type)
                && draft.settings.is_none()
            {
                settings.compact_command = None;
                settings.compact_command_agent = None;
                compact_cleared = true;
            }
        } else if existing.is_none() {
            return Err("pick the agent the personal agent runs on".into());
        }
        let effective_agent = new_config
            .as_ref()
            .map(|c| c.agent_type)
            .or(old_config.as_ref().map(|c| c.agent_type));
        if settings.compact_command.is_some() {
            settings.compact_command_agent = effective_agent.map(|a| a.as_wire().into_owned());
        }
        let worker = existing.as_ref().is_some_and(|r| r.kind == BotKind::Worker);
        // The agent its work runs on (D1): a copy of the brain as it is
        // saved — every option the same, its own from then on — or one
        // picked apart. The first save copies the brain unless told
        // otherwise; a later one changes it only when asked, a change of the
        // brain alone leaving it as it is.
        let work_choice = match (draft.work.clone(), existing.is_none()) {
            (Some(w), _) => Some(w),
            (None, true) => Some(crate::models::personal_agent::WorkChoice::SameAsBrain),
            (None, false) => None,
        };
        match work_choice {
            Some(crate::models::personal_agent::WorkChoice::SameAsBrain) => {
                let brain = new_config
                    .clone()
                    .or_else(|| old_config.clone())
                    .ok_or("pick the agent the personal agent runs on")?;
                write.work = Some(svc::AgentColumns::of(&brain));
            }
            Some(crate::models::personal_agent::WorkChoice::Config { mut config }) => {
                crate::db::service::assistant_service::validate_agent_config(&config)
                    .map_err(|e| e.to_string())?;
                self.let_go_if_removed(&mut config).await?;
                write.work = Some(svc::AgentColumns::of(&config));
            }
            None => {}
        }
        if let Some(text) = draft.work_instructions.as_deref() {
            if text.chars().count() > crate::models::personal_agent::MAX_WORK_INSTRUCTIONS_CHARS {
                return Err(format!(
                    "the standing instructions for its work are longer than {} characters",
                    crate::models::personal_agent::MAX_WORK_INSTRUCTIONS_CHARS
                ));
            }
            write.work_instructions = Some(Some(text.to_string()).filter(|t| !t.trim().is_empty()));
        }
        if worker {
            // The owner's language is the account's, on the primary's row.
            settings.locale = None;
        }
        // Over what is stored at the moment of writing, not what was read:
        // a preference changed meanwhile stays. A save that brings no
        // settings writes only what it changes — the owner's language, a
        // compact command the switch of brain cleared — so an item another
        // window changed meanwhile is not taken back.
        if existing.is_some() {
            let full = crate::models::personal_agent::settings_patch(&settings, !worker);
            write.settings_patch = Some(if draft.settings.is_some() {
                full
            } else {
                let mut keys: Vec<&str> = vec!["locale"];
                if compact_cleared {
                    keys.extend(["compact_command", "compact_command_agent"]);
                }
                if worker {
                    keys.extend(crate::models::personal_agent::ACCOUNT_KEYS);
                }
                let mut patch = serde_json::Map::new();
                for k in keys {
                    patch.insert(k.to_string(), full.get(k).cloned().unwrap_or(serde_json::Value::Null));
                }
                serde_json::Value::Object(patch)
            });
        } else {
            let mut json = crate::models::personal_agent::merge_settings_json("{}", &settings, !worker);
            // A primary set up now meets the owner from the page that set it
            // up (5.4) — marked with the row itself, so a start running at
            // the same moment never takes it for one from before this version.
            if self.fixed_bot.is_none() {
                if let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str::<serde_json::Value>(&json) {
                    map.insert(super::meet::MEET_KEY.into(), serde_json::json!({ "from": "new" }));
                    json = serde_json::Value::Object(map).to_string();
                }
            }
            write.settings_json = Some(json);
        }
        let first_save = existing.is_none();
        let renamed = existing
            .as_ref()
            .zip(write.name.as_deref())
            .is_some_and(|(row, name)| row.name.trim() != name.trim());
        let saved = match (self.fixed_bot, existing.as_ref()) {
            (Some(id), _) => svc::save_bot(&self.db.conn, id, write).await,
            (None, Some(row)) => svc::save_bot(&self.db.conn, row.id, write).await,
            // Not while a primary is being deleted (`PRIMARY_LIFE`).
            (None, None) => {
                let _life = super::bots::PRIMARY_LIFE.lock().await;
                svc::save_primary(&self.db.conn, write).await
            }
        }
        .map_err(|e| e.to_string())?;
        if renamed {
            if let Ok(Some(seg)) = svc::open_segment(&self.db.conn, self.bot().await).await {
                self.update_segment_state(seg.id, |s| s.persona_resend = true).await;
            }
        }
        // The primary set up (or saved again after a setup whose directory
        // failed): every assistant with no brain yet gets a copy of its
        // brain (D3, §5) — before the directory, which may fail and is
        // made again on the next save; with none missing it changes
        // nothing.
        if saved.kind == BotKind::Primary {
            super::ready::fill_brains(&self.db, &self.emitter).await;
        }
        // The first save sets the working directory up — a worker's row is
        // made before its engine first saves, so "first" is the directory's
        // state, not the row's — and a save after one whose history failed
        // finishes it. A worker converted on upgrade or imported has its
        // own made the one way (with the persona it came with).
        let workdir_now = self.workdir_of(&saved);
        if saved.kind == BotKind::Worker && !saved.workdir_ready {
            super::ready::ensure_worker_ready(&self.db, &self.data_dir, saved.id).await?;
        } else if first_save
            || !workdir::is_workdir(&workdir_now)
            // The primary's setup whose history failed, saved again.
            || (saved.kind == BotKind::Primary && !workdir::has_commit(&workdir_now).await)
        {
            let workdir = self.workdir_of(&saved);
            workdir::ensure_bot_workdir(
                &workdir,
                self.owner_locale(&saved, None).await,
                saved.kind == BotKind::Worker,
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        if let (Some(old), Some(new)) = (old_config.as_ref(), new_config.as_ref()) {
            self.apply_brain_change(old, new).await;
        }
        // Deleted meanwhile: nothing more is written for it (its directory
        // is gone with it).
        let saved = self
            .agent_row()
            .await
            .ok_or("this assistant was deleted")?;
        let workdir = self.workdir_of(&saved);
        if let Some(agent_type) = effective_agent {
            workdir::sync_bot_skill(
                &workdir,
                agent_type,
                settings.skill_enabled,
                saved.kind == BotKind::Worker,
                self.prefs().await.cards,
                &skill_switches(&saved),
            );
        }
        self.emit(PersonalAgentChange::Agent);
        self.emit(PersonalAgentChange::Status);
        self.info_of(&saved).ok_or_else(|| "the saved configuration is unreadable".into())
    }

    /// Install this assistant's skill anew: the owner's preference on cards
    /// or its own skill switch changed (9.1). Sessions already running read
    /// the change from `<codeg-prefs>`; the next one loads the new files.
    pub(super) async fn resync_skill(&self) {
        let _held = self.skill_sync_lock.lock().await;
        let Some(row) = self.agent_row().await else {
            return;
        };
        let Some(brain) = brain_of(&row) else {
            return;
        };
        workdir::sync_bot_skill(
            &self.workdir_of(&row),
            brain.agent_type,
            settings_of(&row).skill_enabled,
            row.kind == BotKind::Worker,
            self.prefs().await.cards,
            &skill_switches(&row),
        );
    }

    async fn apply_brain_change(&self, old: &AssistantAgentConfig, new: &AssistantAgentConfig) {
        let Ok(Some(seg)) = svc::open_segment(&self.db.conn, self.bot().await).await else {
            return;
        };
        // Another agent, or fixed to another source than the one it runs on: a
        // new session (a source's sessions are its own). The open segment
        // keeps its options snapshot — it ran, and resumes, on those. Set to
        // be picked by the rules, or fixed to where it runs already, it goes
        // on: only its next session is picked anew — which is the next one at
        // once where the rules may pick and this one waits for its limit.
        let moved = old.pick() != new.pick()
            && (!runs_as(&seg, new)
                || (new.pick().fixed.is_none() && self.turn_waits_at_limit().await));
        if old.agent_type != new.agent_type || moved {
            let _ = svc::set_pending_reason(&self.db.conn, seg.id, Some(SegmentReason::Switch)).await;
            self.marker(
                Some(seg.id),
                "pending_switch",
                format!(
                    "Switching to {}: a new session starts with the next message.",
                    new.label_snapshot.agent
                ),
                serde_json::json!({
                    "reason": "switch",
                    "agent_type": new.agent_type,
                    "agent_instance": new.pick().fixed,
                    "agent": new.label_snapshot.agent,
                }),
            )
            .await;
            self.leave_limit().await;
            return;
        }
        if old.agent_options == new.agent_options {
            return;
        }
        // The open segment still on another source (a switch saved before,
        // waiting for the next delivery): it is not this config's session —
        // its snapshot and its live connection are left as they ran, and the
        // pending switch stands.
        if !runs_as(&seg, new) {
            return;
        }
        // Same agent: options apply within the session.
        if let Ok(snapshot) = serde_json::to_string(new) {
            let _ = svc::set_segment_options(&self.db.conn, seg.id, snapshot).await;
        }
        let conn = {
            let st = self.state.lock().await;
            match (&st.connection_id, st.connection_segment) {
                (Some(c), Some(s)) if s == seg.id => Some(c.clone()),
                _ => None,
            }
        };
        // What the agent takes between turns only is set before the next
        // delivery (`ensure_session`).
        let after_turn = match conn {
            Some(conn) => {
                self.set_options(&conn, &new.agent_options, Some(&old.agent_options))
                    .await
            }
            None => false,
        };
        let changed: Vec<serde_json::Value> = new
            .label_snapshot
            .options
            .iter()
            .filter(|o| {
                old.label_snapshot
                    .options
                    .iter()
                    .find(|p| p.id == o.id)
                    .is_none_or(|p| p.value_label != o.value_label)
            })
            .map(|o| serde_json::json!({ "name": o.name, "value": o.value_label }))
            .collect();
        let mode_changed = old.label_snapshot.mode != new.label_snapshot.mode;
        self.marker(
            Some(seg.id),
            "options_changed",
            if after_turn {
                "Options changed, from the next turn on."
            } else {
                "Options changed."
            },
            serde_json::json!({
                "options": changed,
                "after_turn": after_turn,
                "mode": if mode_changed { new.label_snapshot.mode.clone() } else { None },
            }),
        )
        .await;
    }

    /// The language codeg writes in for the owner: the UI's when a request
    /// from it carries one, else the one the settings remember, else the UI
    /// language the owner picked in codeg's settings (in "follow the system"
    /// mode only the UI knows it), else English.
    pub(super) async fn owner_locale(&self, row: &agent_entity::Model, ui: Option<&str>) -> AppLocale {
        if let Some(tag) = ui.map(str::trim).filter(|t| !t.is_empty()) {
            return super::templates::template_locale(tag);
        }
        // The account's: on the primary's row, whichever assistant asks.
        let remembered = if row.kind == BotKind::Primary {
            settings_of(row).locale
        } else {
            match svc::primary_bot(&self.db.conn).await {
                Ok(Some(p)) => settings_of(&p).locale,
                _ => None,
            }
        };
        if let Some(locale) = remembered {
            return locale;
        }
        match crate::commands::system_settings_store::load_system_language_settings(&self.db.conn).await {
            Ok(s) if s.mode == LanguageMode::Manual => s.language,
            _ => AppLocale::En,
        }
    }

    /// Move the working directory. Idle only; the old directory is left as it
    /// is, and the next delivery starts a new segment there. `locale` is the
    /// UI's, for the template files of a directory made anew.
    pub async fn set_workdir(
        &self,
        path: Option<String>,
        locale: Option<&str>,
    ) -> Result<PersonalAgentInfo, String> {
        // A worker converted on upgrade or imported has its own directory
        // made first, with the persona it came with — the move leaves that
        // one as any move leaves the old one, never the persona unwritten.
        super::ready::ensure_worker_ready(&self.db, &self.data_dir, self.bot().await).await?;
        // Settled first: a turn's commit, taken after its turn is done, goes
        // to the directory the turn worked in — never to the new one.
        let moved = {
            let _settling = self.pump_lock.lock().await;
            self.set_workdir_held(path, locale).await
        };
        // A delivery that found the lock held left it to the holder: what
        // waits goes out now, not at the next thing that happens.
        self.nudge();
        moved
    }

    async fn set_workdir_held(
        &self,
        path: Option<String>,
        locale: Option<&str>,
    ) -> Result<PersonalAgentInfo, String> {
        if self.state.lock().await.turn.is_some() {
            return Err("wait for the turn in flight to finish".into());
        }
        let row = self.agent_row().await.ok_or("configure the personal agent first")?;
        let target = match path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => PathBuf::from(p),
            None => workdir::default_workdir_of_bot(&self.data_dir, &row),
        };
        // One spelling of a directory the owner names: no `.` or `..` that
        // could make it look like another than it is. (The default is the
        // data directory's, as configured.)
        if path.as_deref().is_some_and(|p| !p.trim().is_empty()) && !workdir::plain_path(&target) {
            return Err(format!(
                "{} names a directory with . or ..: give its plain path",
                target.display()
            ));
        }
        if target == self.workdir_of(&row) {
            return self.info_of(&row).ok_or_else(|| "unreadable".into());
        }
        // Looked at and taken in one hold: no other assistant takes the same
        // directory meanwhile.
        let _claim = workdir::WORKDIR_CLAIM.lock().await;
        if let Some(other) = self.workdir_taken(row.id, &target).await? {
            return Err(format!(
                "{} is {other}'s working directory, or inside it or around it: pick another",
                target.display()
            ));
        }
        // A project open in codeg is not taken — refused before anything is
        // written into it.
        if crate::db::service::folder_service::other_folder_paths(&self.db.conn)
            .await
            .map_err(|e| e.to_string())?
            .iter()
            .any(|p| workdir::normalized(std::path::Path::new(p)) == workdir::normalized(&target))
        {
            return Err(format!(
                "{} is already open in codeg as a folder; pick another directory",
                target.display()
            ));
        }
        workdir::ensure_bot_workdir(
            &target,
            self.owner_locale(&row, locale).await,
            row.kind == BotKind::Worker,
        )
        .await
        .map_err(|e| e.to_string())?;
        let folder = crate::db::service::folder_service::ensure_personal_folder(
            &self.db.conn,
            &target.to_string_lossy(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let custom = path.filter(|p| !p.trim().is_empty());
        svc::set_workdir(&self.db.conn, row.id, custom, Some(folder.id))
            .await
            .map_err(|e| e.to_string())?;
        // The directory is the assistant's now, and only then guarded.
        workdir::ensure_guard(&target).await;
        if let Ok(Some(seg)) = svc::open_segment(&self.db.conn, self.bot().await).await {
            let _ = svc::set_pending_reason(&self.db.conn, seg.id, Some(SegmentReason::Workdir)).await;
        }
        self.marker(
            self.current_segment_id().await,
            "workdir_changed",
            format!("Working directory moved to {}.", target.display()),
            serde_json::json!({ "path": target.to_string_lossy() }),
        )
        .await;
        let row = self.agent_row().await.ok_or("unreadable")?;
        self.emit(PersonalAgentChange::Agent);
        self.emit(PersonalAgentChange::Status);
        self.info_of(&row).ok_or_else(|| "unreadable".into())
    }

    /// The assistant whose working directory `target` is, is inside, or
    /// holds — any but assistant `me` — by name.
    pub(super) async fn workdir_taken(
        &self,
        me: i32,
        target: &std::path::Path,
    ) -> Result<Option<String>, String> {
        let bots = svc::list_bots(&self.db.conn).await.map_err(|e| e.to_string())?;
        Ok(bots
            .iter()
            .filter(|b| b.id != me)
            .find(|b| workdir::overlaps(&workdir::workdir_of_bot(&self.data_dir, b), target))
            .map(super::messages::display_name))
    }

    /// The owner saved a persona/memory file from the page. The persona and
    /// rules are handed to the agent at the next delivery.
    pub async fn save_file(&self, name: &str, content: &str) -> Result<(), String> {
        let row = self.agent_row().await.ok_or("configure the personal agent first")?;
        if row.kind == BotKind::Worker && name == workdir::USER_FILE {
            return Err("the owner's profile is the primary assistant's: edit it there".into());
        }
        let workdir = self.workdir_of(&row);
        // Written and committed in one hold of the directory's lock: an undo
        // or a draft applied meanwhile never writes over it. Only the file
        // they saved: what a turn left uncommitted stays the turn's, for its
        // memory card (7.7).
        let content = content.to_string();
        workdir::write_for_owner(
            &workdir,
            &[(name, &|_| Some(content.clone()))],
            &format!("owner: edit {name}"),
        )
        .await
        .map_err(|e| e.to_string())?;
        if name == workdir::SOUL_FILE || name == workdir::RULES_FILE {
            if let Ok(Some(seg)) = svc::open_segment(&self.db.conn, self.bot().await).await {
                self.update_segment_state(seg.id, |s| s.persona_resend = true).await;
            }
        }
        // The roster shows the persona's head: every window reads it again.
        if name == workdir::SOUL_FILE {
            self.emit(PersonalAgentChange::Agent);
        }
        // A process skill of theirs is installed as they wrote it (7.8).
        if let Some(skill) = workdir::skill_name_of(name) {
            self.approve_skill(skill, Some(content.as_str())).await?;
            self.resync_skill().await;
        }
        Ok(())
    }

    /// Delete a memory entry the owner no longer wants kept, with its line in
    /// the index.
    pub async fn delete_file(&self, name: &str) -> Result<(), String> {
        // A process skill goes with its folder (7.8).
        if let Some(skill) = workdir::skill_name_of(name) {
            return self.delete_skill(skill).await;
        }
        let row = self.agent_row().await.ok_or("configure the personal agent first")?;
        let workdir = self.workdir_of(&row);
        workdir::delete_entry_for_owner(&workdir, name, &format!("owner: delete {name}"))
            .await
            .map_err(|e| e.to_string())
    }

    /// Whether `connection_id` is the personal agent's current connection —
    /// the only one its tools answer.
    pub async fn is_current_connection(&self, connection_id: &str) -> bool {
        self.state.lock().await.connection_id.as_deref() == Some(connection_id)
    }

    /// The current delivery's batch, for dispatches made during it.
    /// When the delivery running now began; `None` outside one.
    pub(super) async fn turn_started_at(&self) -> Option<DateTime<Utc>> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .filter(|t| t.kind == BatchKind::Delivery)
            .map(|t| t.started_at)
    }

    pub(super) async fn current_batch(&self) -> Option<i32> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .filter(|t| t.kind == BatchKind::Delivery)
            .map(|t| t.batch_id)
    }

    /// The delivery a tool call made now belongs to, and the batches its
    /// ledger lookups cover; `None` outside a delivery (a compaction carries
    /// nobody's call, and a call that came late finds no turn).
    pub(super) async fn ledger_batch(&self) -> Option<(i32, Vec<i32>)> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .filter(|t| t.kind == BatchKind::Delivery)
            .map(|t| (t.batch_id, t.ledger_scope.clone()))
    }

    /// The delivery a `dispatch_wait` call waits in — `None` once no
    /// delivery runs (it ended, or was never one).
    pub(super) async fn waiting_turn(&self) -> Option<WaitingTurn> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .filter(|t| t.kind == BatchKind::Delivery && t.flush.is_none())
            .map(|t| WaitingTurn {
                batch_id: t.batch_id,
                preempted: t.preempted,
                owner_writes: t.owner_writes,
            })
    }

    /// The result cards the running delivery was given from the start (its
    /// events): `dispatch_wait` does not hand them again.
    pub(super) async fn turn_covers(&self, batch_id: i32) -> Vec<i32> {
        self.state
            .lock()
            .await
            .turn
            .as_ref()
            .filter(|t| t.batch_id == batch_id)
            .map(|t| t.covers_from.rows.clone())
            .unwrap_or_default()
    }

    /// `dispatch_wait` handed the delivery of `batch_id` the result card
    /// `row`: its reply may report it. False when that delivery is over.
    pub(super) async fn note_waited(&self, batch_id: i32, row: i32) -> bool {
        let mut st = self.state.lock().await;
        match st.turn.as_mut().filter(|t| t.batch_id == batch_id) {
            Some(t) => {
                if !t.waited.contains(&row) {
                    t.waited.push(row);
                }
                true
            }
            None => false,
        }
    }

    /// The news `dispatch_wait` handed a turn that its reply reported:
    /// settled with the turn (and read), so it is not delivered again.
    async fn settle_waited(&self, turn: &ActiveTurn, reported: &[i32]) {
        let rows: Vec<i32> = turn
            .waited
            .iter()
            .copied()
            .filter(|r| reported.contains(r))
            .collect();
        if rows.is_empty() {
            return;
        }
        let bot = self.bot().await;
        let settled = match svc::settle_waited_events(&self.db.conn, bot, &rows, turn.batch_id).await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!(target: "codeg_lib::personal_agent::engine", 
                    "[personal_agent] news batch {} reported mid-turn not settled: {e}",
                    turn.batch_id
                );
                return;
            }
        };
        if settled.is_empty() {
            return;
        }
        if let Ok(read) = svc::set_result_rows_read(&self.db.conn, bot, &settled, Some(Utc::now())).await {
            self.emit_rows(read.into_iter().map(svc::to_row).collect());
        }
        // A failure held for the owner is decided now, as for the events a
        // turn took (B6).
        if let Some(host) = self.host_ref() {
            host.turn_over(&settled);
        }
    }

    // ── status ──────────────────────────────────────────────────────────────

    pub async fn snapshot(&self) -> PersonalAgentSnapshot {
        let row = self.agent_row().await;
        let agent = row.as_ref().and_then(|r| self.info_of(r));
        let mut status = status_from_db(&self.db, row.as_ref(), EngineHost::Here, &self.data_dir).await;
        let (conn, turn, last_check, last_error) = {
            let st = self.state.lock().await;
            (
                st.connection_id.clone(),
                st.turn.clone(),
                st.last_check.clone(),
                st.last_error.clone(),
            )
        };
        status.connection_id = conn.clone();
        if let Some(t) = turn.as_ref() {
            if let (Some(row_id), Some(token)) = (t.reply_row_id, t.reply_token.as_deref()) {
                let snap = match self.manager.get_state(&t.conn_id).await {
                    Some(state) => state.read().await.reply_turns.snapshot(token),
                    None => None,
                };
                status.live_reply = Some(match snap {
                    Some(s) => LiveReply {
                        row_id,
                        current: s.current,
                        texts: s.texts,
                        ver: s.ver,
                    },
                    None => LiveReply {
                        row_id,
                        current: None,
                        texts: Vec::new(),
                        ver: 0,
                    },
                });
            }
        }
        status.turn = turn.as_ref().map(|t| TurnInfo {
            batch_id: t.batch_id,
            kind: t.kind,
            started_at: t.started_at,
            compaction_initiator: t
                .compaction
                .as_ref()
                .map(|c| c.initiator)
                .or(t.flush.map(|f| f.then)),
            for_owner: !t.owner_row_ids.is_empty(),
            flush: t.flush.is_some(),
        });
        status.last_check = last_check;
        status.last_error = last_error;
        if let Some(conn) = conn.as_deref() {
            if let Some(state) = self.manager.get_state(conn).await {
                let s = state.read().await;
                status.connected = !matches!(
                    s.status,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error
                );
                status.pending_permission = s.pending_permission.is_some();
                status.pending_question =
                    s.pending_question.is_some() || s.pending_plan_approval.is_some();
            }
            status.usage = self
                .context_reading(conn, status.segment.as_ref().and_then(|s| s.conversation_id))
                .await;
            if let (Some(row), Some(seg)) = (row.as_ref(), status.segment.as_ref()) {
                let advertised = match self.manager.get_state(conn).await {
                    Some(state) => state.read().await.available_commands.clone(),
                    None => Vec::new(),
                };
                status.compact_command = compact::resolve_compact_command(
                    settings_of(row).compact_command_for(seg.agent_type),
                    seg.agent_type,
                    &advertised,
                );
            }
        }
        let account = self.account().await;
        PersonalAgentSnapshot {
            agent,
            status,
            account,
        }
    }
}

/// The turn in flight, as the live state reads it (`live`).
pub(super) struct TurnView {
    pub(super) batch_id: i32,
    pub(super) compaction: bool,
    /// The notes before a compaction (7.7).
    pub(super) flush: bool,
    pub(super) conn_id: String,
    /// The tag the connection builds the reply under.
    pub(super) token: Option<String>,
}

impl PersonalAgentEngine {
    pub(super) async fn turn_view(&self) -> Option<TurnView> {
        let st = self.state.lock().await;
        st.turn.as_ref().map(|t| TurnView {
            batch_id: t.batch_id,
            compaction: t.kind == BatchKind::Compaction,
            flush: t.flush.is_some(),
            conn_id: t.conn_id.clone(),
            token: t.reply_token.clone(),
        })
    }
}

/// What `pump` works with: the open segment and its live connection.
struct Session {
    segment: segment_entity::Model,
    conn_id: String,
    folder_id: i32,
    /// The connection is a brand-new session (nothing to compact).
    fresh: bool,
    /// Options the owner chose wait for a turn of the agent's to end
    /// (`set_options`).
    options_wait: bool,
}

enum CompactionStart {
    Started,
    NoCommand,
}

/// The payload of [`PERSONAL_AGENT_CHANGED_EVENT`]: the change with the
/// assistant it is about.
pub fn change_payload(bot_id: i32, change: &PersonalAgentChange) -> serde_json::Value {
    let mut v = serde_json::to_value(change).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(map) = v.as_object_mut() {
        map.insert("bot_id".into(), bot_id.into());
    }
    v
}

/// Whether the turn in flight on `conn_id` waits for a usage limit to reset:
/// the agent does nothing until then, and takes nothing in.
pub(super) fn waits_at_limit(conn_id: &str) -> bool {
    codeg_acp::driver::shell::shell_of(conn_id)
        .is_some_and(|shell| shell.turn_status().waiting_on_limit())
}

/// A fingerprint of a text.
pub(super) fn text_digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `serde`'s snake_case name of an enum value.
pub(super) fn enum_str<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

pub(super) fn settings_of(row: &agent_entity::Model) -> PersonalAgentSettings {
    serde_json::from_str(&row.settings).unwrap_or_default()
}

/// Where an assistant's settings keep the process skills the owner turned
/// off (7.8): `{ "<name>": true }`, one key each, so turning one off or on
/// is a patch of its own key — never a write over another's.
pub(super) const SKILLS_OFF_KEY: &str = "skills_off";

/// Where an assistant's settings keep the version of each process skill
/// that may load (7.8): `{ "<name>": "<content hash>" }`, one key each.
pub(super) const SKILLS_APPROVED_KEY: &str = "skills_approved";

/// What decides which of this assistant's process skills load: the ones
/// turned off, and each one's approved version.
pub fn skill_switches(row: &agent_entity::Model) -> workdir::SkillSwitches {
    let approved = serde_json::from_str::<serde_json::Value>(&row.settings)
        .ok()
        .and_then(|v| {
            v.get(SKILLS_APPROVED_KEY)
                .and_then(|o| o.as_object())
                .map(|o| {
                    o.iter()
                        .filter_map(|(name, h)| h.as_str().map(|h| (name.clone(), h.to_string())))
                        .collect()
                })
        })
        .unwrap_or_default();
    workdir::SkillSwitches {
        off: skills_off(row),
        approved,
    }
}

/// The process skills the owner turned off for this assistant.
pub fn skills_off(row: &agent_entity::Model) -> std::collections::BTreeSet<String> {
    serde_json::from_str::<serde_json::Value>(&row.settings)
        .ok()
        .and_then(|v| {
            v.get(SKILLS_OFF_KEY).and_then(|o| o.as_object()).map(|o| {
                o.iter()
                    .filter(|(_, on)| on.as_bool() == Some(true))
                    .map(|(name, _)| name.clone())
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// Whether a change asked for an agent selection says what it runs on. Only a
/// whole selection can: `{agent_type, options}`, as the tools take it, and a
/// card from before an agent had several sources do not.
fn names_source(asked: &serde_json::Value) -> bool {
    asked.get("label_snapshot").is_some() && asked.get("agent_instance").is_some()
}

/// `planned`, what the change `asked` came to over `old`: one that does not
/// say what it runs on is a change of options, and stays on `old`'s source
/// while it is on the same agent.
pub(super) fn keep_source(
    mut planned: AssistantAgentConfig,
    asked: &serde_json::Value,
    old: Option<&AssistantAgentConfig>,
) -> AssistantAgentConfig {
    if !names_source(asked) {
        if let Some(old) = old.filter(|o| o.agent_type == planned.agent_type) {
            planned.agent_instance = old.agent_instance.clone();
        }
    }
    planned
}

/// A settings value for comparing two: an agent selection that does not say
/// what it runs on (one on a card from before an agent had several sources)
/// reads as by the rules; anything else as it is.
pub(super) fn comparable(value: &serde_json::Value) -> serde_json::Value {
    let mut value = value.clone();
    if value.get("label_snapshot").is_some() {
        if let Some(selection) = value.as_object_mut() {
            selection
                .entry("agent_instance")
                .or_insert(serde_json::Value::Null);
        }
    }
    value
}

/// The change as asked, for a card to replay on accept, when it does not say
/// what the agent runs on: the planned selection with that left out again —
/// accepted after the owner moved to another source of that agent, it lands on
/// that one, not on the one it was planned on. `None` when it was said (or
/// nothing was planned): the planned selection is what is applied.
pub(super) fn source_left_out_op(
    asked: &serde_json::Value,
    planned: &serde_json::Value,
) -> Option<serde_json::Value> {
    if names_source(asked) {
        return None;
    }
    let mut op = planned.clone();
    op.as_object_mut()?.remove("agent_instance");
    Some(op)
}

/// An agent with every option picked, out of the columns a row keeps one in
/// (`instance`: its account column).
fn agent_config_of(
    agent_type: &str,
    instance: Option<&str>,
    options: &str,
    labels: &str,
) -> Option<AssistantAgentConfig> {
    let pick = AgentPick::of_columns(agent_type, instance)?;
    Some(AssistantAgentConfig {
        agent_type: pick.agent,
        agent_instance: pick.fixed,
        agent_options: serde_json::from_str(options).unwrap_or_default(),
        label_snapshot: serde_json::from_str::<AssistantLabelSnapshot>(labels).unwrap_or_else(|_| {
            AssistantLabelSnapshot {
                agent: agent_type.to_string(),
                mode: None,
                options: Vec::new(),
            }
        }),
    })
}

/// The brain, as an assistant stores one; `None` for one with no brain yet
/// (converted on upgrade before there was a primary, D3).
pub(super) fn brain_of(row: &agent_entity::Model) -> Option<AssistantAgentConfig> {
    agent_config_of(
        row.agent_type.as_deref()?,
        row.agent_instance.as_deref(),
        row.agent_options.as_deref().unwrap_or("{}"),
        row.label_snapshot.as_deref().unwrap_or("{}"),
    )
}

/// The source a segment's session is started and resumed on: the one the
/// segment was made on when that is one of `agent_type` (the agent it runs
/// with), else `agent_type`'s own settings.
pub(super) fn segment_source(
    seg: &segment_entity::Model,
    agent_type: AgentType,
) -> codeg_protocol::agent::AgentInstanceId {
    svc::segment_instance(seg)
        .filter(|instance| instance.kind() == agent_type)
        .unwrap_or_else(|| codeg_protocol::agent::AgentInstanceId::default_for(agent_type))
}

/// Whether `seg`'s session is one of `config`: its agent, on the source fixed
/// for it when one is.
fn runs_as(seg: &segment_entity::Model, config: &AssistantAgentConfig) -> bool {
    let pick = config.pick();
    svc::segment_instance(seg).is_some_and(|ran_on| {
        ran_on.kind() == pick.agent && pick.fixed.is_none_or(|fixed| fixed == ran_on)
    })
}

/// The agent an assistant's work runs on, as it stores it; `None` when it
/// names no agent codeg knows.
pub fn work_of_row(row: &agent_entity::Model) -> Option<AssistantAgentConfig> {
    agent_config_of(
        &row.work_agent_type,
        row.work_agent_instance.as_deref(),
        &row.work_agent_options,
        &row.work_label_snapshot,
    )
}

pub(super) fn to_info(row: &agent_entity::Model, workdir: &std::path::Path) -> Option<PersonalAgentInfo> {
    let brain = brain_of(row);
    Some(PersonalAgentInfo {
        id: row.id,
        name: row.name.clone(),
        avatar: serde_json::from_str::<BotAvatar>(&row.avatar).unwrap_or(BotAvatar::Emoji {
            emoji: "🧭".into(),
            color: "violet".into(),
        }),
        agent_type: brain.as_ref().map(|b| b.agent_type),
        agent_instance: brain.as_ref().and_then(|b| b.agent_instance.clone()),
        agent_options: brain.as_ref().map(|b| b.agent_options.clone()),
        label_snapshot: brain.map(|b| b.label_snapshot),
        work: work_of_row(row),
        work_instructions: row.work_instructions.clone().unwrap_or_default(),
        settings: settings_of(row),
        workdir: workdir.to_string_lossy().to_string(),
        workdir_custom: row.workdir.as_deref().is_some_and(|w| !w.trim().is_empty()),
        folder_id: row.folder_id,
        revision: row.revision,
        created_at: row.created_at,
        updated_at: row.updated_at,
        kind: row.kind,
        uid: row.uid.clone(),
        legacy_assistant_id: row.legacy_assistant_id,
    })
}

pub(super) fn segment_info(seg: &segment_entity::Model) -> Option<SegmentInfo> {
    let snapshot = serde_json::from_str::<AssistantAgentConfig>(&seg.agent_options).ok();
    let state = SegmentState::parse(&seg.state);
    Some(SegmentInfo {
        id: seg.id,
        seq: seg.seq,
        agent_type: AgentType::from_wire(&seg.agent_type)?,
        agent_instance: svc::segment_instance(seg)?,
        label_snapshot: snapshot
            .map(|s| s.label_snapshot)
            .unwrap_or_else(|| AssistantLabelSnapshot {
                agent: seg.agent_type.clone(),
                mode: None,
                options: Vec::new(),
            }),
        conversation_id: seg.conversation_id,
        agent_session_id: seg.agent_session_id.clone(),
        start_reason: seg.start_reason,
        end_reason: seg.end_reason,
        pending_reason: seg.pending_reason,
        started_at: seg.started_at,
        ended_at: seg.ended_at,
        handoff_size: seg.handoff_size,
        handoff_trimmed: state.handoff_trimmed,
        compactions_auto: seg.compactions_auto,
        compactions_manual: seg.compactions_manual,
        compactions_agent: seg.compactions_agent,
        auto_compact_paused: seg.auto_compact_paused,
    })
}

/// The status as the database alone tells it — all a process that does not
/// run the engine can show.
pub async fn status_from_db(
    db: &AppDatabase,
    row: Option<&agent_entity::Model>,
    engine: EngineHost,
    data_dir: &std::path::Path,
) -> PersonalAgentStatus {
    // Nothing is filed under 0: an assistant not set up has no records.
    let bot = row.map(|r| r.id).unwrap_or(0);
    let segment = svc::open_segment(&db.conn, bot)
        .await
        .ok()
        .flatten()
        .and_then(|s| segment_info(&s));
    let settings = row.map(settings_of).unwrap_or_default();
    let running = svc::count_active_conversation_dispatches(&db.conn, bot)
        .await
        .unwrap_or(0) as u32;
    let queued = svc::queued_conversation_dispatches(&db.conn, bot)
        .await
        .map(|v| v.len() as u32)
        .unwrap_or(0);
    let last_compaction = match segment.as_ref() {
        Some(seg) => svc::last_compaction(&db.conn, seg.id)
            .await
            .ok()
            .flatten()
            .map(|b| {
                let detail = b
                    .detail
                    .as_deref()
                    .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                    .unwrap_or_default();
                let before = detail.get("before").and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.get("percent").and_then(|p| p.as_f64()))
                });
                crate::models::personal_agent::LastCompaction {
                    at: b.ended_at.unwrap_or(b.started_at),
                    initiator: detail
                        .get("initiator")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    status: match b.status {
                        BatchStatus::Running => "running".to_string(),
                        BatchStatus::Completed => "ok".to_string(),
                        BatchStatus::Canceled => "canceled".to_string(),
                        _ => "failed".to_string(),
                    },
                    before_percent: before,
                    after_percent: detail.get("after").and_then(|v| v.as_f64()),
                }
            }),
        None => None,
    };
    let workdir = row.map(|r| workdir::workdir_of_bot(data_dir, r).to_string_lossy().to_string());
    // What the next compaction would send, as far as it is known without a
    // live session: the setting, or the agent's own built-in command. A live
    // session's catalog refines it (see `snapshot`).
    let agent_type = segment
        .as_ref()
        .map(|s| s.agent_type)
        .or_else(|| row.and_then(brain_of).map(|b| b.agent_type));
    let compact_command = agent_type.and_then(|t| {
        compact::resolve_compact_command(settings.compact_command_for(t), t, &[])
    });
    PersonalAgentStatus {
        engine,
        configured: row.is_some(),
        segment,
        connection_id: None,
        connected: false,
        turn: None,
        usage: None,
        auto_compact_percent: settings.auto_compact_percent,
        compact_command,
        last_check: None,
        last_compaction,
        queued_messages: svc::count_queued_owner_rows(&db.conn, bot).await.unwrap_or(0) as u32,
        pending_events: svc::count_pending_events(&db.conn, bot).await.unwrap_or(0) as u32,
        unseen: svc::count_unseen(&db.conn, bot).await.unwrap_or(0) as u32,
        dispatch_running: running,
        dispatch_queued: queued,
        dispatch_limit: settings.dispatch_concurrency,
        pending_permission: false,
        pending_question: false,
        last_error: None,
        workdir,
        live_reply: None,
    }
}

/// Snapshot of an assistant (`None`: the primary) for any process: the
/// engine's own when one runs it here, the database's otherwise.
pub async fn snapshot_any(
    db: &AppDatabase,
    data_dir: &std::path::Path,
    bot: Option<i32>,
) -> PersonalAgentSnapshot {
    if let Some(engine) = engine_for(bot).await {
        return engine.snapshot().await;
    }
    let row = match bot {
        Some(id) => svc::get_bot(&db.conn, id).await,
        None => svc::primary_bot(&db.conn).await,
    }
    .ok()
    .flatten();
    let agent = row
        .as_ref()
        .and_then(|r| to_info(r, &workdir::workdir_of_bot(data_dir, r)));
    // An assistant no engine runs: elsewhere when there is an engine in
    // another process, idle here — a worker nothing runs yet.
    let host = if engine().is_some() {
        EngineHost::Here
    } else {
        EngineHost::Elsewhere
    };
    let status = status_from_db(db, row.as_ref(), host, data_dir).await;
    let account = match svc::primary_bot(&db.conn).await.ok().flatten() {
        Some(p) => crate::models::personal_agent_prefs::AccountView::from_settings(&p.settings),
        None => crate::models::personal_agent_prefs::AccountView::from_settings("{}"),
    };
    PersonalAgentSnapshot {
        agent,
        status,
        account,
    }
}

/// Whether a connection id belongs to a conversation the personal agent
/// dispatched (owner label check, for code that only has the state).
pub fn is_dispatch_owner(owner_window_label: &str) -> bool {
    owner_window_label == DISPATCH_OWNER_LABEL
}

/// The lines codeg adds after the owner's message `row_id` for the
/// assistant: what it brought up (6.8), and — an answer to one of its
/// questions — which (§5.3), and whether its turn's end is to close that
/// question: only while the question still waits on this answer
/// (`linked`, [`matter_svc::still_linked`] as the delivery is put
/// together). The tag says so itself, with the condition the closing is
/// made on: an assistant whose working directory predates the rule reads
/// it there too.
fn owner_notes(
    data: Option<&serde_json::Value>,
    me: i32,
    row_id: i32,
    linked: &std::collections::HashSet<(i32, i32)>,
) -> Vec<String> {
    let mut notes: Vec<String> = super::mentions::hits_in(data)
        .iter()
        .map(|h| super::mentions::delivery_note(h, me))
        .collect();
    if let Some(a) = data.and_then(|d| d.get(matter_svc::ANSWERS_ITEM)) {
        if let Some(id) = a["id"].as_i64().and_then(|id| i32::try_from(id).ok()) {
            let summary = a["summary"].as_str().unwrap_or_default().replace('<', "‹");
            notes.push(if linked.contains(&(id, row_id)) {
                format!(
                    "<codeg-answer matter=\"i{id}\" linked=\"yes\">Question i{id}: {summary} \
                     When your turn ends normally and i{id} still waits on you with this answer, \
                     codeg closes it; if you or the owner change i{id} before then, it stays as \
                     it is when your turn ends.</codeg-answer>"
                )
            } else {
                format!(
                    "<codeg-answer matter=\"i{id}\" linked=\"no\">Question i{id}: {summary} \
                     It changed after the owner answered: codeg leaves i{id} as it is when your \
                     turn ends.</codeg-answer>"
                )
            });
        }
    }
    notes
}

/// The questions the owner rows `rows` answer that still wait on them
/// ([`matter_svc::still_linked`]); none, when it cannot be read — every
/// answer then tells the assistant codeg leaves its question be, the
/// promise that cannot turn out false.
async fn linked_answers<'a>(
    conn: &impl sea_orm::ConnectionTrait,
    rows: impl IntoIterator<Item = (i32, Option<&'a serde_json::Value>)>,
) -> std::collections::HashSet<(i32, i32)> {
    let pairs: Vec<(i32, i32)> = rows
        .into_iter()
        .filter_map(|(row_id, data)| {
            let id = data?.get(matter_svc::ANSWERS_ITEM)?["id"].as_i64()?;
            Some((i32::try_from(id).ok()?, row_id))
        })
        .collect();
    match matter_svc::still_linked(conn, &pairs).await {
        Ok(linked) => linked,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::personal_agent::engine", "[personal_agent] answers' questions not read: {e}");
            Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_state_reads_old_and_partial_json() {
        assert_eq!(SegmentState::parse("{}"), SegmentState::default());
        assert_eq!(SegmentState::parse("not json"), SegmentState::default());
        let s = SegmentState::parse(r#"{"needs_state_card":true}"#);
        assert!(s.needs_state_card);
        assert!(!s.handoff_pending);
    }

    #[test]
    fn enum_names_are_the_wire_names() {
        use crate::db::entities::personal_agent_dispatch::DispatchState;
        assert_eq!(enum_str(&DispatchState::WaitingInput), "waiting_input");
        assert_eq!(enum_str(&SegmentReason::OptionRestart), "option_restart");
    }

    #[test]
    fn a_reply_reports_what_it_names_of_what_it_was_given_and_its_sole_card() {
        let many = Covers { rows: vec![20, 22], sole: None };
        assert_eq!(many.of(&[22, 99, 22]), vec![22], "named and given, once");
        assert!(many.of(&[]).is_empty(), "among many, only what it names");
        let one = Covers { rows: vec![20], sole: Some(20) };
        assert_eq!(one.of(&[]), vec![20]);
        assert_eq!(one.of(&[20]), vec![20]);
        assert!(Covers::default().of(&[20]).is_empty(), "never a card it was not given");
    }

    #[test]
    fn a_checkpoint_keeps_the_markers_of_its_body_apart_from_the_turn_s() {
        let c = ReplyContent::from_checkpoint(Some(
            r#"{"last_text":{"n":3,"text":"The first is done.","quotes":[20]},"quotes":[22,20]}"#,
        ));
        assert_eq!((c.text.as_str(), c.body_quotes, c.quotes), ("The first is done.", vec![20], vec![22, 20]));
        // One written before the body's markers were kept names none.
        let old = ReplyContent::from_checkpoint(Some(r#"{"last_text":{"n":1,"text":"Hi"},"quotes":[22]}"#));
        assert!(old.body_quotes.is_empty());
    }
}
