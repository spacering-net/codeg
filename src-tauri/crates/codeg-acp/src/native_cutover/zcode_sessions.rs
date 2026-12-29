//! ZCode's conversations from before Codeg ran it itself: the bridge they went
//! through had ids of its own for them. One that ZCode has all of gets ZCode's, by
//! which it is read, edited and gone on with from then on; any other stays as it is
//! ([`ZCodeHistory`]). What Codeg recorded of it gets that name, too: it is all there
//! is in a backup that is restored where ZCode has nothing.

use std::collections::BTreeSet;
use std::path::PathBuf;

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect};

use codeg_history::parsers::zcode::recorded::ZCodeHistory;

use crate::db::begin_write;
use crate::db::entities::{conversation, personal_agent_segment};
use crate::db::error::DbError;
use crate::db::service::agent_setting_service;
use crate::models::agent::AgentType;

/// Every session of ZCode's own begins with this.
const OWN: &str = "sess_";

/// Runs at every start: a restored backup or an import can bring old ones, and
/// what ZCode has can come later.
pub(super) async fn run(conn: &DatabaseConnection) {
    let env = agent_setting_service::load_agent_env(conn, AgentType::ZCode).await;
    match carry(conn, ZCodeHistory::for_env(&env)).await {
        Ok(0) => {}
        Ok(changed) => {
            tracing::info!(target: "codeg_lib::native_cutover::zcode_sessions", changed, "ZCode's conversations go by its own ids now");
        }
        Err(error) => {
            tracing::warn!(target: "codeg_lib::native_cutover::zcode_sessions", %error, "ZCode's conversations keep the ids they had; trying again at the next start");
        }
    }
}

/// How many conversations have ZCode's id now.
async fn carry(conn: &DatabaseConnection, history: ZCodeHistory) -> Result<usize, DbError> {
    let kind = AgentType::ZCode.as_wire();
    let of_conversations: Vec<Option<String>> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::ExternalId)
        .filter(conversation::Column::AgentType.eq(kind.as_ref()))
        .into_tuple()
        .all(conn)
        .await?;
    let of_segments: Vec<Option<String>> = personal_agent_segment::Entity::find()
        .select_only()
        .column(personal_agent_segment::Column::AgentSessionId)
        .filter(personal_agent_segment::Column::AgentType.eq(kind.as_ref()))
        .into_tuple()
        .all(conn)
        .await?;
    let old: BTreeSet<String> = of_conversations
        .into_iter()
        .chain(of_segments)
        .flatten()
        .filter(|id| !id.starts_with(OWN))
        .collect();
    if old.is_empty() {
        return Ok(0);
    }
    let known = tokio::task::spawn_blocking(move || {
        let with_its_own = |id: String| {
            let own = history.id_at_zcode(&id)?;
            let record = history.record_as(&id, &own);
            Some((id, own, record))
        };
        old.into_iter().filter_map(with_its_own).collect::<Vec<_>>()
    });
    let mut changed = 0;
    for (id, own, record) in known.await.unwrap_or_default() {
        match rename(conn, &id, &own).await {
            Ok(()) => {
                changed += 1;
                rename_record(record);
            }
            // Another conversation has it: this one is still read as recorded.
            Err(error) => {
                tracing::info!(target: "codeg_lib::native_cutover::zcode_sessions", %id, %own, %error, "a conversation of ZCode's keeps the id it had");
            }
        }
    }
    Ok(changed)
}

fn rename_record(record: Option<(PathBuf, PathBuf)>) {
    let Some((from, to)) = record else { return };
    if let Err(error) = std::fs::rename(&from, &to) {
        tracing::warn!(target: "codeg_lib::native_cutover::zcode_sessions", from = %from.display(), %error, "what Codeg recorded of a conversation of ZCode's keeps the name it had");
    }
}

async fn rename(conn: &DatabaseConnection, id: &str, own: &str) -> Result<(), DbError> {
    let kind = AgentType::ZCode.as_wire();
    let tx = begin_write(conn).await?;
    conversation::Entity::update_many()
        .col_expr(conversation::Column::ExternalId, Expr::value(own))
        .filter(conversation::Column::AgentType.eq(kind.as_ref()))
        .filter(conversation::Column::ExternalId.eq(id))
        .exec(&tx)
        .await?;
    personal_agent_segment::Entity::update_many()
        .col_expr(
            personal_agent_segment::Column::AgentSessionId,
            Expr::value(own),
        )
        .filter(personal_agent_segment::Column::AgentType.eq(kind.as_ref()))
        .filter(personal_agent_segment::Column::AgentSessionId.eq(id))
        .exec(&tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use codeg_history::parsers::zcode::recorded::testing::{at_zcode, bridge_list, recorded};
    use codeg_history::parsers::AgentParser;
    use sea_orm::{ActiveModelTrait, ConnectionTrait, IntoActiveModel, QueryOrder, Set};

    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::db::AppDatabase;

    async fn with_session(db: &AppDatabase, folder: i32, agent: AgentType, session: &str) -> i32 {
        let id = seed_conversation(db, folder, agent).await;
        let mut row = conversation_of(db, id).await.into_active_model();
        row.external_id = Set(Some(session.to_owned()));
        row.update(&db.conn).await.unwrap();
        id
    }

    async fn conversation_of(db: &AppDatabase, id: i32) -> conversation::Model {
        let row = conversation::Entity::find_by_id(id).one(&db.conn).await;
        row.unwrap().unwrap()
    }

    async fn session_of(db: &AppDatabase, id: i32) -> String {
        conversation_of(db, id).await.external_id.unwrap()
    }

    fn history(dir: &Path) -> ZCodeHistory {
        ZCodeHistory::new_in(dir.join(".zcode"), dir.join("records"))
    }

    #[tokio::test]
    async fn an_old_conversation_gets_zcodes_id_where_zcode_has_all_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let (zcode, records) = (dir.path().join(".zcode"), dir.path().join("records"));
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/app").await;
        let of = |session: &'static str| with_session(&db, folder, AgentType::ZCode, session);
        let whole = of("b1").await;
        let forgotten = of("b2").await;
        let in_parts = of("b3").await;
        let unknown = of("b4").await;
        let own = of("sess_9").await;
        let bridge = AgentType::custom("my-zcode").unwrap();
        let of_another_agent = with_session(&db, folder, bridge, "b1").await;
        for (id, before) in [("b1", None), ("b2", None), ("b3", Some("b0")), ("b4", None)] {
            recorded(&records, id, "hello", before);
        }
        for id in ["sess_1", "sess_3", "sess_9"] {
            at_zcode(&zcode, id, "hello");
        }

        // Without the bridge's list nobody knows which is which.
        assert_eq!(carry(&db.conn, history(dir.path())).await.unwrap(), 0);
        assert_eq!(session_of(&db, whole).await, "b1");

        bridge_list(&zcode, &[("b1", "sess_1"), ("b2", "sess_2"), ("b3", "sess_3")]);
        let before = conversation_of(&db, whole).await;
        assert_eq!(carry(&db.conn, history(dir.path())).await.unwrap(), 1);
        let after = conversation_of(&db, whole).await;
        assert_eq!(after.external_id.as_deref(), Some("sess_1"));
        assert_eq!(after.updated_at, before.updated_at, "nothing was said in it");
        // Where ZCode has nothing, what Codeg recorded is still found.
        let elsewhere = ZCodeHistory::new_in(dir.path().join("another"), records.clone());
        assert!(elsewhere.is_only_recorded("sess_1").unwrap());
        assert!(!elsewhere.is_only_recorded("b1").unwrap());
        assert!(!elsewhere.get_conversation("sess_1").unwrap().turns.is_empty());
        for (row, session) in [
            (forgotten, "b2"),
            (in_parts, "b3"),
            (unknown, "b4"),
            (own, "sess_9"),
            (of_another_agent, "b1"),
        ] {
            assert_eq!(session_of(&db, row).await, session);
        }
        // Once more, as at the next start.
        assert_eq!(carry(&db.conn, history(dir.path())).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn an_id_another_conversation_has_stays_there_and_the_others_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let zcode = dir.path().join(".zcode");
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/app").await;
        let imported = with_session(&db, folder, AgentType::ZCode, "sess_1").await;
        let old = with_session(&db, folder, AgentType::ZCode, "b1").await;
        let other = with_session(&db, folder, AgentType::ZCode, "b2").await;
        for id in ["sess_1", "sess_2"] {
            at_zcode(&zcode, id, "hello");
        }
        bridge_list(&zcode, &[("b1", "sess_1"), ("b2", "sess_2")]);

        assert_eq!(carry(&db.conn, history(dir.path())).await.unwrap(), 1);
        for (row, session) in [(imported, "sess_1"), (old, "b1"), (other, "sess_2")] {
            assert_eq!(session_of(&db, row).await, session);
        }
    }

    #[tokio::test]
    async fn an_assistant_keeps_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let zcode = dir.path().join(".zcode");
        let db = fresh_in_memory_db().await;
        for (id, agent) in [(1, "zcode"), (2, "gemini")] {
            let sql = format!(
                "INSERT INTO personal_agent_segment (id, seq, agent_type, agent_options, \
                 agent_session_id, start_reason, started_at, ended_at, bot_id) VALUES \
                 ({id}, {id}, '{agent}', '{{}}', 'b1', 'first', '2026-12-01 00:00:00', \
                 '2026-12-02 00:00:00', 1)"
            );
            db.conn.execute_unprepared(&sql).await.unwrap();
        }
        at_zcode(&zcode, "sess_1", "hello");
        bridge_list(&zcode, &[("b1", "sess_1")]);

        assert_eq!(carry(&db.conn, history(dir.path())).await.unwrap(), 1);
        let segments = personal_agent_segment::Entity::find()
            .order_by_asc(personal_agent_segment::Column::Id)
            .all(&db.conn)
            .await
            .unwrap();
        let sessions: Vec<Option<&str>> = segments
            .iter()
            .map(|segment| segment.agent_session_id.as_deref())
            .collect();
        assert_eq!(sessions, [Some("sess_1"), Some("b1")]);
    }
}
