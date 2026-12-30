//! The store of the search over conversations: what they say, message by
//! message, and how far each was read. All writes to it are here.
//!
//! The text may be the only copy there is (an agent's CLI deletes its
//! transcripts after a while), so when in doubt it stays: at worst a result
//! leads to a message that is gone. It goes only when
//!
//! - a read holds an earlier *and* a later message of its segment, and not
//!   the message itself ([`store`]); text from before the migration doesn't
//!   say its segment, so any one segment will do;
//! - Codeg rewound the conversation past it ([`forget_from`]);
//! - its conversation was deleted, or the search was turned off.
//!
//! A read is long and runs outside a transaction. What it began from is in
//! its [`ReadTicket`], and [`store`] refuses one that no longer holds.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use codeg_history::segments::{fold_segments, segment_label};
use codeg_protocol::agent::AgentInstanceId;
use sea_orm::{
    ActiveEnum, ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, ConnectionTrait,
    DatabaseConnection, DbBackend, DbErr, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    Set, Statement, Value,
};

use crate::db::begin_write;
use crate::db::entities::conversation::ConversationKind;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::entities::conversation_search_doc as doc;
use crate::db::entities::conversation_search_state as state;
use crate::db::error::DbError;
use crate::db::service::app_metadata_service;
use crate::models::conversation_search::{ConversationSearchStatus, SearchRole};
use crate::models::AgentType;

mod query;
#[cfg(test)]
mod tests;

pub use query::{candidates, excerpt, search, terms};

/// `app_metadata`: whether what conversations say is searched; on unless
/// it says `false`.
pub const KEY_ENABLED: &str = "conversation_search.enabled";

/// Raised when what is taken from a transcript changes: every conversation is
/// read again.
pub const READER_VERSION: i32 = 1;

/// The conversations searched. An [`ConversationKind::Ask`] is found only
/// while the conversation it was asked on is there.
pub const KINDS: [ConversationKind; 3] = [
    ConversationKind::Regular,
    ConversationKind::Chat,
    ConversationKind::Ask,
];

/// How many reads in a row may fail before the conversation is left as it is.
const FAILURES_MAX: i32 = 3;
/// What the label of text from before the migration is (`old:<part>`).
const OLD: &str = "old";
/// The rows written, or deleted, in one statement.
const CHUNK: usize = 200;

/// A message as a transcript holds it, to be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub item_id: String,
    /// The user's side, or the agent's.
    pub from_user: bool,
    pub body: String,
    pub at: DateTime<Utc>,
    /// When its turn (its message, as the parsers group them) began: what
    /// text from before the migration is recognized by.
    pub turn_at: DateTime<Utc>,
}

/// What a read of a conversation found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Said {
    /// In the transcript's order.
    pub messages: Vec<NewMessage>,
    /// The items the transcript took back: a message that was sent again where
    /// the conversation went on.
    pub taken_back: Vec<String>,
    /// A part of it couldn't be read, which may do later.
    pub in_part: bool,
}

/// This many conversations are due at any time: each is for a while after its
/// turn. The search is being built when there are more.
const SETTLING: i64 = 20;

/// What a read began from.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct ReadTicket {
    pub conversation_id: i32,
    pub updated_at: DateTime<Utc>,
    pub external_id: Option<String>,
    /// The state's `revision`; 0 without one.
    pub revision: i32,
    /// When the search was last turned on or off.
    pub switched_at: Option<DateTime<Utc>>,
}

/// What became of a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    Kept,
    /// Something changed under it: read again if it is still due.
    Refused,
}

/// Which messages [`candidates`] gives.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// All live folders when absent or empty.
    pub folder_ids: Option<Vec<i32>>,
    pub agent_types: Option<Vec<String>>,
    pub since: Option<DateTime<Utc>>,
}

/// A message that has all the words.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundMessage {
    pub id: i64,
    pub conversation_id: i32,
    pub item_id: String,
    pub role: SearchRole,
    /// Codeg started the conversation.
    pub by_codeg: bool,
    /// The assistant that handed it out.
    pub bot: Option<i32>,
    pub title: Option<String>,
    pub folder_id: i32,
    pub agent_type: String,
    pub body: String,
    pub at: DateTime<Utc>,
}

fn sql(text: impl Into<String>, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, text, values)
}

/// The conversations that are read, as a condition on `conversation c`.
fn in_scope() -> String {
    let kinds = KINDS.map(|kind| format!("'{}'", kind.to_value()));
    format!("c.deleted_at IS NULL AND c.kind IN ({})", kinds.join(", "))
}

/// Whether `conversation c` was read as it is now, by its
/// `conversation_search_state s` (all NULL without one).
fn up_to_date() -> String {
    format!(
        "(s.read_updated_at IS c.updated_at AND s.read_external_id IS c.external_id \
         AND s.reader_version >= {READER_VERSION})"
    )
}

/// Whether the search is on, in SQL.
fn is_on() -> String {
    format!(
        "((SELECT value FROM app_metadata WHERE key = '{KEY_ENABLED}' AND deleted_at IS NULL) \
         IS NOT 'false')"
    )
}

fn millis(at: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(at).unwrap_or_default()
}

/// The label of the segment an item is in: what its id begins with.
fn label(item_id: &str) -> &str {
    item_id.split_once(':').map_or(item_id, |(label, _)| label)
}

// ── reading ─────────────────────────────────────────────────────────────────

pub async fn enabled(conn: &DatabaseConnection) -> Result<bool, DbError> {
    enabled_in(conn).await
}

async fn enabled_in<C: ConnectionTrait>(conn: &C) -> Result<bool, DbError> {
    let value = app_metadata_service::get_value_conn(conn, KEY_ENABLED).await?;
    Ok(value.as_deref() != Some("false"))
}

/// Begin to read `conversation_id`; `None` when it isn't searched (deleted,
/// another kind, the search is off).
pub async fn begin_read(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<ReadTicket>, DbError> {
    Ok(ticket_now(conn, conversation_id).await?)
}

/// What a read of `conversation_id` begun now begins from.
async fn ticket_now<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<ReadTicket>, DbErr> {
    let query = format!(
        "SELECT c.id AS conversation_id, c.updated_at, c.external_id, \
         COALESCE(s.revision, 0) AS revision, m.updated_at AS switched_at \
         FROM conversation c \
         LEFT JOIN conversation_search_state s ON s.conversation_id = c.id \
         LEFT JOIN app_metadata m ON m.key = ? AND m.deleted_at IS NULL \
         WHERE c.id = ? AND m.value IS NOT 'false' AND {}",
        in_scope()
    );
    ReadTicket::find_by_statement(sql(query, [KEY_ENABLED.into(), conversation_id.into()]))
        .one(conn)
        .await
}

impl ReadTicket {
    /// Whether what it read is still to be believed, `now` being
    /// [`ticket_now`]. The conversation may have gone on meanwhile
    /// (`updated_at`): what was read is as good, and it is read once more.
    fn holds(&self, now: &ReadTicket) -> bool {
        now.revision == self.revision
            && now.external_id == self.external_id
            && now.switched_at == self.switched_at
    }
}

/// Keep what the read of `ticket` found. One that got a part of it counts as
/// failed, so that it is due again ([`read_failed`]).
pub async fn store(
    conn: &DatabaseConnection,
    ticket: &ReadTicket,
    said: &Said,
) -> Result<Stored, DbError> {
    let id = ticket.conversation_id;
    let txn = begin_write(conn).await?;
    let now = ticket_now(&txn, id).await?;
    let Some(now) = now.filter(|now| ticket.holds(now)) else {
        return Ok(Stored::Refused);
    };
    put(&txn, id, &said.messages).await?;
    if !said.taken_back.is_empty() {
        doc::Entity::delete_many()
            .filter(doc::Column::ConversationId.eq(id))
            .filter(doc::Column::ItemId.is_in(said.taken_back.iter().map(String::as_str)))
            .exec(&txn)
            .await?;
    }
    if said.in_part {
        count_failure(&txn, ticket, &now, 1).await?;
    } else {
        mark_read(&txn, ticket, &now, 1).await?;
    }
    txn.commit().await?;
    Ok(Stored::Kept)
}

/// The read of `ticket` failed. Three in a row and it is left until the
/// conversation changes.
pub async fn read_failed(conn: &DatabaseConnection, ticket: &ReadTicket) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    let now = ticket_now(&txn, ticket.conversation_id).await?;
    let Some(now) = now.filter(|now| ticket.holds(now)) else {
        return Ok(());
    };
    // The revision stays: another process may be reading the same
    // conversation, and may get through.
    count_failure(&txn, ticket, &now, 0).await?;
    txn.commit().await?;
    Ok(())
}

/// One more read of `ticket`'s conversation failed; `now` and `writes` as in
/// [`mark_read`].
async fn count_failure<C: ConnectionTrait>(
    txn: &C,
    ticket: &ReadTicket,
    now: &ReadTicket,
    writes: i32,
) -> Result<(), DbErr> {
    let id = ticket.conversation_id;
    let before = state::Entity::find_by_id(id).one(txn).await?;
    if before.map_or(0, |state| state.failures) + 1 >= FAILURES_MAX {
        return mark_read(txn, ticket, now, writes).await;
    }
    txn.execute_raw(sql(
        "INSERT INTO conversation_search_state (conversation_id, failures, revision) \
         VALUES (?, 1, ?) ON CONFLICT(conversation_id) DO UPDATE \
         SET failures = failures + 1, revision = revision + excluded.revision",
        [id.into(), writes.into()],
    ))
    .await?;
    Ok(())
}

/// The conversation was read as of `ticket`, `now` being [`ticket_now`];
/// `writes` go to its revision.
///
/// Its `updated_at` is copied as it stands in its row, when it is still the
/// one read: written again from the ticket it could be the same time in other
/// words, and [`due`] would never find the two equal.
async fn mark_read<C: ConnectionTrait>(
    txn: &C,
    ticket: &ReadTicket,
    now: &ReadTicket,
    writes: i32,
) -> Result<(), DbErr> {
    txn.execute_raw(sql(
        "INSERT INTO conversation_search_state \
         (conversation_id, read_updated_at, read_external_id, revision, reader_version) \
         SELECT id, CASE WHEN ? THEN updated_at ELSE ? END, external_id, ?, ? \
         FROM conversation WHERE id = ? \
         ON CONFLICT(conversation_id) DO UPDATE SET read_updated_at = excluded.read_updated_at, \
         read_external_id = excluded.read_external_id, failures = 0, \
         revision = revision + excluded.revision, reader_version = excluded.reader_version",
        [
            (now.updated_at == ticket.updated_at).into(),
            ticket.updated_at.into(),
            writes.into(),
            READER_VERSION.into(),
            ticket.conversation_id.into(),
        ],
    ))
    .await?;
    Ok(())
}

fn role_of(message: &NewMessage) -> &'static str {
    if message.from_user {
        "user"
    } else {
        "agent"
    }
}

/// Bring the conversation's rows to `messages`. A row that says what it said
/// isn't written: taking its text out of the full-text index and putting it
/// back makes the index larger each time.
async fn put<C: ConnectionTrait>(
    txn: &C,
    conversation_id: i32,
    messages: &[NewMessage],
) -> Result<(), DbErr> {
    let rows = doc::Entity::find()
        .filter(doc::Column::ConversationId.eq(conversation_id))
        .order_by_asc(doc::Column::Id)
        .all(txn)
        .await?;
    let (mut old, kept): (Vec<_>, Vec<_>) =
        rows.into_iter().partition(|row| label(&row.item_id) == OLD);
    let mut kept: HashMap<String, doc::Model> = kept
        .into_iter()
        .map(|row| (row.item_id.clone(), row))
        .collect();

    let mut named = HashSet::new();
    let messages: Vec<&NewMessage> = messages
        .iter()
        .filter(|message| named.insert(message.item_id.as_str()))
        .collect();
    let mut turns: HashMap<(bool, i64), usize> = HashMap::new();
    // When the first and the last message read of each segment were said.
    let mut read: HashMap<&str, (i64, i64)> = HashMap::new();
    for message in &messages {
        let turn = (message.from_user, message.turn_at.timestamp_millis());
        *turns.entry(turn).or_default() += 1;
        let at = message.at.timestamp_millis();
        let span = read.entry(label(&message.item_id)).or_insert((at, at));
        *span = (span.0.min(at), span.1.max(at));
    }

    let mut new = Vec::new();
    let mut gone: Vec<i64> = Vec::new();
    for message in &messages {
        let turn = (message.from_user, message.turn_at.timestamp_millis());
        let claimed = claim(&mut old, message, turns[&turn] == 1);
        match (kept.remove(&message.item_id), claimed) {
            (Some(row), claimed) => {
                gone.extend(claimed.map(|row| row.id));
                rewrite(txn, row, message).await?;
            }
            (None, Some(row)) => rewrite(txn, row, message).await?,
            (None, None) => new.push(doc::ActiveModel {
                id: NotSet,
                conversation_id: Set(conversation_id),
                item_id: Set(message.item_id.clone()),
                role: Set(role_of(message).to_owned()),
                body: Set(message.body.clone()),
                at: Set(message.at.timestamp_millis()),
            }),
        }
    }
    // What is left of `kept` wasn't read. It went from the transcript only if
    // its segment was read on both sides of it: a read can begin late (the
    // file before was deleted) or end early.
    let around = |row: &doc::Model, (first, last): &(i64, i64)| *first < row.at && row.at < *last;
    gone.extend(
        kept.values()
            .filter(|row| {
                read.get(label(&row.item_id))
                    .is_some_and(|span| around(row, span))
            })
            .map(|row| row.id),
    );
    // The same for what is left of `old`, mostly what an agent said on the
    // way to its reply: that was kept too, and no longer is.
    gone.extend(
        old.iter()
            .filter(|row| read.values().any(|span| around(row, span)))
            .map(|row| row.id),
    );

    let mut new = new.into_iter().peekable();
    while new.peek().is_some() {
        let chunk: Vec<doc::ActiveModel> = new.by_ref().take(CHUNK).collect();
        doc::Entity::insert_many(chunk).exec(txn).await?;
    }
    for ids in gone.chunks(CHUNK) {
        doc::Entity::delete_many()
            .filter(doc::Column::Id.is_in(ids.iter().copied()))
            .exec(txn)
            .await?;
    }
    Ok(())
}

/// Take the row from before the migration that `message` is: the only one of
/// its side and turn when it is `alone` there too, or else one with the same
/// words. The same words in another turn may be another message: when unsure
/// the row stays.
fn claim(old: &mut Vec<doc::Model>, message: &NewMessage, alone: bool) -> Option<doc::Model> {
    let turn = message.turn_at.timestamp_millis();
    let of_turn = |row: &doc::Model| row.role == role_of(message) && row.at == turn;
    // Time 0: the transcript has none, so every message is of one "turn".
    let certain = alone && turn != 0 && old.iter().filter(|row| of_turn(row)).count() == 1;
    let at = old.iter().position(|row| {
        of_turn(row)
            && (certain
                || row
                    .body
                    .split_whitespace()
                    .eq(message.body.split_whitespace()))
    })?;
    Some(old.remove(at))
}

/// Make `row` say what `message` does; it keeps its id.
async fn rewrite<C: ConnectionTrait>(
    txn: &C,
    row: doc::Model,
    message: &NewMessage,
) -> Result<(), DbErr> {
    let mut to: doc::ActiveModel = Default::default();
    if row.item_id != message.item_id {
        to.item_id = Set(message.item_id.clone());
    }
    if row.role != role_of(message) {
        to.role = Set(role_of(message).to_owned());
    }
    if row.body != message.body {
        to.body = Set(message.body.clone());
    }
    if row.at != message.at.timestamp_millis() {
        to.at = Set(message.at.timestamp_millis());
    }
    if to.is_changed() {
        doc::Entity::update_many()
            .set(to)
            .filter(doc::Column::Id.eq(row.id))
            .exec(txn)
            .await?;
    }
    Ok(())
}

// ── what changes under a read ───────────────────────────────────────────────

/// Count a write to the conversation's text, so that a read begun before it is
/// refused, also when the conversation was never read; `reread`: and it is due
/// to be read.
async fn bump<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    reread: bool,
) -> Result<(), DbErr> {
    let mut query = String::from(
        "INSERT INTO conversation_search_state (conversation_id, revision) VALUES (?, 1) \
         ON CONFLICT(conversation_id) DO UPDATE SET revision = revision + 1",
    );
    if reread {
        query.push_str(", read_updated_at = NULL, failures = 0");
    }
    conn.execute_raw(sql(query, [conversation_id.into()]))
        .await?;
    Ok(())
}

/// Codeg rewound the conversation: the items `cut`, and what else it said from
/// `at` on, are no longer part of it. An item can have been said a moment
/// before `at`: its time here is the agent's own, and `at` may be Codeg's.
/// `renamed`: the ids that messages before it had, and have now.
pub async fn forget_from(
    conn: &DatabaseConnection,
    conversation_id: i32,
    at: DateTime<Utc>,
    cut: &[&str],
    renamed: &[(&str, &str)],
) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    doc::Entity::delete_many()
        .filter(doc::Column::ConversationId.eq(conversation_id))
        .filter(doc::Column::At.gte(at.timestamp_millis()))
        .exec(&txn)
        .await?;
    for ids in cut.chunks(CHUNK) {
        doc::Entity::delete_many()
            .filter(doc::Column::ConversationId.eq(conversation_id))
            .filter(doc::Column::ItemId.is_in(ids.iter().copied()))
            .exec(&txn)
            .await?;
    }
    for (from, to) in renamed {
        txn.execute_raw(sql(
            "UPDATE OR IGNORE conversation_search_doc SET item_id = ? \
             WHERE conversation_id = ? AND item_id = ?",
            [(*to).into(), conversation_id.into(), (*from).into()],
        ))
        .await?;
        // Still there: it was read under its new id already.
        doc::Entity::delete_many()
            .filter(doc::Column::ConversationId.eq(conversation_id))
            .filter(doc::Column::ItemId.eq(*from))
            .exec(&txn)
            .await?;
    }
    bump(&txn, conversation_id, false).await?;
    txn.commit().await?;
    Ok(())
}

/// The agent session `from` was on is now `to`'s: the text of `from`'s last
/// segment goes with it, under `to`'s label for it, and both are due to be
/// read. Text from before the migration goes only when `from` has one segment.
pub async fn move_text<C: ConnectionTrait>(txn: &C, from: i32, to: i32) -> Result<(), DbErr> {
    let (left, earlier) = last_segment(txn, from).await?;
    let (label, _) = last_segment(txn, to).await?;
    let of_segment = format!("{left}:%");
    // Only where they are changes, not their text: the full-text index isn't
    // touched. What `to` has already stays, and is the same item.
    txn.execute_raw(sql(
        "UPDATE OR IGNORE conversation_search_doc \
         SET conversation_id = ?, item_id = ? || substr(item_id, ?) \
         WHERE conversation_id = ? AND item_id LIKE ?",
        [
            to.into(),
            label.into(),
            (left.len() as i32 + 1).into(),
            from.into(),
            of_segment.as_str().into(),
        ],
    ))
    .await?;
    txn.execute_raw(sql(
        "DELETE FROM conversation_search_doc WHERE conversation_id = ? AND item_id LIKE ?",
        [from.into(), of_segment.into()],
    ))
    .await?;
    if !earlier {
        // These are named by where they stood, so two of one name may be two
        // messages: one that can't go stays where it is.
        txn.execute_raw(sql(
            "UPDATE OR IGNORE conversation_search_doc SET conversation_id = ? \
             WHERE conversation_id = ? AND item_id LIKE ?",
            [to.into(), from.into(), format!("{OLD}:%").into()],
        ))
        .await?;
    }
    bump(txn, from, true).await?;
    bump(txn, to, true).await
}

/// The label of the segment `conversation_id` is in.
pub async fn current_label<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<String, DbErr> {
    Ok(last_segment(conn, conversation_id).await?.0)
}

/// `conversation_id` got its moves only now, with the text of its session
/// already there ([`move_text`]): the segment that was `before` has the label of
/// its last one from here on.
pub async fn relabel<C: ConnectionTrait>(
    txn: &C,
    conversation_id: i32,
    before: &str,
) -> Result<(), DbErr> {
    let label = current_label(txn, conversation_id).await?;
    if label == before {
        return Ok(());
    }
    txn.execute_raw(sql(
        "UPDATE OR IGNORE conversation_search_doc SET item_id = ? || substr(item_id, ?) \
         WHERE conversation_id = ? AND item_id LIKE ?",
        [
            label.into(),
            (before.len() as i32 + 1).into(),
            conversation_id.into(),
            format!("{before}:%").into(),
        ],
    ))
    .await?;
    bump(txn, conversation_id, true).await
}

/// The label of the conversation's last segment, and whether it has earlier
/// ones.
async fn last_segment<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<(String, bool), DbErr> {
    let moves = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .filter(conversation_instance_move::Column::Status.eq(MoveStatus::Committed))
        .order_by_asc(conversation_instance_move::Column::Seq)
        .all(conn)
        .await?;
    // The moves alone make the labels, whatever the conversation began on.
    let segments = fold_segments(AgentInstanceId::default_for(AgentType::Codex), None, &moves);
    let label = segments
        .last()
        .map_or_else(|| segment_label(None), |segment| segment.label.clone());
    Ok((label, segments.len() > 1))
}

/// `conversation_id`, or every conversation, is due to be read again. Its text
/// stays.
pub async fn mark_stale<C: ConnectionTrait>(
    conn: &C,
    conversation_id: Option<i32>,
) -> Result<(), DbError> {
    if let Some(id) = conversation_id {
        return Ok(bump(conn, id, true).await?);
    }
    // Those without a state too: the first read of one may be under way.
    conn.execute_unprepared(&format!(
        "INSERT INTO conversation_search_state (conversation_id, revision) \
         SELECT c.id, 1 FROM conversation c WHERE {} \
         ON CONFLICT(conversation_id) DO UPDATE \
         SET revision = revision + 1, read_updated_at = NULL, failures = 0",
        in_scope()
    ))
    .await?;
    Ok(())
}

// ── upkeep ──────────────────────────────────────────────────────────────────

/// The conversations due to be read, newest activity first, at most `limit`.
pub async fn due(conn: &DatabaseConnection, limit: u64) -> Result<Vec<i32>, DbError> {
    let query = format!(
        "SELECT c.id FROM conversation c \
         LEFT JOIN conversation_search_state s ON s.conversation_id = c.id \
         WHERE {} AND {} AND NOT {} ORDER BY c.updated_at DESC, c.id DESC LIMIT ?",
        is_on(),
        in_scope(),
        up_to_date()
    );
    Ok(ids(conn, sql(query, [(limit as i64).into()])).await?)
}

async fn ids(conn: &DatabaseConnection, query: Statement) -> Result<Vec<i32>, DbErr> {
    conn.query_all_raw(query)
        .await?
        .iter()
        .map(|row| row.try_get_by_index(0))
        .collect()
}

const OF_A_DELETED_ONE: &str = "conversation_id = ? AND NOT EXISTS \
     (SELECT 1 FROM conversation WHERE id = conversation_id AND deleted_at IS NULL)";

/// Drop the text of deleted conversations.
pub async fn prune(conn: &DatabaseConnection) -> Result<u64, DbError> {
    let gone = ids(
        conn,
        sql(
            "SELECT conversation_id FROM conversation_search_doc \
             UNION SELECT conversation_id FROM conversation_search_state \
             EXCEPT SELECT id FROM conversation WHERE deleted_at IS NULL",
            [],
        ),
    )
    .await?;
    // One at a time, so nothing else waits long to write; and only if it
    // wasn't brought back since.
    let mut dropped = 0;
    for id in gone {
        let texts = conn
            .execute_raw(sql(
                format!("DELETE FROM conversation_search_doc WHERE {OF_A_DELETED_ONE}"),
                [id.into()],
            ))
            .await?;
        dropped += texts.rows_affected();
        conn.execute_raw(sql(
            format!("DELETE FROM conversation_search_state WHERE {OF_A_DELETED_ONE}"),
            [id.into()],
        ))
        .await?;
    }
    Ok(dropped)
}

/// Merge the full-text index after much was written.
pub async fn optimize(conn: &DatabaseConnection) -> Result<(), DbError> {
    conn.execute_unprepared(
        "INSERT INTO conversation_search_fts(conversation_search_fts) VALUES ('optimize')",
    )
    .await?;
    Ok(())
}

/// Turn the search on or off; off, its text goes in the same transaction.
pub async fn set_enabled(conn: &DatabaseConnection, enabled: bool) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    // The row's time says when it was switched: one written over as it was
    // would refuse the reads under way.
    if enabled_in(&txn).await? == enabled {
        return Ok(());
    }
    let value = if enabled { "true" } else { "false" };
    app_metadata_service::upsert_value(&txn, KEY_ENABLED, value).await?;
    if !enabled {
        clear(&txn).await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Drop everything. The trigger would take each text out of the full-text
/// index on its own, which holds the write lock for many seconds; without it
/// both are emptied at once.
async fn clear<C: ConnectionTrait>(txn: &C) -> Result<(), DbErr> {
    let trigger: String = txn
        .query_one_raw(sql(
            "SELECT sql FROM sqlite_master \
             WHERE type = 'trigger' AND name = 'conversation_search_doc_ad'",
            [],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("conversation_search_doc_ad".to_owned()))?
        .try_get_by_index(0)?;
    for statement in [
        "DROP TRIGGER conversation_search_doc_ad",
        "DELETE FROM conversation_search_doc",
        "INSERT INTO conversation_search_fts(conversation_search_fts) VALUES ('delete-all')",
        trigger.as_str(),
        "DELETE FROM conversation_search_state",
    ] {
        txn.execute_unprepared(statement).await?;
    }
    Ok(())
}

pub async fn status(conn: &DatabaseConnection) -> Result<ConversationSearchStatus, DbError> {
    #[derive(FromQueryResult)]
    struct Counts {
        enabled: bool,
        done: i64,
        total: i64,
    }
    let query = format!(
        "SELECT {} AS enabled, COALESCE(SUM({}), 0) AS done, COUNT(*) AS total \
         FROM conversation c \
         LEFT JOIN conversation_search_state s ON s.conversation_id = c.id WHERE {}",
        is_on(),
        up_to_date(),
        in_scope()
    );
    let counts = Counts::find_by_statement(sql(query, []))
        .one(conn)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the counts of the search".to_owned()))?;
    Ok(ConversationSearchStatus {
        enabled: counts.enabled,
        building: counts.enabled && counts.total - counts.done > SETTLING,
        done: counts.done as u32,
        total: counts.total as u32,
    })
}

/// The kept message `id` of `conversation_id`. When its turn began isn't kept:
/// `turn_at` is its own time.
pub async fn message(
    conn: &DatabaseConnection,
    conversation_id: i32,
    id: i64,
) -> Result<Option<NewMessage>, DbError> {
    let row = doc::Entity::find_by_id(id)
        .filter(doc::Column::ConversationId.eq(conversation_id))
        .one(conn)
        .await?;
    Ok(row.map(|row| NewMessage {
        item_id: row.item_id,
        from_user: row.role == "user",
        body: row.body,
        at: millis(row.at),
        turn_at: millis(row.at),
    }))
}
