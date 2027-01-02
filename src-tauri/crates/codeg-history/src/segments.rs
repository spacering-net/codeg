//! Conversation segments (task A24; DESIGN §5B "Segments", §2.3, §16.8): the
//! pieces a conversation that moved between instances is read as.
//!
//! A conversation starts on its original instance and session. Its committed
//! moves (`conversation_instance_move`, folded by `seq`) change that:
//!
//! - `ResumeInGroup` continues the same native session under another instance.
//!   The segment goes on: its instance, external id and store become the move's
//!   `to_*`, and a `segment_boundary` marks the change inside it (an *inner*
//!   boundary).
//! - `FreshWithHandoff` starts a new native session. The segment it leaves ends
//!   at its final store; a new one opens, labelled `s<seq>`, its first item that
//!   move's `segment_boundary`.
//! - `ResumeWithHandoff` goes back to a session the conversation was in before.
//!   It opens a new segment all the same, on what the session holds after the
//!   place it was left at.
//!
//! Every segment, the original included, is read from its final store: `A:x →
//! Fresh B:y → Resume C:y → Fresh D:z` reads A:x, C:y and D:z. Pending and
//! rolled-back moves never happened as far as history goes.
//!
//! # What a segment holds
//!
//! [`Stretch`] says which part of its session is a segment's, and is the only
//! one to say it: from after the opening move's `to_start` to the leaving
//! move's `from_end`, and with it. What is written into a session after the
//! conversation left it (in a terminal) is no part of the conversation until it
//! comes back; then it is the new segment's. `A:x → B:y → A:x` shows every turn
//! of x once. A row that names no end (from before ends were kept) leaves the
//! segment all of its session. [`SegmentReader`] reads segments by it, a session
//! that has several of them once.
//!
//! A session an agent carried on in another one (a Claude `/clear`) is read
//! there only for the segment the conversation is in now. One it has left is
//! what its own file holds, whatever became of the session since.
//!
//! # Labels
//!
//! [`segment_label`] is the `segment` string the history parsers
//! (`AgentParser::read_events`) and the live drivers put in item ids: `s0` for
//! the original segment, `s<seq>` for one the committed move with that `seq`
//! opened. A `segment_boundary` item is
//! `<label>:move:<seq>` ([`Boundary::item_id`]), `<label>` being the segment it
//! stands in. In an item's id the label is all that is the segment's: what
//! follows it ([`within_session`]) names the item in its session, whichever
//! segment shows it. The live items of a session that was come back to are
//! numbered under the new segment's label, and so are they here.
//!
//! # Stores
//!
//! A segment's store is where its session's native files are, recorded on
//! the move rows ([`SegmentStore`]) so reading a segment never depends on its
//! instance still existing (a deleted account keeps its home as a tombstone).
//! The original segment's store is the first move's `from_store`; every later
//! one is the `to_store` of the move that last changed it. When no move names
//! the store of the last segment (a conversation that never moved, a row from
//! before stores were recorded), [`Segment::store`] is `None` and the caller
//! resolves the conversation's current instance.
//!
//! No database or file access; building a launch's store reads Codeg's own
//! environment, which the launched agent inherits.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::ops::Range;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_db_schema::db::entities::conversation_instance_move::{self, MoveStatus};
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, Item, ItemBody, ItemId, ItemStatus, MoveMethod, MoveReason,
    OutReason, TurnId, UserBlock,
};
use serde::{Deserialize, Serialize};

use crate::history_events::{native_call_id, COMPACTION_META_KEY};
use crate::models::{AgentType, ContentBlock, ConversationDetail, MessageTurn, TurnRole};
use crate::parsers::{
    build_agent_parser, build_left_session_parser, carried_on_in, AgentEnv, AgentParser, ParseError,
};

/// The segment label of the conversation's original segment (`None`) or of
/// the one the committed move `seq` opened.
pub fn segment_label(opened_by_move: Option<i32>) -> String {
    match opened_by_move {
        None => "s0".to_owned(),
        Some(seq) => format!("s{seq}"),
    }
}

/// The seq of the move that opened the segment labelled `label`: 0 for the
/// original one.
pub fn opening_seq(label: &str) -> i32 {
    label
        .strip_prefix('s')
        .and_then(|seq| seq.parse().ok())
        .unwrap_or(0)
}

/// The label of the segment that shows the item `id`.
pub fn label_of(id: &ItemId) -> &str {
    id.as_str().split_once(':').map_or("", |(label, _)| label)
}

/// `id` without the segment's label: what names the item in its session.
pub fn within_session(id: &ItemId) -> &str {
    id.as_str().split_once(':').map_or(id.as_str(), |(_, rest)| rest)
}

/// Where a segment's native session store is: the variables its kind's history
/// parser finds the store through, each holding the location the launch
/// effectively used, and nothing else (never a credential).
///
/// # Format
///
/// The JSON the move engine writes into `conversation_instance_move.from_store`
/// / `to_store`: `{"env": {"<VAR>": "<value>", …}}`, `env` left out when empty.
/// The variables are the ones [`SegmentStore::vars`] lists for the kind, and
/// every one of them is there: an absolute path, or `""`, which the parser
/// reads as unset (it never falls through to Codeg's own environment). Build
/// it with [`SegmentStore::from_home`] from the instance's `ResolvedLaunch`,
/// so what a move writes is exactly what history reads; read it back with
/// [`SegmentStore::from_json`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentStore {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
}

/// OpenCode's database variable: a store variable, not a root.
const OPENCODE_DB: &str = "OPENCODE_DB";

/// What ZCode's files are found by, none of them a root: its database is in the
/// user's home, whatever else is moved, and its longest texts are in its storage.
const ZCODE_VARS: [&str; 2] = [
    if cfg!(windows) { "USERPROFILE" } else { "HOME" },
    "ZCODE_STORAGE_DIR",
];

/// One directory root of a kind, as its history parser is pointed at it.
#[derive(Debug, Clone, Copy)]
struct Root {
    /// The root's key in `ResolvedLaunch.home`: the first of the catalog's
    /// `home_vars` for it.
    key: &'static str,
    /// The variable the parser reads the root from.
    var: &'static str,
    /// The directory name the parser joins onto `var`'s value
    /// (`GEMINI_CLI_HOME` → `<value>/.gemini`, `XDG_DATA_HOME` →
    /// `<value>/opencode`); `None` when `var` names the directory itself.
    joined: Option<&'static str>,
    /// The parser can't find the kind's history without it. A root that
    /// isn't is set to `""` when the launch can't locate it, so the parser
    /// takes it from the one that is (Pi's and DeepSeek's `sessions`).
    required: bool,
}

impl Root {
    /// `var` names the root itself.
    const fn dir(var: &'static str) -> Self {
        Self {
            key: var,
            var,
            joined: None,
            required: true,
        }
    }

    /// `var` names the directory the parser joins `joined` onto.
    const fn parent(var: &'static str, joined: &'static str) -> Self {
        Self {
            key: var,
            var,
            joined: Some(joined),
            required: true,
        }
    }

    /// `var` names the root itself, and the parser has a fallback for it.
    const fn optional(var: &'static str) -> Self {
        Self {
            key: var,
            var,
            joined: None,
            required: false,
        }
    }

    /// What `var` is set to for the root at `dir`; `None` when the parser's
    /// rule can't name `dir` (its name isn't `joined`, it has no parent).
    /// Paths that aren't UTF-8 are kept lossily.
    fn value(&self, dir: &Path) -> Option<String> {
        let named = match self.joined {
            None => dir,
            Some(name) if dir.file_name() == Some(OsStr::new(name)) => dir.parent()?,
            Some(_) => return None,
        };
        Some(named.to_string_lossy().into_owned()).filter(|value| !value.is_empty())
    }
}

/// The roots `kind`'s history parser locates its store from (`parsers::*`'s
/// `*_for_env` resolvers), keyed the way `ResolvedLaunch.home` keys them (the
/// first of each root's catalog `home_vars`). A kind whose parser reads no
/// such variable has none.
fn roots(kind: AgentType) -> Vec<Root> {
    match kind {
        AgentType::ClaudeCode => vec![Root::dir("CLAUDE_CONFIG_DIR")],
        AgentType::Codex => vec![Root::dir("CODEX_HOME")],
        // `resolve_gemini_base_dir_from`: `<GEMINI_CLI_HOME>/.gemini`.
        AgentType::Gemini => vec![Root::parent("GEMINI_CLI_HOME", ".gemini")],
        // `resolve_opencode_base_dir_for_env`: `<XDG_DATA_HOME>/opencode`.
        AgentType::OpenCode => vec![Root::parent("XDG_DATA_HOME", "opencode")],
        // `CLINE_DATA_DIR` wins over `CLINE_DIR`.
        AgentType::Cline => vec![Root::dir("CLINE_DATA_DIR")],
        AgentType::Hermes => vec![Root::dir("HERMES_HOME")],
        AgentType::CodeBuddy => vec![Root::dir("CODEBUDDY_CONFIG_DIR")],
        AgentType::KimiCode => vec![Root::dir("KIMI_CODE_HOME")],
        AgentType::Pi => vec![
            Root::dir("PI_CODING_AGENT_DIR"),
            Root::optional("PI_CODING_AGENT_SESSION_DIR"),
        ],
        AgentType::Grok => vec![Root::dir("GROK_HOME")],
        // `CURSOR_CONFIG_DIR` wins over `XDG_CONFIG_HOME`.
        AgentType::Cursor => vec![Root::dir("CURSOR_CONFIG_DIR")],
        AgentType::DeepSeek => vec![
            Root::dir("DSH_HOME"),
            Root::optional("DEEPSEEK_ACP_SESSIONS_ROOT"),
        ],
        // `QODER_CONFIG_DIR` (the directory, its name applied) wins over
        // `QODER_CLI_HOME` / `QODER_CONFIG_DIR_NAME`.
        AgentType::Qoder => vec![Root::dir("QODER_CONFIG_DIR")],
        AgentType::Antigravity => vec![Root::dir("GEMINI_HOME")],
        AgentType::Kiro => vec![Root::dir("KIRO_HOME")],
        AgentType::Copilot => vec![Root::dir("COPILOT_HOME")],
        _ => Vec::new(),
    }
}

/// The environment of a launch with `env_set` / `env_remove` over Codeg's own.
pub fn env_of_launch(env_set: &BTreeMap<String, String>, env_remove: &[String]) -> AgentEnv {
    let mut overlay: BTreeMap<String, String> = env_remove
        .iter()
        .map(|name| (name.clone(), String::new()))
        .collect();
    overlay.extend(
        env_set
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    AgentEnv::from_overrides(overlay)
}

/// The database the OpenCode launched with `env_set` / `env_remove` over
/// Codeg's environment opens, by its own rule (`path.resolve(data,
/// $OPENCODE_DB)`, `parsers::opencode::resolve_opencode_db_path_for_env`)
/// under the resolved `data_dir`: an absolute path, `:memory:` (no history
/// on disk), or `""` for the default `opencode.db` there.
fn opencode_db(
    data_dir: &Path,
    env_set: &BTreeMap<String, String>,
    env_remove: &[String],
) -> String {
    let launch = env_of_launch(env_set, env_remove);
    match launch.var_os(OPENCODE_DB).filter(|name| !name.is_empty()) {
        None => String::new(),
        Some(name) if name == ":memory:" => ":memory:".to_owned(),
        Some(name) => data_dir.join(name).to_string_lossy().into_owned(),
    }
}

impl SegmentStore {
    /// The store of a launch: `home` is `ResolvedLaunch.home` (each root,
    /// keyed by its first home variable, and the directory it effectively
    /// names), `env_set` / `env_remove` its env, read only for a store
    /// variable (OpenCode's `OPENCODE_DB`, resolved against the resolved data
    /// dir, and ZCode's, which has no other). Each root becomes the variable
    /// its parser reads, in the form the parser reads it (`GEMINI_CLI_HOME` is
    /// the parent of the `.gemini` home). `None` when `home` lacks a root the
    /// parser can't do without.
    pub fn from_home(
        kind: AgentType,
        home: &BTreeMap<String, PathBuf>,
        env_set: &BTreeMap<String, String>,
        env_remove: &[String],
    ) -> Option<Self> {
        let mut env = BTreeMap::new();
        for root in roots(kind) {
            match home.get(root.key).and_then(|dir| root.value(dir)) {
                Some(value) => {
                    env.insert(root.var.to_owned(), value);
                }
                None if root.required => return None,
                None => {
                    env.insert(root.var.to_owned(), String::new());
                }
            }
        }
        if kind == AgentType::OpenCode {
            let data_dir = home.get("XDG_DATA_HOME")?;
            env.insert(
                OPENCODE_DB.to_owned(),
                opencode_db(data_dir, env_set, env_remove),
            );
        }
        if kind == AgentType::ZCode {
            let launch = env_of_launch(env_set, env_remove);
            for name in ZCODE_VARS {
                env.insert(name.to_owned(), launch.var(name).unwrap_or_default());
            }
        }
        Some(Self { env })
    }

    /// The `ResolvedLaunch.home` keys [`from_home`](Self::from_home) reads for
    /// `kind`.
    pub fn home_keys(kind: AgentType) -> Vec<&'static str> {
        roots(kind).iter().map(|root| root.key).collect()
    }

    /// Every variable a store of `kind` holds.
    pub fn vars(kind: AgentType) -> Vec<&'static str> {
        let mut vars: Vec<&'static str> = roots(kind).iter().map(|root| root.var).collect();
        if kind == AgentType::OpenCode {
            vars.push(OPENCODE_DB);
        }
        if kind == AgentType::ZCode {
            vars.extend(ZCODE_VARS);
        }
        vars
    }

    /// The variables, by name: only [`vars`](Self::vars) of its kind.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The environment a history parser reads this store with
    /// (`parsers::build_agent_parser`).
    pub fn to_agent_env(&self) -> AgentEnv {
        AgentEnv::from_overrides(self.env.clone())
    }

    /// The column value (see the type docs).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    /// A column value of a `kind` store read back, holding only `kind`'s
    /// [`vars`](Self::vars) (anything else is dropped); `None` when absent,
    /// not this shape, or missing one of those variables (the parser would
    /// take it from Codeg's own environment) or a root it can't do without.
    pub fn from_json(kind: AgentType, raw: Option<&str>) -> Option<Self> {
        let mut store: Self = serde_json::from_str(raw?).ok()?;
        let vars = Self::vars(kind);
        store
            .env
            .retain(|name, _| vars.contains(&name.as_str()));
        if vars.iter().any(|var| !store.env.contains_key(*var)) {
            return None;
        }
        let located = roots(kind)
            .iter()
            .filter(|root| root.required)
            .all(|root| store.env.get(root.var).is_some_and(|value| !value.is_empty()));
        located.then_some(store)
    }
}

/// One change of the instance or the session: a committed move row.
#[derive(Debug, Clone, PartialEq)]
pub struct Boundary {
    pub seq: i32,
    pub from_instance: AgentInstanceId,
    pub to_instance: AgentInstanceId,
    pub method: MoveMethod,
    pub reason: MoveReason,
    /// What was the matter with `from_instance`, and the usage window it was.
    pub because: Option<OutReason>,
    pub window: Option<String>,
    /// The model it goes on with, when that is another one.
    pub model: Option<String>,
    /// The item the move happened after, as the move engine recorded it.
    pub anchor_item: Option<String>,
    /// When it began: a message written later was written after it.
    pub began: DateTime<Utc>,
    /// When it committed (when it was written, for a row with no commit time).
    pub at: DateTime<Utc>,
}

impl Boundary {
    /// Its `segment_boundary` item's id inside the segment labelled `label`.
    pub fn item_id(&self, label: &str) -> ItemId {
        ItemId::new(format!("{label}:move:{}", self.seq))
    }

    /// Its `segment_boundary` item inside the segment labelled `label`: no
    /// turn (it counts with the turn before it), already completed.
    pub fn item(&self, label: &str) -> Item {
        Item {
            id: self.item_id(label),
            turn_id: None,
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(self.at),
            body: ItemBody::SegmentBoundary {
                from_instance: self.from_instance.clone(),
                to_instance: self.to_instance.clone(),
                method: self.method,
                reason: self.reason,
                because: self.because,
                window: self.window.clone(),
                model: self.model.clone(),
            },
        }
    }

    /// The same session on the same instance: nothing to show.
    fn is_reopening(&self) -> bool {
        self.reason == MoveReason::Reopened && !self.method.opens_segment()
    }
}

/// The part of a native session that is a segment's (module docs, "What a
/// segment holds"). The default is all of it.
///
/// The bounds are ids of items as the segment that was left had them, so they
/// are looked for by [`within_session`]. One may not be there: the session was
/// rewritten, or its agent went on in another one (a Claude `/clear`). Without
/// `after` the segment begins where the session does; without `until` it is all
/// of its session. Too much is shown rather than nothing, and the log says so.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stretch {
    /// The label of the conversation's first segment on this session, when
    /// that is another one. The session is read as that segment, once for all
    /// that are on it.
    pub first_label: Option<String>,
    /// The item it begins after; `None`: at the session's start.
    pub after: Option<ItemId>,
    /// The item it ends with; `None`: where the session does.
    pub until: Option<ItemId>,
}

impl Stretch {
    /// What a session holds after the item `to_start` (a move row's column).
    pub fn since(to_start: Option<&str>) -> Self {
        Self {
            after: to_start.map(ItemId::from),
            ..Self::default()
        }
    }

    /// All of a session no other segment is on.
    pub fn is_whole(&self) -> bool {
        *self == Self::default()
    }

    /// Its part of the session's `events`: whole turns, but for one that a
    /// bound goes through. That one starts, and ends, in both segments.
    pub fn of_events(&self, events: &[AgentEvent]) -> Vec<AgentEvent> {
        let Range { start, end } = self.range(events);
        if start == 0 && end == events.len() {
            return events.to_vec();
        }
        let mut kept = Vec::new();
        let mut items: HashSet<&ItemId> = HashSet::new();
        // The turn `start` is in, until it has an item here.
        let mut begun: Option<&AgentEvent> = None;
        let mut open: Option<&TurnId> = None;
        for (index, event) in events.iter().enumerate() {
            let inside = (start..end).contains(&index);
            match event {
                AgentEvent::TurnStarted { .. } if index >= end => break,
                AgentEvent::TurnStarted { .. } if !inside => begun = Some(event),
                AgentEvent::TurnStarted { turn_id, .. } => {
                    begun = None;
                    open = Some(turn_id);
                    kept.push(event.clone());
                }
                AgentEvent::TurnCompleted { turn_id, .. } => {
                    if open == Some(turn_id) {
                        open = None;
                        kept.push(event.clone());
                    }
                    begun = None;
                }
                AgentEvent::ItemUpsert { item } if inside => {
                    // What a call from before did since stays out with it.
                    let parent = item.parent_id.as_ref();
                    if start > 0 && parent.is_some_and(|parent| !items.contains(parent)) {
                        continue;
                    }
                    if let Some(turn) = begun.take() {
                        if let AgentEvent::TurnStarted { turn_id, .. } = turn {
                            open = Some(turn_id);
                        }
                        kept.push(turn.clone());
                    }
                    items.insert(&item.id);
                    kept.push(event.clone());
                }
                _ if inside => kept.push(event.clone()),
                _ => {}
            }
        }
        kept
    }

    /// Its part of the session's parsed `turns`, `events` being the same
    /// session's.
    pub fn of_turns(&self, events: &[AgentEvent], mut turns: Vec<MessageTurn>) -> Vec<MessageTurn> {
        let Range { start, end } = self.turn_range(events, &turns);
        turns.truncate(end);
        turns.drain(..start);
        turns
    }

    /// Where its turns are in the session's.
    fn turn_range(&self, events: &[AgentEvent], turns: &[MessageTurn]) -> Range<usize> {
        let Range { start, end } = self.range(events);
        if start == 0 && end == events.len() {
            return 0..turns.len();
        }
        let shown = shown_in(events, turns);
        let place = |cut| turn_after(events, cut, &shown, turns.len());
        let end = place(end).unwrap_or(turns.len());
        let start = place(start).unwrap_or(0);
        start.min(end)..end
    }

    /// Where its events are in the session's: from the first one when `after`
    /// isn't there, and all of them when `until` isn't, or comes before it.
    fn range(&self, events: &[AgentEvent]) -> Range<usize> {
        let place = |bound: Option<&ItemId>, open: usize| {
            bound.map_or(Some(open), |id| place_after(events, id))
        };
        let start = place(self.after.as_ref(), 0);
        let end = place(self.until.as_ref(), events.len());
        let read = match (start, end) {
            (Some(start), Some(end)) if start <= end => return start..end,
            (None, Some(end)) => 0..end,
            _ => 0..events.len(),
        };
        tracing::warn!(
            target: "codeg_lib::segments",
            after = ?self.after,
            until = ?self.until,
            "a segment's bounds aren't both in its session; more of it is read"
        );
        read
    }
}

fn item_of(event: &AgentEvent) -> Option<&Item> {
    match event {
        AgentEvent::ItemUpsert { item } => Some(item),
        _ => None,
    }
}

/// The index after the item `id` in `events`, whichever segment they are
/// numbered for.
fn place_after(events: &[AgentEvent], id: &ItemId) -> Option<usize> {
    events
        .iter()
        .rposition(|event| {
            item_of(event).is_some_and(|item| within_session(&item.id) == within_session(id))
        })
        .map(|place| place + 1)
}

/// What an item and a block of a parsed turn both show. Text is without its
/// spaces, which the two may trim differently.
#[derive(PartialEq, Eq, Hash)]
enum Part {
    /// A message of the user's.
    Asked(String),
    /// Text of the agent's, or a notice.
    Said(String),
    Thought(String),
    /// A tool call, by its native id: the agent's, or a command the user ran.
    Called(String),
    /// The divider of a context compaction.
    Compacted,
}

impl Part {
    /// `None` for an item a turn's blocks don't tell, and for what a sub-agent
    /// did: that is in its call's result.
    fn of_item(item: &Item) -> Option<Self> {
        if item.parent_id.is_some() {
            return None;
        }
        match &item.body {
            ItemBody::UserMessage { content, .. } => {
                let texts = content.iter().filter_map(|block| match block {
                    UserBlock::Text { text } => Some(text.as_str()),
                    UserBlock::Image { .. } => None,
                });
                Some(Self::Asked(without_spaces(texts)))
            }
            ItemBody::AssistantText { text } | ItemBody::Notice { text, .. } => {
                Some(Self::Said(without_spaces([text.as_str()])))
            }
            ItemBody::Reasoning { text } => Some(Self::Thought(without_spaces([text.as_str()]))),
            ItemBody::ToolCall(call) => native_call_id(call).map(|id| Self::Called(id.to_owned())),
            // History makes one of a compaction only.
            ItemBody::Unmodelled { .. } => Some(Self::Compacted),
            _ => None,
        }
    }

    /// Those of `turn`. The text and images of a message of the user's are one.
    fn of_turn(turn: &MessageTurn) -> Vec<Self> {
        let is_user = matches!(turn.role, TurnRole::User);
        let mut parts = Vec::new();
        if is_user {
            let texts = turn.blocks.iter().filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            });
            let asked = without_spaces(texts);
            let is_image = |block: &ContentBlock| matches!(block, ContentBlock::Image { .. });
            if !asked.is_empty() || turn.blocks.iter().any(is_image) {
                parts.push(Self::Asked(asked));
            }
        }
        parts.extend(turn.blocks.iter().filter_map(|block| match block {
            ContentBlock::Text { text } if !is_user => {
                Some(Self::Said(without_spaces([text.as_str()])))
            }
            ContentBlock::Thinking { text } => Some(Self::Thought(without_spaces([text.as_str()]))),
            ContentBlock::ToolUse { meta: Some(meta), .. }
                if meta.get(COMPACTION_META_KEY).is_some() =>
            {
                Some(Self::Compacted)
            }
            ContentBlock::ToolUse { tool_use_id, .. } => tool_use_id.clone().map(Self::Called),
            _ => None,
        }));
        parts
    }
}

fn without_spaces<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    texts.into_iter().flat_map(str::split_whitespace).collect()
}

/// Which of a session's `turns` shows the item of each of its `events`. Neither
/// has the other's id, but both readers go through the same messages: what an
/// item shows for the third time is what the turns show for the third time.
/// `None` for no item, and for a part the two don't have equally often.
fn shown_in(events: &[AgentEvent], turns: &[MessageTurn]) -> Vec<Option<usize>> {
    let mut parts: HashMap<Part, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (place, event) in events.iter().enumerate() {
        if let Some(part) = item_of(event).and_then(Part::of_item) {
            parts.entry(part).or_default().0.push(place);
        }
    }
    for (place, turn) in turns.iter().enumerate() {
        for part in Part::of_turn(turn) {
            parts.entry(part).or_default().1.push(place);
        }
    }
    let mut shown = vec![None; events.len()];
    for (items, blocks) in parts.into_values() {
        if items.len() == blocks.len() {
            for (item, turn) in items.into_iter().zip(blocks) {
                shown[item] = Some(turn);
            }
        }
    }
    shown
}

/// The first of a session's `turns` from after `events[..cut]`, by the turns
/// its items are `shown` in: the next item's, or the one after the last item's
/// before the cut, whose turn a cut inside of it leaves on that side. `None`
/// when no item's turn is known.
fn turn_after(
    events: &[AgentEvent],
    cut: usize,
    shown: &[Option<usize>],
    turns: usize,
) -> Option<usize> {
    if cut == 0 {
        return Some(0);
    }
    let own = |event: &AgentEvent| item_of(event).is_some_and(|item| item.parent_id.is_none());
    let Some(next) = events[cut..].iter().position(own) else {
        return Some(turns);
    };
    let next = cut + next;
    let left = shown[..cut]
        .iter()
        .rev()
        .find_map(|turn| turn.map(|turn| turn + 1));
    left.max(shown[next])
        .or_else(|| shown[next..].iter().find_map(|turn| *turn))
}

/// The last item of a session's `events`: where a segment that is left ends
/// (`from_end`).
pub fn last_item(events: &[AgentEvent]) -> Option<&ItemId> {
    events.iter().rev().find_map(item_of).map(|item| &item.id)
}

/// Number `events` for the segment `label`.
fn relabel(events: &mut [AgentEvent], label: &str) {
    let renamed = |id: &ItemId| ItemId::new(format!("{label}:{}", within_session(id)));
    for event in events {
        let AgentEvent::ItemUpsert { item } = event else {
            continue;
        };
        item.id = renamed(&item.id);
        item.parent_id = item.parent_id.as_ref().map(renamed);
        match &mut item.body {
            ItemBody::ToolCall(call) => {
                call.subagent_ref = call.subagent_ref.as_ref().map(renamed);
            }
            ItemBody::BackgroundTask { tool_call, .. } => {
                *tool_call = tool_call.as_ref().map(renamed);
            }
            _ => {}
        }
    }
}

/// A segment to read, and where.
#[derive(Debug, Clone, Copy)]
pub struct SegmentAt<'a> {
    /// [`segment_label`].
    pub label: &'a str,
    /// The kind whose session it is, and whose parser reads it.
    pub kind: AgentType,
    /// The environment the session's store is found with.
    pub env: &'a AgentEnv,
    pub external_id: &'a str,
    pub stretch: &'a Stretch,
    /// The conversation is in it now: a session its agent carried on in another
    /// one is read there (module docs, "What a segment holds").
    pub is_current: bool,
}

impl SegmentAt<'_> {
    pub fn parser(&self) -> Box<dyn AgentParser> {
        if self.is_current {
            build_agent_parser(self.kind, self.env)
        } else {
            build_left_session_parser(self.kind, self.env)
        }
    }

    /// What is read for it, the same for every segment on the session.
    fn session(&self) -> SessionRead {
        let carried_on = self
            .is_current
            .then(|| carried_on_in(self.kind, self.env, self.external_id))
            .flatten();
        SessionRead {
            kind: self.kind,
            env: self.env.clone(),
            external_id: carried_on.unwrap_or_else(|| self.external_id.to_owned()),
            label: self
                .stretch
                .first_label
                .as_deref()
                .unwrap_or(self.label)
                .to_owned(),
        }
    }
}

/// A native session's own record, read as the segment `label`.
#[derive(Debug, Clone, PartialEq)]
struct SessionRead {
    kind: AgentType,
    env: AgentEnv,
    external_id: String,
    label: String,
}

impl SessionRead {
    fn parser(&self) -> Box<dyn AgentParser> {
        build_left_session_parser(self.kind, &self.env)
    }
}

/// Reads the segments of one conversation (module docs, "What a segment
/// holds"). A session that several of them are on is parsed once. Blocking.
#[derive(Default)]
pub struct SegmentReader {
    without_images: bool,
    events: Vec<(SessionRead, Vec<AgentEvent>)>,
    details: Vec<(SessionRead, ConversationDetail)>,
}

impl SegmentReader {
    /// One whose items may be without their pictures' data
    /// ([`AgentParser::read_events_without_images`]).
    pub fn without_images() -> Self {
        Self {
            without_images: true,
            ..Self::default()
        }
    }

    fn read(
        &self,
        parser: &dyn AgentParser,
        external_id: &str,
        label: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        if self.without_images {
            parser.read_events_without_images(external_id, label)
        } else {
            parser.read_events(external_id, label)
        }
    }

    /// The segment's items, in its turns.
    pub fn events(&mut self, at: SegmentAt<'_>) -> Result<Vec<AgentEvent>, ParseError> {
        if at.stretch.is_whole() {
            return self.read(&*at.parser(), at.external_id, at.label);
        }
        let mut events = at.stretch.of_events(self.session_events(at)?);
        relabel(&mut events, at.label);
        Ok(events)
    }

    /// The segment's session as its parser's detail has it, with the turns of
    /// all of it: a caller that places what the session knows as a whole does
    /// so before [`Self::cut`].
    pub fn session(&mut self, at: SegmentAt<'_>) -> Result<ConversationDetail, ParseError> {
        if at.stretch.is_whole() {
            return at.parser().get_conversation(at.external_id);
        }
        let session = at.session();
        if let Some((_, detail)) = self.details.iter().find(|(read, _)| *read == session) {
            return Ok(detail.clone());
        }
        let detail = session.parser().get_conversation(&session.external_id)?;
        self.details.push((session, detail.clone()));
        Ok(detail)
    }

    /// Of the `turns` of its session, the segment's.
    pub fn cut(
        &mut self,
        at: SegmentAt<'_>,
        turns: Vec<MessageTurn>,
    ) -> Result<Vec<MessageTurn>, ParseError> {
        if at.stretch.is_whole() {
            return Ok(turns);
        }
        Ok(at.stretch.of_turns(self.session_events(at)?, turns))
    }

    /// How many of the `turns` of `at`'s session one of `stretches`, segments
    /// on that session, still shows: up to the last one's end that shows any.
    pub fn shown(
        &mut self,
        at: SegmentAt<'_>,
        stretches: &[&Stretch],
        turns: &[MessageTurn],
    ) -> Result<usize, ParseError> {
        if stretches.iter().any(|stretch| stretch.is_whole()) {
            return Ok(turns.len());
        }
        let events = self.session_events(at)?;
        let shown = stretches
            .iter()
            .map(|stretch| stretch.turn_range(events, turns))
            .filter(|range| !range.is_empty())
            .map(|range| range.end);
        Ok(shown.max().unwrap_or(0))
    }

    /// The segment's parsed turns.
    pub fn turns(&mut self, at: SegmentAt<'_>) -> Result<Vec<MessageTurn>, ParseError> {
        let turns = self.session(at)?.turns;
        self.cut(at, turns)
    }

    fn session_events(&mut self, at: SegmentAt<'_>) -> Result<&[AgentEvent], ParseError> {
        let session = at.session();
        let known = self.events.iter().position(|(read, _)| *read == session);
        let place = match known {
            Some(place) => place,
            None => {
                let events = self.read(&*session.parser(), &session.external_id, &session.label)?;
                self.events.push((session, events));
                self.events.len() - 1
            }
        };
        Ok(&self.events[place].1)
    }
}

/// One stretch of a conversation read from one native session.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// [`segment_label`].
    pub label: String,
    /// The instance it ended on.
    pub instance: AgentInstanceId,
    pub kind: AgentType,
    /// Its native session; `None` when no row named one.
    pub external_id: Option<String>,
    /// Its final store; `None` when no move names it (see the module docs).
    pub store: Option<SegmentStore>,
    /// What of the session is its.
    pub stretch: Stretch,
    /// When the move that opened it began, just before its session was opened;
    /// `None` for the original.
    pub opened_at: Option<DateTime<Utc>>,
    /// The move into a new session that opened it; `None` for the original.
    pub boundary_before: Option<Boundary>,
    /// The `ResumeInGroup` moves inside it, by `seq`; not the ones that only
    /// opened its session again.
    pub inner_boundaries: Vec<Boundary>,
}

impl Segment {
    fn original(instance: AgentInstanceId, external_id: Option<String>) -> Self {
        Self {
            label: segment_label(None),
            kind: instance.kind(),
            instance,
            external_id,
            store: None,
            stretch: Stretch::default(),
            opened_at: None,
            boundary_before: None,
            inner_boundaries: Vec::new(),
        }
    }

    /// It and where it is read, its store being found with `env`; `None` when
    /// no session was started in it. `is_current`: the conversation is in it.
    pub fn at<'a>(&'a self, env: &'a AgentEnv, is_current: bool) -> Option<SegmentAt<'a>> {
        Some(SegmentAt {
            label: &self.label,
            kind: self.kind,
            env,
            external_id: self.external_id.as_deref()?,
            stretch: &self.stretch,
            is_current,
        })
    }
}

/// Tell the segments on a session an earlier one is on which one that is
/// ([`Stretch::first_label`]).
fn note_first_labels(segments: &mut [Segment]) {
    for index in 1..segments.len() {
        let (earlier, rest) = segments.split_at_mut(index);
        let segment = &mut rest[0];
        segment.stretch.first_label = earlier
            .iter()
            .find(|first| {
                first.kind == segment.kind
                    && first.external_id.is_some()
                    && first.external_id == segment.external_id
            })
            .map(|first| first.label.clone());
    }
}

/// The segments of a conversation that started on `original_instance` with
/// `original_external_id`, from its move rows (in any order, any status):
/// the committed ones folded by `seq` (module docs). Never empty. A row whose
/// instance doesn't parse is skipped; an unknown `method` counts as
/// `ResumeInGroup` and an unknown `reason` as `Manual` (logged once per call).
pub fn fold_segments(
    original_instance: AgentInstanceId,
    original_external_id: Option<String>,
    moves: &[conversation_instance_move::Model],
) -> Vec<Segment> {
    let mut committed: Vec<&conversation_instance_move::Model> = moves
        .iter()
        .filter(|row| row.status == MoveStatus::Committed)
        .collect();
    committed.sort_by_key(|row| row.seq);

    let mut warned = false;
    let mut segments = Vec::new();
    let mut current = Segment::original(original_instance, original_external_id);
    for row in committed {
        let Some(boundary) = boundary_of(row, &mut warned) else {
            continue;
        };
        // The store the segment was on when it moved: the original
        // segment's (its tombstone keeps it), or one an earlier move left
        // unnamed.
        if current.store.is_none() {
            current.store =
                SegmentStore::from_json(boundary.from_instance.kind(), row.from_store.as_deref());
        }
        let to_store =
            SegmentStore::from_json(boundary.to_instance.kind(), row.to_store.as_deref());
        if boundary.method.opens_segment() {
            // What the session was called last (a Claude `/clear` renames it).
            if row.from_external_id.is_some() {
                current.external_id.clone_from(&row.from_external_id);
            }
            current.stretch.until = row.from_end.as_deref().map(ItemId::from);
            let next = Segment {
                label: segment_label(Some(row.seq)),
                kind: boundary.to_instance.kind(),
                instance: boundary.to_instance.clone(),
                external_id: row.to_external_id.clone(),
                store: to_store,
                stretch: Stretch::since(row.to_start.as_deref()),
                opened_at: Some(row.created_at),
                boundary_before: Some(boundary),
                inner_boundaries: Vec::new(),
            };
            segments.push(std::mem::replace(&mut current, next));
        } else {
            current.kind = boundary.to_instance.kind();
            current.instance = boundary.to_instance.clone();
            if let Some(external_id) = &row.to_external_id {
                current.external_id = Some(external_id.clone());
            }
            current.store = to_store;
            if !boundary.is_reopening() {
                current.inner_boundaries.push(boundary);
            }
        }
    }
    segments.push(current);
    note_first_labels(&mut segments);
    segments
}

/// [`fold_segments`] for a conversation as its row stands now: it started on
/// the first committed move's `from_instance` / `from_external_id` (on
/// `current_instance` / `current_external_id` when it never moved), and its
/// last segment is the row's current instance and session. The row is what a
/// commit writes, so it wins over the fold for the last segment: a later id
/// change (a Claude `/clear` rollover) is the row's, and a last segment whose
/// instance isn't the row's loses its store, so the caller resolves the
/// row's instance.
pub fn segments_of(
    current_instance: AgentInstanceId,
    current_external_id: Option<String>,
    moves: &[conversation_instance_move::Model],
) -> Vec<Segment> {
    let first = moves
        .iter()
        .filter(|row| row.status == MoveStatus::Committed)
        .filter_map(|row| Some((row.seq, row.from_instance.parse::<AgentInstanceId>().ok()?, row)))
        .min_by_key(|(seq, ..)| *seq);
    let (original_instance, original_external_id) = match first {
        Some((_, instance, row)) => (instance, row.from_external_id.clone()),
        None => (current_instance.clone(), current_external_id.clone()),
    };
    let mut segments = fold_segments(original_instance, original_external_id, moves);
    if let Some(last) = segments.last_mut() {
        if last.instance != current_instance {
            last.kind = current_instance.kind();
            last.instance = current_instance;
            last.store = None;
        }
        if current_external_id.is_some() {
            last.external_id = current_external_id;
        }
    }
    note_first_labels(&mut segments);
    segments
}

/// `row` as a boundary, committed or about to be; `None` when an instance
/// doesn't parse.
pub fn boundary_of(
    row: &conversation_instance_move::Model,
    warned: &mut bool,
) -> Option<Boundary> {
    let from_instance = row.from_instance.parse::<AgentInstanceId>();
    let to_instance = row.to_instance.parse::<AgentInstanceId>();
    let (Ok(from_instance), Ok(to_instance)) = (from_instance, to_instance) else {
        tracing::warn!(
            target: "codeg_lib::segments",
            conversation_id = row.conversation_id,
            seq = row.seq,
            from_instance = %row.from_instance,
            to_instance = %row.to_instance,
            "a move names an instance that doesn't parse; skipped"
        );
        return None;
    };
    let method = wire::<MoveMethod>(&row.method);
    let reason = wire::<MoveReason>(&row.reason);
    if (method.is_none() || reason.is_none()) && !*warned {
        *warned = true;
        tracing::warn!(
            target: "codeg_lib::segments",
            conversation_id = row.conversation_id,
            seq = row.seq,
            method = %row.method,
            reason = %row.reason,
            "a move has a method or reason this build doesn't know; \
             read as resume_in_group / manual"
        );
    }
    Some(Boundary {
        seq: row.seq,
        from_instance,
        to_instance,
        method: method.unwrap_or(MoveMethod::ResumeInGroup),
        reason: reason.unwrap_or(MoveReason::Manual),
        because: row.failure_code.as_deref().and_then(wire),
        window: row.window_id.clone(),
        model: row.to_model.clone(),
        anchor_item: row.anchor_item.clone(),
        began: row.created_at,
        at: row.committed_at.unwrap_or(row.created_at),
    })
}

/// A snake_case wire value read as its contract enum.
fn wire<T: serde::de::DeserializeOwned>(raw: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok()
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// The items' names in their session, in order.
    pub(crate) fn names(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(item_of)
            .map(|item| within_session(&item.id).to_owned())
            .collect()
    }

    fn assert_whole_turns(case: &str, events: &[AgentEvent]) {
        let mut open: Option<&TurnId> = None;
        for event in events {
            match event {
                AgentEvent::TurnStarted { turn_id, .. } => {
                    assert_eq!(open.replace(turn_id), None, "{case}: a turn inside another");
                }
                AgentEvent::TurnCompleted { turn_id, .. } => {
                    assert_eq!(open.take(), Some(turn_id), "{case}: a turn ends twice");
                }
                _ => assert!(open.is_some(), "{case}: an item outside a turn"),
            }
        }
        assert_eq!(open, None, "{case}: a turn never ends");
    }

    /// How often each message of the user's stands in `events`.
    fn asked(events: &[AgentEvent]) -> BTreeMap<String, usize> {
        let mut asked = BTreeMap::new();
        for item in events.iter().filter_map(item_of) {
            let ItemBody::UserMessage { content, .. } = &item.body else {
                continue;
            };
            let said = content.iter().filter_map(|block| match block {
                UserBlock::Text { text } => Some(text.split_whitespace().collect::<String>()),
                UserBlock::Image { .. } => None,
            });
            *asked.entry(said.collect()).or_default() += 1;
        }
        asked
    }

    /// The same of parsed turns.
    fn asked_in(turns: &[MessageTurn]) -> BTreeMap<String, usize> {
        let mut asked = BTreeMap::new();
        for turn in turns {
            let said = turn.blocks.iter().filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.split_whitespace().collect::<String>()),
                _ => None,
            });
            let said: String = said.collect();
            if matches!(turn.role, TurnRole::User) && !said.is_empty() {
                *asked.entry(said).or_default() += 1;
            }
        }
        asked
    }

    /// Leave `session` after each of its items and come back to it: the
    /// segment before and the one after show every item once, in its order, and
    /// its parsed turns too. Between two turns both readers cut at the same
    /// place. Returns how many of those places had a message to compare.
    pub(crate) fn assert_cuts(case: &str, parser: &dyn AgentParser, session: &str) -> usize {
        let events = parser.read_events(session, "s0").expect("the items");
        let turns = parser.get_conversation(session).expect("the turns").turns;
        let (whole, whole_in_turns) = (asked(&events), asked_in(&turns));
        let mut compared = 0;
        for (place, event) in events.iter().enumerate() {
            let Some(last) = item_of(event).filter(|item| item.parent_id.is_none()) else {
                continue;
            };
            // As the segment that was left numbered it.
            let bound = ItemId::new(format!("s4:{}", within_session(&last.id)));
            let left = Stretch {
                until: Some(bound.clone()),
                ..Stretch::default()
            };
            let back = Stretch {
                first_label: Some("s0".into()),
                after: Some(bound),
                until: None,
            };

            let (before, after) = (left.of_events(&events), back.of_events(&events));
            assert_whole_turns(case, &before);
            assert_whole_turns(case, &after);
            assert_eq!(names(&before).last(), names(std::slice::from_ref(event)).last());
            let mut shown = names(&before);
            shown.extend(names(&after));
            let mut shown = shown.into_iter().peekable();
            for item in events.iter().filter_map(item_of) {
                if shown.peek().is_some_and(|name| name == within_session(&item.id)) {
                    shown.next();
                } else {
                    assert!(item.parent_id.is_some(), "{case}: {} is lost", item.id);
                }
            }
            assert_eq!(shown.next(), None, "{case}: an item twice");

            let turns_before = left.of_turns(&events, turns.clone());
            let turns_after = back.of_turns(&events, turns.clone());
            let ids = |turns: &[MessageTurn]| -> Vec<String> {
                turns.iter().map(|turn| turn.id.clone()).collect()
            };
            let mut parted = ids(&turns_before);
            parted.extend(ids(&turns_after));
            assert_eq!(parted, ids(&turns), "{case}: after {}", last.id);

            if matches!(events.get(place + 1), Some(AgentEvent::TurnCompleted { .. })) {
                let (items, parsed) = (asked(&before), asked_in(&turns_before));
                for (said, times) in &whole {
                    if whole_in_turns.get(said) == Some(times) {
                        assert_eq!(items.get(said), parsed.get(said), "{case}: {said}");
                        compared += 1;
                    }
                }
            }
        }
        compared
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{assert_cuts, names};
    use super::*;
    use crate::parsers::claude::ClaudeParser;
    use crate::parsers::codex::CodexParser;
    use crate::parsers::pi::PiParser;

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid instance id")
    }

    /// The store of `instance`'s kind whose (first) root is `dir`.
    fn store(instance: &str, dir: &str) -> SegmentStore {
        let kind = id(instance).kind();
        let key = SegmentStore::home_keys(kind)[0];
        SegmentStore::from_home(
            kind,
            &BTreeMap::from([(key.to_owned(), PathBuf::from(dir))]),
            &BTreeMap::new(),
            &[],
        )
        .expect("a store")
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("a valid time")
    }

    /// A move row; `stores` = (from, to) home directories.
    fn row(
        seq: i32,
        method: &str,
        from: &str,
        to: &str,
        external_ids: (&str, &str),
        stores: (&str, &str),
        status: MoveStatus,
    ) -> conversation_instance_move::Model {
        conversation_instance_move::Model {
            id: seq,
            conversation_id: 7,
            seq,
            from_instance: from.to_owned(),
            to_instance: to.to_owned(),
            from_external_id: Some(external_ids.0.to_owned()),
            to_external_id: Some(external_ids.1.to_owned()),
            from_store: Some(store(from, stores.0).to_json()),
            to_store: Some(store(to, stores.1).to_json()),
            from_route: None,
            method: method.to_owned(),
            reason: "manual".to_owned(),
            actor: "interactive".to_owned(),
            status,
            anchor_item: Some(format!("anchor-{seq}")),
            failure_code: None,
            window_id: None,
            resets_at: None,
            carried: None,
            from_model: None,
            to_model: None,
            from_selection: None,
            to_selection: None,
            from_end: None,
            to_start: None,
            first_message: None,
            first_message_id: None,
            first_written: None,
            created_at: at(i64::from(seq)),
            committed_at: (status == MoveStatus::Committed).then(|| at(i64::from(seq) + 100)),
            rolled_back_at: None,
        }
    }

    /// `A:x → Fresh B:y → Resume C:y → Fresh D:z`.
    fn example() -> Vec<conversation_instance_move::Model> {
        vec![
            row(
                1,
                "fresh_with_handoff",
                "claude_code",
                "claude_code@b",
                ("x", "y"),
                ("/homes/a", "/homes/b"),
                MoveStatus::Committed,
            ),
            row(
                2,
                "resume_in_group",
                "claude_code@b",
                "claude_code@c",
                ("y", "y"),
                ("/homes/b", "/homes/c"),
                MoveStatus::Committed,
            ),
            row(
                3,
                "fresh_with_handoff",
                "claude_code@c",
                "claude_code@d",
                ("y", "z"),
                ("/homes/c", "/homes/d"),
                MoveStatus::Committed,
            ),
        ]
    }

    /// Each segment as `<label> <instance> <session> <store dir>` (`-` for
    /// none).
    fn reads(segments: &[Segment]) -> Vec<String> {
        segments
            .iter()
            .map(|segment| {
                let dir = segment
                    .store
                    .as_ref()
                    .and_then(|store| store.env().values().next())
                    .map_or("-", String::as_str);
                format!(
                    "{} {} {} {dir}",
                    segment.label,
                    segment.instance,
                    segment.external_id.as_deref().unwrap_or("-"),
                )
            })
            .collect()
    }

    #[test]
    fn labels_are_s0_and_the_opening_moves_seq() {
        assert_eq!(segment_label(None), "s0");
        assert_eq!(segment_label(Some(3)), "s3");
    }

    #[test]
    fn the_design_example_reads_each_segment_once_from_its_final_store() {
        let segments = fold_segments(id("claude_code"), Some("x".into()), &example());
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@c y /homes/c",
                "s3 claude_code@d z /homes/d",
            ]
        );
        assert_eq!(segments[0].boundary_before, None);
        assert!(segments[0].inner_boundaries.is_empty());

        let opened = segments[1].boundary_before.as_ref().expect("s1 opened by a move");
        assert_eq!(opened.seq, 1);
        assert_eq!(opened.method, MoveMethod::FreshWithHandoff);
        assert_eq!(opened.from_instance, id("claude_code"));
        assert_eq!(opened.to_instance, id("claude_code@b"));
        assert_eq!(opened.at, at(101));
        let inner: Vec<(i32, MoveMethod, Option<&str>)> = segments[1]
            .inner_boundaries
            .iter()
            .map(|b| (b.seq, b.method, b.anchor_item.as_deref()))
            .collect();
        assert_eq!(inner, vec![(2, MoveMethod::ResumeInGroup, Some("anchor-2"))]);

        let last = segments[2].boundary_before.as_ref().expect("s3 opened by a move");
        assert_eq!((last.seq, last.method), (3, MoveMethod::FreshWithHandoff));
        assert!(segments[2].inner_boundaries.is_empty());
    }

    #[test]
    fn pending_and_rolled_back_moves_never_happened() {
        let mut moves = example();
        moves[1].status = MoveStatus::Pending;
        moves[2].status = MoveStatus::RolledBack;
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec!["s0 claude_code x /homes/a", "s1 claude_code@b y /homes/b"]
        );
        assert!(segments[1].inner_boundaries.is_empty());
    }

    #[test]
    fn rows_fold_by_seq_whatever_order_they_come_in() {
        let mut moves = example();
        moves.reverse();
        moves.swap(0, 1);
        assert_eq!(
            fold_segments(id("claude_code"), Some("x".into()), &moves),
            fold_segments(id("claude_code"), Some("x".into()), &example())
        );
    }

    #[test]
    fn a_conversation_that_never_moved_is_one_segment_with_no_store() {
        let segments = fold_segments(id("codex@work"), Some("thread-1".into()), &[]);
        assert_eq!(
            segments,
            vec![Segment {
                label: "s0".into(),
                instance: id("codex@work"),
                kind: AgentType::Codex,
                external_id: Some("thread-1".into()),
                store: None,
                stretch: Stretch::default(),
                opened_at: None,
                boundary_before: None,
                inner_boundaries: Vec::new(),
            }]
        );
    }

    #[test]
    fn native_resume_changes_the_segments_instance_and_store_only() {
        let moves = vec![row(
            1,
            "resume_in_group",
            "codex",
            "codex@alt",
            ("t", "t"),
            ("/homes/a", "/homes/b"),
            MoveStatus::Committed,
        )];
        let segments = fold_segments(id("codex"), Some("t".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec!["s0 codex@alt t /homes/b"]
        );
        assert_eq!(segments[0].kind, AgentType::Codex);
        assert_eq!(segments[0].inner_boundaries[0].method, MoveMethod::ResumeInGroup);
    }

    #[test]
    fn an_unknown_method_reads_as_a_native_resume() {
        let mut moves = example();
        moves[0].method = "teleport".into();
        moves[0].reason = "whim".into();
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        // seq 1 no longer opens a segment: s0 continues on B, then C.
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].label, "s0");
        let inner: Vec<(i32, MoveMethod, MoveReason)> = segments[0]
            .inner_boundaries
            .iter()
            .map(|b| (b.seq, b.method, b.reason))
            .collect();
        assert_eq!(
            inner,
            vec![
                (1, MoveMethod::ResumeInGroup, MoveReason::Manual),
                (2, MoveMethod::ResumeInGroup, MoveReason::Manual),
            ]
        );
        assert_eq!(segments[1].label, "s3");
    }

    #[test]
    fn a_row_naming_a_bad_instance_is_skipped() {
        let mut moves = example();
        moves[1].to_instance = "nope@B".into();
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@b y /homes/b",
                "s3 claude_code@d z /homes/d",
            ]
        );
    }

    #[test]
    fn a_store_left_unnamed_is_taken_from_the_next_moves_from_store() {
        // The move into C recorded no store: s1 stays on none until the
        // move out of it names the one it left.
        let mut moves = example();
        moves[1].to_store = None;
        moves[2].from_store = Some(store("claude_code@c", "/homes/c-left").to_json());
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@c y /homes/c-left",
                "s3 claude_code@d z /homes/d",
            ]
        );

        // Nothing to take it from: s0's only from_store doesn't parse, and
        // no move leaves the last segment.
        let mut moves = example();
        moves[0].from_store = Some("not json".into());
        moves[2].to_store = None;
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(segments[0].store, None);
        assert_eq!(segments[1].store, Some(store("claude_code@c", "/homes/c")));
        assert_eq!(segments[2].store, None);
    }

    #[test]
    fn the_conversation_row_wins_for_the_last_segment() {
        // Folded from the rows' own start, with the row's current session.
        let segments = segments_of(id("claude_code@d"), Some("z2".into()), &example());
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@c y /homes/c",
                "s3 claude_code@d z2 /homes/d",
            ]
        );

        // A row on another instance than the fold ends on: resolve the row's.
        let segments = segments_of(id("claude_code@e"), None, &example());
        let last = segments.last().expect("a segment");
        assert_eq!(last.instance, id("claude_code@e"));
        assert_eq!(last.external_id.as_deref(), Some("z"));
        assert_eq!(last.store, None);

        // Never moved: the row is the original.
        let segments = segments_of(id("pi"), Some("p".into()), &[]);
        assert_eq!(reads(&segments), vec!["s0 pi p -"]);
    }

    fn paths(pairs: &[(&str, &Path)]) -> BTreeMap<String, PathBuf> {
        pairs
            .iter()
            .map(|(name, dir)| ((*name).to_owned(), dir.to_path_buf()))
            .collect()
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_store_holds_its_kinds_resolved_locations_and_nothing_else() {
        let home = paths(&[
            ("PI_CODING_AGENT_DIR", Path::new("/homes/pi")),
            ("PI_CODING_AGENT_SESSION_DIR", Path::new("/homes/u/sessions")),
        ]);
        // The launch's own value (a `~` pi expands against the child's home)
        // never replaces the directory it resolved to; a credential and
        // another kind's variable never get in.
        let env_set = vars(&[
            ("PI_CODING_AGENT_SESSION_DIR", "~/sessions"),
            ("ANTHROPIC_API_KEY", "sk-secret"),
            ("CLAUDE_CONFIG_DIR", "/not/pi"),
        ]);
        let pi = SegmentStore::from_home(AgentType::Pi, &home, &env_set, &[]).expect("a store");
        assert_eq!(
            pi.env(),
            &vars(&[
                ("PI_CODING_AGENT_DIR", "/homes/pi"),
                ("PI_CODING_AGENT_SESSION_DIR", "/homes/u/sessions"),
            ])
        );
        let json = pi.to_json();
        assert!(!json.contains("sk-secret"), "{json}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({"env": {
                "PI_CODING_AGENT_DIR": "/homes/pi",
                "PI_CODING_AGENT_SESSION_DIR": "/homes/u/sessions",
            }})
        );
        assert_eq!(
            SegmentStore::from_json(AgentType::Pi, Some(&json)),
            Some(pi.clone())
        );
        assert_eq!(
            pi.to_agent_env(),
            AgentEnv::from_overrides(pi.env().clone())
        );
        assert_eq!(
            crate::parsers::pi::resolve_pi_sessions_dir_for_env(&pi.to_agent_env()),
            PathBuf::from("/homes/u/sessions")
        );
    }

    #[test]
    fn a_root_the_launch_cant_locate() {
        // Pi's session dir has a fallback: unset (never Codeg's own value),
        // so pi takes `sessions` under the agent dir.
        let home = paths(&[("PI_CODING_AGENT_DIR", Path::new("/homes/pi"))]);
        let pi = SegmentStore::from_home(AgentType::Pi, &home, &BTreeMap::new(), &[])
            .expect("a store");
        assert_eq!(
            pi.env(),
            &vars(&[
                ("PI_CODING_AGENT_DIR", "/homes/pi"),
                ("PI_CODING_AGENT_SESSION_DIR", ""),
            ])
        );
        assert_eq!(
            crate::parsers::pi::resolve_pi_sessions_dir_for_env(&pi.to_agent_env()),
            PathBuf::from("/homes/pi").join("sessions")
        );

        // No home to read from: no store, so the caller resolves the
        // instance instead of reading a default directory.
        for kind in [AgentType::Pi, AgentType::ClaudeCode, AgentType::OpenCode] {
            assert_eq!(
                SegmentStore::from_home(kind, &BTreeMap::new(), &BTreeMap::new(), &[]),
                None,
                "{kind:?}"
            );
        }
        // A Gemini home that isn't a `.gemini` directory can't be named.
        let odd = paths(&[("GEMINI_CLI_HOME", Path::new("/homes/g/profile"))]);
        assert_eq!(
            SegmentStore::from_home(AgentType::Gemini, &odd, &BTreeMap::new(), &[]),
            None
        );
        // A kind whose parser reads no location variable.
        assert_eq!(
            SegmentStore::from_home(AgentType::OpenClaw, &BTreeMap::new(), &BTreeMap::new(), &[]),
            Some(SegmentStore::default())
        );
    }

    #[test]
    fn a_stored_store_keeps_only_its_kinds_variables() {
        let raw = r#"{"env": {
            "CLAUDE_CONFIG_DIR": "/homes/c",
            "ANTHROPIC_API_KEY": "sk-secret",
            "HOME": "/elsewhere"
        }}"#;
        let claude = SegmentStore::from_json(AgentType::ClaudeCode, Some(raw)).expect("a store");
        assert_eq!(claude.env(), &vars(&[("CLAUDE_CONFIG_DIR", "/homes/c")]));
        // Read as another kind's, it names none of that kind's roots.
        assert_eq!(SegmentStore::from_json(AgentType::Codex, Some(raw)), None);
        // A root missing or empty: no store.
        for raw in ["{}", r#"{"env": {"CLAUDE_CONFIG_DIR": ""}}"#] {
            assert_eq!(
                SegmentStore::from_json(AgentType::ClaudeCode, Some(raw)),
                None,
                "{raw}"
            );
        }
        // A variable missing, not empty: the parser would inherit Codeg's own.
        for (kind, raw) in [
            (
                AgentType::OpenCode,
                r#"{"env": {"XDG_DATA_HOME": "/homes/x"}}"#,
            ),
            (
                AgentType::Pi,
                r#"{"env": {"PI_CODING_AGENT_DIR": "/homes/pi"}}"#,
            ),
        ] {
            assert_eq!(SegmentStore::from_json(kind, Some(raw)), None, "{raw}");
        }
        assert_eq!(
            SegmentStore::from_json(AgentType::OpenClaw, Some("{}")),
            Some(SegmentStore::default())
        );
        assert_eq!(SegmentStore::default().to_json(), "{}");
        for garbage in ["", "not json", "[1,2]", r#"{"env": 3}"#, r#"{"env": {"A": 1}}"#] {
            assert_eq!(
                SegmentStore::from_json(AgentType::OpenClaw, Some(garbage)),
                None,
                "{garbage:?}"
            );
        }
        assert_eq!(SegmentStore::from_json(AgentType::ClaudeCode, None), None);
    }

    const GEMINI_SESSION_ID: &str = "32c7d221-0553-46c8-ba50-e664719cae7f";

    /// A Gemini chat as Gemini CLI writes it under `<.gemini>/tmp/<alias>/chats`.
    const GEMINI_SESSION: &str = r#"{
  "sessionId": "32c7d221-0553-46c8-ba50-e664719cae7f",
  "projectHash": "abc",
  "startTime": "2026-03-02T04:30:20.796Z",
  "lastUpdated": "2026-03-02T04:33:13.631Z",
  "messages": [
    {
      "id": "u1",
      "timestamp": "2026-03-02T04:30:20.796Z",
      "type": "user",
      "content": [{"text": "hello"}]
    },
    {
      "id": "a1",
      "timestamp": "2026-03-02T04:33:13.631Z",
      "type": "gemini",
      "content": "hi",
      "model": "gemini-3.1-pro-preview"
    }
  ]
}"#;

    /// The session ids `store`'s kind's parser lists.
    fn listed(kind: AgentType, store: &SegmentStore) -> Vec<String> {
        crate::parsers::build_agent_parser(kind, &store.to_agent_env())
            .list_conversations()
            .expect("list the store")
            .into_iter()
            .map(|summary| summary.id)
            .collect()
    }

    /// `ResolvedLaunch.home` names Gemini's `.gemini` directory, and
    /// `GEMINI_CLI_HOME` is the directory above it: the parser joins
    /// `.gemini` on again.
    #[test]
    fn a_gemini_store_finds_the_session_its_launch_wrote() {
        let temp = tempfile::tempdir().expect("a temp dir");
        let account = temp.path().join("account");
        let gemini_home = account.join(".gemini");
        let alias = gemini_home.join("tmp").join("codeg");
        let chats = alias.join("chats");
        std::fs::create_dir_all(&chats).expect("create the chats dir");
        std::fs::write(alias.join(".project_root"), "/work/demo").expect("write the root");
        std::fs::write(
            chats.join("session-2026-03-02T04-30-32c7d221.json"),
            GEMINI_SESSION,
        )
        .expect("write the session");

        let home = paths(&[("GEMINI_CLI_HOME", gemini_home.as_path())]);
        let store = SegmentStore::from_home(AgentType::Gemini, &home, &BTreeMap::new(), &[])
            .expect("a store");
        assert_eq!(
            store.env(),
            &BTreeMap::from([(
                "GEMINI_CLI_HOME".to_owned(),
                account.to_string_lossy().into_owned()
            )])
        );
        assert_eq!(listed(AgentType::Gemini, &store), vec![GEMINI_SESSION_ID]);
        let stored = SegmentStore::from_json(AgentType::Gemini, Some(&store.to_json()));
        assert_eq!(stored.as_ref(), Some(&store));
    }

    /// An OpenCode database with one session (the tables and columns the
    /// parser reads, as `tests/parsers_snapshot.rs` builds them).
    fn write_opencode_db(path: &Path, session: &str) {
        let t0: i64 = 1_772_020_800_000;
        let conn = rusqlite::Connection::open(path).expect("open the database");
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, \
             title TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, \
             time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, \
             time_created INTEGER, data TEXT);",
        )
        .expect("create the tables");
        conn.execute(
            "INSERT INTO session (id, directory, title, time_created, time_updated) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![session, "/work/demo", "demo", t0, t0 + 4_000],
        )
        .expect("insert the session");
        let messages = [
            (
                format!("{session}-u"),
                t0 + 500,
                serde_json::json!({"role": "user", "time": {"created": t0 + 500}}),
                "hello",
            ),
            (
                format!("{session}-a"),
                t0 + 2_000,
                serde_json::json!({
                    "role": "assistant",
                    "modelID": "claude-sonnet-4-6",
                    "time": {"created": t0 + 2_000, "completed": t0 + 3_000},
                }),
                "hi",
            ),
        ];
        for (message, at, data, text) in messages {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![message, session, at, data.to_string()],
            )
            .expect("insert a message");
            let part = serde_json::json!({"type": "text", "text": text}).to_string();
            conn.execute(
                "INSERT INTO part (id, message_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![format!("{message}-p"), message, at, part],
            )
            .expect("insert a part");
        }
    }

    /// `ResolvedLaunch.home` names OpenCode's `opencode` data dir, and
    /// `XDG_DATA_HOME` is the directory above it; the database the launch
    /// opens is recorded absolute, and an inherited `OPENCODE_DB` the launch
    /// removes stays removed.
    #[test]
    fn an_opencode_store_finds_the_database_its_launch_opened() {
        let temp = tempfile::tempdir().expect("a temp dir");
        let data_home = temp.path().join("data");
        let data_dir = data_home.join("opencode");
        std::fs::create_dir_all(&data_dir).expect("create the data dir");
        write_opencode_db(&data_dir.join("opencode.db"), "oc-default");
        write_opencode_db(&data_dir.join("alt.db"), "oc-alt");
        let home = paths(&[("XDG_DATA_HOME", data_dir.as_path())]);

        let removed = ["OPENCODE_DB".to_owned()];
        let store = SegmentStore::from_home(AgentType::OpenCode, &home, &BTreeMap::new(), &removed)
            .expect("a store");
        assert_eq!(
            store.env(),
            &BTreeMap::from([
                ("OPENCODE_DB".to_owned(), String::new()),
                (
                    "XDG_DATA_HOME".to_owned(),
                    data_home.to_string_lossy().into_owned()
                ),
            ])
        );
        assert_eq!(listed(AgentType::OpenCode, &store), vec!["oc-default"]);

        // A relative `OPENCODE_DB` is OpenCode's data dir's: recorded as the
        // absolute path it opened.
        let env_set = vars(&[("OPENCODE_DB", "alt.db")]);
        let store = SegmentStore::from_home(AgentType::OpenCode, &home, &env_set, &[])
            .expect("a store");
        assert_eq!(
            store.env().get("OPENCODE_DB"),
            Some(&data_dir.join("alt.db").to_string_lossy().into_owned())
        );
        assert_eq!(listed(AgentType::OpenCode, &store), vec!["oc-alt"]);
        let stored = SegmentStore::from_json(AgentType::OpenCode, Some(&store.to_json()));
        assert_eq!(stored.as_ref(), Some(&store));
    }

    /// ZCode has no folder of its own that a launch could name: where its files are
    /// is said by the user's home, and by the one variable that moves some of them.
    #[test]
    fn a_zcode_store_is_in_the_home_of_its_launch() {
        let [home, storage] = ZCODE_VARS;
        let env_set = vars(&[(home, "/homes/z")]);
        let removed = [storage.to_owned()];
        let store =
            SegmentStore::from_home(AgentType::ZCode, &BTreeMap::new(), &env_set, &removed)
                .expect("a store");
        assert_eq!(store.env(), &vars(&[(home, "/homes/z"), (storage, "")]));
        let read = |raw: &str| SegmentStore::from_json(AgentType::ZCode, Some(raw));
        assert_eq!(read(&store.to_json()), Some(store));

        let moved = vars(&[(home, "/homes/z"), (storage, "/data/zcode")]);
        let store = SegmentStore::from_home(AgentType::ZCode, &BTreeMap::new(), &moved, &[])
            .expect("a store");
        assert_eq!(store.env(), &moved);
        // One from before Codeg read ZCode's files itself.
        assert_eq!(read("{}"), None);
    }

    /// `A:x → B:y → A:x → C:z → A:x`, each segment left at the item named.
    fn returned_to_twice() -> Vec<conversation_instance_move::Model> {
        let moved = |seq, method, (from, to), ids, from_end: &str, to_start: Option<&str>| {
            conversation_instance_move::Model {
                from_end: Some(from_end.into()),
                to_start: to_start.map(str::to_owned),
                ..row(seq, method, from, to, ids, ("/h/a", "/h/b"), MoveStatus::Committed)
            }
        };
        let (fresh, back) = ("fresh_with_handoff", "resume_with_handoff");
        let (x2, x4) = ("s0:claude:x:2", "s2:claude:x:4");
        vec![
            moved(1, fresh, ("claude_code", "codex"), ("x", "y"), x2, None),
            moved(2, back, ("codex", "claude_code"), ("y", "x"), "s1:codex:y:1", Some(x2)),
            moved(3, fresh, ("claude_code", "pi"), ("x", "z"), x4, None),
            moved(4, back, ("pi", "claude_code"), ("z", "x"), "s3:pi:z:1", Some(x4)),
        ]
    }

    fn stretch(first: Option<&str>, after: Option<&str>, until: Option<&str>) -> Stretch {
        Stretch {
            first_label: first.map(str::to_owned),
            after: after.map(ItemId::from),
            until: until.map(ItemId::from),
        }
    }

    #[test]
    fn a_session_come_back_to_is_told_apart_by_where_it_was_left() {
        let segments = segments_of(id("claude_code"), Some("x".into()), &returned_to_twice());
        let (x2, x4) = ("s0:claude:x:2", "s2:claude:x:4");
        let read: Vec<(&str, Option<&str>, &Stretch)> = segments
            .iter()
            .map(|segment| {
                let session = segment.external_id.as_deref();
                (segment.label.as_str(), session, &segment.stretch)
            })
            .collect();
        assert_eq!(
            read,
            vec![
                ("s0", Some("x"), &stretch(None, None, Some(x2))),
                ("s1", Some("y"), &stretch(None, None, Some("s1:codex:y:1"))),
                ("s2", Some("x"), &stretch(Some("s0"), Some(x2), Some(x4))),
                ("s3", Some("z"), &stretch(None, None, Some("s3:pi:z:1"))),
                ("s4", Some("x"), &stretch(Some("s0"), Some(x4), None)),
            ]
        );
        let opened: Vec<Option<DateTime<Utc>>> =
            segments.iter().map(|segment| segment.opened_at).collect();
        assert_eq!(opened, [None, Some(at(1)), Some(at(2)), Some(at(3)), Some(at(4))]);
    }

    /// Rows from before ends were kept: each segment is all of its session.
    #[test]
    fn a_move_that_names_no_end_leaves_the_whole_session() {
        let segments = fold_segments(id("claude_code"), Some("x".into()), &example());
        assert!(segments.iter().all(|segment| segment.stretch.is_whole()));
    }

    /// The session a segment ended on is the one it was left with, whatever id
    /// it was opened under.
    #[test]
    fn a_segment_left_after_a_clear_is_on_the_session_the_clear_started() {
        let mut moves = returned_to_twice();
        moves.truncate(2);
        moves[1].from_external_id = Some("y2".into());
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(segments[1].external_id.as_deref(), Some("y2"));
    }

    #[test]
    fn an_items_name_in_its_session_is_what_follows_the_label() {
        let item = ItemId::from("s12:codex:thread:turn:tool:x");
        assert_eq!(label_of(&item), "s12");
        assert_eq!(within_session(&item), "codex:thread:turn:tool:x");
        assert_eq!((opening_seq("s0"), opening_seq(label_of(&item))), (0, 12));
    }

    /// Item `name` of session x at `second`, in turn `turn`.
    fn shown(name: &str, turn: &str, second: i64, parent: Option<&str>) -> AgentEvent {
        AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(format!("s0:claude:x:{name}")),
                turn_id: Some(TurnId::from(turn)),
                parent_id: parent.map(|parent| ItemId::new(format!("s0:claude:x:{parent}"))),
                status: ItemStatus::Completed,
                at: Some(at(second)),
                body: ItemBody::AssistantText { text: name.into() },
            },
        }
    }

    fn turn(id: &str, items: Vec<AgentEvent>) -> Vec<AgentEvent> {
        use codeg_protocol::agent::{StopReason, TurnOrigin};
        let mut events = vec![AgentEvent::TurnStarted {
            turn_id: TurnId::from(id),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        }];
        events.extend(items);
        events.push(AgentEvent::TurnCompleted {
            turn_id: TurnId::from(id),
            attempt: 1,
            origin: TurnOrigin::Prompt,
            stop_reason: StopReason::EndTurn,
            failure: None,
        });
        events
    }

    /// Two turns: 1 with a call 2 and what hangs under it, then 4 and 5.
    fn session_x() -> Vec<AgentEvent> {
        let mut events = turn(
            "a",
            vec![
                shown("1", "a", 10, None),
                shown("2", "a", 20, None),
                shown("3", "a", 25, Some("2")),
            ],
        );
        events.extend(turn("b", vec![shown("4", "b", 100, None), shown("5", "b", 110, None)]));
        events
    }

    /// `<turn` and `turn>` around its items' last parts.
    fn outline(events: &[AgentEvent]) -> String {
        let words: Vec<String> = events
            .iter()
            .map(|event| match event {
                AgentEvent::TurnStarted { turn_id, .. } => format!("<{turn_id}"),
                AgentEvent::TurnCompleted { turn_id, .. } => format!("{turn_id}>"),
                AgentEvent::ItemUpsert { item } => {
                    let (_, name) = item.id.as_str().rsplit_once(':').expect("a labelled id");
                    name.to_owned()
                }
                other => format!("{other:?}"),
            })
            .collect();
        words.join(" ")
    }

    #[test]
    fn a_stretch_is_whole_turns_and_the_parts_of_one_a_bound_goes_through() {
        let events = session_x();
        let of = |after: Option<&str>, until: Option<&str>| {
            outline(&stretch(None, after, until).of_events(&events))
        };
        let (all, x3, x5) = ("<a 1 2 3 a> <b 4 5 b>", "s7:claude:x:3", "s7:claude:x:5");
        assert_eq!(of(None, None), all);
        // Between turns, whichever segment the bound was numbered in.
        assert_eq!(of(None, Some(x3)), "<a 1 2 3 a>");
        assert_eq!(of(Some(x3), None), "<b 4 5 b>");
        // Within one: both sides have a turn that starts and ends.
        assert_eq!(of(None, Some("s0:claude:x:4")), "<a 1 2 3 a> <b 4 b>");
        assert_eq!(of(Some("s0:claude:x:4"), None), "<b 5 b>");
        // What a call from before did later is that call's.
        assert_eq!(of(Some("s0:claude:x:2"), None), "<b 4 5 b>");
        // Nothing was added since, or before it was left again.
        assert_eq!(of(Some(x5), None), "");
        assert_eq!(of(Some(x3), Some(x3)), "");
        assert_eq!(of(None, Some(x5)), all);
    }

    /// Without its beginning (it went on in this session after a `/clear`) a
    /// segment still ends where it was left; without its end it is all there.
    #[test]
    fn a_session_that_does_not_hold_a_bound_shows_more_of_it() {
        let events = session_x();
        let of = |after: Option<&str>, until: Option<&str>| {
            outline(&stretch(None, after, until).of_events(&events))
        };
        let (all, gone) = ("<a 1 2 3 a> <b 4 5 b>", "s0:claude:x:gone");
        assert_eq!(of(None, Some(gone)), all);
        assert_eq!(of(Some(gone), None), all);
        assert_eq!(of(Some(gone), Some("s0:claude:x:3")), "<a 1 2 3 a>");
        assert_eq!(of(Some(gone), Some("s0:claude:x:4")), "<a 1 2 3 a> <b 4 b>");
        assert_eq!(of(Some(gone), Some("s0:claude:x:lost")), all);
        // It was cut back to where the conversation came back to it.
        assert_eq!(of(Some("s0:claude:x:5"), Some(gone)), all);
        // It ends before it begins.
        assert_eq!(of(Some("s0:claude:x:3"), Some("s0:claude:x:1")), all);
    }

    #[test]
    fn the_last_item_is_where_a_segment_ends() {
        let events = session_x();
        let last = last_item(&events).expect("an item");
        assert_eq!(last.as_str(), "s0:claude:x:5");
        assert_eq!(last_item(&events[..1]), None);
    }

    fn recordings(kind: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codeg-acp/tests/recordings")
            .join(kind)
    }

    /// Every session of `parser`'s store, cut anywhere.
    fn assert_store_cuts(case: &str, parser: &dyn AgentParser) -> usize {
        let sessions = parser.list_conversations().expect("list the store");
        assert!(!sessions.is_empty(), "{case}: no session");
        sessions
            .iter()
            .map(|session| assert_cuts(case, parser, &session.id))
            .sum()
    }

    #[test]
    fn a_claude_session_is_cut_at_the_same_place_by_both_readers() {
        let mut compared = 0;
        for case in [
            "resume",
            "repeated-prompt",
            "permission",
            "interrupted-stream",
            "narration",
            "subagent",
        ] {
            let store = recordings("claude/2.1.352").join(case).join("transcript/projects");
            compared += assert_store_cuts(case, &ClaudeParser::with_base_dir(store));
        }
        assert!(compared > 0);
    }

    #[test]
    fn a_codex_session_is_cut_at_the_same_place_by_both_readers() {
        let mut compared = 0;
        for case in ["resume", "repeated-prompt", "permission", "interrupted-stream"] {
            let store = recordings("codex/0.179.0").join(case).join("transcript/sessions");
            compared += assert_store_cuts(case, &CodexParser::with_base_dir(store));
        }
        assert!(compared > 0);
    }

    #[test]
    fn a_pi_session_is_cut_at_the_same_place_by_both_readers() {
        let mut compared = 0;
        for case in ["resume", "repeated-prompt", "permission", "interrupted-stream"] {
            let store = recordings("pi/1.10.0").join(case).join("transcript");
            compared += assert_store_cuts(case, &PiParser::with_base_dir(store));
        }
        assert!(compared > 0);
    }

    /// Pi gives a record without a time that of the one before it: a prompt can
    /// be told from the answer before it only by what it says, and one that says
    /// the same as an earlier one only by its place.
    #[test]
    fn turns_of_one_time_are_cut_where_the_items_are() {
        const SESSION: &str = "0b7a4a53-6a0e-4a52-8c5e-6f4fd1a1f7c1";
        let store = tempfile::tempdir().expect("a temp dir");
        let mut lines = vec![serde_json::json!({
            "type": "session",
            "version": 3,
            "id": SESSION,
            "timestamp": "2026-12-21T11:34:40.841Z",
            "cwd": "/w",
        })];
        let said = [
            ("user", "go on"),
            ("assistant", "one"),
            ("user", "go on"),
            ("assistant", "two"),
        ];
        for (place, (role, text)) in said.into_iter().enumerate() {
            lines.push(serde_json::json!({
                "type": "message",
                "id": format!("m{place}"),
                "parentId": place.checked_sub(1).map(|before| format!("m{before}")),
                "message": { "role": role, "content": [{ "type": "text", "text": text }] },
            }));
        }
        let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
        let file = store.path().join(format!("2026_{SESSION}.jsonl"));
        std::fs::write(file, lines.join("\n")).expect("write the session");

        let parser = PiParser::with_base_dir(store.path().to_path_buf());
        assert!(assert_cuts("pi", &parser, SESSION) > 0);
        let events = parser.read_events(SESSION, "s0").expect("the items");
        let turns = parser.get_conversation(SESSION).expect("the turns").turns;
        assert_eq!((names(&events).len(), turns.len()), (4, 4));
        assert!(turns.iter().all(|turn| turn.timestamp == turns[0].timestamp));
        let answered = events.iter().filter_map(item_of).nth(1).expect("an answer");
        let left = Stretch {
            until: Some(answered.id.clone()),
            ..Stretch::default()
        };
        assert_eq!(left.of_turns(&events, turns).len(), 2);
    }

    /// `A:x → B → A:x`: x's file is parsed for the first of the two segments
    /// on it, and serves the second one, whose items are numbered for it.
    #[test]
    fn a_session_with_two_segments_is_parsed_once() {
        const SESSION: &str = "2b23fda0-279c-4a1a-beb3-1dce35f8dca4";
        let recorded = recordings("claude/2.1.352")
            .join("resume/transcript/projects/-NDLIVE-w-resume")
            .join(format!("{SESSION}.jsonl"));
        let home = tempfile::tempdir().expect("a temp dir");
        let project = home.path().join("projects").join("-w");
        std::fs::create_dir_all(&project).expect("create the project dir");
        let file = project.join(format!("{SESSION}.jsonl"));
        std::fs::copy(&recorded, &file).expect("copy the session");

        let env = store("claude_code", home.path().to_str().expect("UTF-8")).to_agent_env();
        let parser = build_agent_parser(AgentType::ClaudeCode, &env);
        let events = parser.read_events(SESSION, "s0").expect("the items");
        let turns = parser.get_conversation(SESSION).expect("the turns").turns;
        assert_eq!(names(&events).len(), 4, "two messages and their answers");
        let answered = item_of(&events[2]).expect("the first answer").id.clone();

        let left = Stretch {
            until: Some(answered.clone()),
            ..Stretch::default()
        };
        let back = Stretch {
            first_label: Some("s0".into()),
            after: Some(answered),
            until: None,
        };
        let at = |label, stretch, is_current| SegmentAt {
            label,
            kind: AgentType::ClaudeCode,
            env: &env,
            external_id: SESSION,
            stretch,
            is_current,
        };
        let mut reader = SegmentReader::default();
        let was = at("s0", &left, false);
        let first = reader.events(was).expect("the first segment");
        let first_turns = reader.turns(was).expect("its turns");
        std::fs::remove_file(&file).expect("drop the file");
        let is = at("s2", &back, true);
        let second = reader.events(is).expect("the second segment");
        let second_turns = reader.turns(is).expect("its turns");

        assert_eq!(names(&first), names(&events)[..2]);
        assert_eq!(names(&second), names(&events)[2..]);
        let labels = |events: &[AgentEvent]| -> HashSet<String> {
            events
                .iter()
                .filter_map(item_of)
                .map(|item| label_of(&item.id).to_owned())
                .collect()
        };
        assert_eq!(labels(&first), HashSet::from(["s0".to_owned()]));
        assert_eq!(labels(&second), HashSet::from(["s2".to_owned()]));
        let asked = |turns: &[MessageTurn]| {
            turns
                .iter()
                .filter(|turn| matches!(turn.role, TurnRole::User))
                .count()
        };
        assert_eq!((asked(&first_turns), asked(&second_turns)), (1, 1));
        assert_eq!(first_turns.len() + second_turns.len(), turns.len());
    }

    /// The live items of a session that was come back to carry the new
    /// segment's label. History reads the session under its first one and
    /// numbers the items over: the same ids as reading it under the new label.
    #[test]
    fn a_relabelled_item_has_the_id_its_live_frame_has() {
        let claude = recordings("claude/2.1.352").join("subagent/transcript/projects");
        let codex = recordings("codex/0.179.0").join("permission/transcript/sessions");
        let pi = recordings("pi/1.10.0").join("permission/transcript");
        let parsers: [Box<dyn AgentParser>; 3] = [
            Box::new(ClaudeParser::with_base_dir(claude)),
            Box::new(CodexParser::with_base_dir(codex)),
            Box::new(PiParser::with_base_dir(pi)),
        ];
        for parser in parsers {
            for session in parser.list_conversations().expect("list the store") {
                let mut events = parser.read_events(&session.id, "s0").expect("the items");
                relabel(&mut events, "s2");
                let live = parser.read_events(&session.id, "s2").expect("the items");
                assert_eq!(events, live, "{}", session.id);
            }
        }
    }

    #[test]
    fn a_boundary_is_an_item_of_its_segment() {
        let segments = fold_segments(id("claude_code"), Some("x".into()), &example());
        let opened = segments[1].boundary_before.as_ref().unwrap();
        let item = opened.item(&segments[1].label);
        assert_eq!(item.id.as_str(), "s1:move:1");
        assert_eq!(item.turn_id, None);
        assert_eq!(item.status, ItemStatus::Completed);
        assert_eq!(item.at, Some(at(101)));
        assert_eq!(
            item.body,
            ItemBody::SegmentBoundary {
                from_instance: id("claude_code"),
                to_instance: id("claude_code@b"),
                method: MoveMethod::FreshWithHandoff,
                reason: MoveReason::Manual,
                because: None,
                window: None,
                model: None,
            }
        );
        let inner = &segments[1].inner_boundaries[0];
        assert_eq!(inner.item_id(&segments[1].label).as_str(), "s1:move:2");
    }

    #[test]
    fn a_boundary_says_what_was_the_matter_and_what_it_goes_on_with() {
        let mut moves = example();
        moves[0].reason = "switched".into();
        moves[0].failure_code = Some("usage_limit".into());
        moves[0].window_id = Some("five_hour".into());
        moves[0].from_model = Some("opus".into());
        moves[0].to_model = Some("glm-5.2".into());
        // As an earlier build wrote it.
        moves[2].reason = "usage_limit_manual".into();
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        let opened = segments[1].boundary_before.as_ref().unwrap();
        assert_eq!(opened.reason, MoveReason::Switched);
        assert_eq!(opened.because, Some(OutReason::UsageLimit));
        assert_eq!(opened.window.as_deref(), Some("five_hour"));
        assert_eq!(opened.model.as_deref(), Some("glm-5.2"));
        let last = segments[2].boundary_before.as_ref().unwrap();
        assert_eq!((last.reason, last.because), (MoveReason::Answered, None));
    }

    #[test]
    fn a_session_opened_again_where_it_was_shows_nothing() {
        let again = |seq, reason: &str| conversation_instance_move::Model {
            reason: reason.to_owned(),
            ..row(
                seq,
                "resume_in_group",
                "codex",
                "codex",
                ("t", "t"),
                ("/homes/a", "/homes/a"),
                MoveStatus::Committed,
            )
        };
        let moves = [again(1, "reopened"), again(2, "source_changed")];
        let segments = fold_segments(id("codex"), Some("t".into()), &moves);
        assert_eq!(reads(&segments), vec!["s0 codex t /homes/a"]);
        let shown: Vec<i32> = segments[0].inner_boundaries.iter().map(|b| b.seq).collect();
        assert_eq!(shown, [2]);
    }
}
