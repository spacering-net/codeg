//! The rows waiting on the owner they chose to ignore on the activity
//! panel ([`super::activity_view::dismiss_mark`]): each kept as the row
//! stood when it was ignored, so the same thing moving on shows again.
//! Every assistant's list reads the one set — a row is the same thing on
//! the primary's page and on its own assistant's. Kept in `app_metadata`,
//! every one for good: an ignored row is out of sight until it moves on,
//! however long that takes, and a thing ignored again as it stands later
//! (say, a pull request that cannot be read) keeps the first mark too — back
//! where it was ignored first, it stays out of sight. Marks are only ever
//! added by the owner's own Ignore, a few dozen bytes each.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection};
use tokio::sync::Mutex;

use crate::db::error::DbError;
use crate::db::service::app_metadata_service;

const KEY: &str = "personal_agent.activity_dismissed";

/// One write at a time: two ignored at once both kept.
static WRITE: Mutex<()> = Mutex::const_new(());

fn parse(raw: Option<String>) -> HashMap<String, DateTime<Utc>> {
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// The marks ignored. Unreadable, none: nothing is hidden by mistake.
pub async fn load<C: ConnectionTrait>(conn: &C) -> HashSet<String> {
    let raw = app_metadata_service::get_value_conn(conn, KEY)
        .await
        .ok()
        .flatten();
    parse(raw).into_keys().collect()
}

/// A card the owner ignored where it is (its own [Ignore], or the activity
/// row that stands for it): the card as it stands — any change to it shows
/// it again. An ignored card waits on nobody: not in what the assistant's
/// face and the roster say, nor in the activity, while it stands so.
pub fn card_mark(notice_id: i32, updated_at: DateTime<Utc>) -> String {
    format!("notice:{notice_id}@{}", updated_at.timestamp_millis())
}

/// A piece of the assistant's work the owner ignored as it stands — its
/// row waiting on them, or its news card in the conversation (the two one
/// ignore): its board task as it read it, so the task moving on shows it
/// again. What the roster says the assistant has on its hands leaves it out
/// ([`crate::models::personal_agent_roster::HandWork::ignored`]).
pub fn hand_mark(dispatch_id: i32, task_updated_at: DateTime<Utc>) -> String {
    format!("hand:{dispatch_id}@{}", task_updated_at.timestamp_millis())
}

/// The work ignored as it stands now ([`hand_mark`]): its board task, else
/// the work itself, as it was when the owner ignored it.
pub async fn ignored_work<C: ConnectionTrait>(conn: &C, marks: &HashSet<String>) -> Vec<i32> {
    use crate::db::entities::{personal_agent_dispatch as dispatch, work_task};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let mut ignored_at: HashMap<i32, HashSet<i64>> = HashMap::new();
    for mark in marks {
        let Some((id, at)) = mark.strip_prefix("hand:").and_then(|m| m.split_once('@')) else {
            continue;
        };
        if let (Ok(id), Ok(at)) = (id.parse::<i32>(), at.parse::<i64>()) {
            ignored_at.entry(id).or_default().insert(at);
        }
    }
    if ignored_at.is_empty() {
        return Vec::new();
    }
    let works = dispatch::Entity::find()
        .filter(dispatch::Column::Id.is_in(ignored_at.keys().copied()))
        .all(conn)
        .await
        .unwrap_or_default();
    let task_ids: Vec<i32> = works.iter().filter_map(|d| d.work_task_id).collect();
    let tasks: HashMap<i32, DateTime<Utc>> = if task_ids.is_empty() {
        HashMap::new()
    } else {
        work_task::Entity::find()
            .filter(work_task::Column::Id.is_in(task_ids))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.id, t.updated_at))
            .collect()
    };
    let mut ids: Vec<i32> = works
        .into_iter()
        .filter(|d| {
            let at = d.work_task_id.and_then(|t| tasks.get(&t).copied()).unwrap_or(d.updated_at);
            ignored_at.get(&d.id).is_some_and(|set| set.contains(&at.timestamp_millis()))
        })
        .map(|d| d.id)
        .collect();
    ids.sort_unstable();
    ids
}

/// The timeline rows of the open cards ignored as they stand.
pub async fn ignored_card_rows<C: ConnectionTrait>(conn: &C, marks: &HashSet<String>) -> Vec<i32> {
    use crate::db::entities::personal_agent_notice::{self as notice, NoticeState};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    if !marks.iter().any(|m| m.starts_with("notice:")) {
        return Vec::new();
    }
    let open = notice::Entity::find()
        .filter(notice::Column::State.eq(NoticeState::Open))
        .all(conn)
        .await
        .unwrap_or_default();
    open.into_iter()
        .filter(|n| marks.contains(&card_mark(n.id, n.updated_at)))
        .filter_map(|n| n.timeline_id)
        .collect()
}

/// The cards the owner ignored as they stand, as the conversation reads
/// them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct IgnoredCards {
    /// Their rows, with the copies of them shown where their work came from
    /// (an ask forwarded to the owner, mirrored in the conversation that
    /// handed the work out: its card's `mirrors`). Sorted, once each.
    pub rows: Vec<i32>,
    /// What the assistant's own prompts among them were asked under (their
    /// rows' `ref_id`: a permission's request, a question's, a plan
    /// approval's) — a prompt drawn from its session, its row not loaded,
    /// knows it so. Sorted, once each.
    pub prompts: Vec<String>,
}

/// [`IgnoredCards`] of `rows`.
pub async fn read_ignored<C: ConnectionTrait>(conn: &C, mut rows: Vec<i32>) -> IgnoredCards {
    use crate::db::entities::personal_agent_timeline::{self as timeline, TimelineKind};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let mut prompts = Vec::new();
    if !rows.is_empty() {
        let found = timeline::Entity::find()
            .filter(timeline::Column::Id.is_in(rows.clone()))
            .all(conn)
            .await
            .unwrap_or_default();
        for r in found {
            if matches!(r.kind, TimelineKind::Permission | TimelineKind::Question) {
                prompts.extend(r.ref_id.clone());
            }
            let data: serde_json::Value = r
                .data
                .as_deref()
                .and_then(|d| serde_json::from_str(d).ok())
                .unwrap_or_default();
            if let Some(mirrors) = data["mirrors"].as_array() {
                rows.extend(
                    mirrors
                        .iter()
                        .filter_map(|m| m["row_id"].as_i64())
                        .filter_map(|id| i32::try_from(id).ok()),
                );
            }
        }
    }
    rows.sort_unstable();
    rows.dedup();
    prompts.sort_unstable();
    prompts.dedup();
    IgnoredCards { rows, prompts }
}

/// Ignore `mark` from now on, with every mark ignored before.
pub async fn dismiss(conn: &DatabaseConnection, mark: &str) -> Result<(), DbError> {
    dismiss_all(conn, &[mark]).await
}

/// Ignore every one of `marks` from now on, in one write: all or none.
pub async fn dismiss_all(conn: &DatabaseConnection, marks: &[&str]) -> Result<(), DbError> {
    let _guard = WRITE.lock().await;
    let mut kept = parse(app_metadata_service::get_value(conn, KEY).await?);
    let now = Utc::now();
    for mark in marks {
        kept.insert(mark.to_string(), now);
    }
    let value = serde_json::to_string(&kept).unwrap_or_default();
    app_metadata_service::upsert_value(conn, KEY, &value).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every mark is kept: none let go for its age, and a thing ignored
    /// again as it stands later keeps its first mark beside the new one.
    #[tokio::test]
    async fn every_ignored_mark_is_kept_for_good() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let long_ago = Utc::now() - chrono::Duration::days(400);
        // Far more than any cap would keep, the oldest long ago.
        let mut stored: HashMap<String, DateTime<Utc>> = (0..600)
            .map(|i| (format!("dispatch:{i}@1"), Utc::now()))
            .collect();
        stored.insert("item:1@100".to_string(), long_ago);
        let stored = serde_json::to_string(&stored).unwrap();
        app_metadata_service::upsert_value(&db.conn, KEY, &stored)
            .await
            .unwrap();
        dismiss(&db.conn, "pr:7@200#checks_slow").await.unwrap();
        dismiss(&db.conn, "pr:7@200#read_failed:auth")
            .await
            .unwrap();
        let marks = load(&db.conn).await;
        assert_eq!(marks.len(), 603);
        for mark in [
            "item:1@100",
            "pr:7@200#checks_slow",
            "pr:7@200#read_failed:auth",
        ] {
            assert!(marks.contains(mark), "{mark}");
        }
    }

    /// An ask ignored as it stands takes its copies where the work came
    /// from with it; a card with none is itself alone; a prompt of the
    /// assistant's own says what it was asked under.
    #[tokio::test]
    async fn an_ignored_card_takes_its_mirrors_and_names_its_prompt() {
        use crate::db::entities::personal_agent_timeline::TimelineKind;
        use crate::db::service::personal_agent_service::{self as pa, AgentColumns, NewRow, NewWorker};
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let cols = AgentColumns {
            agent_type: "codex".into(),
            agent_instance: None,
            agent_options_json: "{}".into(),
            label_snapshot_json: "{}".into(),
        };
        let bot = pa::create_worker(
            &db.conn,
            NewWorker::made("Dev".into(), "{}".into(), cols.clone(), cols, "{}".into()),
        )
        .await
        .unwrap()
        .id;
        let row = |kind: TimelineKind, data: serde_json::Value, ref_id: Option<&str>| {
            let mut r = NewRow::new(kind, "card");
            r.data = Some(data);
            r.ref_id = ref_id.map(str::to_string);
            r
        };
        let insert = |r: NewRow| {
            let conn = db.conn.clone();
            async move { pa::insert_row(&conn, bot, r).await.unwrap().id }
        };
        let plain = insert(row(TimelineKind::Notice, serde_json::json!({ "notice": "confirm" }), Some("7"))).await;
        let ask = insert(row(
            TimelineKind::Notice,
            serde_json::json!({ "notice": "ask", "mirrors": [{ "bot_id": 1, "row_id": 900 }] }),
            Some("8"),
        ))
        .await;
        let permission = insert(row(TimelineKind::Permission, serde_json::json!({ "state": "pending" }), Some("req-1"))).await;
        let read = read_ignored(&db.conn, vec![plain]).await;
        assert_eq!(read, IgnoredCards { rows: vec![plain], prompts: vec![] });
        let read = read_ignored(&db.conn, vec![permission, ask, plain, ask]).await;
        assert_eq!(read.rows, vec![plain, ask, permission, 900]);
        assert_eq!(read.prompts, vec!["req-1".to_string()]);
        assert_eq!(read_ignored(&db.conn, Vec::new()).await, IgnoredCards::default());
    }

    #[test]
    fn an_unreadable_value_hides_nothing() {
        assert!(parse(Some("not json".into())).is_empty());
        assert!(parse(None).is_empty());
    }
}
