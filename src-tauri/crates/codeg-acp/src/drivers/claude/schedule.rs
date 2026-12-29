//! The jobs Claude scheduled in its session: a check in 20 minutes, a prompt
//! every hour, the next round of a `/loop`.
//!
//! The CLI keeps them in memory and starts a turn of its own for each, so they
//! end with the process, which has to stay as long as one waits
//! ([`EventSink::waits_until`](crate::driver::EventSink::waits_until)). No frame
//! says what waits: [`Schedule`] reads it from the results of the tools that make
//! and end jobs.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

/// How long past its time a job still counts: the CLI may start it a moment
/// later.
const LATE: Duration = Duration::minutes(5);
/// How long the CLI repeats a job when the result doesn't say.
const REPEATS_FOR: Duration = Duration::days(7);

/// The session's scheduled jobs, each with the time from which it needs the
/// process no more. A job whose time has passed may still be listed.
#[derive(Debug, Default)]
pub(super) struct Schedule {
    jobs: HashMap<String, DateTime<Utc>>,
    /// The next round of a loop, of which there is one: a new one takes its
    /// place.
    wakeup: Option<DateTime<Utc>>,
}

impl Schedule {
    /// The tool `name` succeeded with `result`.
    pub(super) fn on_result(&mut self, name: &str, result: &Value, now: DateTime<Utc>) {
        let id = result.get("id").and_then(Value::as_str);
        match (name, id) {
            ("CronCreate", Some(id)) => {
                if let Some(over) = over(result, now) {
                    self.jobs.insert(id.to_owned(), over);
                }
            }
            ("CronDelete", Some(id)) => {
                self.jobs.remove(id);
                if result.get("endedLoopWakeup") == Some(&Value::Bool(true)) {
                    self.wakeup = None;
                }
            }
            ("ScheduleWakeup", _) => {
                // 0: none was scheduled, or the loop was ended.
                self.wakeup = past(result, "scheduledFor");
            }
            _ => {}
        }
    }

    /// Until when the process has to stay for the jobs; `None`: there is none.
    pub(super) fn waits_until(&self) -> Option<DateTime<Utc>> {
        self.jobs.values().copied().chain(self.wakeup).max()
    }
}

/// When the job `created` tells of has run for the last time; `None` when it
/// never runs.
fn over(created: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if created.get("recurring") != Some(&Value::Bool(true)) {
        return past(created, "nextFireAt");
    }
    let repeats_for = match millis(created, "maxAgeMs") {
        // It repeats until it is deleted.
        Some(0) => return Some(DateTime::<Utc>::MAX_UTC),
        Some(ms) => Duration::try_milliseconds(ms)?,
        None => REPEATS_FOR,
    };
    now.checked_add_signed(repeats_for)?.checked_add_signed(LATE)
}

/// When the time `key` holds has passed for sure.
fn past(result: &Value, key: &str) -> Option<DateTime<Utc>> {
    let ms = millis(result, key).filter(|ms| *ms > 0)?;
    DateTime::from_timestamp_millis(ms)?.checked_add_signed(LATE)
}

/// The milliseconds `key` holds. The CLI spreads its jobs by a fraction of
/// their interval, so they are rarely whole.
fn millis(result: &Value, key: &str) -> Option<i64> {
    let ms = result.get(key).and_then(Value::as_f64)?;
    Some(ms as i64)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(1_800_000_000_000).unwrap() + Duration::minutes(minutes)
    }

    fn after(results: &[(&str, Value)]) -> Option<DateTime<Utc>> {
        let mut schedule = Schedule::default();
        for (name, result) in results {
            schedule.on_result(name, result, at(0));
        }
        schedule.waits_until()
    }

    fn once(id: &str, minutes: i64) -> (&'static str, Value) {
        let due = at(minutes).timestamp_millis() as f64 + 0.25;
        let job = json!({"id": id, "humanSchedule": "once", "recurring": false,
            "nextFireAt": due});
        ("CronCreate", job)
    }

    fn deleted(id: &str) -> (&'static str, Value) {
        ("CronDelete", json!({"id": id}))
    }

    #[test]
    fn a_job_that_runs_once_waits_until_its_time() {
        assert_eq!(after(&[]), None);
        assert_eq!(after(&[once("a", 20)]), Some(at(20) + LATE));
        // The last of them counts, whichever came first.
        assert_eq!(after(&[once("a", 60), once("b", 20)]), Some(at(60) + LATE));
        assert_eq!(
            after(&[once("a", 60), once("b", 20), deleted("a")]),
            Some(at(20) + LATE)
        );
        assert_eq!(after(&[once("a", 60), deleted("a")]), None);
        // One that never runs.
        let never = json!({"id": "a", "humanSchedule": "Feb 30", "recurring": false});
        assert_eq!(after(&[("CronCreate", never)]), None);
    }

    #[test]
    fn a_job_that_repeats_waits_as_long_as_the_cli_repeats_it() {
        let every_hour = |more: Value| {
            let mut job = json!({"id": "a", "humanSchedule": "every hour", "recurring": true,
                "nextFireAt": at(60).timestamp_millis()});
            for (key, value) in more.as_object().unwrap() {
                job[key] = value.clone();
            }
            ("CronCreate", job)
        };
        let month = Duration::days(30);
        assert_eq!(
            after(&[every_hour(json!({"maxAgeMs": month.num_milliseconds()}))]),
            Some(at(0) + month + LATE)
        );
        assert_eq!(
            after(&[every_hour(json!({}))]),
            Some(at(0) + REPEATS_FOR + LATE)
        );
        // It has no end, but it can be deleted.
        let endless = || every_hour(json!({"maxAgeMs": 0}));
        assert_eq!(after(&[endless()]), Some(DateTime::<Utc>::MAX_UTC));
        assert_eq!(after(&[endless(), deleted("a")]), None);
    }

    #[test]
    fn a_loop_waits_for_its_next_round_only() {
        let round = |minutes| {
            let result = json!({"scheduledFor": at(minutes).timestamp_millis(),
                "clampedDelaySeconds": 60, "wasClamped": false});
            ("ScheduleWakeup", result)
        };
        assert_eq!(after(&[round(30), round(10)]), Some(at(10) + LATE));
        let stopped = json!({"scheduledFor": 0, "clampedDelaySeconds": 0, "wasClamped": false,
            "stopped": true});
        assert_eq!(after(&[round(30), ("ScheduleWakeup", stopped)]), None);
        // Deleted by its id. That leaves the other jobs.
        let ended = json!({"id": "w", "endedLoopWakeup": true});
        assert_eq!(
            after(&[once("a", 20), round(30), ("CronDelete", ended)]),
            Some(at(20) + LATE)
        );
    }
}
