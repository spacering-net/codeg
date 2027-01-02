//! Conversations that go on by themselves after a restart: the switch in the
//! settings, off until the user turns it on, and what a run writes down for the
//! one after it ([`ThisRun`]). Going on itself is `codeg-acp`'s
//! (`sources::after_restart`).
//!
//! Both are `app_metadata` of this computer, which the settings another computer
//! sends don't change. A restored backup keeps this computer's switch, and nothing
//! is known of a run before.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::app_error::AppCommandError;
#[cfg(feature = "tauri-runtime")]
use crate::db::AppDatabase;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::{app_metadata_service, conversation_service};
use crate::models::conversation::CutOff;

/// The switch. Only the literal `"true"` turns it on.
pub const CONTINUE_KEY: &str = "after_restart.continue";
/// What the last run wrote down ([`ThisRun`]).
pub const LAST_KEY: &str = "after_restart.last";

#[codeg_macros::boxed_async]
pub async fn get_continue_after_restart_core(
    conn: &DatabaseConnection,
) -> Result<bool, AppCommandError> {
    let stored = app_metadata_service::get_value(conn, CONTINUE_KEY).await?;
    Ok(stored.as_deref() == Some("true"))
}

#[codeg_macros::boxed_async]
pub async fn set_continue_after_restart_core(
    conn: &DatabaseConnection,
    enabled: bool,
) -> Result<(), AppCommandError> {
    let value = if enabled { "true" } else { "false" };
    app_metadata_service::upsert_value(conn, CONTINUE_KEY, value).await?;
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_continue_after_restart(
    db: tauri::State<'_, AppDatabase>,
) -> Result<bool, AppCommandError> {
    get_continue_after_restart_core(&db.conn).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn set_continue_after_restart(
    enabled: bool,
    db: tauri::State<'_, AppDatabase>,
) -> Result<(), AppCommandError> {
    set_continue_after_restart_core(&db.conn, enabled).await
}

/// A run of Codeg, as it is written down.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Run {
    started_at: DateTime<Utc>,
    /// It ended with a quit. A crash leaves this as it was.
    #[serde(default)]
    quit: bool,
    /// The conversations it went on with by itself, or was about to.
    #[serde(default)]
    continued: BTreeMap<i32, Continued>,
}

/// What a conversation was like before a run went on with it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Continued {
    /// The mark it had, which is off the conversation from here on.
    cut_off: CutOff,
    /// Moves once a turn ended since.
    turn_ended_at: Option<i64>,
}

/// This run of Codeg, and what the one before it wrote down. Only for the
/// runtime that was alone with the database as it started
/// (`runtime_lock::alone_since`): another one's end says nothing about it.
pub struct ThisRun {
    conn: DatabaseConnection,
    before: Option<Run>,
    now: Mutex<Run>,
}

impl ThisRun {
    /// Right after what the run before left running was settled
    /// (`conversation_service::cancel_left_running`).
    pub async fn begin(conn: &DatabaseConnection, started: DateTime<Utc>) -> Result<Self, DbError> {
        let last = app_metadata_service::get_value(conn, LAST_KEY).await?;
        let before = last.and_then(|last| serde_json::from_str::<Run>(&last).ok());
        // It ended with some still to be opened: they offer to continue again.
        // Their marks are from before that run, so none goes on by itself.
        for (id, continued) in before.iter().flat_map(|before| &before.continued) {
            let Continued { cut_off, turn_ended_at } = continued;
            conversation_service::return_cut_off(conn, *id, cut_off, *turn_ended_at).await?;
        }
        let now = Run {
            started_at: started,
            quit: false,
            continued: BTreeMap::new(),
        };
        write(conn, &now).await?;
        Ok(Self {
            conn: conn.clone(),
            before,
            now: Mutex::new(now),
        })
    }

    /// When the run before began: what is marked cut off since then was cut off
    /// with it. `None`: nothing is known of one.
    pub fn before_since(&self) -> Option<DateTime<Utc>> {
        self.before.as_ref().map(|before| before.started_at)
    }

    /// Whether the run before ended with a quit, which says when that was
    /// (`conversation_service::mark_cut_off`).
    pub fn after_a_quit(&self) -> bool {
        self.before.as_ref().is_some_and(|before| before.quit)
    }

    /// Whether the run before crashed on a conversation it had gone on with by
    /// itself: doing so again might end the same way, each time.
    pub fn crashed_on(&self, row: &conversation::Model) -> bool {
        let Some(before) = self.before.as_ref().filter(|before| !before.quit) else {
            return false;
        };
        let continued = before.continued.get(&row.id);
        continued.is_some_and(|continued| continued.turn_ended_at == row.turn_ended_at)
    }

    /// This run is about to take the mark `cut_off` off a conversation to go on
    /// with it. `false`: not any more, Codeg quits.
    pub async fn goes_on_with(
        &self,
        conversation_id: i32,
        cut_off: &CutOff,
        turn_ended_at: Option<i64>,
    ) -> Result<bool, DbError> {
        let mut now = self.now.lock().await;
        if now.quit {
            return Ok(false);
        }
        let continued = Continued {
            cut_off: cut_off.clone(),
            turn_ended_at,
        };
        now.continued.insert(conversation_id, continued);
        write(&self.conn, &now).await?;
        Ok(true)
    }

    /// Nothing was sent to the conversation after all.
    pub async fn left(&self, conversation_id: i32) -> Result<(), DbError> {
        let mut now = self.now.lock().await;
        if now.continued.remove(&conversation_id).is_some() {
            write(&self.conn, &now).await?;
        }
        Ok(())
    }

    /// Codeg quits.
    pub async fn quits(&self) -> Result<(), DbError> {
        let mut now = self.now.lock().await;
        now.quit = true;
        write(&self.conn, &now).await
    }
}

async fn write(conn: &DatabaseConnection, run: &Run) -> Result<(), DbError> {
    let last = serde_json::to_string(run).map_err(|e| DbError::Validation(e.to_string()))?;
    app_metadata_service::upsert_value(conn, LAST_KEY, &last).await
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::db::AppDatabase;
    use crate::models::agent::AgentType;

    async fn begin(db: &AppDatabase) -> ThisRun {
        ThisRun::begin(&db.conn, Utc::now()).await.unwrap()
    }

    /// A conversation whose turn the end of Codeg cut off an hour ago.
    async fn cut_off(db: &AppDatabase) -> i32 {
        let folder = seed_folder(db, "/work/after-restart").await;
        let id = seed_conversation(db, folder, AgentType::Codex).await;
        let active = conversation::ActiveModel {
            id: Set(id),
            updated_at: Set(Utc::now() - chrono::Duration::hours(1)),
            ..Default::default()
        };
        active.update(&db.conn).await.unwrap();
        let repaired = conversation_service::cancel_left_running(&db.conn, Utc::now()).await;
        assert_eq!(repaired.unwrap(), [id]);
        id
    }

    async fn row(db: &AppDatabase, id: i32) -> conversation::Model {
        let row = conversation::Entity::find_by_id(id).one(&db.conn).await;
        row.unwrap().unwrap()
    }

    /// `run` takes the mark off and is about to go on, or did.
    async fn goes_on(run: &ThisRun, db: &AppDatabase, id: i32) {
        let row = row(db, id).await;
        let cut_off = CutOff {
            at: row.cut_off_at.expect("marked"),
            lost: Vec::new(),
        };
        assert!(run.goes_on_with(id, &cut_off, row.turn_ended_at).await.unwrap());
        let taken = conversation_service::take_cut_off(&db.conn, id).await.unwrap();
        assert_eq!(taken, Some(cut_off));
    }

    async fn a_turn_ends(db: &AppDatabase, id: i32) {
        let ended = row(db, id).await.turn_ended_at.unwrap_or_default() + 1;
        let ended = conversation::ActiveModel {
            id: Set(id),
            turn_ended_at: Set(Some(ended)),
            ..Default::default()
        };
        ended.update(&db.conn).await.unwrap();
    }

    #[tokio::test]
    async fn the_switch_is_off_until_it_is_turned_on() {
        let db = fresh_in_memory_db().await;
        let conn = &db.conn;
        assert!(!get_continue_after_restart_core(conn).await.unwrap());
        for on in [true, false] {
            set_continue_after_restart_core(conn, on).await.unwrap();
            assert_eq!(get_continue_after_restart_core(conn).await.unwrap(), on);
        }
        app_metadata_service::upsert_value(conn, CONTINUE_KEY, "yes").await.unwrap();
        assert!(!get_continue_after_restart_core(conn).await.unwrap());
    }

    #[tokio::test]
    async fn a_run_knows_when_the_one_before_it_began() {
        let db = fresh_in_memory_db().await;
        let started = Utc::now() - chrono::Duration::hours(1);
        let first = ThisRun::begin(&db.conn, started).await.unwrap();
        assert_eq!(first.before_since(), None);
        assert_eq!(begin(&db).await.before_since(), Some(started));

        // Nothing is known by what can't be read.
        app_metadata_service::upsert_value(&db.conn, LAST_KEY, "{").await.unwrap();
        assert_eq!(begin(&db).await.before_since(), None);
    }

    /// Only a crash, and only until a turn ended.
    #[tokio::test]
    async fn a_run_that_crashed_on_a_conversation_is_told_from_one_that_quit() {
        for (quits, ends, crashed) in [
            (false, false, true),
            (false, true, false),
            (true, false, false),
        ] {
            let db = fresh_in_memory_db().await;
            let id = cut_off(&db).await;
            let run = begin(&db).await;
            goes_on(&run, &db, id).await;
            if ends {
                a_turn_ends(&db, id).await;
            }
            if quits {
                run.quits().await.unwrap();
            }
            let next = begin(&db).await;
            assert_eq!(next.after_a_quit(), quits);
            assert_eq!(next.crashed_on(&row(&db, id).await), crashed);
            // It says so of the run right before it only.
            assert!(!begin(&db).await.crashed_on(&row(&db, id).await));
        }
    }

    #[tokio::test]
    async fn what_a_run_only_held_offers_to_continue_again() {
        let db = fresh_in_memory_db().await;
        let id = cut_off(&db).await;
        let at = row(&db, id).await.cut_off_at;
        goes_on(&begin(&db).await, &db, id).await;
        assert_eq!(row(&db, id).await.cut_off_at, None);
        let next = begin(&db).await;
        assert_eq!(row(&db, id).await.cut_off_at, at);
        assert!(at < next.before_since(), "it was cut off before that run");

        // Its message went out, and its turn ended.
        goes_on(&next, &db, id).await;
        a_turn_ends(&db, id).await;
        begin(&db).await;
        assert_eq!(row(&db, id).await.cut_off_at, None);
    }

    #[tokio::test]
    async fn a_run_that_quits_goes_on_with_nothing_more() {
        let db = fresh_in_memory_db().await;
        let id = cut_off(&db).await;
        let run = begin(&db).await;
        goes_on(&run, &db, id).await;
        run.left(id).await.unwrap();
        assert!(!begin(&db).await.crashed_on(&row(&db, id).await), "it was left");
        run.quits().await.unwrap();
        let cut_off = CutOff {
            at: Utc::now(),
            lost: Vec::new(),
        };
        assert!(!run.goes_on_with(id, &cut_off, None).await.unwrap());
    }
}
