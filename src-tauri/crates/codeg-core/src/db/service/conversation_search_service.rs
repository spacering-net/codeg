//! Full-text conversation search store and query engine.
//!
//! Stores one row per searchable user/assistant turn in `conversation_search_turn`,
//! kept in sync with an external-content SQLite FTS5 `trigram` virtual table
//! (`conversation_search_fts`) via SQLite triggers. Queries with terms of 3+ chars
//! use the trigram FTS5 index; 1-2 char terms fall back to parameterized `LIKE`.
//! All visibility, scope (`all` / `chat` / `folder`), and agent filters are applied
//! in SQL via `JOIN conversation` before `LIMIT`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveValue::{NotSet, Set},
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult,
    PaginatorTrait, QueryFilter, Statement, TransactionTrait, Value,
};
use serde::{Deserialize, Serialize};

use crate::db::entities::conversation::{self, ConversationKind};
use crate::db::entities::conversation_search_state as search_state;
use crate::db::entities::conversation_search_turn as search_turn;
use crate::db::entities::folder;
use crate::db::error::DbError;
use crate::db::service::conversation_service::conv_to_summary;
use crate::models::{AgentType, ContentBlock, DbConversationSummary, MessageTurn, TurnRole};

/// Per-turn UTF-8 byte cap to keep very large pastes from bloating the index.
pub const MAX_TURN_BYTES: usize = 16 * 1024;
/// Maximum query length in Unicode scalar values.
pub const MAX_QUERY_CHARS: usize = 256;
/// Maximum body match snippets returned per conversation.
pub const MAX_SNIPPETS_PER_CONVERSATION: usize = 3;
pub const DEFAULT_SEARCH_LIMIT: usize = 40;
pub const MAX_SEARCH_LIMIT: usize = 100;

pub const MARK_OPEN: &str = "[[mark]]";
pub const MARK_CLOSE: &str = "[[/mark]]";

const INSERT_CHUNK: usize = 200;
const SNIPPET_BEFORE_CHARS: usize = 45;
const SNIPPET_AFTER_CHARS: usize = 95;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchableTurnInput {
    pub turn_index: i32,
    pub turn_id: String,
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSearchScopeKind {
    All,
    Chat,
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationSearchScope {
    All,
    Chat,
    Folder(i32),
}

impl ConversationSearchScope {
    pub fn from_parts(kind: Option<ConversationSearchScopeKind>, folder_id: Option<i32>) -> Self {
        match kind.unwrap_or(ConversationSearchScopeKind::All) {
            ConversationSearchScopeKind::All => Self::All,
            ConversationSearchScopeKind::Chat => Self::Chat,
            ConversationSearchScopeKind::Folder => match folder_id {
                Some(id) if id > 0 => Self::Folder(id),
                _ => Self::All,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSearchSnippet {
    pub turn_index: i32,
    pub turn_id: String,
    pub role: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationSearchHit {
    pub conversation: DbConversationSummary,
    pub folder_name: Option<String>,
    pub title_matched: bool,
    pub external_id_matched: bool,
    pub snippets: Vec<ConversationSearchSnippet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSearchIndexStatus {
    pub indexed_conversations: u64,
    pub total_conversations: u64,
    pub indexed_turns: u64,
    pub is_indexing: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationSearchResponse {
    pub hits: Vec<ConversationSearchHit>,
    pub index_status: ConversationSearchIndexStatus,
}

/// Extract searchable user/assistant text turns and a deterministic FNV-1a
/// content hash so unchanged conversations skip DB rewrites.
pub fn extract_searchable_turns(turns: &[MessageTurn]) -> (Vec<SearchableTurnInput>, String) {
    let mut out = Vec::new();
    let mut hash: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001b3;

    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
        *h ^= 0xff;
        *h = h.wrapping_mul(FNV_PRIME);
    };

    for (idx, turn) in turns.iter().enumerate() {
        let role = match turn.role {
            TurnRole::User => "user",
            TurnRole::Assistant => "assistant",
            TurnRole::System => continue,
        };
        let mut combined = String::new();
        for block in &turn.blocks {
            if let ContentBlock::Text { text } = block {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(trimmed);
                if combined.len() >= MAX_TURN_BYTES {
                    break;
                }
            }
        }
        if combined.is_empty() {
            continue;
        }
        let content = truncate_utf8_bytes(&combined, MAX_TURN_BYTES);
        let turn_index = idx as i32;
        mix(&mut hash, &turn_index.to_le_bytes());
        mix(&mut hash, turn.id.as_bytes());
        mix(&mut hash, role.as_bytes());
        mix(&mut hash, content.as_bytes());
        out.push(SearchableTurnInput {
            turn_index,
            turn_id: turn.id.clone(),
            role: role.to_string(),
            content,
        });
    }

    mix(&mut hash, &(out.len() as u64).to_le_bytes());
    (out, format!("{hash:016x}"))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// Upsert searchable turns for a single conversation. Skips deleting/rewriting
/// turns when the stored `content_hash` already matches.
#[codeg_macros::boxed_async]
pub async fn upsert_conversation_turns(
    conn: &DatabaseConnection,
    conversation_id: i32,
    source_updated_at: DateTime<Utc>,
    turns: Vec<SearchableTurnInput>,
    content_hash: String,
) -> Result<bool, DbError> {
    let now = Utc::now();
    if let Some(existing) = search_state::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
    {
        if existing.content_hash == content_hash {
            if existing.source_updated_at != source_updated_at {
                search_state::Entity::insert(search_state::ActiveModel {
                    conversation_id: Set(conversation_id),
                    source_updated_at: Set(source_updated_at),
                    content_hash: Set(content_hash),
                    indexed_at: Set(now),
                })
                .on_conflict(
                    sea_orm::sea_query::OnConflict::column(search_state::Column::ConversationId)
                        .update_columns([
                            search_state::Column::SourceUpdatedAt,
                            search_state::Column::IndexedAt,
                        ])
                        .to_owned(),
                )
                .exec(conn)
                .await?;
            }
            return Ok(false);
        }
    }

    let txn = conn.begin().await?;
    search_turn::Entity::delete_many()
        .filter(search_turn::Column::ConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;

    let mut iter = turns.into_iter().peekable();
    while iter.peek().is_some() {
        let chunk: Vec<search_turn::ActiveModel> = iter
            .by_ref()
            .take(INSERT_CHUNK)
            .map(|t| search_turn::ActiveModel {
                id: NotSet,
                conversation_id: Set(conversation_id),
                turn_index: Set(t.turn_index),
                turn_id: Set(t.turn_id),
                role: Set(t.role),
                content: Set(t.content),
            })
            .collect();
        search_turn::Entity::insert_many(chunk).exec(&txn).await?;
    }

    search_state::Entity::insert(search_state::ActiveModel {
        conversation_id: Set(conversation_id),
        source_updated_at: Set(source_updated_at),
        content_hash: Set(content_hash),
        indexed_at: Set(now),
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::column(search_state::Column::ConversationId)
            .update_columns([
                search_state::Column::SourceUpdatedAt,
                search_state::Column::ContentHash,
                search_state::Column::IndexedAt,
            ])
            .to_owned(),
    )
    .exec(&txn)
    .await?;

    txn.commit().await?;
    Ok(true)
}

/// Remove all indexed turns and state rows so the background worker rebuilds
/// from scratch.
#[codeg_macros::boxed_async]
pub async fn clear_all(conn: &DatabaseConnection) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    search_turn::Entity::delete_many().exec(&txn).await?;
    search_state::Entity::delete_many().exec(&txn).await?;
    txn.commit().await?;
    Ok(())
}

/// Remove indexed turns and state for a single conversation (e.g. on soft delete).
#[codeg_macros::boxed_async]
pub async fn delete_conversation(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    search_turn::Entity::delete_many()
        .filter(search_turn::Column::ConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;
    search_state::Entity::delete_many()
        .filter(search_state::Column::ConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

/// Remove indexed rows belonging to conversations that have been soft-deleted,
/// live in a soft-deleted folder, or changed to non-searchable kinds.
#[codeg_macros::boxed_async]
pub async fn prune_stale_rows(conn: &DatabaseConnection) -> Result<u64, DbError> {
    let visible_subquery = "SELECT c.id FROM conversation c \
         JOIN folder f ON f.id = c.folder_id \
         WHERE c.deleted_at IS NULL AND f.deleted_at IS NULL \
           AND c.parent_id IS NULL AND c.kind IN ('regular', 'chat')";
    let del_turns = conn
        .execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("DELETE FROM conversation_search_turn WHERE conversation_id NOT IN ({visible_subquery})"),
        ))
        .await?;
    let _ = conn
        .execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("DELETE FROM conversation_search_state WHERE conversation_id NOT IN ({visible_subquery})"),
        ))
        .await?;
    Ok(del_turns.rows_affected())
}

#[derive(Debug, FromQueryResult)]
struct StaleConversationRow {
    id: i32,
    updated_at: DateTime<Utc>,
}

/// List sidebar-visible conversations that are unindexed or have been updated
/// since last indexing, ordered newest-first so recent chats become searchable
/// immediately.
#[codeg_macros::boxed_async]
pub async fn list_stale_conversations(
    conn: &DatabaseConnection,
    settle_before: DateTime<Utc>,
    limit: u64,
) -> Result<Vec<(i32, DateTime<Utc>)>, DbError> {
    let sql = "SELECT c.id, c.updated_at \
               FROM conversation c \
               JOIN folder f ON f.id = c.folder_id \
               LEFT JOIN conversation_search_state s ON s.conversation_id = c.id \
               WHERE c.deleted_at IS NULL \
                 AND f.deleted_at IS NULL \
                 AND c.parent_id IS NULL \
                 AND c.kind IN ('regular', 'chat') \
                 AND c.updated_at <= ? \
                 AND (s.conversation_id IS NULL OR s.source_updated_at < c.updated_at) \
               ORDER BY c.updated_at DESC, c.id DESC \
               LIMIT ?";
    let rows = StaleConversationRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        vec![Value::from(settle_before), Value::from(limit as i64)],
    ))
    .all(conn)
    .await?;
    Ok(rows.into_iter().map(|r| (r.id, r.updated_at)).collect())
}

#[derive(Debug, FromQueryResult)]
struct CountRow {
    cnt: i64,
}

#[codeg_macros::boxed_async]
pub async fn index_status(
    conn: &DatabaseConnection,
    is_indexing: bool,
) -> Result<ConversationSearchIndexStatus, DbError> {
    let total = CountRow::find_by_statement(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT COUNT(*) AS cnt FROM conversation c \
         JOIN folder f ON f.id = c.folder_id \
         WHERE c.deleted_at IS NULL AND f.deleted_at IS NULL \
           AND c.parent_id IS NULL AND c.kind IN ('regular', 'chat')"
            .to_string(),
    ))
    .one(conn)
    .await?
    .map(|r| r.cnt.max(0) as u64)
    .unwrap_or(0);

    let indexed = CountRow::find_by_statement(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT COUNT(*) AS cnt \
         FROM conversation_search_state s \
         JOIN conversation c ON c.id = s.conversation_id \
         JOIN folder f ON f.id = c.folder_id \
         WHERE c.deleted_at IS NULL AND f.deleted_at IS NULL \
           AND c.parent_id IS NULL AND c.kind IN ('regular', 'chat')"
            .to_string(),
    ))
    .one(conn)
    .await?
    .map(|r| r.cnt.max(0) as u64)
    .unwrap_or(0);

    let indexed_turns = search_turn::Entity::find().count(conn).await?;

    Ok(ConversationSearchIndexStatus {
        indexed_conversations: indexed.min(total),
        total_conversations: total,
        indexed_turns,
        is_indexing,
    })
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn fts_quote(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn normalize_query_terms(raw: &str) -> Vec<String> {
    let clipped: String = raw.trim().chars().take(MAX_QUERY_CHARS).collect();
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    for part in clipped.split_whitespace() {
        let lower = part.to_lowercase();
        if !lower.is_empty() && seen.insert(lower.clone()) {
            terms.push(part.to_string());
        }
    }
    terms
}

#[derive(Debug, FromQueryResult)]
struct BodyMatchRow {
    conversation_id: i32,
    turn_index: i32,
    turn_id: String,
    role: String,
    content: String,
}

#[derive(Debug, FromQueryResult)]
struct IdRow {
    id: i32,
}

fn push_scope_and_agent_filters(
    sql: &mut String,
    params: &mut Vec<Value>,
    scope: &ConversationSearchScope,
    agent_type: Option<AgentType>,
) {
    match scope {
        ConversationSearchScope::All => {
            sql.push_str(" AND c.kind IN ('regular', 'chat')");
        }
        ConversationSearchScope::Chat => {
            sql.push_str(" AND c.kind = 'chat'");
        }
        ConversationSearchScope::Folder(folder_id) => {
            sql.push_str(" AND c.kind = 'regular' AND c.folder_id = ?");
            params.push(Value::from(*folder_id));
        }
    }
    if let Some(at) = agent_type {
        let agent_str = serde_json::to_value(at)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        if !agent_str.is_empty() {
            sql.push_str(" AND c.agent_type = ?");
            params.push(Value::from(agent_str));
        }
    }
}

/// Search conversations by title, `external_id`, and indexed turn content.
#[codeg_macros::boxed_async]
pub async fn search(
    conn: &DatabaseConnection,
    query: &str,
    scope: ConversationSearchScope,
    agent_type: Option<AgentType>,
    limit: Option<usize>,
    is_indexing: bool,
) -> Result<ConversationSearchResponse, DbError> {
    let limit = limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let terms = normalize_query_terms(query);
    let status = index_status(conn, is_indexing).await?;

    if terms.is_empty() {
        let hits = list_recent_in_scope(conn, &scope, agent_type, limit).await?;
        return Ok(ConversationSearchResponse {
            hits,
            index_status: status,
        });
    }

    // 1. Title / external_id matches.
    let mut title_sql = String::from(
        "SELECT c.id FROM conversation c \
         JOIN folder f ON f.id = c.folder_id \
         WHERE c.deleted_at IS NULL AND f.deleted_at IS NULL AND c.parent_id IS NULL",
    );
    let mut title_params: Vec<Value> = Vec::new();
    push_scope_and_agent_filters(&mut title_sql, &mut title_params, &scope, agent_type);

    // Every term must match title OR every term must match external_id.
    title_sql.push_str(" AND ((");
    for (idx, term) in terms.iter().enumerate() {
        if idx > 0 {
            title_sql.push_str(" AND ");
        }
        title_sql.push_str("LOWER(COALESCE(c.title, '')) LIKE ? ESCAPE '\\'");
        title_params.push(Value::from(format!("%{}%", escape_like(&term.to_lowercase()))));
    }
    title_sql.push_str(") OR (");
    for (idx, term) in terms.iter().enumerate() {
        if idx > 0 {
            title_sql.push_str(" AND ");
        }
        title_sql.push_str("LOWER(COALESCE(c.external_id, '')) LIKE ? ESCAPE '\\'");
        title_params.push(Value::from(format!("%{}%", escape_like(&term.to_lowercase()))));
    }
    title_sql.push_str(")) ORDER BY c.updated_at DESC, c.id DESC LIMIT ?");
    title_params.push(Value::from(limit as i64));

    let title_ids: Vec<i32> = IdRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        &title_sql,
        title_params,
    ))
    .all(conn)
    .await?
    .into_iter()
    .map(|r| r.id)
    .collect();

    // 2. Body matches: >=3-char terms via FTS5 trigram, 1-2-char terms via LIKE.
    let long_terms: Vec<&str> = terms
        .iter()
        .filter(|t| t.chars().count() >= 3)
        .map(String::as_str)
        .collect();
    let short_terms: Vec<&str> = terms
        .iter()
        .filter(|t| t.chars().count() < 3)
        .map(String::as_str)
        .collect();

    let mut body_sql = String::from("WITH matched AS (");
    let mut body_params: Vec<Value> = Vec::new();
    if !long_terms.is_empty() {
        body_sql.push_str(
            "SELECT t.conversation_id, t.turn_index, t.turn_id, t.role, t.content, \
                    c.updated_at AS conv_updated_at, \
                    ROW_NUMBER() OVER (PARTITION BY t.conversation_id ORDER BY t.turn_index ASC) AS rn \
             FROM conversation_search_fts fts \
             JOIN conversation_search_turn t ON t.id = fts.rowid \
             JOIN conversation c ON c.id = t.conversation_id \
             JOIN folder f ON f.id = c.folder_id \
             WHERE conversation_search_fts MATCH ? \
               AND c.deleted_at IS NULL AND f.deleted_at IS NULL AND c.parent_id IS NULL",
        );
        let match_expr = long_terms
            .iter()
            .map(|t| fts_quote(t))
            .collect::<Vec<_>>()
            .join(" ");
        body_params.push(Value::from(match_expr));
    } else {
        body_sql.push_str(
            "SELECT t.conversation_id, t.turn_index, t.turn_id, t.role, t.content, \
                    c.updated_at AS conv_updated_at, \
                    ROW_NUMBER() OVER (PARTITION BY t.conversation_id ORDER BY t.turn_index ASC) AS rn \
             FROM conversation_search_turn t \
             JOIN conversation c ON c.id = t.conversation_id \
             JOIN folder f ON f.id = c.folder_id \
             WHERE c.deleted_at IS NULL AND f.deleted_at IS NULL AND c.parent_id IS NULL",
        );
    }

    for short in &short_terms {
        body_sql.push_str(" AND LOWER(t.content) LIKE ? ESCAPE '\\'");
        body_params.push(Value::from(format!(
            "%{}%",
            escape_like(&short.to_lowercase())
        )));
    }

    push_scope_and_agent_filters(&mut body_sql, &mut body_params, &scope, agent_type);
    body_sql.push_str(
        ") SELECT conversation_id, turn_index, turn_id, role, content \
         FROM matched \
         WHERE rn <= ? \
         ORDER BY conv_updated_at DESC, conversation_id DESC, turn_index ASC \
         LIMIT ?",
    );
    body_params.push(Value::from(MAX_SNIPPETS_PER_CONVERSATION as i64));
    body_params.push(Value::from((limit * MAX_SNIPPETS_PER_CONVERSATION) as i64));

    let body_rows = BodyMatchRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        &body_sql,
        body_params,
    ))
    .all(conn)
    .await?;

    // Group body snippets per conversation (up to MAX_SNIPPETS_PER_CONVERSATION).
    let mut snippets_by_conv: HashMap<i32, Vec<ConversationSearchSnippet>> = HashMap::new();
    let mut candidate_ids: HashSet<i32> = title_ids.iter().copied().collect();
    for row in body_rows {
        let entry = snippets_by_conv.entry(row.conversation_id).or_default();
        if entry.len() >= MAX_SNIPPETS_PER_CONVERSATION {
            continue;
        }
        let snippet = build_highlighted_snippet(&row.content, &terms);
        entry.push(ConversationSearchSnippet {
            turn_index: row.turn_index,
            turn_id: row.turn_id,
            role: row.role,
            snippet,
        });
        candidate_ids.insert(row.conversation_id);
    }

    if candidate_ids.is_empty() {
        return Ok(ConversationSearchResponse {
            hits: Vec::new(),
            index_status: status,
        });
    }

    let id_vec: Vec<i32> = candidate_ids.into_iter().collect();
    let hydrated = hydrate_conversations_with_folder_names(conn, id_vec).await?;

    let mut hits = Vec::with_capacity(hydrated.len());
    for (model, folder_name) in hydrated {
        let conv_id = model.id;
        let title_matched = model
            .title
            .as_deref()
            .is_some_and(|t| all_terms_match(t, &terms));
        let external_id_matched = model
            .external_id
            .as_deref()
            .is_some_and(|eid| all_terms_match(eid, &terms));
        let snippets = snippets_by_conv.remove(&conv_id).unwrap_or_default();
        if !title_matched && !external_id_matched && snippets.is_empty() {
            continue;
        }
        hits.push(ConversationSearchHit {
            conversation: conv_to_summary(model),
            folder_name,
            title_matched,
            external_id_matched,
            snippets,
        });
    }

    hits.sort_by(|a, b| {
        let a_head = a.title_matched || a.external_id_matched;
        let b_head = b.title_matched || b.external_id_matched;
        b_head
            .cmp(&a_head)
            .then_with(|| b.conversation.updated_at.cmp(&a.conversation.updated_at))
            .then_with(|| b.conversation.id.cmp(&a.conversation.id))
    });
    hits.truncate(limit);

    Ok(ConversationSearchResponse {
        hits,
        index_status: status,
    })
}

async fn hydrate_conversations_with_folder_names(
    conn: &DatabaseConnection,
    ids: Vec<i32>,
) -> Result<Vec<(conversation::Model, Option<String>)>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let conv_models = conversation::Entity::find()
        .filter(conversation::Column::Id.is_in(ids))
        .all(conn)
        .await?;

    let folder_ids: Vec<i32> = conv_models
        .iter()
        .map(|c| c.folder_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let folder_names: HashMap<i32, String> = folder::Entity::find()
        .filter(folder::Column::Id.is_in(folder_ids))
        .all(conn)
        .await?
        .into_iter()
        .map(|f| (f.id, f.alias.unwrap_or(f.name)))
        .collect();

    Ok(conv_models
        .into_iter()
        .map(|model| {
            let folder_name = if model.kind == ConversationKind::Chat {
                None
            } else {
                folder_names.get(&model.folder_id).cloned()
            };
            (model, folder_name)
        })
        .collect())
}

async fn list_recent_in_scope(
    conn: &DatabaseConnection,
    scope: &ConversationSearchScope,
    agent_type: Option<AgentType>,
    limit: usize,
) -> Result<Vec<ConversationSearchHit>, DbError> {
    let mut sql = String::from(
        "SELECT c.id FROM conversation c \
         JOIN folder f ON f.id = c.folder_id \
         WHERE c.deleted_at IS NULL AND f.deleted_at IS NULL AND c.parent_id IS NULL",
    );
    let mut params: Vec<Value> = Vec::new();
    push_scope_and_agent_filters(&mut sql, &mut params, scope, agent_type);
    sql.push_str(" ORDER BY c.updated_at DESC, c.id DESC LIMIT ?");
    params.push(Value::from(limit as i64));

    let ids: Vec<i32> = IdRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        &sql,
        params,
    ))
    .all(conn)
    .await?
    .into_iter()
    .map(|r| r.id)
    .collect();

    let hydrated = hydrate_conversations_with_folder_names(conn, ids).await?;
    let mut hits: Vec<ConversationSearchHit> = hydrated
        .into_iter()
        .map(|(model, folder_name)| ConversationSearchHit {
            conversation: conv_to_summary(model),
            folder_name,
            title_matched: false,
            external_id_matched: false,
            snippets: Vec::new(),
        })
        .collect();

    hits.sort_by(|a, b| {
        b.conversation
            .updated_at
            .cmp(&a.conversation.updated_at)
            .then_with(|| b.conversation.id.cmp(&a.conversation.id))
    });
    Ok(hits)
}

fn all_terms_match(haystack: &str, terms: &[String]) -> bool {
    let lower = haystack.to_lowercase();
    terms.iter().all(|t| lower.contains(&t.to_lowercase()))
}

/// Build a single-line excerpt around the first matched term, wrapping all
/// matched terms inside the window with `[[mark]]...[[/mark]]`.
pub fn build_highlighted_snippet(raw: &str, terms: &[String]) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = collapsed.chars().collect();
    let lower_chars: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    let mut spans: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        let needle: Vec<char> = term
            .chars()
            .map(|c| c.to_lowercase().next().unwrap_or(c))
            .collect();
        if needle.is_empty() || needle.len() > lower_chars.len() {
            continue;
        }
        let mut i = 0;
        while i + needle.len() <= lower_chars.len() {
            if lower_chars[i..i + needle.len()] == needle[..] {
                spans.push((i, i + needle.len()));
                i += needle.len();
            } else {
                i += 1;
            }
        }
    }

    if spans.is_empty() {
        let end = chars.len().min(SNIPPET_BEFORE_CHARS + SNIPPET_AFTER_CHARS);
        let mut out: String = chars[..end].iter().collect();
        if end < chars.len() {
            out.push('…');
        }
        return out;
    }

    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let first_start = merged[0].0;
    let win_start = first_start.saturating_sub(SNIPPET_BEFORE_CHARS);
    let win_end = (first_start + SNIPPET_AFTER_CHARS).min(chars.len());

    let mut out = String::new();
    if win_start > 0 {
        out.push('…');
    }
    let mut cursor = win_start;
    for (s, e) in merged {
        if e <= win_start {
            continue;
        }
        if s >= win_end {
            break;
        }
        let seg_s = s.max(win_start);
        let seg_e = e.min(win_end);
        if seg_s > cursor {
            out.extend(chars[cursor..seg_s].iter());
        }
        out.push_str(MARK_OPEN);
        out.extend(chars[seg_s..seg_e].iter());
        out.push_str(MARK_CLOSE);
        cursor = seg_e;
    }
    if cursor < win_end {
        out.extend(chars[cursor..win_end].iter());
    }
    if win_end < chars.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use sea_orm::{ActiveModelTrait, Database, Set};
    use sea_orm_migration::MigratorTrait;

    use super::*;
    use crate::db::entities::conversation::{self, ConversationKind, ConversationStatus};
    use crate::db::entities::folder::{self, FolderKind};
    use crate::db::migration::Migrator;

    async fn setup_db() -> DatabaseConnection {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        Migrator::up(&conn, None).await.expect("migrations");
        conn
    }

    async fn insert_folder(
        conn: &DatabaseConnection,
        name: &str,
        path: &str,
        kind: FolderKind,
    ) -> i32 {
        let now = Utc::now();
        folder::ActiveModel {
            id: NotSet,
            name: Set(name.to_string()),
            alias: Set(None),
            path: Set(path.to_string()),
            git_branch: Set(None),
            last_opened_at: Set(now),
            is_open: Set(true),
            sort_order: Set(0),
            color: Set(String::new()),
            default_agent_type: Set(None),
            deleted_at: Set(None),
            parent_id: Set(None),
            kind: Set(kind),
            group_id: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(conn)
        .await
        .expect("insert folder")
        .id
    }

    async fn insert_conv(
        conn: &DatabaseConnection,
        folder_id: i32,
        title: Option<&str>,
        external_id: Option<&str>,
        agent_type: &str,
        kind: ConversationKind,
        updated_at: DateTime<Utc>,
    ) -> i32 {
        conversation::ActiveModel {
            id: NotSet,
            folder_id: Set(folder_id),
            title: Set(title.map(String::from)),
            title_locked: Set(false),
            agent_type: Set(agent_type.to_string()),
            status: Set(ConversationStatus::Completed),
            kind: Set(kind),
            model: Set(None),
            git_branch: Set(None),
            external_id: Set(external_id.map(String::from)),
            message_count: Set(2),
            created_at: Set(updated_at),
            updated_at: Set(updated_at),
            deleted_at: Set(None),
            pinned_at: Set(None),
            parent_id: Set(None),
            parent_tool_use_id: Set(None),
            delegation_call_id: Set(None),
            origin_cwd: Set(None),
            assistant_id: Set(None),
            assistant_snapshot: Set(None),
            bot_uid: Set(None),
            source: Set(None),
            selector_state: Set(None),
        }
        .insert(conn)
        .await
        .expect("insert conv")
        .id
    }

    fn make_turn(id: &str, role: TurnRole, blocks: Vec<ContentBlock>) -> MessageTurn {
        MessageTurn {
            id: id.to_string(),
            role,
            blocks,
            timestamp: Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
            send_id: None,
            extension_appended: Vec::new(),
        }
    }

    #[test]
    fn extract_ignores_thinking_tools_system_and_truncates() {
        let huge = "a".repeat(MAX_TURN_BYTES + 500);
        let turns = vec![
            make_turn(
                "turn-0",
                TurnRole::System,
                vec![ContentBlock::Text {
                    text: "system prompt".into(),
                }],
            ),
            make_turn(
                "turn-1",
                TurnRole::User,
                vec![
                    ContentBlock::Text {
                        text: "hello world".into(),
                    },
                    ContentBlock::Thinking {
                        text: "secret thought".into(),
                    },
                ],
            ),
            make_turn(
                "turn-2",
                TurnRole::Assistant,
                vec![
                    ContentBlock::ToolUse {
                        tool_use_id: None,
                        tool_name: "bash".into(),
                        input_preview: Some("rm -rf".into()),
                        status: None,
                        meta: None,
                    },
                    ContentBlock::Text { text: huge },
                ],
            ),
        ];

        let (extracted, hash1) = extract_searchable_turns(&turns);
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0].turn_index, 1);
        assert_eq!(extracted[0].role, "user");
        assert_eq!(extracted[0].content, "hello world");
        assert_eq!(extracted[1].turn_index, 2);
        assert_eq!(extracted[1].role, "assistant");
        assert_eq!(extracted[1].content.len(), MAX_TURN_BYTES);

        let (_, hash2) = extract_searchable_turns(&turns);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn snippet_marks_multiple_terms_safely() {
        let snippet = build_highlighted_snippet(
            "修复登录超时问题：Retry timeout after 30s when connecting",
            &["登录".to_string(), "timeout".to_string()],
        );
        assert!(snippet.contains("[[mark]]登录[[/mark]]"));
        assert!(snippet.contains("[[mark]]timeout[[/mark]]"));
    }

    #[tokio::test]
    async fn search_supports_trigram_short_cjk_scope_and_title_priority() {
        let conn = setup_db().await;
        let now = Utc::now();
        let f_alpha = insert_folder(&conn, "alpha", "/tmp/alpha", FolderKind::Regular).await;
        let f_beta = insert_folder(&conn, "beta", "/tmp/beta", FolderKind::Regular).await;
        let f_chat1 = insert_folder(&conn, "Chat", "/tmp/chat-1", FolderKind::Chat).await;
        let f_chat2 = insert_folder(&conn, "Chat", "/tmp/chat-2", FolderKind::Chat).await;

        let c_body = insert_conv(
            &conn,
            f_alpha,
            Some("Unrelated title"),
            Some("slug-alpha-1"),
            "claude_code",
            ConversationKind::Regular,
            now,
        )
        .await;
        let c_title = insert_conv(
            &conn,
            f_beta,
            Some("Fix login timeout"),
            Some("slug-beta-2"),
            "codex",
            ConversationKind::Regular,
            now - Duration::minutes(10),
        )
        .await;
        let c_chat1 = insert_conv(
            &conn,
            f_chat1,
            Some("Quick chat"),
            None,
            "claude_code",
            ConversationKind::Chat,
            now - Duration::minutes(5),
        )
        .await;
        let c_chat2 = insert_conv(
            &conn,
            f_chat2,
            Some("Another chat"),
            None,
            "claude_code",
            ConversationKind::Chat,
            now - Duration::minutes(2),
        )
        .await;

        upsert_conversation_turns(
            &conn,
            c_body,
            now,
            vec![SearchableTurnInput {
                turn_index: 0,
                turn_id: "turn-0".into(),
                role: "user".into(),
                content: "We hit a login timeout error when retrying".into(),
            }],
            "h1".into(),
        )
        .await
        .expect("upsert c_body");

        upsert_conversation_turns(
            &conn,
            c_chat1,
            now - Duration::minutes(5),
            vec![SearchableTurnInput {
                turn_index: 0,
                turn_id: "turn-0".into(),
                role: "assistant".into(),
                content: "修复登录问题，已定位到超时".into(),
            }],
            "h2".into(),
        )
        .await
        .expect("upsert c_chat1");

        upsert_conversation_turns(
            &conn,
            c_chat2,
            now - Duration::minutes(2),
            vec![SearchableTurnInput {
                turn_index: 0,
                turn_id: "turn-0".into(),
                role: "user".into(),
                content: "登录界面样式调整".into(),
            }],
            "h3".into(),
        )
        .await
        .expect("upsert c_chat2");

        // 1. Trigram multi-word query: title hit ranks above newer body-only hit.
        let res = search(
            &conn,
            "login timeout",
            ConversationSearchScope::All,
            None,
            Some(20),
            false,
        )
        .await
        .expect("search");
        assert_eq!(res.hits.len(), 2);
        assert_eq!(res.hits[0].conversation.id, c_title);
        assert!(res.hits[0].title_matched);
        assert_eq!(res.hits[1].conversation.id, c_body);
        assert!(!res.hits[1].title_matched);
        assert_eq!(res.hits[1].snippets.len(), 1);
        assert!(res.hits[1].snippets[0].snippet.contains("[[mark]]login[[/mark]]"));

        // 2. Folder scope applies BEFORE limit and filters cleanly.
        let folder_res = search(
            &conn,
            "login timeout",
            ConversationSearchScope::Folder(f_alpha),
            None,
            Some(20),
            false,
        )
        .await
        .expect("folder search");
        assert_eq!(folder_res.hits.len(), 1);
        assert_eq!(folder_res.hits[0].conversation.id, c_body);

        // 3. Short 2-char CJK query via LIKE fallback + Chat scope aggregates across both hidden chat folders.
        let chat_res = search(
            &conn,
            "登录",
            ConversationSearchScope::Chat,
            None,
            Some(20),
            false,
        )
        .await
        .expect("chat search");
        assert_eq!(chat_res.hits.len(), 2);
        assert_eq!(chat_res.hits[0].conversation.id, c_chat2);
        assert_eq!(chat_res.hits[1].conversation.id, c_chat1);
        assert!(chat_res.hits[0].folder_name.is_none());

        // 4. External ID search works.
        let ext_res = search(
            &conn,
            "slug-alpha-1",
            ConversationSearchScope::All,
            None,
            Some(20),
            false,
        )
        .await
        .expect("ext search");
        assert_eq!(ext_res.hits.len(), 1);
        assert!(ext_res.hits[0].external_id_matched);
    }

    #[tokio::test]
    async fn search_excludes_soft_deleted_folders_and_prevents_turn_starvation() {
        let conn = setup_db().await;
        let now = Utc::now();
        let f_live = insert_folder(&conn, "live", "/tmp/live", FolderKind::Regular).await;
        let f_deleted = insert_folder(&conn, "gone", "/tmp/gone", FolderKind::Regular).await;

        // Soft-delete f_deleted.
        conn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE folder SET deleted_at = ? WHERE id = ?",
            vec![Value::from(now), Value::from(f_deleted)],
        ))
        .await
        .expect("soft delete folder");

        let c_hidden = insert_conv(
            &conn,
            f_deleted,
            Some("needle in deleted folder"),
            None,
            "claude_code",
            ConversationKind::Regular,
            now,
        )
        .await;
        let c_many = insert_conv(
            &conn,
            f_live,
            Some("Chatty session"),
            None,
            "claude_code",
            ConversationKind::Regular,
            now - Duration::minutes(1),
        )
        .await;
        let c_older = insert_conv(
            &conn,
            f_live,
            Some("Older session"),
            None,
            "claude_code",
            ConversationKind::Regular,
            now - Duration::minutes(5),
        )
        .await;

        upsert_conversation_turns(
            &conn,
            c_hidden,
            now,
            vec![SearchableTurnInput {
                turn_index: 0,
                turn_id: "turn-0".into(),
                role: "user".into(),
                content: "needle hidden body".into(),
            }],
            "h-hidden".into(),
        )
        .await
        .expect("upsert hidden");

        // 20 matching turns in one conversation must not starve c_older when limit = 2.
        let many_turns: Vec<SearchableTurnInput> = (0..20)
            .map(|i| SearchableTurnInput {
                turn_index: i,
                turn_id: format!("turn-{i}"),
                role: "assistant".into(),
                content: format!("needle occurrence {i}"),
            })
            .collect();
        upsert_conversation_turns(&conn, c_many, now - Duration::minutes(1), many_turns, "h-many".into())
            .await
            .expect("upsert many");

        upsert_conversation_turns(
            &conn,
            c_older,
            now - Duration::minutes(5),
            vec![SearchableTurnInput {
                turn_index: 0,
                turn_id: "turn-0".into(),
                role: "user".into(),
                content: "needle in older conversation".into(),
            }],
            "h-older".into(),
        )
        .await
        .expect("upsert older");

        let res = search(
            &conn,
            "needle",
            ConversationSearchScope::All,
            None,
            Some(2),
            false,
        )
        .await
        .expect("search");
        assert_eq!(res.hits.len(), 2);
        assert_eq!(res.hits[0].conversation.id, c_many);
        assert_eq!(res.hits[0].snippets.len(), MAX_SNIPPETS_PER_CONVERSATION);
        assert_eq!(res.hits[1].conversation.id, c_older);
        assert_eq!(res.hits[1].snippets.len(), 1);
        assert_eq!(res.index_status.total_conversations, 2);
        assert_eq!(res.index_status.indexed_conversations, 2);
    }
}
