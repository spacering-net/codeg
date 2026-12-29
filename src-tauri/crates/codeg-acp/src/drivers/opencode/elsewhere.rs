//! opencode driver: `elsewhere`. What became of a session after Codeg was cut
//! off in it, going by the rows OpenCode keeps.
//!
//! An execution that ended has an `idle` row. One whose server went in the
//! middle has none, and the user's own OpenCode goes on with it when it starts
//! next: it says so in a `synthetic` row and runs the session, maybe before Codeg
//! is back. An execution that was interrupted first it leaves alone.

use chrono::{DateTime, Utc};

use super::client::OpenCodeApi;
use super::open::{failed, request_failure};
use super::session::read_rows;
use super::types::{Millis, SessionMessage, SessionTime};
use crate::driver::DriverError;

/// [`AgentDriver::went_on_since`](crate::driver::AgentDriver::went_on_since).
pub(super) async fn went_on_since(
    api: &dyn OpenCodeApi,
    session: &str,
    since: DateTime<Utc>,
) -> Result<bool, DriverError> {
    let info = api.session(session).await.map_err(failed)?;
    let rows = read_rows(api, session).await.map_err(failed)?;
    went_on(&rows, &info.time, Millis(since.timestamp_millis()))
        .ok_or_else(|| request_failure("OpenCode may be working in this session elsewhere"))
}

/// `None`: it can't be told.
fn went_on(rows: &[SessionMessage], time: &SessionTime, since: Millis) -> Option<bool> {
    let mut interrupted = false;
    for row in rows.iter().filter(|row| created(row) >= Some(since)) {
        match row.kind.as_str() {
            "synthetic" if row.data["metadata"]["notice"] == "restart" => return Some(true),
            // After the end of what was cut off: somebody else's.
            "user" if interrupted => return Some(true),
            "idle" if row.data["outcome"] != "interrupted" => return Some(true),
            "idle" => interrupted = true,
            _ => {}
        }
    }
    // The latest execution hasn't ended. Without an end since, that is the one
    // that was cut off.
    let runs = time.busy > time.idle;
    (!interrupted || !runs).then_some(false)
}

fn created(row: &SessionMessage) -> Option<Millis> {
    let created = row.data["time"]["created"].as_f64()?;
    Some(Millis(created as i64))
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::client::ApiError;
    use super::super::scripted::ScriptedApi;
    use super::*;

    const CUT_OFF: i64 = 1_000;

    /// OpenCode's database after a recorded run.
    macro_rules! database {
        ($recording:literal) => {
            include_str!(concat!(
                "../../../tests/recordings/opencode/2.6.7-server/",
                $recording,
                "/transcript/opencode-db.json"
            ))
        };
    }

    fn row(kind: &str, at: i64, more: Value) -> Value {
        let mut row = json!({ "id": format!("msg_{at}"), "type": kind, "time": { "created": at } });
        let more = more.as_object().cloned().unwrap_or_default();
        row.as_object_mut().unwrap().extend(more);
        row
    }

    fn user(at: i64) -> Value {
        row("user", at, json!({ "text": "go" }))
    }

    fn answer(at: i64) -> Value {
        row("assistant", at, json!({ "content": [] }))
    }

    fn idle(at: i64, outcome: &str) -> Value {
        row("idle", at, json!({ "outcome": outcome }))
    }

    fn notice(at: i64, notice: &str) -> Value {
        row("synthetic", at, json!({ "metadata": { "notice": notice }, "text": "…" }))
    }

    /// What is told of a session with `rows`, whose last execution began and
    /// ended at `time`; `None`: that it can't be.
    async fn told(rows: Vec<Value>, time: Value, since: i64) -> Option<bool> {
        let api = ScriptedApi::new();
        api.answer(
            "session",
            json!({ "id": "ses_a", "location": { "directory": "/project" }, "time": time }),
        );
        api.answer("messages", json!({ "data": rows }));
        let since = DateTime::from_timestamp_millis(since).unwrap();
        went_on_since(&api, "ses_a", since).await.ok()
    }

    /// A session as OpenCode left it, and when its long turn began.
    fn recorded(database: &str) -> (Vec<Value>, i64) {
        let database: Value = serde_json::from_str(database).unwrap();
        let rows = database["session_message"].as_array().unwrap();
        let rows: Vec<Value> = rows
            .iter()
            .map(|stored| {
                let data = match &stored["data"] {
                    Value::String(data) => serde_json::from_str(data).unwrap(),
                    data => data.clone(),
                };
                let mut row = json!({ "id": stored["id"], "type": stored["type"] });
                row.as_object_mut()
                    .unwrap()
                    .extend(data.as_object().unwrap().clone());
                row
            })
            .collect();
        let long = rows.iter().find(|row| row["text"] == "SLOW 200").unwrap();
        let began = long["time"]["created"].as_i64().unwrap();
        (rows, began)
    }

    /// The user's own OpenCode started while a turn of Codeg's ran, after Codeg
    /// was killed in one, and after one Codeg had ended.
    #[tokio::test]
    async fn a_session_the_users_own_opencode_went_on_with_is_known() {
        for (database, went_on) in [
            (database!("service-alive"), true),
            (database!("service-closed"), true),
            (database!("service-interrupted"), false),
        ] {
            let (rows, began) = recorded(database);
            let time = json!({ "created": 1, "updated": 1 });
            assert_eq!(told(rows, time, began - 5).await, Some(went_on));
        }
    }

    #[tokio::test]
    async fn what_ended_or_was_said_since_is_somebody_elses() {
        let ended = json!({ "busy": 1_001, "idle": 1_100 });
        // What came before has no say.
        let before = [user(1), notice(2, "restart"), idle(900, "succeeded")];
        for (since_then, went_on) in [
            // The crash was in the middle of it.
            (vec![user(1_001), answer(1_002)], false),
            // The turn ended just as Codeg went.
            (vec![idle(1_010, "succeeded")], true),
            (vec![idle(1_010, "failed")], true),
            // Codeg quit, and a job it stopped was told to the agent.
            (vec![idle(1_010, "interrupted")], false),
            (
                vec![
                    idle(1_010, "interrupted"),
                    notice(1_020, "job"),
                    idle(1_030, "interrupted"),
                ],
                false,
            ),
            // Somebody wrote in a terminal, and stopped that.
            (
                vec![
                    idle(1_010, "interrupted"),
                    user(1_050),
                    idle(1_100, "interrupted"),
                ],
                true,
            ),
        ] {
            let rows = before.iter().cloned().chain(since_then.clone()).collect();
            let told = told(rows, ended.clone(), CUT_OFF).await;
            assert_eq!(told, Some(went_on), "{since_then:?}");
        }
    }

    #[tokio::test]
    async fn what_cannot_be_told_is_not_said() {
        // It runs again, with nothing written yet.
        let runs = json!({ "busy": 1_200, "idle": 1_010 });
        let rows = vec![user(990), idle(1_010, "interrupted")];
        assert_eq!(told(rows, runs.clone(), CUT_OFF).await, None);
        // The crash left it so.
        assert_eq!(told(vec![user(1_001)], runs, CUT_OFF).await, Some(false));

        let api = ScriptedApi::new();
        api.fail("messages", ApiError::Unclear("timed out".to_owned()));
        let since = DateTime::from_timestamp_millis(CUT_OFF).unwrap();
        assert!(went_on_since(&api, "ses_a", since).await.is_err());
    }
}
