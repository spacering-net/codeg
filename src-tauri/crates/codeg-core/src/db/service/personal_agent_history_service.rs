//! The time machine's store (8.2): the documents, the full-text index kept
//! in step with them by triggers, and how far each source has been read.
//! What the conversations say is not here but in
//! `conversation_search_service`; only their titles are looked through
//! ([`search_titles`]). What goes in a document, and how hits are ranked, is
//! the engine's (`personal_agent::history`).

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveEnum,
    ActiveValue::{NotSet, Set},
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult,
    PaginatorTrait, QueryFilter, Statement, TransactionTrait, Value,
};

use crate::db::entities::conversation::ConversationKind;
use crate::db::entities::personal_agent_history_cursor as cursor;
use crate::db::entities::personal_agent_history_doc as doc;
use crate::db::error::DbError;
use crate::db::service::conversation_search_service::KINDS;

pub const TIMELINE: &str = "timeline";
pub const MESSAGE: &str = "message";
pub const SESSION: &str = "session";
pub const TASK: &str = "task";

/// Every source, in the order a search names them.
pub const SOURCES: [&str; 4] = [TIMELINE, SESSION, TASK, MESSAGE];

const INSERT_CHUNK: usize = 200;

/// A document to write.
#[derive(Debug, Clone, PartialEq)]
pub struct NewDoc {
    pub source: &'static str,
    pub ref_id: i32,
    pub part: String,
    pub role: &'static str,
    pub bot_id: Option<i32>,
    pub peer_bot_id: Option<i32>,
    pub folder_id: Option<i32>,
    pub agent_type: Option<String>,
    pub title: Option<String>,
    pub body: String,
    pub weight: i32,
    pub at: DateTime<Utc>,
    pub row_id: Option<i32>,
    pub conversation_id: Option<i32>,
}

impl NewDoc {
    fn into_active(self) -> doc::ActiveModel {
        doc::ActiveModel {
            id: NotSet,
            source: Set(self.source.to_string()),
            ref_id: Set(self.ref_id),
            part: Set(self.part),
            role: Set(self.role.to_string()),
            bot_id: Set(self.bot_id),
            peer_bot_id: Set(self.peer_bot_id),
            folder_id: Set(self.folder_id),
            agent_type: Set(self.agent_type),
            title: Set(self.title),
            body: Set(self.body),
            weight: Set(self.weight),
            at: Set(self.at),
            row_id: Set(self.row_id),
            conversation_id: Set(self.conversation_id),
        }
    }
}

async fn put<C: ConnectionTrait>(
    conn: &C,
    source: &str,
    ref_id: i32,
    docs: Vec<NewDoc>,
) -> Result<(), DbError> {
    doc::Entity::delete_many()
        .filter(doc::Column::Source.eq(source))
        .filter(doc::Column::RefId.eq(ref_id))
        .exec(conn)
        .await?;
    let mut docs = docs.into_iter().peekable();
    while docs.peek().is_some() {
        let chunk: Vec<doc::ActiveModel> = docs
            .by_ref()
            .take(INSERT_CHUNK)
            .map(NewDoc::into_active)
            .collect();
        doc::Entity::insert_many(chunk).exec(conn).await?;
    }
    Ok(())
}

/// What `source`'s `ref_id` reads as now: its documents, none when there is
/// nothing to find in it.
pub async fn replace(
    conn: &DatabaseConnection,
    source: &str,
    ref_id: i32,
    docs: Vec<NewDoc>,
) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    put(&txn, source, ref_id, docs).await?;
    txn.commit().await?;
    Ok(())
}

/// How far `source` (timeline, messages, tasks) has been read: the last
/// change, by its time and id.
pub async fn cursor_of(
    conn: &DatabaseConnection,
    source: &str,
) -> Result<Option<(DateTime<Utc>, i32)>, DbError> {
    Ok(cursor::Entity::find_by_id((source.to_string(), 0))
        .one(conn)
        .await?
        .and_then(|c| Some((c.at?, c.mark?))))
}

pub async fn set_cursor(
    conn: &DatabaseConnection,
    source: &str,
    at: DateTime<Utc>,
    id: i32,
) -> Result<(), DbError> {
    cursor::Entity::insert(cursor::ActiveModel {
        source: Set(source.to_string()),
        ref_id: Set(0),
        at: Set(Some(at)),
        mark: Set(Some(id)),
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::columns([cursor::Column::Source, cursor::Column::RefId])
            .update_columns([cursor::Column::At, cursor::Column::Mark])
            .to_owned(),
    )
    .exec(conn)
    .await?;
    Ok(())
}

/// Forget `source`: its documents and how far it was read.
pub async fn clear_source(conn: &DatabaseConnection, source: &str) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    doc::Entity::delete_many()
        .filter(doc::Column::Source.eq(source))
        .exec(&txn)
        .await?;
    cursor::Entity::delete_many()
        .filter(cursor::Column::Source.eq(source))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

/// Whether anything of `source` is kept.
pub async fn has_source(conn: &DatabaseConnection, source: &str) -> Result<bool, DbError> {
    let docs = doc::Entity::find()
        .filter(doc::Column::Source.eq(source))
        .count(conn)
        .await?;
    let read = cursor::Entity::find()
        .filter(cursor::Column::Source.eq(source))
        .count(conn)
        .await?;
    Ok(docs + read > 0)
}

/// Forget everything: the index is built again from the start.
pub async fn clear_all(conn: &DatabaseConnection) -> Result<(), DbError> {
    let txn = conn.begin().await?;
    doc::Entity::delete_many().exec(&txn).await?;
    cursor::Entity::delete_many().exec(&txn).await?;
    txn.commit().await?;
    Ok(())
}

/// What is no longer there leaves the index: rows and messages gone (or
/// their assistant deleted), tasks deleted.
pub async fn prune(conn: &DatabaseConnection) -> Result<u64, DbError> {
    let mut gone = 0;
    for sql in [
        "DELETE FROM personal_agent_history_doc WHERE source = 'timeline' AND (\
            ref_id NOT IN (SELECT id FROM personal_agent_timeline) \
            OR bot_id IN (SELECT id FROM personal_agent WHERE deleted_at IS NOT NULL))",
        "DELETE FROM personal_agent_history_doc WHERE source = 'message' AND (\
            ref_id NOT IN (SELECT id FROM personal_agent_message) \
            OR bot_id IN (SELECT id FROM personal_agent WHERE deleted_at IS NOT NULL))",
        "DELETE FROM personal_agent_history_doc WHERE source = 'task' AND \
            ref_id NOT IN (SELECT id FROM work_task WHERE deleted_at IS NULL)",
    ] {
        gone += conn.execute_unprepared(sql).await?.rows_affected();
    }
    Ok(gone)
}

pub async fn doc_count(conn: &DatabaseConnection) -> Result<u64, DbError> {
    Ok(doc::Entity::find().count(conn).await?)
}

/// What a search is limited to.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// The sources searched; all when empty.
    pub sources: Vec<&'static str>,
    pub since: Option<DateTime<Utc>>,
    /// Only documents of these folders.
    pub folders: Option<Vec<i32>>,
}

/// A document a search found.
#[derive(Debug, Clone, FromQueryResult)]
pub struct Found {
    pub id: i32,
    pub source: String,
    pub ref_id: i32,
    pub part: String,
    pub role: String,
    pub bot_id: Option<i32>,
    pub peer_bot_id: Option<i32>,
    pub folder_id: Option<i32>,
    pub agent_type: Option<String>,
    pub title: Option<String>,
    pub body: String,
    pub weight: i32,
    pub at: DateTime<Utc>,
    pub row_id: Option<i32>,
    pub conversation_id: Option<i32>,
    /// The index's excerpt, the match between `\u{2}` and `\u{3}`; none
    /// from a scan.
    pub excerpt: Option<String>,
    /// Always 0: what one index says of how well a document matched does not
    /// compare with what another does.
    pub rank: f64,
}

/// A conversation whose title a search found.
#[derive(Debug, Clone, FromQueryResult)]
pub struct FoundTitle {
    pub id: i32,
    pub kind: ConversationKind,
    pub folder_id: i32,
    pub agent_type: String,
    pub title: String,
    /// When the conversation was made.
    pub at: DateTime<Utc>,
}

/// `%`, `_` and the escape itself, escaped for `LIKE … ESCAPE '\'`.
fn like(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('%');
    for c in term.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// The `AND …` the filter and the short terms add, and their values.
fn conditions(filter: &Filter, contains: &[String], values: &mut Vec<Value>) -> String {
    let mut sql = String::new();
    if !filter.sources.is_empty() {
        sql.push_str(" AND d.source IN (");
        for (i, s) in filter.sources.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push('?');
            values.push((*s).into());
        }
        sql.push(')');
    }
    if let Some(since) = filter.since {
        sql.push_str(" AND d.at >= ?");
        values.push(since.into());
    }
    if let Some(folders) = &filter.folders {
        if folders.is_empty() {
            sql.push_str(" AND 0");
        } else {
            sql.push_str(" AND d.folder_id IN (");
            for (i, f) in folders.iter().enumerate() {
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
                values.push((*f).into());
            }
            sql.push(')');
        }
    }
    for term in contains {
        sql.push_str(" AND d.body LIKE ? ESCAPE '\\'");
        values.push(like(term).into());
    }
    sql
}

const COLUMNS: &str = "d.id, d.source, d.ref_id, d.part, d.role, d.bot_id, d.peer_bot_id, \
    d.folder_id, d.agent_type, d.title, d.weight, d.at, d.row_id, d.conversation_id";

/// Through the index: documents matching every one of `terms` (each three
/// characters or more), and containing each of `contains`, newest first.
pub async fn search_index(
    conn: &DatabaseConnection,
    terms: &[String],
    contains: &[String],
    filter: &Filter,
    limit: u64,
) -> Result<Vec<Found>, DbError> {
    let expr = terms
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    let mut values: Vec<Value> = vec![expr.into()];
    let more = conditions(filter, contains, &mut values);
    values.push((limit as i64).into());
    let sql = format!(
        "SELECT {COLUMNS}, '' AS body, \
         snippet(personal_agent_history_fts, 0, char(2), char(3), '…', 40) AS excerpt, \
         0.0 AS rank \
         FROM personal_agent_history_fts \
         JOIN personal_agent_history_doc d ON d.id = personal_agent_history_fts.rowid \
         WHERE personal_agent_history_fts MATCH ?{more} \
         ORDER BY d.at DESC, d.id DESC LIMIT ?"
    );
    Ok(Found::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .all(conn)
    .await?)
}

/// Without the index (terms too short for it): documents since `since`
/// containing each of `contains`, newest first, with their text.
pub async fn search_scan(
    conn: &DatabaseConnection,
    contains: &[String],
    filter: &Filter,
    limit: u64,
) -> Result<Vec<Found>, DbError> {
    let mut values: Vec<Value> = Vec::new();
    let more = conditions(filter, contains, &mut values);
    values.push((limit as i64).into());
    let sql = format!(
        "SELECT {COLUMNS}, d.body, NULL AS excerpt, 0.0 AS rank \
         FROM personal_agent_history_doc d WHERE 1{more} \
         ORDER BY d.at DESC, d.id DESC LIMIT ?"
    );
    Ok(Found::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .all(conn)
    .await?)
}

/// The conversations whose title contains every one of `terms`, newest
/// first: of those `conversation_search_service` searches, within `filter`'s
/// time and folders.
pub async fn search_titles(
    conn: &DatabaseConnection,
    terms: &[String],
    filter: &Filter,
    limit: u64,
) -> Result<Vec<FoundTitle>, DbError> {
    let kinds = KINDS
        .iter()
        .map(|k| format!("'{}'", k.to_value()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut values: Vec<Value> = Vec::new();
    let within = Filter {
        sources: Vec::new(),
        ..filter.clone()
    };
    let more = conditions(&within, terms, &mut values);
    values.push((limit as i64).into());
    let sql = format!(
        "SELECT d.id, d.kind, d.folder_id, d.agent_type, d.body AS title, d.at FROM (\
         SELECT c.id, c.kind, c.folder_id, c.agent_type, c.title AS body, c.created_at AS at \
         FROM conversation c \
         JOIN folder f ON f.id = c.folder_id AND f.deleted_at IS NULL \
         WHERE c.deleted_at IS NULL AND c.kind IN ({kinds}) \
         AND (c.kind != 'ask' OR EXISTS (SELECT 1 FROM conversation p \
         WHERE p.id = c.parent_id AND p.deleted_at IS NULL))) d \
         WHERE 1{more} ORDER BY d.at DESC, d.id DESC LIMIT ?"
    );
    Ok(
        FoundTitle::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            sql,
            values,
        ))
        .all(conn)
        .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    fn new_doc(
        source: &'static str,
        ref_id: i32,
        part: &str,
        body: &str,
        at: DateTime<Utc>,
    ) -> NewDoc {
        NewDoc {
            source,
            ref_id,
            part: part.into(),
            role: "owner",
            bot_id: Some(1),
            peer_bot_id: None,
            folder_id: Some(7),
            agent_type: None,
            title: None,
            body: body.into(),
            weight: 2,
            at,
            row_id: None,
            conversation_id: None,
        }
    }

    #[tokio::test]
    async fn the_index_finds_any_three_characters_and_keeps_in_step_with_the_documents() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let now = Utc::now();
        replace(
            conn,
            TIMELINE,
            1,
            vec![new_doc(
                TIMELINE,
                1,
                "",
                "为什么把打包脚本改成 PowerShell 了",
                now,
            )],
        )
        .await
        .unwrap();
        replace(
            conn,
            TASK,
            2,
            vec![new_doc(TASK, 2, "", "Bump the Windows installer", now)],
        )
        .await
        .unwrap();
        let all = Filter::default();
        let found = search_index(conn, &["打包脚本".into()], &[], &all, 10)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ref_id, 1);
        let excerpt = found[0].excerpt.as_deref().unwrap();
        assert!(excerpt.contains("\u{2}打包脚本\u{3}"), "{excerpt}");
        // Case does not matter; every term must be there.
        assert_eq!(
            search_index(conn, &["windows".into()], &[], &all, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            search_index(conn, &["windows".into()], &["打包".into()], &all, 10)
                .await
                .unwrap()
                .is_empty()
        );
        // A short term is looked for in the text.
        let found = search_index(conn, &["installer".into()], &["Bu".into()], &all, 10)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        // Quotes in a term are the term's.
        assert!(search_index(conn, &["a\"b OR c".into()], &[], &all, 10)
            .await
            .unwrap()
            .is_empty());
        // Replaced, the old text is no longer found; removed, nothing is.
        replace(
            conn,
            TASK,
            2,
            vec![new_doc(TASK, 2, "", "Bump the macOS installer", now)],
        )
        .await
        .unwrap();
        assert!(search_index(conn, &["windows".into()], &[], &all, 10)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            search_index(conn, &["macos".into()], &[], &all, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        replace(conn, TASK, 2, Vec::new()).await.unwrap();
        assert!(search_index(conn, &["macos".into()], &[], &all, 10)
            .await
            .unwrap()
            .is_empty());
        // The filter: sources, time, folders.
        let only_tasks = Filter {
            sources: vec![TASK],
            ..Default::default()
        };
        assert!(
            search_index(conn, &["打包脚本".into()], &[], &only_tasks, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let later = Filter {
            since: Some(now + chrono::Duration::seconds(1)),
            ..Default::default()
        };
        assert!(search_index(conn, &["打包脚本".into()], &[], &later, 10)
            .await
            .unwrap()
            .is_empty());
        let elsewhere = Filter {
            folders: Some(vec![8]),
            ..Default::default()
        };
        assert!(
            search_index(conn, &["打包脚本".into()], &[], &elsewhere, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let here = Filter {
            folders: Some(vec![7]),
            ..Default::default()
        };
        assert_eq!(
            search_index(conn, &["打包脚本".into()], &[], &here, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_scan_finds_one_or_two_characters_newest_first_and_escapes_like() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let now = Utc::now();
        replace(
            conn,
            TIMELINE,
            1,
            vec![new_doc(
                TIMELINE,
                1,
                "",
                "改了 UI 的颜色",
                now - chrono::Duration::days(1),
            )],
        )
        .await
        .unwrap();
        replace(
            conn,
            TIMELINE,
            2,
            vec![new_doc(TIMELINE, 2, "", "颜色 100% 对了", now)],
        )
        .await
        .unwrap();
        let all = Filter::default();
        let found = search_scan(conn, &["颜色".into()], &all, 10).await.unwrap();
        assert_eq!(
            found.iter().map(|f| f.ref_id).collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(found[0].body, "颜色 100% 对了");
        assert_eq!(
            search_scan(conn, &["ui".into()], &all, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        let found = search_scan(conn, &["0%".into()], &all, 10).await.unwrap();
        assert_eq!(found.len(), 1, "% is the text's, not a wildcard");
        assert!(search_scan(conn, &["_".into()], &all, 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn what_matches_comes_newest_first_however_well_it_does() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let now = Utc::now();
        // The oldest says it twice, in fewer words.
        for (id, body) in [
            (1, "PowerShell, PowerShell"),
            (2, "a longer text about the PowerShell build"),
            (3, "one more text about the PowerShell build"),
        ] {
            let at = now - chrono::Duration::days(3 - i64::from(id));
            let doc = new_doc(TASK, id, "", body, at);
            replace(conn, TASK, id, vec![doc]).await.unwrap();
        }
        let found = search_index(conn, &["PowerShell".into()], &[], &Filter::default(), 2)
            .await
            .unwrap();
        assert_eq!(found.iter().map(|f| f.ref_id).collect::<Vec<_>>(), [3, 2]);
    }

    #[tokio::test]
    async fn what_is_gone_leaves_the_index() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        // No such row, message or task.
        for source in [TIMELINE, MESSAGE, TASK] {
            let doc = new_doc(source, 5, "", "hello world", now);
            replace(conn, source, 5, vec![doc]).await.unwrap();
            set_cursor(conn, source, now, 5).await.unwrap();
        }
        assert_eq!(prune(conn).await.unwrap(), 3);
        assert_eq!(doc_count(conn).await.unwrap(), 0);
        // How far each was read is kept, and moves on.
        set_cursor(conn, TASK, now, 6).await.unwrap();
        for (source, id) in [(TIMELINE, 5), (MESSAGE, 5), (TASK, 6)] {
            assert_eq!(cursor_of(conn, source).await.unwrap(), Some((now, id)));
        }
    }

    #[tokio::test]
    async fn a_title_is_found_while_its_conversation_is_searched() {
        use crate::acp::delegation::link::DelegationLink;
        use crate::db::service::{conversation_service, folder_service};
        use crate::db::test_helpers::seed_folder;
        use crate::models::AgentType;

        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        let here = seed_folder(&db, "/tmp/titles-here").await;
        let there = seed_folder(&db, "/tmp/titles-there").await;
        let agent = AgentType::ClaudeCode;
        let create = |folder: i32, title: &str| {
            conversation_service::create(conn, folder, agent, Some(title.into()), None)
        };
        let main = create(here, "Windows 打包 50% done").await.unwrap().id;
        let other = create(there, "windows signing").await.unwrap().id;
        let asked = conversation_service::create_ask(
            conn,
            main,
            here,
            agent,
            Some("Why Windows?".into()),
            None,
        )
        .await
        .unwrap()
        .id;
        // What a sub-agent ran in is not searched, nor what has no title.
        let link = DelegationLink {
            parent_conversation_id: main,
            parent_tool_use_id: "tu-1".into(),
            delegation_call_id: "call-1".into(),
            assistant: None,
            agent_instance: None,
        };
        conversation_service::create_with_delegation(
            conn,
            here,
            agent,
            Some("Windows sub-agent".into()),
            None,
            Some(link),
        )
        .await
        .unwrap();
        conversation_service::create(conn, here, agent, None, None)
            .await
            .unwrap();

        async fn found(conn: &DatabaseConnection, terms: &[&str], filter: &Filter) -> Vec<i32> {
            let terms: Vec<String> = terms.iter().map(|t| t.to_string()).collect();
            let titles = search_titles(conn, &terms, filter, 10).await.unwrap();
            titles.into_iter().map(|t| t.id).collect()
        }
        let all = Filter::default();
        assert_eq!(found(conn, &["WINDOWS"], &all).await, [asked, other, main]);
        // Every word, `%` as itself.
        assert_eq!(found(conn, &["windows", "打包"], &all).await, [main]);
        assert_eq!(found(conn, &["0%"], &all).await, [main]);
        assert!(found(conn, &["w%s"], &all).await.is_empty());
        // The filter: folders (none of them is none), time; the sources say
        // nothing of a title.
        let of = |folders: Vec<i32>| Filter {
            sources: vec![TIMELINE, SESSION],
            since: None,
            folders: Some(folders),
        };
        assert_eq!(found(conn, &["windows"], &of(vec![there])).await, [other]);
        assert!(found(conn, &["windows"], &of(Vec::new())).await.is_empty());
        let later = Filter {
            since: Some(Utc::now() + chrono::Duration::minutes(1)),
            ..Default::default()
        };
        assert!(found(conn, &["windows"], &later).await.is_empty());
        // Its title as it is now, and what it belongs to.
        let title = &search_titles(conn, &["signing".into()], &all, 10)
            .await
            .unwrap()[0];
        assert_eq!(
            (title.title.as_str(), title.folder_id, &title.kind),
            ("windows signing", there, &ConversationKind::Regular)
        );
        assert_eq!(title.agent_type, "claude_code");
        // Gone with its folder, itself, or the conversation it was asked on.
        folder_service::soft_delete_folder(conn, there)
            .await
            .unwrap();
        assert_eq!(found(conn, &["windows"], &all).await, [asked, main]);
        conversation_service::soft_delete(conn, main).await.unwrap();
        assert!(found(conn, &["windows"], &all).await.is_empty());
    }
}
