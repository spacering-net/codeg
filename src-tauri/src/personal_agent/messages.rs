//! Assistants working with each other.
//!
//! - **Inputs** (4.11). Every input a delivery carries keeps where its chain
//!   started: an owner's message is its own start; another assistant's
//!   message carries its chain's start and its thread; a dispatch's news
//!   carries the dispatch's. An action names the input it is for (`for`);
//!   with one source in the batch it may leave it out. What is recorded is
//!   the logical input — a resent message's first copy — so the ledger and
//!   the chain hold across resends.
//! - **Messages** (4.8). `bot_message` writes the message, the receiver's
//!   event, a line on each side, the sender's "waiting for an answer"
//!   matter and the thread's count in one transaction, ledgered for a call
//!   made in a delivery. The receiver is woken; an answer wakes the sender.
//! - **Loops** (4.9). On one thread, a pair of assistants going back and
//!   forth past the owner's limit with no progress, or a new request to an
//!   assistant waiting on that thread for someone else, stops the thread and
//!   puts a card in front of the owner. Not a gate on who may write to whom.
//! - **Stops** (4.10). The owner's stop takes the turn with it, and what the
//!   turn set going that nobody has started on yet; what is under way
//!   elsewhere is listed on a card, each with a way to stop it there.
//! - **Mirrors** (4.11). The brain's own question or permission request,
//!   when it is for an input whose chain started at another assistant's
//!   conversation, shows there too; an answer in either place is the one.

use std::sync::Arc;

use serde_json::{json, Value};

use super::engine::PersonalAgentEngine;
use crate::db::entities::personal_agent::{self as agent_entity};
use crate::db::entities::personal_agent_dispatch::{
    self as dispatch_entity, DispatchState,
};
use crate::db::entities::personal_agent_event as event_entity;
use crate::db::entities::personal_agent_item::ItemStatus;
use crate::db::entities::personal_agent_message::{self as message_entity, MessageState};
use crate::db::entities::personal_agent_notice::{NoticeKind, NoticeLevel, NoticeState};
use crate::db::entities::personal_agent_thread::ThreadState;
use crate::db::entities::personal_agent_timeline::TimelineKind;
use crate::db::entities::personal_agent_handoff_source::{HolderKind, SourceKind};
use crate::db::service::personal_agent_handoff_service::{self as hsvc, NewSource};
use crate::db::service::personal_agent_message_service as msvc;
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_service::{
    ItemWrite, LedgerSlot, Ledgered, Lineage, NewNotice, NewRow,
};
use crate::models::personal_agent::{PersonalAgentChange, TimelineRow};

/// Longest message, in characters.
pub const MAX_MESSAGE_CHARS: usize = 20_000;
/// Rounds a pair may go back and forth on a thread with no progress when the
/// owner set none.
pub use crate::models::personal_agent_prefs::DEFAULT_LOOP_ROUNDS;
/// How far back a resent message is followed to its first copy.
const RESEND_CHAIN_MAX: usize = 64;

/// One input of a delivery, as an action names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    /// As the delivery numbers it: `#58` (an owner's message, or an event's
    /// card), `m12` (a message), `e7` (an event with no card).
    pub reference: String,
    /// The logical input: `owner:<first copy>`, `message:<id>`,
    /// `event:<id>`.
    pub logical: String,
    /// Where its chain started.
    pub origin_bot: Option<i32>,
    pub origin_row: Option<i32>,
    /// The thread between assistants it is on.
    pub thread: Option<i32>,
    /// Who or what it is, for the brain and the page.
    pub label: String,
}

impl Input {
    /// Whether it has a start to keep: someone started it.
    fn has_source(&self) -> bool {
        self.origin_row.is_some() || self.thread.is_some()
    }

    /// The source it comes from: inputs of one source are one matter's.
    fn source(&self) -> (Option<i32>, Option<i32>) {
        (self.origin_bot, self.thread)
    }

    /// What an action taken for it inherits.
    pub fn lineage(&self) -> Lineage {
        Lineage {
            origin_bot_id: self.origin_bot,
            origin_row_id: self.origin_row,
            thread_id: self.thread,
            for_input: Some(self.logical.clone()),
        }
    }
}

/// The inputs a delivery carries that have a source, grouped by it: one
/// group is one matter.
fn sources(inputs: &[Input]) -> Vec<Vec<&Input>> {
    let mut groups: Vec<Vec<&Input>> = Vec::new();
    for i in inputs.iter().filter(|i| i.has_source()) {
        match groups.iter_mut().find(|g| g[0].source() == i.source()) {
            Some(g) => g.push(i),
            None => groups.push(vec![i]),
        }
    }
    groups
}

/// The inputs to choose from, for an error asking which one.
fn list_inputs(inputs: &[&Input]) -> String {
    inputs
        .iter()
        .map(|i| format!("{} ({})", i.reference, i.label))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What to do when an action does not say which input it is for.
pub enum Unnamed {
    /// Refuse, listing the inputs (a dispatch, a message).
    Refuse,
    /// Take none: the action is filed under no input (a question, a
    /// permission request — the agent asks once, it does not retry).
    Nothing,
}

/// The key on an owner's message row that marks it typed by them.
pub const TYPED_KEY: &str = "typed";

/// Whether an owner's message row is one they typed themselves.
pub fn typed_row(row: &crate::db::entities::personal_agent_timeline::Model) -> bool {
    row.kind == TimelineKind::Owner
        && row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<Value>(d).ok())
            .and_then(|d| d.get(TYPED_KEY).and_then(|v| v.as_bool()))
            .unwrap_or(false)
}

/// Text with its ends trimmed and every run of whitespace one space.
fn folded(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `quote` is in one of `typed` (the owner's own messages), their
/// spacing aside.
pub fn quote_in(quote: &str, typed: &[String]) -> bool {
    let quote = folded(quote);
    !quote.is_empty() && typed.iter().any(|t| folded(t).contains(&quote))
}

/// Whether two names of an input are the same one: `#58` and `owner:58`,
/// `m4` and `message:4`, `e7` and `event:7`.
fn same_input(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let s = s.trim();
        if let Some(r) = s.strip_prefix("owner:") {
            return format!("#{r}");
        }
        if let Some(r) = s.strip_prefix("message:") {
            return format!("m{r}");
        }
        if let Some(r) = s.strip_prefix("event:") {
            return format!("e{r}");
        }
        s.to_string()
    }
    norm(a) == norm(b)
}

/// Parse a message reference: `m12`, `12`.
fn message_ref(s: &str) -> Option<i32> {
    let s = s.trim();
    let s = s.strip_prefix("message:").unwrap_or(s);
    let s = s.strip_prefix('m').unwrap_or(s);
    s.parse().ok()
}

/// Normalized for the ledger key: case and spacing do not make a message
/// another.
fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The ledger key of a message.
pub fn message_key(to: i32, body: &str, reply_to: Option<i32>, for_input: Option<&str>) -> String {
    format!(
        "message:{to}:{}:{}:{}",
        super::engine::text_digest(&normalize(body)),
        reply_to.map(|r| r.to_string()).unwrap_or_default(),
        for_input.unwrap_or("")
    )
}

/// The first line of a text, cut for a summary.
fn first_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}

/// An assistant's name as the brains read it: the primary may have none
/// (the page then calls it by its role).
/// An assistant the owner @-mentioned, as their composer writes it:
/// `[@name](codeg://bot/<uid>)`, the name backslash-escaped.
static BOT_LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"\[@((?:\\.|[^\]\\\n])*)\]\(codeg://bot/([0-9a-z_-]{1,64})\)")
        .expect("a valid pattern")
});

/// The owner's words as an assistant's brain reads them (D8): each
/// assistant they @-mentioned as "@name (#N)" — its name as it is now, N
/// its number on the team list — and one no longer on it as "@name". No
/// link or routing in it: whether to hand anything over is the brain's own
/// call (`bot_message`). What a queued delivery and a message steered into
/// a turn carry, and what [`PersonalAgentEngine::owner_typed_it`] also
/// takes a quote from.
pub fn owner_text_for_brain(body: &str, bots: &[agent_entity::Model]) -> String {
    if !body.contains("codeg://bot/") {
        return body.to_string();
    }
    BOT_LINK
        .replace_all(body, |caps: &regex::Captures<'_>| {
            let uid = &caps[2];
            match bots
                .iter()
                .find(|b| b.deleted_at.is_none() && b.uid.as_deref() == Some(uid))
            {
                Some(b) => format!("@{} (#{})", display_name(b), b.id),
                None => {
                    let mut label = String::new();
                    let mut escaped = false;
                    for c in caps[1].chars() {
                        if escaped || c != '\\' {
                            label.push(c);
                            escaped = false;
                        } else {
                            escaped = true;
                        }
                    }
                    format!("@{label}")
                }
            }
        })
        .into_owned()
}

pub fn display_name(b: &agent_entity::Model) -> String {
    let name = b.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    match b.kind {
        crate::db::entities::personal_agent::BotKind::Primary => "the primary assistant".into(),
        crate::db::entities::personal_agent::BotKind::Worker => format!("assistant #{}", b.id),
    }
}

/// An assistant as a line or a card shows it.
pub fn bot_face(b: &agent_entity::Model) -> Value {
    json!({
        "id": b.id,
        "name": b.name,
        "avatar": serde_json::from_str::<Value>(&b.avatar).unwrap_or(Value::Null),
        "kind": b.kind,
    })
}

/// A `bot_message` call.
#[derive(Debug, Clone, Default)]
pub struct MessageCall {
    /// The receiver: an id, or a name from `bot_list`.
    pub to: Option<String>,
    pub text: String,
    pub reply_to: Option<String>,
    pub wants_reply: Option<bool>,
    pub for_input: Option<String>,
    /// The inputs it hands on, as named: the owner's words and what came
    /// with them, carried as they are. None: a message between assistants.
    pub sources: Vec<String>,
}

/// A `bot_message` call made concrete (`resolve_message`): what a card
/// asking the owner first keeps, and sends as it is.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ResolvedMessage {
    pub to: i32,
    /// The receiver's name when it was resolved, for the card.
    #[serde(default)]
    pub to_name: String,
    pub body: String,
    pub reply_to: Option<i32>,
    pub wants_reply: bool,
    pub thread: Option<i32>,
    #[serde(default)]
    pub lineage: svc::Lineage,
    /// What it hands on, resolved: its bundle. Empty: it hands on none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<NewSource>,
}

/// How a message is recorded in the ledger.
#[derive(Debug, Clone)]
pub enum MessageAuth {
    /// A delivery's tool call: one per batch and key, across the batches it
    /// re-delivers.
    Ledgered { batch_id: i32, scope: Vec<i32> },
    /// The owner said so on card `notice_id`.
    Card { notice_id: i32 },
    /// Outside any delivery and any card.
    Direct,
    /// codeg's own step under a stable operation id (a plan's step handed
    /// to a work assistant, 7.6): one on record already is not sent again.
    Op { op_id: String },
}

/// What a `bot_message` call came to.
#[derive(Debug, Clone)]
pub struct MessageSent {
    pub message: message_entity::Model,
    pub to_name: String,
    /// A re-delivered turn's same call: the message it sent then.
    pub earlier: bool,
}

/// The states in which a dispatch can still be stopped.
const LIVE: &[DispatchState] = &[
    DispatchState::Queued,
    DispatchState::Running,
    DispatchState::WaitingInput,
    DispatchState::Review,
];

/// What a stop covers.
#[derive(Debug, Clone)]
enum StopScope {
    /// What the turn of this batch set going.
    Batch(i32),
    /// Everything the assistant has going.
    All,
    /// What was set going for this input.
    Input(String),
}

impl PersonalAgentEngine {
    // ── inputs ──────────────────────────────────────────────────────────────

    /// An owner's message's first copy: resending one keeps the input.
    async fn first_copy(&self, row_id: i32) -> i32 {
        let mut id = row_id;
        for _ in 0..RESEND_CHAIN_MAX {
            let from = svc::get_row(&self.db.conn, id)
                .await
                .ok()
                .flatten()
                .and_then(|r| r.data)
                .and_then(|d| serde_json::from_str::<Value>(&d).ok())
                .and_then(|d| d.get("resent_from").and_then(|v| v.as_i64()))
                .and_then(|v| i32::try_from(v).ok());
            match from {
                Some(f) if f != id => id = f,
                _ => break,
            }
        }
        id
    }

    pub(super) async fn owner_input(&self, row_id: i32) -> Input {
        let first = self.first_copy(row_id).await;
        Input {
            reference: format!("#{row_id}"),
            logical: format!("owner:{first}"),
            origin_bot: Some(self.bot().await),
            origin_row: Some(first),
            thread: None,
            label: "the owner".into(),
        }
    }

    /// The message `input` is when it is one `to` sent `me` that still
    /// waits for `me`'s answer.
    async fn answer_owed(
        &self,
        input: Option<&Input>,
        me: i32,
        to: i32,
    ) -> Option<message_entity::Model> {
        let id = input?
            .logical
            .strip_prefix("message:")?
            .parse::<i32>()
            .ok()?;
        msvc::get_message(&self.db.conn, id)
            .await
            .ok()
            .flatten()
            .filter(|m| {
                m.to_bot_id == me
                    && m.from_bot_id == to
                    && m.wants_reply
                    && msvc::LIVE_MESSAGE_STATES.contains(&m.state)
            })
    }

    async fn message_input(&self, m: &message_entity::Model) -> Input {
        let from = svc::get_bot_any(&self.db.conn, m.from_bot_id)
            .await
            .ok()
            .flatten()
            .map(|b| display_name(&b))
            .unwrap_or_else(|| format!("assistant #{}", m.from_bot_id));
        Input {
            reference: format!("m{}", m.id),
            logical: format!("message:{}", m.id),
            origin_bot: m.origin_bot_id.or(Some(m.from_bot_id)),
            origin_row: m.origin_row_id,
            thread: m.thread_id,
            label: format!("a message from {from}"),
        }
    }

    pub(super) async fn event_input(&self, e: &event_entity::Model) -> Option<Input> {
        if e.kind == msvc::MESSAGE_EVENT {
            let id = e
                .payload
                .as_deref()
                .and_then(|p| serde_json::from_str::<Value>(p).ok())
                .and_then(|p| p.get("message_id").and_then(|v| v.as_i64()))
                .and_then(|v| i32::try_from(v).ok())?;
            let m = msvc::get_message(&self.db.conn, id).await.ok().flatten()?;
            return Some(self.message_input(&m).await);
        }
        let card = svc::result_rows_of_events(&self.db.conn, &[e.id])
            .await
            .ok()
            .and_then(|rows| rows.into_iter().next());
        let dispatch = e
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str::<Value>(p).ok())
            .and_then(|p| p.get("dispatch_id").and_then(|v| v.as_i64()))
            .and_then(|v| i32::try_from(v).ok());
        Some(Input {
            reference: match card {
                Some(c) => format!("#{}", c.id),
                None => format!("e{}", e.id),
            },
            logical: format!("event:{}", e.id),
            origin_bot: e.origin_bot_id,
            origin_row: e.origin_row_id,
            thread: e.thread_id,
            label: match dispatch {
                Some(d) => format!("news of dispatch d{d}"),
                None => "an event".into(),
            },
        })
    }

    /// The inputs batch `batch_id` carries: the owner's messages (those it
    /// took in while running too), then the messages and events.
    pub(super) async fn batch_inputs(&self, batch_id: i32) -> Vec<Input> {
        let mut out = Vec::new();
        for o in svc::owner_rows_of_batch(&self.db.conn, batch_id)
            .await
            .unwrap_or_default()
        {
            out.push(self.owner_input(o.id).await);
        }
        for e in svc::events_of_batch(&self.db.conn, batch_id)
            .await
            .unwrap_or_default()
        {
            if let Some(i) = self.event_input(&e).await {
                out.push(i);
            }
        }
        out
    }

    /// One input named by reference — of this assistant's, carried by the
    /// turn or not: `#58`, `m12`, `e7`, or a logical name.
    async fn named_input(&self, name: &str) -> Result<Input, String> {
        let bot = self.bot().await;
        let name = name.trim();
        let unknown = || format!("`for`: {name} is not one of your inputs");
        if let Some(rest) = name
            .strip_prefix("event:")
            .or_else(|| name.strip_prefix('e'))
        {
            if let Ok(id) = rest.parse::<i32>() {
                let e = svc::get_event_of(&self.db.conn, bot, id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(unknown)?;
                return self.event_input(&e).await.ok_or_else(unknown);
            }
        }
        if name.starts_with('m') || name.starts_with("message:") {
            let id = message_ref(name).ok_or_else(unknown)?;
            let m = msvc::get_message(&self.db.conn, id)
                .await
                .map_err(|e| e.to_string())?
                .filter(|m| m.to_bot_id == bot)
                .ok_or_else(unknown)?;
            return Ok(self.message_input(&m).await);
        }
        let digits = name
            .strip_prefix("owner:")
            .or_else(|| name.strip_prefix('#'))
            .unwrap_or(name);
        let id: i32 = digits.parse().map_err(|_| unknown())?;
        let row = svc::get_row_of(&self.db.conn, bot, id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(unknown)?;
        match row.kind {
            TimelineKind::Owner => Ok(self.owner_input(row.id).await),
            TimelineKind::Result => {
                let eid = row.event_id.ok_or_else(unknown)?;
                let e = svc::get_event_of(&self.db.conn, bot, eid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(unknown)?;
                self.event_input(&e).await.ok_or_else(unknown)
            }
            TimelineKind::Exchange => {
                let id = row
                    .ref_id
                    .as_deref()
                    .and_then(message_ref)
                    .ok_or_else(unknown)?;
                let m = msvc::get_message(&self.db.conn, id)
                    .await
                    .map_err(|e| e.to_string())?
                    .filter(|m| m.to_bot_id == bot)
                    .ok_or_else(unknown)?;
                Ok(self.message_input(&m).await)
            }
            _ => Err(unknown()),
        }
    }

    /// The sources a handoff names (`sources`, the one it is `for` among
    /// them), resolved to what goes into a bundle, in the order they were
    /// written: each of this assistant's own — a row of its timeline (an
    /// owner's message, a reply, a result, an exchange), a message to or
    /// from it, an event of its. An owner's message counts as their words
    /// only when they typed it; a message handing on a bundle brings that
    /// bundle in. Work that answers to the owner (`primary` started at one
    /// of their messages) must carry some of their words.
    pub(super) async fn named_inputs(
        &self,
        names: &[String],
        primary: Option<&Input>,
    ) -> Result<Vec<NewSource>, String> {
        let mut wanted: Vec<String> = names
            .iter()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        if let Some(p) = primary {
            if !wanted.iter().any(|n| same_input(n, &p.reference) || same_input(n, &p.logical)) {
                wanted.insert(0, p.reference.clone());
            }
        }
        let mut out: Vec<NewSource> = Vec::new();
        for name in &wanted {
            let got = match self.named_sources(name).await {
                Ok(got) => got,
                Err(()) => return Err(self.unknown_source(name).await),
            };
            for s in got {
                if !out.iter().any(|o| o.input_ref == s.input_ref) {
                    out.push(s);
                }
            }
        }
        out.sort_by_key(|s| s.at);
        // Work that answers to the owner: the input it is for, or one it
        // names, goes back to a message they typed.
        let mut owed = match primary {
            Some(p) => self.owes_owner(p).await,
            None => false,
        };
        for name in &wanted {
            if owed {
                break;
            }
            owed = match self.named_input(name).await {
                Ok(i) => self.owes_owner(&i).await,
                // A message it sent itself (or its line): its chain too.
                Err(_) => match self.own_message_named(name).await {
                    Some(m) => self.owes_owner(&self.message_input(&m).await).await,
                    None => false,
                },
            };
        }
        if owed && !out.iter().any(|s| s.kind == SourceKind::Owner) {
            return Err("this work answers to the owner, and none of their own words are in \
                        `sources`: name the owner's messages it comes from (the one they \
                        typed, and any earlier one it refers to). Handed a request without \
                        them by another assistant: ask it to hand the owner's words on with \
                        `sources`."
                .into());
        }
        Ok(out)
    }

    /// A message this assistant sent, named as `mN` or by its line `#N`.
    async fn own_message_named(&self, name: &str) -> Option<message_entity::Model> {
        let bot = self.bot().await;
        let id = if name.starts_with('m') || name.starts_with("message:") {
            message_ref(name)?
        } else {
            let row_id: i32 = name.strip_prefix('#').unwrap_or(name).parse().ok()?;
            let row = svc::get_row_of(&self.db.conn, bot, row_id).await.ok().flatten()?;
            if row.kind != TimelineKind::Exchange {
                return None;
            }
            row.ref_id.as_deref().and_then(message_ref)?
        };
        msvc::get_message(&self.db.conn, id)
            .await
            .ok()
            .flatten()
            .filter(|m| m.from_bot_id == bot)
    }

    /// Whether `input`'s chain started at a message the owner typed.
    async fn owes_owner(&self, input: &Input) -> bool {
        let Some(row) = input.origin_row else {
            return false;
        };
        svc::get_row(&self.db.conn, row)
            .await
            .ok()
            .flatten()
            .is_some_and(|r| typed_row(&r))
    }

    /// An unknown source refused, with the inputs this turn carries.
    async fn unknown_source(&self, name: &str) -> String {
        let listed = match self.current_batch().await {
            Some(batch) => {
                let inputs = self.batch_inputs(batch).await;
                let refs: Vec<&Input> = inputs.iter().collect();
                list_inputs(&refs)
            }
            None => String::new(),
        };
        if listed.is_empty() {
            format!("`sources`: {name} is not one of your inputs")
        } else {
            format!("`sources`: {name} is not one of your inputs; this turn has {listed}")
        }
    }

    /// What one named source brings: `Err` when it is not this assistant's.
    async fn named_sources(&self, name: &str) -> Result<Vec<NewSource>, ()> {
        let bot = self.bot().await;
        let author = format!("bot:{bot}");
        if let Some(rest) = name.strip_prefix("event:").or_else(|| name.strip_prefix('e')) {
            if let Ok(id) = rest.parse::<i32>() {
                let e = svc::get_event_of(&self.db.conn, bot, id)
                    .await
                    .ok()
                    .flatten()
                    .ok_or(())?;
                return self.event_sources(&e).await;
            }
        }
        if name.starts_with('m') || name.starts_with("message:") {
            let id = message_ref(name).ok_or(())?;
            let m = msvc::get_message(&self.db.conn, id)
                .await
                .ok()
                .flatten()
                .filter(|m| m.to_bot_id == bot || m.from_bot_id == bot)
                .ok_or(())?;
            return Ok(self.message_sources(&m).await);
        }
        let digits = name
            .strip_prefix("owner:")
            .or_else(|| name.strip_prefix('#'))
            .unwrap_or(name);
        let id: i32 = digits.parse().map_err(|_| ())?;
        let row = svc::get_row_of(&self.db.conn, bot, id)
            .await
            .ok()
            .flatten()
            .ok_or(())?;
        match row.kind {
            TimelineKind::Owner => {
                let typed = typed_row(&row);
                let blocks = row
                    .data
                    .as_deref()
                    .and_then(|d| serde_json::from_str::<Value>(d).ok())
                    .and_then(|d| d.get("blocks").cloned())
                    .filter(|b| b.as_array().is_some_and(|a| !a.is_empty()))
                    .map(|b| b.to_string());
                Ok(vec![NewSource {
                    kind: if typed {
                        SourceKind::Owner
                    } else {
                        SourceKind::Assistant
                    },
                    author: "owner".into(),
                    input_ref: format!("#{}", row.id),
                    body: row.body,
                    blocks,
                    at: row.created_at,
                }])
            }
            TimelineKind::Reply | TimelineKind::Result => Ok(vec![NewSource {
                kind: SourceKind::Assistant,
                author,
                input_ref: format!("#{}", row.id),
                body: row.body,
                blocks: None,
                at: row.created_at,
            }]),
            TimelineKind::Exchange => {
                let id = row.ref_id.as_deref().and_then(message_ref).ok_or(())?;
                let m = msvc::get_message(&self.db.conn, id)
                    .await
                    .ok()
                    .flatten()
                    .filter(|m| m.to_bot_id == bot || m.from_bot_id == bot)
                    .ok_or(())?;
                Ok(self.message_sources(&m).await)
            }
            _ => Err(()),
        }
    }

    /// A message as sources: its text, an assistant's notes, and the bundle
    /// it hands on, when it does.
    async fn message_sources(&self, m: &message_entity::Model) -> Vec<NewSource> {
        let mut out = Vec::new();
        if m.has_bundle {
            for s in hsvc::bundle_at(&self.db.conn, (HolderKind::Message, m.id), None)
                .await
                .unwrap_or_default()
            {
                out.push(NewSource {
                    kind: s.kind,
                    author: s.author,
                    input_ref: s.input_ref,
                    body: s.body,
                    blocks: s.blocks,
                    at: s.created_at,
                });
            }
        }
        if !m.body.trim().is_empty() {
            out.push(NewSource {
                kind: SourceKind::RelayNote,
                author: format!("bot:{}", m.from_bot_id),
                input_ref: format!("m{}", m.id),
                body: m.body.clone(),
                blocks: None,
                at: m.created_at,
            });
        }
        out
    }

    /// An event as sources: a pull request's news is codeg's word on what
    /// to see to; another event is context.
    async fn event_sources(&self, e: &event_entity::Model) -> Result<Vec<NewSource>, ()> {
        if e.kind == msvc::MESSAGE_EVENT {
            let id = e
                .payload
                .as_deref()
                .and_then(|p| serde_json::from_str::<Value>(p).ok())
                .and_then(|p| p.get("message_id").and_then(|v| v.as_i64()))
                .and_then(|v| i32::try_from(v).ok())
                .ok_or(())?;
            let m = msvc::get_message(&self.db.conn, id)
                .await
                .ok()
                .flatten()
                .ok_or(())?;
            return Ok(self.message_sources(&m).await);
        }
        // A pull request's news names what the forge reported (check names,
        // titles): data from outside, in its envelope.
        if e.kind == "pr" {
            let body = crate::forge::envelope::forge_untrusted_envelope(
                "the forge",
                &crate::forge::envelope::ForgeSnapshot {
                    title: format!("Pull request news (e{})", e.id),
                    body: Some(e.summary.clone()),
                    labels: Vec::new(),
                    author: Some("codeg's pull request watch".into()),
                },
            );
            return Ok(vec![NewSource {
                kind: SourceKind::External,
                author: "codeg".into(),
                input_ref: format!("e{}", e.id),
                body: body.trim().to_string(),
                blocks: None,
                at: e.created_at,
            }]);
        }
        Ok(vec![NewSource {
            kind: SourceKind::Assistant,
            author: "codeg".into(),
            input_ref: format!("e{}", e.id),
            body: e.summary.clone(),
            blocks: None,
            at: e.created_at,
        }])
    }

    /// The input an action of the turn in flight is for: the one it names,
    /// or — when it names none — the only source the turn carries. Several
    /// sources and none named: refused with the list, or (`Nothing`) none.
    pub(super) async fn input_for(
        &self,
        named: Option<&str>,
        unnamed: Unnamed,
    ) -> Result<Option<Input>, String> {
        if let Some(n) = named.map(str::trim).filter(|n| !n.is_empty()) {
            return self.named_input(n).await.map(Some);
        }
        let Some(batch) = self.current_batch().await else {
            return Ok(None);
        };
        let inputs = self.batch_inputs(batch).await;
        let groups = sources(&inputs);
        match groups.len() {
            0 => Ok(None),
            // One matter: its first input (an owner's message before what
            // came of it).
            1 => Ok(groups[0].first().map(|i| (*i).clone())),
            _ => match unnamed {
                Unnamed::Nothing => Ok(None),
                Unnamed::Refuse => {
                    let all: Vec<&Input> = groups.iter().flatten().copied().collect();
                    Err(format!(
                        "this turn carries inputs from more than one source: {}. Say which one \
                         this is for with `for` (for example \"for\": \"{}\") and call again.",
                        list_inputs(&all),
                        all[0].reference
                    ))
                }
            },
        }
    }

    /// Whether `quote` is the owner's own words in the turn in flight: in
    /// a message of theirs this delivery carries that they typed
    /// themselves — not one a card's button or a hand-over wrote for them.
    /// Outside a delivery nothing is.
    pub(super) async fn owner_typed_it(&self, quote: &str) -> bool {
        #[cfg(test)]
        if self
            .quotes_trusted_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return true;
        }
        let Some(batch) = self.current_batch().await else {
            return false;
        };
        let typed: Vec<String> = svc::owner_rows_of_batch(&self.db.conn, batch)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(typed_row)
            .map(|r| r.body)
            .collect();
        if quote_in(quote, &typed) {
            return true;
        }
        // Or as the brain read them: an assistant @-mentioned is "@name
        // (#N)" there, not the link stored.
        let bots = svc::list_bots(&self.db.conn).await.unwrap_or_default();
        let read: Vec<String> = typed
            .iter()
            .map(|body| owner_text_for_brain(body, &bots))
            .collect();
        quote_in(quote, &read)
    }

    /// What an action for `input` inherits; with none, the chain starts at
    /// this assistant (nobody started it).
    pub(super) async fn lineage_of(&self, input: Option<&Input>) -> Lineage {
        match input {
            Some(i) => i.lineage(),
            None => Lineage {
                origin_bot_id: Some(self.bot().await),
                ..Default::default()
            },
        }
    }

    /// The note a delivery carries when it holds inputs from more than one
    /// source: each action must say which it is for.
    pub(super) fn sources_note(inputs: &[Input]) -> Option<String> {
        let groups = sources(inputs);
        if groups.len() < 2 {
            return None;
        }
        let all: Vec<&Input> = groups.iter().flatten().copied().collect();
        Some(super::cards::sources_note(&list_inputs(&all)))
    }

    // ── messages ────────────────────────────────────────────────────────────

    /// Broadcast a change about another assistant (its own page hears it).
    pub(super) fn emit_for(&self, bot: i32, change: PersonalAgentChange) {
        crate::web::event_bridge::emit_event(
            &self.emitter,
            super::engine::PERSONAL_AGENT_CHANGED_EVENT,
            super::engine::change_payload(bot, &change),
        );
        self.touch_live(bot);
    }

    /// The engine of assistant `bot` in this process, made if need be.
    pub(super) async fn peer(&self, bot: i32) -> Option<Arc<PersonalAgentEngine>> {
        self.host_ref()?.engine_for(Some(bot)).await
    }

    /// The assistant a `to` names: an id, or a name (any case).
    pub(super) async fn receiver(&self, to: &str) -> Result<agent_entity::Model, String> {
        let to = to.trim().trim_start_matches('#');
        if let Ok(id) = to.parse::<i32>() {
            return match svc::get_bot_any(&self.db.conn, id)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(b) if b.deleted_at.is_some() => Err(format!(
                    "{} was deleted and takes no more messages; use bot_list",
                    display_name(&b)
                )),
                Some(b) => Ok(b),
                None => Err(format!("there is no assistant #{id}; use bot_list")),
            };
        }
        let bots = svc::list_bots(&self.db.conn)
            .await
            .map_err(|e| e.to_string())?;
        let wanted = to.to_lowercase();
        bots.into_iter()
            .find(|b| b.name.trim().to_lowercase() == wanted)
            .ok_or_else(|| format!("no assistant is called \"{to}\"; use bot_list"))
    }

    /// The pair limit on a thread: messages between two assistants with no
    /// progress (twice the owner's rounds); 0 is none.
    async fn loop_limit(&self) -> u32 {
        self.prefs().await.loop_rounds * 2
    }

    /// Send a message to another assistant, as `bot_message` does: checked,
    /// written with all it sets going, the receiver woken. A repeat of a
    /// call the ledger holds (a re-delivered turn) sends nothing and gets
    /// the message sent then.
    pub async fn send_message(self: &Arc<Self>, call: MessageCall) -> Result<MessageSent, String> {
        let (resolved, unflagged) = self.resolve_call(call).await?;
        let auth = match self.ledger_batch().await {
            Some((batch_id, scope)) => MessageAuth::Ledgered { batch_id, scope },
            None => MessageAuth::Direct,
        };
        if let Some(refusal) = unflagged {
            // A re-delivered turn's same call still gets what it sent then.
            if let MessageAuth::Ledgered { scope, .. } = &auth {
                if let Some(earlier) = self.sent_before(&resolved, scope).await? {
                    return Ok(earlier);
                }
            }
            return Err(refusal);
        }
        self.send_resolved(resolved, auth).await
    }

    /// A `bot_message` call made concrete: who it goes to, what it
    /// answers, what it is for and the thread it goes on — what a card
    /// keeps, so the message sent is the one shown. Refused, too, when it
    /// writes back to whoever asked without saying whether it is the
    /// answer ([`Self::resolve_call`]).
    pub async fn resolve_message(&self, call: MessageCall) -> Result<ResolvedMessage, String> {
        match self.resolve_call(call).await? {
            (_, Some(refusal)) => Err(refusal),
            (resolved, None) => Ok(resolved),
        }
    }

    /// [`Self::resolve_message`], with its refusal of a call that writes
    /// back to whoever asked, for what they asked, with neither `reply_to`
    /// nor `wants_reply`: the answer, or a question back, or a note on the
    /// way — codeg cannot tell, and only the answer ends their wait (sent as
    /// a new request it would leave them waiting on an answer already given,
    /// and have this one wait on them); and of an answer to a message that
    /// wants none that asks nothing back — an acknowledgement, which only
    /// wakes its receiver for nothing. Handed back beside the message as
    /// it would go, so a re-delivered turn's same call — sent, or on a card,
    /// before this refusal was — is found first.
    pub(super) async fn resolve_call(
        &self,
        call: MessageCall,
    ) -> Result<(ResolvedMessage, Option<String>), String> {
        let me = self
            .agent_row()
            .await
            .ok_or("configure the assistant first")?;
        let body = call.text.trim().to_string();
        if body.is_empty() {
            return Err("`text` is required".into());
        }
        if body.chars().count() > MAX_MESSAGE_CHARS {
            return Err(format!(
                "`text` is longer than {MAX_MESSAGE_CHARS} characters"
            ));
        }
        // An answer goes back to whoever wrote what it answers, on that
        // thread, with that chain.
        let answered = match call
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(r) => {
                let id = message_ref(r).ok_or("`reply_to` takes a message id such as \"m12\"")?;
                let m = msvc::get_message(&self.db.conn, id)
                    .await
                    .map_err(|e| e.to_string())?
                    .filter(|m| m.to_bot_id == me.id)
                    .ok_or_else(|| format!("m{id} is not a message you received"))?;
                Some(m)
            }
            None => None,
        };
        let to = match (
            call.to.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            &answered,
        ) {
            (Some(t), _) => self.receiver(t).await?,
            (None, Some(m)) => svc::get_bot_any(&self.db.conn, m.from_bot_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("the assistant you answer is gone")?,
            (None, None) => return Err("`to` is required; use bot_list".into()),
        };
        if to.deleted_at.is_some() {
            return Err(format!(
                "{} was deleted and takes no more messages; use bot_list",
                display_name(&to)
            ));
        }
        if to.id == me.id {
            return Err("that is you; write to another assistant".into());
        }
        // One with no brain yet reads nothing (D3); it gets one when the
        // primary has one, so this is only before the primary is set up.
        if to.agent_type.is_none() {
            return Err(format!(
                "{} has no brain yet and reads no messages; hand the work to another assistant",
                display_name(&to)
            ));
        }
        if let Some(m) = &answered {
            if m.from_bot_id != to.id {
                return Err(format!(
                    "m{} came from another assistant; an answer goes to whoever wrote it",
                    m.id
                ));
            }
        }
        // What it is for, and so what it inherits: an answer, what it
        // answers; a new request, the input it names (or the only one).
        let input = match &answered {
            Some(m) => Some(self.message_input(m).await),
            None => {
                self.input_for(call.for_input.as_deref(), Unnamed::Refuse)
                    .await?
            }
        };
        let unflagged = if answered.is_none() && call.wants_reply.is_none() {
            self.answer_owed(input.as_ref(), me.id, to.id)
                .await
                .map(|owed| {
                    format!(
                        "m{id} from {name} waits for your answer. If this is it, send it again \
                         with `reply_to`: \"m{id}\" — that ends their wait. If it is not the \
                         answer yet, say so with `wants_reply`: true for a question back, false \
                         for a note on the way",
                        id = owed.id,
                        name = display_name(&to),
                    )
                })
        } else {
            None
        };
        let wants_reply = call.wants_reply.unwrap_or(answered.is_none());
        // An answer to a message that wants none, asking nothing back: an
        // acknowledgement ("noted", "received, confirmed") — it would only
        // wake whoever wrote it with nothing to do, and add a line to both
        // conversations. Anything new for them goes as a question back, or
        // as a message of its own.
        let unflagged = unflagged.or_else(|| match &answered {
            Some(m) if !m.wants_reply && !wants_reply => Some(format!(
                "m{id} from {name} wants no answer (wants-reply=\"no\"), so nothing was sent: \
                 an acknowledgement only wakes them with nothing to do. Write to them only with \
                 something they need — a question back on it (`reply_to` with `wants_reply`: \
                 true), or new work or information as a message of its own (no `reply_to`)",
                id = m.id,
                name = display_name(&to),
            )),
            _ => None,
        });
        let lineage = self.lineage_of(input.as_ref()).await;
        let thread = match (&answered, lineage.thread_id) {
            (Some(m), _) => m.thread_id,
            (None, t) => t,
        };
        // What it hands on, resolved now: a card keeps it so.
        let sources = if call.sources.is_empty() {
            Vec::new()
        } else {
            self.named_inputs(&call.sources, input.as_ref()).await?
        };
        Ok((
            ResolvedMessage {
                to: to.id,
                to_name: display_name(&to),
                body,
                reply_to: answered.as_ref().map(|m| m.id),
                wants_reply,
                thread,
                lineage,
                sources,
            },
            unflagged,
        ))
    }

    /// The ledger key of a resolved message: the inputs it hands on count
    /// too (the same words handing on another screenshot are another
    /// message).
    pub(super) fn resolved_key(m: &ResolvedMessage) -> String {
        let key = message_key(m.to, &m.body, m.reply_to, m.lineage.for_input.as_deref());
        if m.sources.is_empty() {
            return key;
        }
        let mut refs: Vec<&str> = m.sources.iter().map(|s| s.input_ref.as_str()).collect();
        refs.sort_unstable();
        refs.dedup();
        format!("{key}:{}", refs.join(","))
    }

    /// The message a re-delivered turn's same call sent, when there is one.
    pub(super) async fn sent_before(
        &self,
        m: &ResolvedMessage,
        scope: &[i32],
    ) -> Result<Option<MessageSent>, String> {
        let key = Self::resolved_key(m);
        let earlier = svc::ledger_entries(&self.db.conn, scope, &key)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|e| e.state == crate::db::entities::personal_agent_action::ActionState::Committed);
        match earlier {
            Some(entry) => {
                let to = svc::get_bot_any(&self.db.conn, m.to)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("the receiver is gone")?;
                self.earlier_message(&entry, &to).await.map(Some)
            }
            None => Ok(None),
        }
    }

    /// Send a resolved message: checked against the thread, written with
    /// all it sets going, the receiver woken.
    pub async fn send_resolved(
        self: &Arc<Self>,
        m: ResolvedMessage,
        auth: MessageAuth,
    ) -> Result<MessageSent, String> {
        let me = self
            .agent_row()
            .await
            .ok_or("configure the assistant first")?;
        let to = svc::get_bot_any(&self.db.conn, m.to)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the receiver is gone")?;
        if to.deleted_at.is_some() {
            return Err(format!(
                "{} was deleted and takes no more messages; use bot_list",
                display_name(&to)
            ));
        }
        let key = Self::resolved_key(&m);
        // A repeat costs nothing to find before anything is checked or
        // written: the message was sent, whatever the thread says now.
        if let MessageAuth::Ledgered { scope, .. } = &auth {
            if let Some(earlier) = self.sent_before(&m, scope).await? {
                return Ok(earlier);
            }
        }
        if let Some(t) = m.thread {
            self.check_thread(t, me.id, to.id, m.reply_to.is_none(), &m.body)
                .await?;
        }
        let excerpt = first_line(&m.body, 80);
        // Where the sender's line goes among what its turn wrote (after the
        // text the turn had written before sending), as the page draws it.
        let turn = match &auth {
            MessageAuth::Ledgered { batch_id, .. } => self.turn_mark(*batch_id).await,
            _ => None,
        };
        let mut sender_line = json!({ "peer": bot_face(&to) });
        if let (Some(line), Some(turn)) = (sender_line.as_object_mut(), turn) {
            line.insert("turn".into(), turn);
        }
        // What the turn wrote before it reaches the page first.
        self.push_reply_now().await;
        let (ledger, ledger_notice, sent_batch_id) = match &auth {
            MessageAuth::Ledgered { batch_id, .. } => (
                Some(LedgerSlot::in_batch(*batch_id, key.clone(), super::ledger::fresh_op_id())),
                None,
                Some(*batch_id),
            ),
            MessageAuth::Card { notice_id } => (
                Some(LedgerSlot::outside(super::ledger::card_op_id(*notice_id, 1))),
                Some(*notice_id),
                None,
            ),
            MessageAuth::Direct => (None, None, None),
            MessageAuth::Op { op_id } => (Some(LedgerSlot::outside(op_id.clone())), None, None),
        };
        // Each side's line where it is in the turn that side is running.
        let sender_turn_at = self.turn_at(true).await;
        let receiver_turn_at = super::engine::turn_at_of(to.id, true).await;
        let new = msvc::NewMessage {
            sender_turn_at,
            receiver_turn_at,
            bundle: m.sources.clone(),
            from: me.id,
            to: to.id,
            body: m.body.clone(),
            wants_reply: m.wants_reply,
            reply_to: m.reply_to,
            thread: match m.thread {
                Some(t) => msvc::ThreadPick::On(t),
                None => msvc::ThreadPick::New,
            },
            origin_bot_id: m.lineage.origin_bot_id,
            origin_row_id: m.lineage.origin_row_id,
            for_input: m.lineage.for_input.clone(),
            sent_batch_id,
            sent_segment_id: self.state.lock().await.connection_segment,
            summary: format!("{} wrote to you: {excerpt}", display_name(&me)),
            waiting_summary: format!("Waiting for {}'s answer: {excerpt}", display_name(&to)),
            sender_line,
            receiver_line: json!({ "peer": bot_face(&me) }),
            ledger,
            ledger_notice,
            ledger_payload: Some(json!({
                "to": to.id,
                "text": m.body,
                "reply_to": m.reply_to,
                "for": m.lineage.for_input,
            })),
        };
        let sent = match msvc::send_message(&self.db.conn, new)
            .await
            .map_err(|e| e.to_string())?
        {
            Ledgered::New(s) => s,
            Ledgered::Earlier(entry) => return self.earlier_message(&entry, &to).await,
        };
        self.emit_rows(vec![svc::to_row(sent.sender_row.clone())]);
        self.emit_for(
            to.id,
            PersonalAgentChange::Timeline {
                rows: vec![svc::to_row(sent.receiver_row.clone())],
            },
        );
        if let Some(i) = &sent.item {
            self.emit(PersonalAgentChange::Item { id: i.id });
        }
        if let Some(id) = sent.closed_item {
            self.emit_for(to.id, PersonalAgentChange::Item { id });
        }
        if let Some(a) = &sent.answered {
            self.refresh_lines(a.id, "replied").await;
            // The answer to a plan's step is its conclusion (7.6).
            self.plan_message_answered(a.id).await;
        }
        self.emit(PersonalAgentChange::Status);
        self.emit_for(to.id, PersonalAgentChange::Status);
        // Low news: the owner may take it in a digest (1.13).
        if let Some(host) = self.host_ref() {
            host.tell(super::reach::News {
                key: format!("exchange:{}", sent.sender_row.id),
                bot_id: me.id,
                kind: "exchange",
                what: super::reach::What::Plain {
                    text: format!("→ {}: {excerpt}", display_name(&to)),
                },
                link: Some(super::reach::NotifyLink::Bot {
                    bot_id: me.id,
                    row_id: Some(sent.sender_row.id),
                }),
                need: None,
            })
            .await;
        }
        // The receiver takes it from here.
        if let Some(peer) = self.peer(to.id).await {
            peer.nudge();
        }
        Ok(MessageSent {
            message: sent.message,
            to_name: display_name(&to),
            earlier: false,
        })
    }

    /// The message an earlier, identical call sent.
    async fn earlier_message(
        &self,
        entry: &crate::db::entities::personal_agent_action::Model,
        to: &agent_entity::Model,
    ) -> Result<MessageSent, String> {
        let id = entry
            .ref_id
            .as_deref()
            .and_then(|r| r.parse::<i32>().ok())
            .ok_or("an earlier identical message is on record, but not which one")?;
        let message = msvc::get_message(&self.db.conn, id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("m{id} of an earlier identical call is gone"))?;
        Ok(MessageSent {
            message,
            to_name: display_name(to),
            earlier: true,
        })
    }

    /// May a message from `from` to `to` go on thread `t`? A stopped thread
    /// takes none. Going back and forth past the limit with no progress, or
    /// a new request to an assistant waiting on the thread for someone
    /// else's answer (a circle), stops it here and tells the owner.
    async fn check_thread(
        &self,
        t: i32,
        from: i32,
        to: i32,
        request: bool,
        body: &str,
    ) -> Result<(), String> {
        let Some(thread) = msvc::get_thread(&self.db.conn, t)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        match thread.state {
            ThreadState::Open => {}
            ThreadState::Looped => {
                return Err(format!(
                    "the exchange on thread t{t} was stopped because it went round without \
                     progress; the owner decides whether it goes on. Send nothing more on it, and \
                     say so in your reply if it matters"
                ))
            }
            ThreadState::Stopped => {
                return Err(format!(
                    "the owner stopped the work on thread t{t}; send nothing more on it"
                ))
            }
        }
        if request && self.waits_on_thread_for_another(t, to, from).await {
            self.stop_looped(t, from, to, "cycle", body).await;
            return Err(format!(
                "this would go round in a circle: the assistant you write to is waiting on this \
                 same exchange (t{t}) for another assistant's answer. codeg stopped the exchange \
                 and asked the owner. Do not send it again; tell the owner where things stand"
            ));
        }
        let limit = self.loop_limit().await;
        let count = msvc::thread_counts(&thread)
            .get(&msvc::pair_key(from, to))
            .copied()
            .unwrap_or(0);
        if limit > 0 && count >= limit {
            self.stop_looped(t, from, to, "no_progress", body).await;
            return Err(format!(
                "you and this assistant have gone back and forth {count} times on t{t} with no \
                 progress (no work dispatched or done, no word from the owner). codeg stopped \
                 the exchange and asked the owner. Do not send it again; tell the owner where \
                 things stand"
            ));
        }
        Ok(())
    }

    /// Whether `bot` waits on thread `t` for the answer of someone other
    /// than `except`.
    async fn waits_on_thread_for_another(&self, t: i32, bot: i32, except: i32) -> bool {
        msvc::messages_of_thread(&self.db.conn, t)
            .await
            .unwrap_or_default()
            .iter()
            .any(|m| {
                m.from_bot_id == bot
                    && m.to_bot_id != except
                    && m.wants_reply
                    && msvc::LIVE_MESSAGE_STATES.contains(&m.state)
            })
    }

    /// Stop thread `t` as looped and put the card in front of the owner: in
    /// the conversation its chain started in, or the primary's.
    async fn stop_looped(&self, t: i32, from: i32, to: i32, why: &str, body: &str) {
        if !msvc::move_thread(&self.db.conn, t, &[ThreadState::Open], ThreadState::Looped)
            .await
            .unwrap_or(false)
        {
            return;
        }
        let thread = msvc::get_thread(&self.db.conn, t).await.ok().flatten();
        let count = thread
            .as_ref()
            .and_then(|th| {
                msvc::thread_counts(th)
                    .get(&msvc::pair_key(from, to))
                    .copied()
            })
            .unwrap_or(0);
        let target = match thread.as_ref().and_then(|th| th.origin_bot_id) {
            Some(b)
                if svc::get_bot(&self.db.conn, b)
                    .await
                    .ok()
                    .flatten()
                    .is_some() =>
            {
                b
            }
            _ => match svc::primary_bot(&self.db.conn).await.ok().flatten() {
                Some(p) => p.id,
                None => return,
            },
        };
        let face = |id: i32| {
            let conn = self.db.conn.clone();
            async move {
                svc::get_bot_any(&conn, id)
                    .await
                    .ok()
                    .flatten()
                    .map(|b| bot_face(&b))
                    .unwrap_or(Value::Null)
            }
        };
        let bots = vec![face(from).await, face(to).await];
        let name = |v: &Value| {
            v.get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string()
        };
        let title = if why == "cycle" {
            format!(
                "{} → {}: the exchange went round in a circle and was stopped",
                name(&bots[0]),
                name(&bots[1])
            )
        } else {
            format!(
                "{} and {} went back and forth {count} times with no progress; stopped",
                name(&bots[0]),
                name(&bots[1])
            )
        };
        let mut row = NewRow::new(TimelineKind::Notice, title);
        row.data = Some(json!({
            "notice": "loop",
            "state": "open",
            "thread_id": t,
            "why": why,
            "count": count,
            "bots": bots,
            "refused": first_line(body, 200),
        }));
        self.place_in_turn_on(target, &mut row).await;
        let made = svc::create_notice_with_row(
            &self.db.conn,
            target,
            NewNotice {
                kind: NoticeKind::Loop,
                subject_key: Some(format!("thread:{t}")),
                level: NoticeLevel::Normal,
                batch_id: None,
                payload: json!({ "thread_id": t, "from": from, "to": to, "why": why }),
            },
            row,
        )
        .await;
        if let Ok((_, card)) = made {
            self.emit_for(
                target,
                PersonalAgentChange::Timeline {
                    rows: vec![svc::to_row(card)],
                },
            );
            self.emit_for(target, PersonalAgentChange::Status);
        }
    }

    /// Something moved on thread `t` (work handed out or done, the owner
    /// spoke): its counts start over.
    pub(super) async fn thread_progress(&self, t: i32) {
        let _ = msvc::thread_progress(&self.db.conn, t).await;
    }

    /// The owner spoke to this assistant: progress on every thread it is
    /// on.
    pub(super) async fn owner_spoke(&self) {
        for t in msvc::open_threads_of(&self.db.conn, self.bot().await)
            .await
            .unwrap_or_default()
        {
            self.thread_progress(t).await;
        }
    }

    /// Rewrite the state both lines of message `id` show, and show them.
    pub(super) async fn refresh_lines(&self, id: i32, state: &str) {
        for line in msvc::lines_of_message(&self.db.conn, id)
            .await
            .unwrap_or_default()
        {
            let mut data = line
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str::<Value>(d).ok())
                .unwrap_or_else(|| json!({}));
            if let Some(map) = data.as_object_mut() {
                map.insert("state".into(), state.into());
            }
            let _ = svc::update_row_data(&self.db.conn, line.id, None, Some(data)).await;
            if let (Ok(Some(row)), Some(bot)) =
                (svc::get_row(&self.db.conn, line.id).await, line.bot_id)
            {
                self.emit_for(
                    bot,
                    PersonalAgentChange::Timeline {
                        rows: vec![svc::to_row(row)],
                    },
                );
            }
        }
    }

    /// The messages among `events` (a delivery's), in order.
    pub(super) async fn messages_of(
        &self,
        events: &[event_entity::Model],
    ) -> Vec<message_entity::Model> {
        let ids: Vec<i32> = events
            .iter()
            .filter(|e| e.kind == msvc::MESSAGE_EVENT)
            .filter_map(|e| {
                e.payload
                    .as_deref()
                    .and_then(|p| serde_json::from_str::<Value>(p).ok())
                    .and_then(|p| p.get("message_id").and_then(|v| v.as_i64()))
                    .and_then(|v| i32::try_from(v).ok())
            })
            .collect();
        msvc::messages_by_ids(&self.db.conn, &ids)
            .await
            .unwrap_or_default()
    }

    /// How messages read in a delivery.
    pub(super) async fn message_lines(
        &self,
        messages: &[message_entity::Model],
    ) -> Vec<super::cards::MessageLine> {
        let mut out = Vec::with_capacity(messages.len());
        for m in messages {
            let handoff = self.message_handoff(m).await.map(|(text, _)| text);
            let from = svc::get_bot_any(&self.db.conn, m.from_bot_id)
                .await
                .ok()
                .flatten();
            out.push(super::cards::MessageLine {
                id: m.id,
                from: from
                    .as_ref()
                    .map(display_name)
                    .unwrap_or_else(|| format!("assistant #{}", m.from_bot_id)),
                from_primary: from.as_ref().is_some_and(|b| {
                    b.kind == crate::db::entities::personal_agent::BotKind::Primary
                }),
                thread: m.thread_id,
                reply_to: m.reply_to,
                wants_reply: m.wants_reply,
                // One that hands on a bundle has its text in it.
                text: if handoff.is_some() { String::new() } else { m.body.clone() },
                handoff,
            });
        }
        out
    }

    /// The bundle message `m` hands on, rendered, and its attachments. Its
    /// text is in it as its sender's notes, as it goes on with the bundle
    /// when the message is named in `sources` ([`Self::message_sources`]).
    pub(super) async fn message_handoff(
        &self,
        m: &message_entity::Model,
    ) -> Option<(String, Vec<crate::acp::types::PromptInputBlock>)> {
        if !m.has_bundle {
            return None;
        }
        let mut sources = hsvc::bundle_at(&self.db.conn, (HolderKind::Message, m.id), None)
            .await
            .ok()?;
        if sources.is_empty() {
            return None;
        }
        if !m.body.trim().is_empty() {
            let seq = sources.iter().map(|s| s.seq).max().unwrap_or(0) + 1;
            sources.push(crate::db::entities::personal_agent_handoff_source::Model {
                id: 0,
                holder_kind: HolderKind::Message,
                holder_id: m.id,
                seq,
                version: 1,
                kind: SourceKind::RelayNote,
                author: format!("bot:{}", m.from_bot_id),
                input_ref: format!("m{}", m.id),
                body: m.body.clone(),
                blocks: None,
                created_at: m.created_at,
            });
        }
        let names = self.author_names(&sources).await;
        let header = super::handoff::Header::message(m.id);
        Some((
            super::handoff::render(&header, &sources, 1, &names),
            super::handoff::attachments(&sources, None, 1),
        ))
    }

    /// A delivery took these messages: they are delivered, and both lines
    /// say so.
    pub(super) async fn messages_taken(&self, messages: &[message_entity::Model], batch_id: i32) {
        let ids: Vec<i32> = messages.iter().map(|m| m.id).collect();
        let moved = msvc::mark_messages_delivered(&self.db.conn, &ids, batch_id)
            .await
            .unwrap_or_default();
        for id in moved {
            self.refresh_lines(id, "delivered").await;
        }
    }

    /// A delivery that carried these messages ended well: one that wants no
    /// answer is closed.
    pub(super) async fn messages_handled(&self, batch_id: i32) {
        let events = svc::events_of_batch(&self.db.conn, batch_id)
            .await
            .unwrap_or_default();
        let ids: Vec<i32> = self
            .messages_of(&events)
            .await
            .into_iter()
            .filter(|m| !m.wants_reply)
            .map(|m| m.id)
            .collect();
        for id in msvc::move_messages(
            &self.db.conn,
            &ids,
            &[MessageState::Delivered],
            MessageState::Closed,
        )
        .await
        .unwrap_or_default()
        {
            self.refresh_lines(id, "closed").await;
        }
    }

    // ── loop cards ──────────────────────────────────────────────────────────

    /// The owner's answer on a loop card: `accept` lets the exchange go on
    /// (its counts start over), `dismiss` leaves it stopped — theirs now.
    pub(super) async fn act_on_loop(
        &self,
        notice: &crate::db::entities::personal_agent_notice::Model,
        action: &str,
    ) -> Result<TimelineRow, String> {
        let payload: Value = serde_json::from_str(&notice.payload).unwrap_or_default();
        let t = payload
            .get("thread_id")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok());
        let from = payload
            .get("from")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok());
        let (to_state, card_state) = match action {
            "accept" => (NoticeState::Acted, "acted"),
            "dismiss" => (NoticeState::Dismissed, "dismissed"),
            _ => return Err("`action` must be accept or dismiss".into()),
        };
        if !svc::move_notice(&self.db.conn, notice.id, &[NoticeState::Open], to_state)
            .await
            .map_err(|e| e.to_string())?
        {
            return Err("this card was answered already".into());
        }
        if let (Some(t), "accept") = (t, action) {
            let _ = msvc::move_thread(&self.db.conn, t, &[ThreadState::Looped], ThreadState::Open)
                .await;
            self.thread_progress(t).await;
        }
        // The assistant whose message was refused hears it with its next
        // turn — and is woken when it may go on.
        if let (Some(t), Some(from)) = (t, from) {
            let summary = if action == "accept" {
                format!(
                    "The owner let the exchange on t{t} go on: you may send the message codeg \
                     stopped again, if it is still needed."
                )
            } else {
                format!(
                    "The owner is taking over the exchange on t{t}, which codeg stopped: send \
                     nothing more on it."
                )
            };
            let _ = svc::insert_event(
                &self.db.conn,
                from,
                "loop",
                &format!("notice:{}:{action}", notice.id),
                None,
                summary,
                Some(json!({ "notice_id": notice.id, "thread_id": t })),
                action == "accept",
            )
            .await;
            if action == "accept" {
                if let Some(peer) = self.peer(from).await {
                    peer.nudge();
                }
            }
        }
        self.write_card_row(notice, card_state, Value::Null, None)
            .await
    }

    // ── stops ───────────────────────────────────────────────────────────────

    /// The owner's [Stop] in the conversation: the turn, and what it set
    /// going that nobody started on yet (4.10).
    pub async fn stop(self: &Arc<Self>) -> Result<(), String> {
        let batch = self.current_batch().await;
        // A turn whose connection is gone already is stopped as it is; what
        // it set going is stopped all the same.
        if let Err(e) = self.cancel_turn().await {
            tracing::info!("[personal_agent] stopping the turn: {e}");
        }
        if let Some(b) = batch {
            self.stop_scope(StopScope::Batch(b), true).await?;
        }
        Ok(())
    }

    /// Stop the turn of batch `batch` — the one a row of the activity read
    /// — and only it: one over already, or another begun since, is left.
    /// Whether it was stopped.
    pub async fn stop_batch(self: &Arc<Self>, batch: i32) -> Result<bool, String> {
        match self.cancel_turn_of(batch).await {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            // A turn whose connection is gone already is stopped as it is;
            // what it set going is stopped all the same.
            Err(e) => tracing::info!("[personal_agent] stopping the turn: {e}"),
        }
        // What that turn set going, by its batch: never another's.
        self.stop_scope(StopScope::Batch(batch), true).await?;
        Ok(true)
    }

    /// The roster's "stop everything": all this assistant has going.
    pub async fn stop_all(self: &Arc<Self>) -> Result<(), String> {
        let turn = self.current_batch().await.is_some();
        if let Err(e) = self.cancel_turn().await {
            tracing::info!("[personal_agent] stopping the turn: {e}");
        }
        self.stop_scope(StopScope::All, turn).await
    }

    /// Stop, here, what was set going for input `logical` — the [Also stop
    /// this one] of another assistant's stop card: the turn too, when the
    /// turn in flight carries it.
    pub(super) async fn stop_input(self: &Arc<Self>, logical: &str) -> Result<(), String> {
        if let Some(b) = self.current_batch().await {
            if self
                .batch_inputs(b)
                .await
                .iter()
                .any(|i| i.logical == logical)
            {
                return self.stop().await;
            }
        }
        self.stop_scope(StopScope::Input(logical.to_string()), false)
            .await
    }

    /// Stop what `scope` covers; when anything besides the turn was
    /// stopped, or could not be, the card says what.
    async fn stop_scope(self: &Arc<Self>, scope: StopScope, turn: bool) -> Result<(), String> {
        let bot = self.bot().await;
        let dispatches: Vec<dispatch_entity::Model> = match &scope {
            // Made by the turn, or continued by it.
            StopScope::Batch(b) => svc::dispatches_run_by_batch(&self.db.conn, *b)
                .await
                .unwrap_or_default(),
            StopScope::All => svc::list_dispatches(&self.db.conn, bot, LIVE, None, 500)
                .await
                .unwrap_or_default(),
            StopScope::Input(l) => svc::list_dispatches(&self.db.conn, bot, LIVE, None, 500)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|d| d.for_input.as_deref() == Some(l.as_str()))
                .collect(),
        };
        let mut stopped_work = Vec::new();
        // One whose stop could not be written goes on running: said, once
        // the rest are stopped — never taken for stopped.
        let mut failed = Vec::new();
        // A turn's: only while that turn still runs it — continued by a
        // later turn since, it is that turn's to stop (the stop's write
        // holds to it).
        let expect = super::stop::StopExpect {
            run_by_batch: match &scope {
                StopScope::Batch(b) => Some(*b),
                _ => None,
            },
            ..Default::default()
        };
        for d in dispatches.into_iter().filter(|d| d.bot_id == Some(bot)) {
            match self
                .stop_dispatch_as(&d, super::stop::StoppedBy::Owner, expect)
                .await
            {
                Ok(super::stop::StopOutcome::Stopped { .. }) => {
                    stopped_work.push(json!({ "id": d.id, "title": d.title, "work_task_id": d.work_task_id }));
                }
                Ok(_) => {}
                Err(e) => failed.push(format!("\"{}\": {e}", d.title)),
            }
        }
        // A turn's work read again once its stop is through: a follow-up of
        // it that was on its way (its session coming back) and turned live
        // meanwhile is stopped too.
        if let StopScope::Batch(b) = &scope {
            for d in svc::dispatches_run_by_batch(&self.db.conn, *b)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|d| d.bot_id == Some(bot) && LIVE.contains(&d.state))
            {
                match self
                    .stop_dispatch_as(&d, super::stop::StoppedBy::Owner, expect)
                    .await
                {
                    Ok(super::stop::StopOutcome::Stopped { .. }) => {
                        stopped_work.push(json!({ "id": d.id, "title": d.title, "work_task_id": d.work_task_id }));
                    }
                    Ok(_) => {}
                    Err(e) => failed.push(format!("\"{}\": {e}", d.title)),
                }
            }
        }
        let messages: Vec<message_entity::Model> = match &scope {
            StopScope::Batch(b) => msvc::messages_sent_in(&self.db.conn, bot, *b)
                .await
                .unwrap_or_default(),
            StopScope::All => msvc::live_messages_from(&self.db.conn, bot)
                .await
                .unwrap_or_default(),
            StopScope::Input(l) => msvc::messages_for_input(&self.db.conn, bot, l)
                .await
                .unwrap_or_default(),
        };
        let mut stopped_messages = Vec::new();
        let mut handled = Vec::new();
        for m in messages
            .into_iter()
            .filter(|m| msvc::LIVE_MESSAGE_STATES.contains(&m.state))
        {
            let to = svc::get_bot_any(&self.db.conn, m.to_bot_id)
                .await
                .ok()
                .flatten();
            let face = to.as_ref().map(bot_face).unwrap_or(Value::Null);
            if m.state == MessageState::Queued
                && msvc::withdraw_message(&self.db.conn, &m, MessageState::Stopped)
                    .await
                    .unwrap_or(false)
            {
                self.refresh_lines(m.id, "stopped").await;
                self.drop_waiting(&m, svc::Closing::new(svc::Closer::Owner, "withdrawn"))
                    .await;
                stopped_messages
                    .push(json!({ "id": m.id, "to": face, "excerpt": first_line(&m.body, 120) }));
                self.emit_for(m.to_bot_id, PersonalAgentChange::Status);
            } else {
                handled
                    .push(json!({ "id": m.id, "to": face, "excerpt": first_line(&m.body, 120) }));
            }
        }
        let outcome = if failed.is_empty() {
            Ok(())
        } else {
            Err(format!("could not stop {}", failed.join("; ")))
        };
        if stopped_work.is_empty() && stopped_messages.is_empty() && handled.is_empty() {
            return outcome;
        }
        let mut row = NewRow::new(TimelineKind::Notice, "Stopped");
        row.segment_id = self.state.lock().await.connection_segment;
        row.batch_id = match &scope {
            StopScope::Batch(b) => Some(*b),
            _ => None,
        };
        row.data = Some(json!({
            "notice": "stopped",
            "state": "open",
            "scope": match scope { StopScope::All => "all", _ => "this" },
            "turn": turn,
            "dispatches": stopped_work,
            "messages": stopped_messages,
            "handled": handled,
            "also_stopped": [],
        }));
        self.place_in_turn_on(bot, &mut row).await;
        if let Ok((_, card)) = svc::create_notice_with_row(
            &self.db.conn,
            bot,
            NewNotice {
                kind: NoticeKind::Stopped,
                subject_key: None,
                level: NoticeLevel::Low,
                batch_id: row.batch_id,
                payload: json!({ "handled": handled.iter().filter_map(|h| h.get("id").cloned()).collect::<Vec<_>>() }),
            },
            row,
        )
        .await
        {
            self.emit_rows(vec![svc::to_row(card)]);
        }
        self.emit(PersonalAgentChange::Status);
        outcome
    }

    /// A stopped message's sender no longer waits for its answer (settled
    /// so: the owner took it back, or its plan was canceled).
    pub(super) async fn drop_waiting(&self, m: &message_entity::Model, closing: svc::Closing) {
        let Some(line) = msvc::lines_of_message(&self.db.conn, m.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|l| l.bot_id == Some(m.from_bot_id))
        else {
            return;
        };
        if let Ok(Some(item)) =
            msvc::waiting_item_of_line(&self.db.conn, m.from_bot_id, line.id).await
        {
            let _ = svc::update_item(
                &self.db.conn,
                item.id,
                ItemWrite {
                    status: Some(ItemStatus::Dropped),
                    waits_for: Some(None),
                    closing: Some(closing),
                    ..Default::default()
                },
            )
            .await;
            self.emit_for(m.from_bot_id, PersonalAgentChange::Item { id: item.id });
        }
    }

    /// [Stop] on one piece of work (8.5): just that one (4.10), by `by` —
    /// the owner on its card (with what the card read, `expect`), the
    /// assistant with `dispatch_stop`.
    pub async fn stop_one(
        &self,
        id: i32,
        by: super::stop::StoppedBy,
        expect: super::stop::StopExpect,
    ) -> Result<super::stop::StopOutcome, String> {
        let d = svc::get_dispatch_of(&self.db.conn, self.bot().await, id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "that work is gone, or is not this assistant's".to_string())?;
        self.stop_dispatch_as(&d, by, expect).await
    }

    /// Stop one dispatch as the owner's conversation [Stop] does: whether
    /// it was stopped now (a failure is logged, not stopped: nothing else
    /// may cancel it in the stop's place).
    pub(super) async fn stop_dispatch(&self, d: &dispatch_entity::Model) -> bool {
        match self
            .stop_dispatch_as(d, super::stop::StoppedBy::Owner, Default::default())
            .await
        {
            Ok(super::stop::StopOutcome::Stopped { .. }) => true,
            Ok(_) => false,
            Err(e) => {
                tracing::warn!("[personal_agent] dispatch d{} not stopped: {e}", d.id);
                false
            }
        }
    }

    /// The owner's answer on a stop card: `stop:<message id>` stops that
    /// message's work where it is now (its receiver's [Stop] on it),
    /// `dismiss` closes the card.
    pub(super) async fn act_on_stopped(
        self: &Arc<Self>,
        notice: &crate::db::entities::personal_agent_notice::Model,
        action: &str,
    ) -> Result<TimelineRow, String> {
        if action == "dismiss" {
            if !svc::move_notice(
                &self.db.conn,
                notice.id,
                &[NoticeState::Open],
                NoticeState::Dismissed,
            )
            .await
            .map_err(|e| e.to_string())?
            {
                return Err("this card was answered already".into());
            }
            return self
                .write_card_row(notice, "dismissed", Value::Null, None)
                .await;
        }
        let id = action
            .strip_prefix("stop:")
            .and_then(message_ref)
            .ok_or("`action` must be stop:<message id> or dismiss")?;
        let payload: Value = serde_json::from_str(&notice.payload).unwrap_or_default();
        let listed = payload
            .get("handled")
            .and_then(|v| v.as_array())
            .is_some_and(|ids| ids.iter().any(|v| v.as_i64() == Some(id as i64)));
        if !listed {
            return Err("that message is not on this card".into());
        }
        let m = msvc::get_message(&self.db.conn, id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the message is gone")?;
        let peer = self
            .peer(m.to_bot_id)
            .await
            .ok_or("its assistant is not running here")?;
        peer.stop_input(&format!("message:{id}")).await?;
        // The card keeps what the owner stopped from it.
        let row_id = notice.timeline_id.ok_or("the card's row is missing")?;
        let row = svc::get_row(&self.db.conn, row_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the card's row is missing")?;
        let mut data = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<Value>(d).ok())
            .unwrap_or_else(|| json!({}));
        if let Some(list) = data.get_mut("also_stopped").and_then(|v| v.as_array_mut()) {
            if !list.iter().any(|v| v.as_i64() == Some(id as i64)) {
                list.push(id.into());
            }
        }
        svc::update_row_data(&self.db.conn, row_id, None, Some(data))
            .await
            .map_err(|e| e.to_string())?;
        let row = svc::get_row(&self.db.conn, row_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the card's row is missing")?;
        let row = svc::to_row(row);
        self.emit_rows(vec![row.clone()]);
        Ok(row)
    }

    /// Stop one dispatch as a stop does, from the row as it was read.
    #[cfg(test)]
    pub(crate) async fn stop_dispatch_for_test(&self, d: &dispatch_entity::Model) -> bool {
        self.stop_dispatch(d).await
    }

    // ── mirrors ─────────────────────────────────────────────────────────────

    /// Where the brain's own question or permission request belongs (4.11):
    /// the input it is for (named, for a question; the only source the turn
    /// carries otherwise). `Err` with the turn's inputs when it carries
    /// several and none was named — the card lists them, nothing is
    /// guessed.
    pub(super) async fn request_input(
        &self,
        named: Option<&str>,
    ) -> Result<Option<Input>, Vec<Input>> {
        match self.input_for(named, Unnamed::Nothing).await {
            Ok(Some(i)) => return Ok(Some(i)),
            Ok(None) => {}
            // A name that is no input of this assistant's: as if none.
            Err(_) => {}
        }
        let Some(batch) = self.current_batch().await else {
            return Ok(None);
        };
        let inputs = self.batch_inputs(batch).await;
        if sources(&inputs).len() > 1 {
            Err(inputs.into_iter().filter(|i| i.has_source()).collect())
        } else {
            Ok(None)
        }
    }

    /// Show a request row of this assistant's in the conversation its input
    /// started in, too, when that is another assistant's — or, with several
    /// inputs and none named, list them on the row.
    pub(super) async fn mirror_request(
        &self,
        own: &TimelineRow,
        attributed: Result<Option<Input>, Vec<Input>>,
    ) {
        let bot = self.bot().await;
        let data = own.data.clone().unwrap_or_else(|| json!({}));
        // What the request's own row gains: written as those keys alone, so
        // an answer settled on it meanwhile stays (M0-1).
        let mut patch = serde_json::Map::new();
        match attributed {
            Ok(Some(input)) => {
                let Some(origin) = input.origin_bot.filter(|b| *b != bot) else {
                    return;
                };
                if svc::get_bot(&self.db.conn, origin)
                    .await
                    .ok()
                    .flatten()
                    .is_none()
                {
                    return;
                }
                let me = self.agent_row().await;
                let mut mirror = NewRow::new(own.kind, own.body.clone());
                mirror.ref_id = own.ref_id.clone();
                let mut mdata = data.clone();
                if let Some(map) = mdata.as_object_mut() {
                    map.insert(
                        "mirror_of".into(),
                        json!({ "bot_id": bot, "row_id": own.id }),
                    );
                    map.insert(
                        "from_bot".into(),
                        me.as_ref().map(bot_face).unwrap_or(Value::Null),
                    );
                    // The asker's agent: how its permission options read.
                    map.insert(
                        "agent_type".into(),
                        me.as_ref()
                            .map(|r| Value::from(r.agent_type.clone()))
                            .unwrap_or(Value::Null),
                    );
                    map.insert("for_row".into(), input.origin_row.into());
                }
                mirror.data = Some(mdata);
                // Where it is in the turn the origin's assistant is running.
                mirror.turn_at = super::engine::turn_at_of(origin, true).await;
                let Ok(made) = svc::insert_row(&self.db.conn, origin, mirror).await else {
                    return;
                };
                self.emit_for(
                    origin,
                    PersonalAgentChange::Timeline {
                        rows: vec![svc::to_row(made.clone())],
                    },
                );
                self.emit_for(origin, PersonalAgentChange::Status);
                patch.insert(
                    "mirrors".into(),
                    json!([{ "bot_id": origin, "row_id": made.id }]),
                );
                patch.insert("for".into(), input.reference.into());
            }
            Ok(None) => return,
            Err(inputs) => {
                let mut listed = Vec::new();
                for i in inputs {
                    let bot_face = match i.origin_bot {
                        Some(b) => svc::get_bot_any(&self.db.conn, b)
                            .await
                            .ok()
                            .flatten()
                            .map(|b| bot_face(&b))
                            .unwrap_or(Value::Null),
                        None => Value::Null,
                    };
                    listed.push(json!({
                        "ref": i.reference,
                        "label": i.label,
                        "origin_bot": bot_face,
                        "origin_row": i.origin_row,
                    }));
                }
                patch.insert("inputs".into(), Value::Array(listed));
            }
        }
        if svc::merge_row_data(&self.db.conn, own.id, &Value::Object(patch))
            .await
            .is_err()
        {
            return;
        }
        if let Ok(Some(row)) = svc::get_row(&self.db.conn, own.id).await {
            // Settled before its mirror was made: the mirror says so too.
            let settled = row
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str::<Value>(d).ok())
                .is_some_and(|d| d.get("state").and_then(Value::as_str) != Some("pending"));
            if settled {
                self.sync_mirrors(&row).await;
            }
            self.emit_rows(vec![svc::to_row(row)]);
        }
    }

    /// A request row's mirrors read as it does now (answered, withdrawn).
    pub(super) async fn sync_mirrors(
        &self,
        own: &crate::db::entities::personal_agent_timeline::Model,
    ) {
        let data = own
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<Value>(d).ok())
            .unwrap_or_default();
        let Some(mirrors) = data.get("mirrors").and_then(|v| v.as_array()) else {
            return;
        };
        for m in mirrors {
            let (Some(bot), Some(row_id)) = (
                m.get("bot_id")
                    .and_then(|v| v.as_i64())
                    .and_then(|v| i32::try_from(v).ok()),
                m.get("row_id")
                    .and_then(|v| v.as_i64())
                    .and_then(|v| i32::try_from(v).ok()),
            ) else {
                continue;
            };
            let Ok(Some(row)) = svc::get_row_of(&self.db.conn, bot, row_id).await else {
                continue;
            };
            let mut mdata = row
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str::<Value>(d).ok())
                .unwrap_or_else(|| json!({}));
            let mut changed = false;
            if let (Some(map), Some(src)) = (mdata.as_object_mut(), data.as_object()) {
                for k in ["state", "answer", "option_id", "origin"] {
                    if let Some(v) = src.get(k) {
                        changed |= map.get(k) != Some(v);
                        map.insert(k.into(), v.clone());
                    }
                }
            }
            // Already as its source reads (synced by another path): nothing
            // to write or tell. Written only while it still waits: of two
            // syncs of one settlement at once, one writes.
            if !changed {
                continue;
            }
            if !matches!(
                svc::write_row_data_if(&self.db.conn, row_id, "pending", &mdata).await,
                Ok(true)
            ) {
                continue;
            }
            if let Ok(Some(updated)) = svc::get_row(&self.db.conn, row_id).await {
                self.emit_for(
                    bot,
                    PersonalAgentChange::Timeline {
                        rows: vec![svc::to_row(updated)],
                    },
                );
                self.emit_for(bot, PersonalAgentChange::Status);
            }
        }
    }

    /// The assistant whose request a mirrored row of this one's stands
    /// for: answering here answers there.
    pub(super) async fn mirror_source(
        &self,
        kind: TimelineKind,
        ref_id: &str,
    ) -> Option<Arc<PersonalAgentEngine>> {
        let row = svc::row_by_ref(&self.db.conn, self.bot().await, kind, ref_id)
            .await
            .ok()
            .flatten()?;
        let data = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<Value>(d).ok())?;
        let bot = data
            .pointer("/mirror_of/bot_id")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())?;
        self.peer(bot).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(r: &str, bot: Option<i32>, row: Option<i32>, thread: Option<i32>) -> Input {
        Input {
            reference: r.into(),
            logical: r.into(),
            origin_bot: bot,
            origin_row: row,
            thread,
            label: "x".into(),
        }
    }

    #[test]
    fn inputs_of_one_source_are_one_matter() {
        // Two messages the owner sent in a row, and news of work done for
        // the first: one matter.
        let one = vec![
            input("#58", Some(1), Some(58), None),
            input("#59", Some(1), Some(59), None),
            input("#61", Some(1), Some(58), None),
            input("e3", None, None, None),
        ];
        assert_eq!(sources(&one).len(), 1);
        // Two assistants' requests: two.
        let two = vec![
            input("m12", Some(2), None, Some(12)),
            input("m14", Some(3), None, Some(14)),
        ];
        assert_eq!(sources(&two).len(), 2);
    }

    #[test]
    fn a_message_key_ignores_spacing_and_case_but_not_what_it_is_for() {
        let a = message_key(2, "Fix  the\nbug", None, Some("owner:58"));
        assert_eq!(a, message_key(2, "fix the bug", None, Some("owner:58")));
        assert_ne!(a, message_key(2, "fix the bug", None, Some("owner:60")));
        assert_ne!(a, message_key(3, "fix the bug", None, Some("owner:58")));
        assert_ne!(a, message_key(2, "fix the bug", Some(4), Some("owner:58")));
    }

    /// The same words handing on another input are another message: its
    /// key (and its confirmation card's) differs; the same inputs in another
    /// order are the same.
    #[test]
    fn a_message_handing_on_other_inputs_is_another_message() {
        let src = |r: &str| NewSource {
            kind: crate::db::entities::personal_agent_handoff_source::SourceKind::Owner,
            author: "owner".into(),
            input_ref: r.into(),
            body: "see the screenshot".into(),
            blocks: None,
            at: chrono::Utc::now(),
        };
        let m = |refs: &[&str]| ResolvedMessage {
            to: 2,
            to_name: "研发".into(),
            body: "Please review".into(),
            reply_to: None,
            wants_reply: true,
            thread: None,
            lineage: svc::Lineage {
                for_input: Some("owner:90".into()),
                ..Default::default()
            },
            sources: refs.iter().map(|r| src(r)).collect(),
        };
        let none = PersonalAgentEngine::resolved_key(&m(&[]));
        assert_eq!(
            none,
            message_key(2, "Please review", None, Some("owner:90")),
            "a message handing on nothing keeps its key"
        );
        let one = PersonalAgentEngine::resolved_key(&m(&["#91"]));
        let other = PersonalAgentEngine::resolved_key(&m(&["#92"]));
        assert_ne!(one, other);
        assert_ne!(one, none);
        assert_eq!(
            PersonalAgentEngine::resolved_key(&m(&["#92", "#91"])),
            PersonalAgentEngine::resolved_key(&m(&["#91", "#92"]))
        );
    }

    #[test]
    fn message_references_read_either_way() {
        assert_eq!(message_ref("m12"), Some(12));
        assert_eq!(message_ref("12"), Some(12));
        assert_eq!(message_ref("message:12"), Some(12));
        assert_eq!(message_ref("x"), None);
    }

    /// The brain reads an assistant the owner @-mentioned by its name now
    /// and its number; one gone by the name the link had, unescaped; and a
    /// quote of either the stored words or the ones it read is theirs.
    #[tokio::test]
    async fn an_assistant_mentioned_reads_as_its_name_and_number() {
        use crate::db::service::personal_agent_service::{self as pa, AgentColumns, NewWorker};
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let cols = AgentColumns {
            agent_type: "codex".into(),
            agent_options_json: "{}".into(),
            label_snapshot_json: "{}".into(),
        };
        let made = |name: &str| {
            NewWorker::made(name.into(), "{}".into(), cols.clone(), cols.clone(), "{}".into())
        };
        let dev = pa::create_worker(&db.conn, made("研发")).await.unwrap();
        let gone = pa::create_worker(&db.conn, made("Gone")).await.unwrap();
        pa::delete_worker(&db.conn, gone.id).await.unwrap();
        let bots = pa::list_bots(&db.conn).await.unwrap();
        let body = format!(
            "ask [@Dev](codeg://bot/{}) and [@R\\&D\\_old](codeg://bot/{}), not [x](codeg://bot/)",
            dev.uid.clone().unwrap(),
            gone.uid.clone().unwrap()
        );
        let read = owner_text_for_brain(&body, &bots);
        assert_eq!(
            read,
            format!("ask @研发 (#{}) and @R&D_old, not [x](codeg://bot/)", dev.id)
        );
        assert_eq!(owner_text_for_brain("plain words", &bots), "plain words");
        let typed = vec![body.clone()];
        assert!(!quote_in(&format!("@研发 (#{})", dev.id), &typed));
        assert!(quote_in(&format!("@研发 (#{})", dev.id), &[read]));
    }

}
