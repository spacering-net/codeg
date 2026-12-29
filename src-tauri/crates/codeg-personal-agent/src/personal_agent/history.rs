//! The time machine (8.2): everything said and done before, searchable —
//! each assistant's timeline (the owner's messages, the replies with their
//! cards as words, results, questions with their answers, codeg's cards),
//! the messages between assistants, the conversations in codeg (their
//! titles, the owner's inputs and the agents' final answers; not those
//! sub-agents ran in, and the assistants' own sessions are their timelines)
//! and the board's tasks.
//!
//! The timeline, the messages and the tasks are read from where they were
//! last read, before each search and every minute. What the conversations
//! say is kept by the search over conversations
//! (`conversation_search_service`), which all of codeg shares: here it is
//! only asked. The owner chooses whether the conversations and the tasks are
//! searched (About you); off, the tasks leave the index and the
//! conversations are not asked for.
//!
//! Three characters or more are looked up in the index (FTS5 trigrams:
//! Chinese and Japanese are found by any three characters); a search of one
//! or two characters looks through the last 90 days. No model is asked:
//! `history_search` and the page's search share [`search`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::Serialize;
use serde_json::{json, Value};

use super::clock;
use super::tools::ToolOutcome;
use super::PersonalAgentEngine;
use crate::db::entities::personal_agent_dispatch as dispatch;
use crate::db::entities::personal_agent_message as message;
use crate::db::entities::personal_agent_timeline::{self as timeline, TimelineKind};
use crate::db::entities::work_task;
use crate::db::error::DbError;
use crate::db::service::conversation_makers::{Made, Makers};
use crate::db::service::conversation_search_service as conversation_search;
use crate::db::service::personal_agent_history_service::{
    self as store, Filter, Found, NewDoc, MESSAGE, SESSION, TASK, TIMELINE,
};
use crate::db::service::personal_agent_service as svc;
use crate::db::AppDatabase;
use crate::models::conversation_search::{ConversationSearchStatus, SearchRole};
use crate::models::personal_agent_prefs::{AccountView, Prefs};

/// A document holds this many characters at most; a longer text is cut
/// into pieces that overlap by [`OVERLAP`], so a phrase across a cut is
/// still found.
const PIECE: usize = 4_000;
const OVERLAP: usize = 200;
/// The pieces of one text at most (256k characters): a pasted log longer
/// than that is not read on.
const PIECES_MAX: usize = 64;
/// The timeline, messages, tasks read at a time.
const ROWS_CHUNK: u64 = 500;
/// How often the sources are read.
const HISTORY_EVERY: StdDuration = StdDuration::from_secs(60);
const HISTORY_FIRST: StdDuration = StdDuration::from_secs(120);
/// A search of one or two characters looks this far back.
pub const SHORT_DAYS: i64 = 90;
/// Documents a search ranks before grouping them, at most: the newest of
/// each store.
const FOUND_MAX: u64 = 500;
/// Hits a search gives by default, and at most.
pub const HITS_DEFAULT: usize = 10;
pub const HITS_MAX: usize = 50;
/// A search's characters, at most.
const QUERY_MAX: usize = 200;

pub const MARK_OPEN: char = '\u{2}';
pub const MARK_CLOSE: char = '\u{3}';

// ── the index's state, per host ─────────────────────────────────────────────

/// One reader at a time.
#[derive(Default)]
pub struct HistoryIndex {
    /// The timeline, messages and tasks are read, or what is gone is
    /// forgotten.
    rows: tokio::sync::Mutex<()>,
    /// It is built again.
    reading: AtomicBool,
}

// ── what a document says ────────────────────────────────────────────────────

/// `text` trimmed, in pieces of [`PIECE`] characters that overlap; none
/// when it is empty.
fn pieces(text: &str) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let at: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let n = at.len();
    if n <= PIECE {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while out.len() < PIECES_MAX {
        let end = (start + PIECE).min(n);
        let to = if end == n { text.len() } else { at[end] };
        out.push(text[at[start]..to].to_string());
        if end == n {
            break;
        }
        start = end - OVERLAP;
    }
    out
}

/// `doc`, its body in pieces: the first keeps its part, the others add
/// `#1`, `#2`…
fn split(doc: NewDoc) -> Vec<NewDoc> {
    pieces(&doc.body)
        .into_iter()
        .enumerate()
        .map(|(k, body)| NewDoc {
            part: if k == 0 {
                doc.part.clone()
            } else {
                format!("{}#{k}", doc.part)
            },
            body,
            ..doc.clone()
        })
        .collect()
}

fn data_of(row: &timeline::Model) -> Value {
    row.data
        .as_deref()
        .and_then(|d| serde_json::from_str(d).ok())
        .unwrap_or(Value::Null)
}

/// What the owner chose for a question: the labels of their answers.
fn answer_words(answer: &Value) -> Vec<String> {
    answer
        .get("answers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .flat_map(|i| {
                    i.get("labels")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A timeline row as it is searched; nothing when there is nothing in it to
/// find: a marker, a permission, a line for a message (the message is its
/// own document), a reply not written yet or never sent, a copy of another
/// assistant's question.
pub(super) fn timeline_doc(row: &timeline::Model, folder: Option<i32>) -> Vec<NewDoc> {
    let data = data_of(row);
    if data.get("mirror_of").is_some_and(|m| !m.is_null()) {
        return Vec::new();
    }
    let (role, body) = match row.kind {
        TimelineKind::Owner => ("owner", row.body.clone()),
        TimelineKind::Reply => {
            if svc::is_discarded(row)
                || data.get("state").and_then(Value::as_str) == Some("running")
            {
                return Vec::new();
            }
            (
                "assistant",
                super::spec_text::cards_as_text(&row.body).into_owned(),
            )
        }
        TimelineKind::Question => {
            let mut body = row.body.clone();
            let chose = data.get("answer").map(answer_words).unwrap_or_default();
            if !chose.is_empty() {
                body.push_str("\n→ ");
                body.push_str(&chose.join("; "));
            }
            ("assistant", body)
        }
        TimelineKind::Dispatch => ("assistant", row.body.clone()),
        TimelineKind::Result | TimelineKind::Notice => (
            "codeg",
            super::spec_text::cards_as_text(&row.body).into_owned(),
        ),
        TimelineKind::Marker | TimelineKind::Permission | TimelineKind::Exchange => {
            return Vec::new()
        }
    };
    split(NewDoc {
        source: TIMELINE,
        ref_id: row.id,
        part: String::new(),
        role,
        bot_id: row.bot_id,
        peer_bot_id: None,
        folder_id: folder,
        agent_type: None,
        title: None,
        body,
        weight: 3,
        at: row.created_at,
        row_id: Some(row.id),
        conversation_id: None,
    })
}

/// A message between assistants, opening at its sender's line.
fn message_doc(m: &message::Model, row: Option<i32>) -> Vec<NewDoc> {
    split(NewDoc {
        source: MESSAGE,
        ref_id: m.id,
        part: String::new(),
        role: "message",
        bot_id: Some(m.from_bot_id),
        peer_bot_id: Some(m.to_bot_id),
        folder_id: None,
        agent_type: None,
        title: None,
        body: m.body.clone(),
        weight: 2,
        at: m.created_at,
        row_id: row,
        conversation_id: None,
    })
}

/// A board task: its title, what it was asked and what came of it.
fn task_doc(t: &work_task::Model, bot: Option<i32>) -> Vec<NewDoc> {
    if t.deleted_at.is_some() {
        return Vec::new();
    }
    let config: Value = serde_json::from_str(&t.config).unwrap_or(Value::Null);
    let asked = config
        .get("display_text")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut body = t.title.trim().to_string();
    for part in [asked, t.result_summary.as_deref().unwrap_or("")] {
        let part = part.trim();
        if !part.is_empty() && part != body {
            body.push_str("\n\n");
            body.push_str(part);
        }
    }
    split(NewDoc {
        source: TASK,
        ref_id: t.id,
        part: String::new(),
        role: "task",
        bot_id: bot,
        peer_bot_id: None,
        folder_id: Some(t.folder_id),
        agent_type: config
            .get("agent_type")
            .and_then(Value::as_str)
            .map(|pick| crate::db::service::work_task_service::agent_pick_kind(pick).to_string()),
        title: Some(t.title.clone()),
        body,
        weight: 2,
        at: t.created_at,
        row_id: None,
        conversation_id: t.conversation_id,
    })
}

// ── reading the sources ─────────────────────────────────────────────────────

/// The account's preferences when a primary assistant is set up; `None`
/// before one exists (or after it is deleted), so background indexing stays
/// dormant instead of building an unused FTS5 index.
async fn active_prefs(db: &AppDatabase) -> Option<Prefs> {
    svc::primary_bot(&db.conn)
        .await
        .ok()
        .flatten()
        .map(|p| AccountView::from_settings(&p.settings).prefs)
}

/// The account's preferences, from the primary's row.
pub async fn prefs_of(db: &AppDatabase) -> Prefs {
    active_prefs(db).await.unwrap_or_default()
}

/// The rows of `T` changed after `(at, id)`, oldest change first.
macro_rules! changed_after {
    ($entity:ident, $conn:expr, $after:expr) => {{
        let mut q = $entity::Entity::find();
        if let Some((at, id)) = $after {
            q = q.filter(
                Condition::any().add($entity::Column::UpdatedAt.gt(at)).add(
                    Condition::all()
                        .add($entity::Column::UpdatedAt.eq(at))
                        .add($entity::Column::Id.gt(id)),
                ),
            );
        }
        q.order_by_asc($entity::Column::UpdatedAt)
            .order_by_asc($entity::Column::Id)
            .limit(ROWS_CHUNK)
            .all($conn)
            .await
    }};
}

/// Forget what is gone (rows, messages, tasks, a deleted assistant's) and
/// the tasks once the owner no longer has them searched, or while no primary
/// is set up. What the conversations say stays whatever the owner chose
/// here: it is not the assistants' alone, and can be the only copy. Whether
/// it went through: a pass that could not read the account, or clear what it
/// should have, is for the next pass to do again.
pub async fn tidy(db: &AppDatabase, index: &HistoryIndex) -> bool {
    let _one = index.rows.lock().await;
    let conn = &db.conn;
    let mut done = true;
    if let Err(e) = store::prune(conn).await {
        tracing::debug!(target: "codeg_lib::personal_agent::history", "[personal_agent] history prune: {e}");
        done = false;
    }
    // Unread is not "none set up": an index is not dropped on a failed read.
    let prefs = match svc::primary_bot(conn).await {
        Ok(p) => p.map(|p| AccountView::from_settings(&p.settings).prefs),
        Err(e) => {
            tracing::debug!(target: "codeg_lib::personal_agent::history", "[personal_agent] history tidy: account unread: {e}");
            return false;
        }
    };
    if prefs.as_ref().is_some_and(Prefs::searches_tasks) {
        return done;
    }
    match store::has_source(conn, TASK).await {
        Ok(false) => {}
        Ok(true) => {
            if let Err(e) = store::clear_source(conn, TASK).await {
                tracing::debug!(target: "codeg_lib::personal_agent::history", "[personal_agent] history {TASK} not cleared: {e}");
                done = false;
            }
        }
        Err(e) => {
            tracing::debug!(target: "codeg_lib::personal_agent::history", "[personal_agent] history {TASK} unread: {e}");
            done = false;
        }
    }
    done
}

/// The assistants deleted: their rows and the messages they sent are not
/// searched.
async fn deleted_bots(db: &AppDatabase) -> HashSet<i32> {
    use crate::db::entities::personal_agent as agent;
    agent::Entity::find()
        .select_only()
        .column(agent::Column::Id)
        .filter(agent::Column::DeletedAt.is_not_null())
        .into_tuple::<i32>()
        .all(&db.conn)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// Read the timeline, the messages and the tasks (when searched) from where
/// they were last read.
pub async fn read_rows(db: &AppDatabase, index: &HistoryIndex) {
    let _one = index.rows.lock().await;
    let conn = &db.conn;
    let prefs = active_prefs(db).await;
    let deleted = deleted_bots(db).await;
    // The timeline.
    loop {
        let after = store::cursor_of(conn, TIMELINE).await.ok().flatten();
        let Ok(rows) = changed_after!(timeline, conn, after) else {
            break;
        };
        let Some(last) = rows.last().map(|r| (r.updated_at, r.id)) else {
            break;
        };
        let ids: Vec<i32> = rows.iter().filter_map(|r| r.dispatch_id).collect();
        let folders: HashMap<i32, Option<i32>> = if ids.is_empty() {
            HashMap::new()
        } else {
            dispatch::Entity::find()
                .select_only()
                .column(dispatch::Column::Id)
                .column(dispatch::Column::FolderId)
                .filter(dispatch::Column::Id.is_in(ids))
                .into_tuple()
                .all(conn)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect()
        };
        for r in &rows {
            let folder = r
                .dispatch_id
                .and_then(|d| folders.get(&d).copied().flatten());
            let docs = match r.bot_id {
                Some(b) if deleted.contains(&b) => Vec::new(),
                _ => timeline_doc(r, folder),
            };
            if store::replace(conn, TIMELINE, r.id, docs).await.is_err() {
                return;
            }
        }
        if store::set_cursor(conn, TIMELINE, last.0, last.1)
            .await
            .is_err()
            || (rows.len() as u64) < ROWS_CHUNK
        {
            break;
        }
    }
    // The messages, each opening at its sender's line.
    loop {
        let after = store::cursor_of(conn, MESSAGE).await.ok().flatten();
        let Ok(rows) = changed_after!(message, conn, after) else {
            break;
        };
        let Some(last) = rows.last().map(|r| (r.updated_at, r.id)) else {
            break;
        };
        let refs: Vec<String> = rows.iter().map(|m| format!("m{}", m.id)).collect();
        let lines: HashMap<(String, Option<i32>), i32> = timeline::Entity::find()
            .select_only()
            .column(timeline::Column::RefId)
            .column(timeline::Column::BotId)
            .column(timeline::Column::Id)
            .filter(timeline::Column::Kind.eq(TimelineKind::Exchange))
            .filter(timeline::Column::RefId.is_in(refs))
            .into_tuple::<(Option<String>, Option<i32>, i32)>()
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(r, b, id)| Some(((r?, b), id)))
            .collect();
        for m in &rows {
            let line = lines
                .get(&(format!("m{}", m.id), Some(m.from_bot_id)))
                .copied();
            let docs = if deleted.contains(&m.from_bot_id) {
                Vec::new()
            } else {
                message_doc(m, line)
            };
            if store::replace(conn, MESSAGE, m.id, docs).await.is_err() {
                return;
            }
        }
        if store::set_cursor(conn, MESSAGE, last.0, last.1)
            .await
            .is_err()
            || (rows.len() as u64) < ROWS_CHUNK
        {
            break;
        }
    }
    // The board's tasks.
    if !prefs.as_ref().is_some_and(Prefs::searches_tasks) {
        return;
    }
    let mut by_dispatch: Option<HashMap<i32, Option<i32>>> = None;
    loop {
        let after = store::cursor_of(conn, TASK).await.ok().flatten();
        let Ok(rows) = changed_after!(work_task, conn, after) else {
            break;
        };
        let Some(last) = rows.last().map(|r| (r.updated_at, r.id)) else {
            break;
        };
        if by_dispatch.is_none() && rows.iter().any(|t| t.personal_agent_dispatch_id.is_some()) {
            by_dispatch = Some(
                dispatch::Entity::find()
                    .select_only()
                    .column(dispatch::Column::Id)
                    .column(dispatch::Column::BotId)
                    .into_tuple()
                    .all(conn)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            );
        }
        for t in &rows {
            let bot = t
                .personal_agent_dispatch_id
                .and_then(|d| by_dispatch.as_ref()?.get(&d).copied().flatten());
            let docs = task_doc(t, bot);
            if store::replace(conn, TASK, t.id, docs).await.is_err() {
                return;
            }
        }
        if store::set_cursor(conn, TASK, last.0, last.1).await.is_err()
            || (rows.len() as u64) < ROWS_CHUNK
        {
            break;
        }
    }
}

/// Build the index again: the timeline, messages and tasks from nothing. The
/// conversations are only due to be read again, and what was kept of them
/// stays until then: where the agent's own transcript is gone, for good.
pub async fn rebuild(db: &AppDatabase, index: &HistoryIndex) {
    index.reading.store(true, Ordering::Relaxed);
    if let Err(e) = conversation_search::mark_stale(&db.conn, None).await {
        tracing::warn!(target: "codeg_lib::personal_agent::history", "[personal_agent] history rebuild: conversations: {e}");
    }
    codeg_acp::conversation_search::wake();
    {
        // Not while a pass writes.
        let _one = index.rows.lock().await;
        if let Err(e) = store::clear_all(&db.conn).await {
            tracing::warn!(target: "codeg_lib::personal_agent::history", "[personal_agent] history rebuild: {e}");
        }
    }
    read_rows(db, index).await;
    index.reading.store(false, Ordering::Relaxed);
}

impl super::host::EngineHost {
    /// Every minute: the timeline, messages and tasks.
    pub(super) async fn history_loop(self: Arc<Self>) {
        tokio::time::sleep(HISTORY_FIRST).await;
        let mut every = tokio::time::interval(HISTORY_EVERY);
        let mut tidied_when_unconfigured = false;
        loop {
            every.tick().await;
            if !self.assistants_set_up().await {
                if !tidied_when_unconfigured {
                    // Run one cleanup pass on startup (or after removing the
                    // primary assistant) so any index built by earlier versions
                    // is cleared, then stay dormant until an assistant exists;
                    // a pass that did not go through is tried again.
                    tidied_when_unconfigured = tidy(&self.db, &self.history).await;
                }
                continue;
            }
            tidied_when_unconfigured = false;
            tidy(&self.db, &self.history).await;
            read_rows(&self.db, &self.history).await;
        }
    }

    /// A preference changed: what is no longer searched leaves at once.
    pub fn history_poke(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            tidy(&me.db, &me.history).await;
            read_rows(&me.db, &me.history).await;
        });
    }

    /// The owner asked to build the index again: at once.
    pub fn history_rebuild(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move { rebuild(&me.db, &me.history).await });
    }
}

// ── how far it is ───────────────────────────────────────────────────────────

/// What the About-you page shows of the index.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryStatus {
    /// Of the timeline, messages and tasks.
    pub documents: u64,
    /// Conversations read as they are now, of those searched.
    pub sessions_done: u32,
    pub sessions_total: u32,
    /// What conversations say is searched: chosen here (About you), and not
    /// turned off for all of codeg (Settings → General).
    pub sessions_on: bool,
    pub tasks_on: bool,
    /// The index is built again, or conversations are still to be read.
    pub reading: bool,
}

pub async fn status(db: &AppDatabase, index: Option<&HistoryIndex>) -> HistoryStatus {
    let prefs = prefs_of(db).await;
    // Unread is not "turned off".
    let kept = conversation_search::status(&db.conn)
        .await
        .unwrap_or(ConversationSearchStatus {
            enabled: true,
            ..Default::default()
        });
    let sessions_on = prefs.searches_sessions() && kept.enabled;
    HistoryStatus {
        documents: store::doc_count(&db.conn).await.unwrap_or(0),
        sessions_done: kept.done,
        sessions_total: kept.total,
        sessions_on,
        tasks_on: prefs.searches_tasks(),
        reading: index.is_some_and(|i| i.reading.load(Ordering::Relaxed))
            || (sessions_on && kept.building),
    }
}

// ── the search ──────────────────────────────────────────────────────────────

/// Where a search looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    All,
    Timeline,
    Sessions,
    Tasks,
    Messages,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim() {
            "" | "all" => Self::All,
            "timeline" => Self::Timeline,
            "sessions" => Self::Sessions,
            "tasks" => Self::Tasks,
            "messages" => Self::Messages,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub text: String,
    pub scope: Scope,
    pub since: Option<DateTime<Utc>>,
    pub project: Option<i32>,
    pub limit: usize,
    /// Timeline rows left out: the owner's messages the asking turn
    /// answers (what it asks would come back first).
    pub skip_rows: Vec<i32>,
}

/// One thing found: a timeline row, a message, a conversation (its best
/// matching part), a task.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Hit {
    pub source: String,
    pub ref_id: i32,
    /// Who said it: `owner`, `assistant`, `agent`, `codeg`, `message`,
    /// `task`, `title`, `prompt`.
    pub role: String,
    pub title: Option<String>,
    /// The words around the match, each match between `\u{2}` and `\u{3}`.
    pub excerpt: String,
    pub at: DateTime<Utc>,
    pub project_id: Option<i32>,
    pub project: Option<String>,
    pub agent_type: Option<String>,
    pub bot_id: Option<i32>,
    pub bot_name: Option<String>,
    pub peer_bot_id: Option<i32>,
    pub peer_name: Option<String>,
    pub row_id: Option<i32>,
    pub conversation_id: Option<i32>,
    /// How many of its parts matched (a conversation's turns).
    pub matches: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Results {
    pub hits: Vec<Hit>,
    /// One or two characters: the last [`SHORT_DAYS`] days looked through.
    pub short: bool,
    pub status: HistoryStatus,
}

/// The words of a search, split as the search over conversations does: those
/// of three characters or more go to the index, the shorter ones are looked
/// for in the text.
fn terms_of(text: &str) -> (Vec<String>, Vec<String>) {
    let mut long = Vec::new();
    let mut short = Vec::new();
    for w in conversation_search::terms(text) {
        let w: String = w.chars().take(QUERY_MAX).collect();
        if long.contains(&w) || short.contains(&w) {
            continue;
        }
        if w.chars().count() >= 3 {
            long.push(w);
        } else {
            short.push(w);
        }
    }
    (long, short)
}

/// Where `needle` is in `hay`, ignoring ASCII case: its byte range.
fn find_ci(hay: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let lower = hay.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    lower.find(&n).map(|i| (i, i + n.len()))
}

/// The words around the first of `terms` in `body`, every term marked.
fn excerpt_of(body: &str, terms: &[String]) -> String {
    const BEFORE: usize = 30;
    const AFTER: usize = 60;
    let first = terms
        .iter()
        .filter_map(|t| find_ci(body, t))
        .min_by_key(|(s, _)| *s);
    let (start, cut_head) = match first {
        Some((s, _)) => {
            let head: Vec<(usize, char)> = body[..s].char_indices().collect();
            if head.len() > BEFORE {
                (head[head.len() - BEFORE].0, true)
            } else {
                (0, false)
            }
        }
        None => (0, false),
    };
    let rest = &body[start..];
    let span = BEFORE + AFTER;
    let (window, cut_tail) = match rest.char_indices().nth(span) {
        Some((e, _)) => (&rest[..e], true),
        None => (rest, false),
    };
    let mut marked = String::new();
    let mut i = 0;
    while i < window.len() {
        let next = terms
            .iter()
            .filter_map(|t| find_ci(&window[i..], t).map(|(s, e)| (i + s, i + e)))
            .min_by_key(|(s, _)| *s);
        match next {
            Some((s, e)) => {
                marked.push_str(&window[i..s]);
                marked.push(MARK_OPEN);
                marked.push_str(&window[s..e]);
                marked.push(MARK_CLOSE);
                i = e;
            }
            None => {
                marked.push_str(&window[i..]);
                break;
            }
        }
    }
    let marked = marked.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{}{marked}{}",
        if cut_head { "…" } else { "" },
        if cut_tail { "…" } else { "" }
    )
}

/// How much a document counts: whose it is, how long ago it was. Not how
/// well it matched: every word is in each of them, and what two indexes say
/// of that does not compare.
fn score(f: &Found, now: DateTime<Utc>) -> f64 {
    let weight = match f.weight {
        3.. => 1.5,
        2 => 1.0,
        _ => 0.5,
    };
    let days = (now - f.at).num_hours().max(0) as f64 / 24.0;
    weight / (1.0 + days / 30.0)
}

/// A place in conversation `id`; what is there is the caller's to add. What
/// codeg made counts less.
fn in_session(id: i32, made: Made, at: DateTime<Utc>) -> Found {
    Found {
        id: 0,
        source: SESSION.into(),
        ref_id: id,
        part: String::new(),
        role: String::new(),
        bot_id: made.bot,
        peer_bot_id: None,
        folder_id: None,
        agent_type: None,
        title: None,
        body: String::new(),
        weight: if made.by_codeg { 1 } else { 2 },
        at,
        row_id: None,
        conversation_id: Some(id),
        excerpt: None,
        rank: 0.0,
    }
}

/// Where the conversations have all of `terms`: the messages that do, then
/// the titles (as old as their conversations).
async fn search_sessions(
    db: &AppDatabase,
    terms: &[String],
    filter: &Filter,
) -> Result<Vec<Found>, DbError> {
    if filter.folders.as_ref().is_some_and(Vec::is_empty) {
        // Taken for every folder there.
        return Ok(Vec::new());
    }
    let within = conversation_search::Filter {
        folder_ids: filter.folders.clone(),
        agent_types: None,
        since: filter.since,
    };
    let mut found: Vec<Found> =
        conversation_search::candidates(&db.conn, &within, terms, FOUND_MAX)
            .await?
            .into_iter()
            .map(|m| {
                let made = Made {
                    by_codeg: m.by_codeg,
                    bot: m.bot,
                };
                Found {
                    role: match m.role {
                        SearchRole::Owner => "owner",
                        SearchRole::Agent => "agent",
                        SearchRole::Prompt => "prompt",
                    }
                    .into(),
                    folder_id: Some(m.folder_id),
                    agent_type: Some(m.agent_type),
                    title: m.title,
                    body: m.body,
                    ..in_session(m.conversation_id, made, m.at)
                }
            })
            .collect();
    let titles = store::search_titles(&db.conn, terms, filter, FOUND_MAX).await?;
    if !titles.is_empty() {
        let makers = Makers::load(db).await;
        found.extend(titles.into_iter().map(|t| Found {
            role: "title".into(),
            folder_id: Some(t.folder_id),
            agent_type: Some(t.agent_type),
            title: Some(t.title.clone()),
            body: t.title,
            ..in_session(t.id, makers.of(t.id, &t.kind), t.at)
        }));
    }
    Ok(found)
}

/// The search the tool and the page share: the sources caught up first
/// (where this process keeps the index), then what was found, best first, a
/// conversation once with its best part.
pub async fn search(
    db: &AppDatabase,
    index: Option<&HistoryIndex>,
    q: &Query,
) -> Result<Results, String> {
    let text: String = q.text.trim().chars().take(QUERY_MAX).collect();
    let (long, short) = terms_of(&text);
    if long.is_empty() && short.is_empty() {
        return Err("say what to look for".into());
    }
    if let Some(index) = index {
        read_rows(db, index).await;
    }
    let prefs = prefs_of(db).await;
    let now = clock::now();
    let mut sources: Vec<&'static str> = match q.scope {
        Scope::All => store::SOURCES.to_vec(),
        Scope::Timeline => vec![TIMELINE],
        Scope::Sessions => vec![SESSION],
        Scope::Tasks => vec![TASK],
        Scope::Messages => vec![MESSAGE],
    };
    sources.retain(|s| match *s {
        SESSION => prefs.searches_sessions(),
        TASK => prefs.searches_tasks(),
        _ => true,
    });
    let status = status(db, index).await;
    if sources.is_empty() {
        return Ok(Results {
            hits: Vec::new(),
            short: long.is_empty(),
            status,
        });
    }
    let folders = super::overview::Folders::load(db).await;
    let folder_ids = q.project.map(|p| folders.of_project(p));
    let short_only = long.is_empty();
    let since = if short_only {
        let floor = now - Duration::days(SHORT_DAYS);
        Some(q.since.map_or(floor, |s| s.max(floor)))
    } else {
        q.since
    };
    // What was said in conversations is in an index of its own. This one had it
    // before, and a Codeg of that time that still runs writes it here.
    let in_sessions = sources.contains(&SESSION);
    sources.retain(|s| *s != SESSION);
    let filter = Filter {
        sources,
        since,
        folders: folder_ids,
    };
    let mut found = if filter.sources.is_empty() {
        Ok(Vec::new())
    } else if short_only {
        store::search_scan(&db.conn, &short, &filter, FOUND_MAX).await
    } else {
        store::search_index(&db.conn, &long, &short, &filter, FOUND_MAX).await
    }
    .map_err(|e| format!("could not search: {e}"))?;
    let all_terms: Vec<String> = long.iter().chain(short.iter()).cloned().collect();
    if in_sessions {
        found.extend(
            search_sessions(db, &all_terms, &filter)
                .await
                .map_err(|e| format!("could not search the conversations: {e}"))?,
        );
    }
    // A conversation is one hit: its best part, and how many matched.
    let mut groups: Vec<(f64, Found, u32)> = Vec::new();
    let mut at: HashMap<(String, i32), usize> = HashMap::new();
    // The assistants there are: what one deleted said, or sent, does not
    // come up (it opens nowhere).
    let bots: HashMap<i32, String> = svc::list_bots(&db.conn)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|b| (b.id, super::messages::display_name(&b)))
        .collect();
    for f in found {
        if f.source == TIMELINE && q.skip_rows.contains(&f.ref_id) {
            continue;
        }
        if (f.source == TIMELINE || f.source == MESSAGE)
            && !f.bot_id.is_some_and(|b| bots.contains_key(&b))
        {
            continue;
        }
        let s = score(&f, now);
        let key = (f.source.clone(), f.ref_id);
        match at.get(&key) {
            Some(&i) => {
                let g = &mut groups[i];
                g.2 += 1;
                if s > g.0 {
                    g.0 = s;
                    g.1 = f;
                }
            }
            None => {
                at.insert(key, groups.len());
                groups.push((s, f, 1));
            }
        }
    }
    // Equal ones by the clock: they come from two places.
    groups.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.1.at.cmp(&a.1.at))
    });
    let limit = if q.limit == 0 {
        HITS_DEFAULT
    } else {
        q.limit.min(HITS_MAX)
    };
    groups.truncate(limit);
    let hits = groups
        .into_iter()
        .map(|(_, f, matches)| {
            let project = f.folder_id.and_then(|id| folders.project(id));
            let excerpt = match f.excerpt.as_deref() {
                Some(e) if !e.is_empty() => e.split_whitespace().collect::<Vec<_>>().join(" "),
                _ => excerpt_of(&f.body, &all_terms),
            };
            Hit {
                source: f.source,
                ref_id: f.ref_id,
                role: f.role,
                title: f.title,
                excerpt,
                at: f.at,
                project_id: project.as_ref().map(|(id, _)| *id),
                project: project.map(|(_, n)| n),
                agent_type: f.agent_type,
                bot_id: f.bot_id,
                bot_name: f.bot_id.and_then(|b| bots.get(&b).cloned()),
                peer_bot_id: f.peer_bot_id,
                peer_name: f.peer_bot_id.and_then(|b| bots.get(&b).cloned()),
                row_id: f.row_id,
                conversation_id: f.conversation_id,
                matches,
            }
        })
        .collect();
    Ok(Results {
        hits,
        short: short_only,
        status,
    })
}

/// `since` as the tool and the page take it: a date in the owner's zone
/// (from its start), or `Nd`, the last N days.
pub fn since_of(
    s: &str,
    tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if let Some(n) = s
        .strip_suffix('d')
        .and_then(|n| n.trim().parse::<i64>().ok())
    {
        if n <= 0 || n > 3_650 {
            return Err("`since` as days is 1d to 3650d".into());
        }
        return Ok(Some(now - Duration::days(n)));
    }
    let day = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| "`since` is a date as YYYY-MM-DD or a number of days as 7d".to_string())?;
    let start = day.and_hms_opt(0, 0, 0).expect("midnight");
    Ok(tz
        .from_local_datetime(&start)
        .earliest()
        .map(|t| t.with_timezone(&Utc)))
}

// ── the tool ────────────────────────────────────────────────────────────────

fn marked_as_text(e: &str) -> String {
    e.replace(MARK_OPEN, "«").replace(MARK_CLOSE, "»")
}

pub(super) fn link_text(title: &str) -> String {
    title
        .chars()
        .map(|c| match c {
            '[' | ']' | '\n' | '\r' => ' ',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn who(role: &str) -> &'static str {
    match role {
        "owner" => "the owner",
        "assistant" => "the assistant",
        "agent" => "the agent",
        "prompt" => "the prompt",
        "codeg" => "codeg",
        "title" => "the title",
        _ => "",
    }
}

pub(super) fn agent_label(wire: &str) -> String {
    crate::models::AgentType::from_wire(wire)
        .map(|a| a.to_string())
        .unwrap_or_else(|| wire.to_string())
}

/// The tool's answer for what was found.
pub(super) fn answer(query: &str, found: &Results, tz: chrono_tz::Tz) -> ToolOutcome {
    let when = |t: DateTime<Utc>| t.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string();
    let mut lines = Vec::new();
    for (i, h) in found.hits.iter().enumerate() {
        let mut facts: Vec<String> = Vec::new();
        if let Some(p) = &h.project {
            facts.push(format!("project {p}"));
        }
        if let Some(a) = &h.agent_type {
            facts.push(agent_label(a));
        }
        facts.push(when(h.at));
        let head = match h.source.as_str() {
            SESSION => {
                let title = h.title.as_deref().map(link_text).filter(|t| !t.is_empty());
                let title = title.unwrap_or_else(|| format!("conversation {}", h.ref_id));
                let mut head = format!("conversation [{title}](codeg://session/{})", h.ref_id);
                if let Some(b) = &h.bot_name {
                    facts.push(format!("handed out by {b}"));
                }
                if h.matches > 1 {
                    facts.push(format!("{} parts match", h.matches));
                }
                head.push_str(&format!(" — {}", facts.join(", ")));
                head
            }
            TASK => {
                let mut head = format!(
                    "task #{} \"{}\" — {}",
                    h.ref_id,
                    h.title.as_deref().unwrap_or_default().trim(),
                    facts.join(", ")
                );
                if let Some(c) = h.conversation_id {
                    head.push_str(&format!(
                        "; its session [task #{}](codeg://session/{c})",
                        h.ref_id
                    ));
                }
                head
            }
            MESSAGE => format!(
                "message from {} to {} — {}",
                h.bot_name.as_deref().unwrap_or("an assistant"),
                h.peer_name.as_deref().unwrap_or("an assistant"),
                facts.join(", ")
            ),
            _ => format!(
                "in {}'s conversation (row #{}) — {}",
                h.bot_name.as_deref().unwrap_or("an assistant"),
                h.ref_id,
                facts.join(", ")
            ),
        };
        let by = who(&h.role);
        let excerpt = marked_as_text(&h.excerpt);
        lines.push(if by.is_empty() {
            format!("{}. {head}\n   {excerpt}", i + 1)
        } else {
            format!("{}. {head}\n   {by}: {excerpt}", i + 1)
        });
    }
    let mut text = if lines.is_empty() {
        format!("Nothing found for \"{query}\".")
    } else {
        format!(
            "Found {} for \"{query}\", best first:\n{}\nRead a conversation with get_session_info when you need more, and give the owner its link.",
            found.hits.len(),
            lines.join("\n")
        )
    };
    let st = &found.status;
    if found.short {
        text.push_str(&format!(
            "\nA search of one or two characters looks through the last {SHORT_DAYS} days only."
        ));
    }
    if !st.sessions_on {
        text.push_str(
            "\nWhat conversations say is left out: the owner turned it off (About you, or Settings → General).",
        );
    } else if st.sessions_done < st.sessions_total {
        text.push_str(&format!(
            "\nThe conversations are still being read: {} of {} so far, older ones may not be found yet.",
            st.sessions_done, st.sessions_total
        ));
    }
    if !st.tasks_on {
        text.push_str("\nThe owner has the board's tasks left out of searches (About you).");
    }
    ToolOutcome::ok(
        text,
        json!({ "hits": found.hits, "short": found.short, "status": st }),
    )
}

impl PersonalAgentEngine {
    /// `history_search`: what was said and done before.
    pub(super) async fn history_search_call(&self, args: &Value) -> ToolOutcome {
        let text = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            return ToolOutcome::refused("`query` is required: the words to look for");
        }
        let scope = match args.get("scope").and_then(Value::as_str) {
            None => Scope::All,
            Some(s) => match Scope::parse(s) {
                Some(s) => s,
                None => {
                    return ToolOutcome::refused(
                        "`scope` is all, timeline, sessions, tasks or messages",
                    )
                }
            },
        };
        let tz = self.owner_tz().await;
        let now = clock::now();
        let since = match args.get("since").and_then(Value::as_str) {
            Some(s) => match since_of(s, tz, now) {
                Ok(s) => s,
                Err(e) => return ToolOutcome::refused(e),
            },
            None => None,
        };
        let project = args.get("project_id").and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str()?.trim().trim_start_matches('#').parse().ok())
                .and_then(|p| i32::try_from(p).ok())
        });
        let q = Query {
            text: text.clone(),
            scope,
            since,
            project,
            limit: HITS_DEFAULT,
            skip_rows: self.turn_owner_rows().await,
        };
        let host = self.host_ref();
        match search(&self.db, host.as_ref().map(|h| &h.history), &q).await {
            Ok(found) => answer(&text, &found, tz),
            Err(e) => ToolOutcome::refused(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: TimelineKind, body: &str, data: Option<Value>) -> timeline::Model {
        let now = Utc::now();
        timeline::Model {
            id: 5,
            segment_id: None,
            batch_id: None,
            kind,
            status: None,
            body: body.into(),
            data: data.map(|d| d.to_string()),
            dispatch_id: None,
            ref_id: None,
            reply_to: None,
            read_at: None,
            event_id: None,
            seen_at: None,
            created_at: now,
            updated_at: now,
            bot_id: Some(2),
            turn_reply_id: None,
            turn_step: None,
        }
    }

    fn one(docs: Vec<NewDoc>) -> NewDoc {
        assert_eq!(docs.len(), 1, "{docs:?}");
        docs.into_iter().next().unwrap()
    }

    #[test]
    fn a_timeline_row_is_found_by_its_words_and_cards_as_words() {
        let owner = one(timeline_doc(
            &row(TimelineKind::Owner, "  why PowerShell?  ", None),
            Some(4),
        ));
        assert_eq!(
            (
                owner.role,
                owner.body.as_str(),
                owner.weight,
                owner.part.as_str()
            ),
            ("owner", "why PowerShell?", 3, "")
        );
        assert_eq!(
            (owner.row_id, owner.folder_id, owner.bot_id),
            (Some(5), Some(4), Some(2))
        );
        let reply = one(timeline_doc(
            &row(
                TimelineKind::Reply,
                "done",
                Some(json!({ "state": "done" })),
            ),
            None,
        ));
        assert_eq!(reply.role, "assistant");
        for (kind, data) in [
            (TimelineKind::Reply, json!({ "state": "running" })),
            (TimelineKind::Reply, json!({ "state": "discarded" })),
            (TimelineKind::Reply, json!({ "state": "silent" })),
            (TimelineKind::Marker, json!({})),
            (TimelineKind::Exchange, json!({})),
            (
                TimelineKind::Question,
                json!({ "mirror_of": { "bot_id": 1, "row_id": 2 } }),
            ),
        ] {
            assert!(
                timeline_doc(&row(kind, "words", Some(data.clone())), None).is_empty(),
                "{kind:?} {data}"
            );
        }
        let asked = one(timeline_doc(
            &row(
                TimelineKind::Question,
                "Which shell?",
                Some(
                    json!({ "state": "answered", "answer": { "answers": [{ "question_id": "q", "labels": ["PowerShell"] }] } }),
                ),
            ),
            None,
        ));
        assert_eq!(asked.body, "Which shell?\n→ PowerShell");
        assert!(timeline_doc(&row(TimelineKind::Owner, "   ", None), None).is_empty());
    }

    #[test]
    fn a_long_text_is_kept_whole_in_pieces_that_overlap() {
        // A decision written after the first piece, and one across a cut.
        let mut long = "字".repeat(PIECE - 3);
        long.push_str("改成PowerShell");
        long.push_str(&"文".repeat(PIECE));
        long.push_str("最后的决定");
        let docs = timeline_doc(&row(TimelineKind::Owner, &long, None), None);
        assert_eq!(docs.len(), 3);
        assert_eq!(
            docs.iter().map(|d| d.part.as_str()).collect::<Vec<_>>(),
            ["", "#1", "#2"]
        );
        assert!(docs.iter().all(|d| d.body.chars().count() <= PIECE));
        assert!(
            docs.iter().any(|d| d.body.contains("改成PowerShell")),
            "across a cut"
        );
        assert!(docs.last().unwrap().body.ends_with("最后的决定"));
        let whole: usize = long.chars().count();
        let kept: usize =
            docs.iter().map(|d| d.body.chars().count()).sum::<usize>() - OVERLAP * (docs.len() - 1);
        assert_eq!(kept, whole, "nothing left out");
        // A pasted log past the last piece is not read on.
        let huge = "x".repeat(PIECE * (PIECES_MAX + 5));
        assert_eq!(pieces(&huge).len(), PIECES_MAX);
        assert!(pieces(" \n ").is_empty());
    }

    #[test]
    fn a_search_splits_into_indexed_and_scanned_words() {
        assert_eq!(
            terms_of("  打包 PowerShell 改成 x PowerShell "),
            (
                vec!["PowerShell".to_string()],
                vec!["打包".to_string(), "改成".into(), "x".into()]
            )
        );
        // In quotes, words in a row.
        assert_eq!(
            terms_of("\"Git Bash\" 打包"),
            (vec!["Git Bash".to_string()], vec!["打包".to_string()])
        );
    }

    #[test]
    fn an_excerpt_is_the_words_around_the_match_every_match_marked() {
        let body = format!(
            "{} the Windows build broke; windows again {}",
            "a ".repeat(40),
            "b ".repeat(60)
        );
        let e = excerpt_of(&body, &["windows".into()]);
        assert!(e.starts_with('…') && e.ends_with('…'), "{e}");
        assert!(
            e.contains("\u{2}Windows\u{3} build broke; \u{2}windows\u{3} again"),
            "{e}"
        );
        assert_eq!(
            excerpt_of("改了颜色", &["颜色".into()]),
            "改了\u{2}颜色\u{3}"
        );
    }

    #[test]
    fn the_newer_and_the_owners_own_count_more() {
        let now = Utc::now();
        let at = |weight: i32, days: i64| {
            let found = Found {
                weight,
                ..in_session(
                    1,
                    Made {
                        by_codeg: false,
                        bot: None,
                    },
                    now - Duration::days(days),
                )
            };
            score(&found, now)
        };
        assert!(at(2, 1) > at(2, 60));
        assert!(at(3, 1) > at(2, 1));
        assert!(at(2, 1) > at(1, 1));
        // Neither alone decides.
        assert!(at(2, 1) > at(3, 60));
    }

    #[test]
    fn since_is_a_date_in_the_owners_zone_or_a_number_of_days() {
        let tz: chrono_tz::Tz = "Asia/Shanghai".parse().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 13, 4, 0, 0).unwrap();
        assert_eq!(
            since_of("2026-11-06", tz, now).unwrap(),
            Some(Utc.with_ymd_and_hms(2026, 11, 5, 16, 0, 0).unwrap())
        );
        assert_eq!(
            since_of("7d", tz, now).unwrap(),
            Some(now - Duration::days(7))
        );
        assert_eq!(since_of(" ", tz, now).unwrap(), None);
        assert!(since_of("last week", tz, now).is_err());
        assert!(since_of("0d", tz, now).is_err());
    }
}
