//! What a call that may take long does with the time its agent gives it
//! ([`TokenEntry::max_wait`](super::listener::TokenEntry::max_wait)): it answers
//! before that is over, whatever it was asked for.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::acp::computer_tools::{
    ACT_NOT_STARTED_NOTE, ACT_UNFINISHED_NOTE, ERROR_ACTION_FAILED, ERROR_READ_FAILED,
    ERROR_UNFINISHED, READ_UNFINISHED_NOTE,
};

/// Why a `computer_*` call has no answer of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Late {
    /// One before it is still going on.
    NotStarted,
    /// It goes on.
    Unfinished,
    /// Nothing was read in time.
    Unread,
}

impl Late {
    pub(super) fn slug(self) -> &'static str {
        match self {
            Self::NotStarted => ERROR_ACTION_FAILED,
            Self::Unfinished => ERROR_UNFINISHED,
            Self::Unread => ERROR_READ_FAILED,
        }
    }

    pub(super) fn note(self) -> &'static str {
        match self {
            Self::NotStarted => ACT_NOT_STARTED_NOTE,
            Self::Unfinished => ACT_UNFINISHED_NOTE,
            Self::Unread => READ_UNFINISHED_NOTE,
        }
    }
}

/// The computer's actions, one after the other. One that has begun is done to
/// its end, whoever still waits for it: it can't be taken back halfway.
#[derive(Default)]
pub(super) struct ComputerTurns {
    acting: Arc<Mutex<()>>,
}

impl ComputerTurns {
    /// An action. It only begins while its agent waits for it.
    pub(super) async fn act<T: Send + 'static>(
        &self,
        max_wait: Option<Duration>,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, Late> {
        let until = max_wait.map(|wait| Instant::now() + wait);
        let turn = Arc::clone(&self.acting).lock_owned();
        let turn = by(until, turn).await.ok_or(Late::NotStarted)?;
        let work = tokio::spawn(async move {
            let _turn = turn;
            work.await
        });
        by(until, work)
            .await
            .and_then(Result::ok)
            .ok_or(Late::Unfinished)
    }

    /// A read, which may have to wait for an action to end.
    pub(super) async fn read<T: Send + 'static>(
        &self,
        max_wait: Option<Duration>,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, Late> {
        let until = max_wait.map(|wait| Instant::now() + wait);
        by(until, tokio::spawn(work))
            .await
            .and_then(Result::ok)
            .ok_or(Late::Unread)
    }
}

/// What `work` comes to; `None` when `until` is there first.
async fn by<T>(until: Option<Instant>, work: impl Future<Output = T>) -> Option<T> {
    match until {
        Some(until) => tokio::time::timeout_at(until, work).await.ok(),
        None => Some(work.await),
    }
}

/// `dispatch_wait`'s arguments, asking for no more than `max_wait`, in whole
/// milliseconds: what the tool can't read it takes for its own longest wait.
pub(super) fn within_wait(mut arguments: Value, max_wait: Option<Duration>) -> Value {
    const WAIT: &str = "wait_ms";
    let (Some(max_wait), Some(given)) = (max_wait, arguments.as_object_mut()) else {
        return arguments;
    };
    let limit = u64::try_from(max_wait.as_millis()).unwrap_or(u64::MAX);
    // An agent may write the number as text.
    let asked = given.get(WAIT).and_then(|asked| {
        asked
            .as_f64()
            .or_else(|| asked.as_str()?.trim().parse().ok())
    });
    let asked = asked.filter(|asked| !asked.is_nan());
    let wait = asked.map_or(limit, |asked| (asked as u64).min(limit));
    given.insert(WAIT.to_owned(), wait.into());
    arguments
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    const WAIT: Option<Duration> = Some(Duration::from_secs(25));

    /// Counts itself done after `seconds`.
    async fn action(done: Arc<AtomicUsize>, seconds: u64) -> &'static str {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        done.fetch_add(1, Ordering::SeqCst);
        "done"
    }

    #[tokio::test(start_paused = true)]
    async fn an_action_in_time_is_its_own_answer() {
        let (turns, done) = (ComputerTurns::default(), Arc::default());
        assert_eq!(
            turns.act(WAIT, action(Arc::clone(&done), 24)).await,
            Ok("done")
        );
        assert_eq!(turns.act(None, action(done, 130)).await, Ok("done"));
        assert_eq!(turns.read(WAIT, async { 1 }).await, Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn an_action_that_began_goes_on_and_the_next_waits_for_it() {
        let turns = ComputerTurns::default();
        let (first, second) = (Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
        let start = Instant::now();
        let answer = turns.act(WAIT, action(Arc::clone(&first), 60)).await;
        assert_eq!(answer, Err(Late::Unfinished));
        assert_eq!(start.elapsed().as_secs(), 25);
        assert_eq!(first.load(Ordering::SeqCst), 0);

        // Not begun by the time its agent has to have an answer: it never is.
        let answer = turns.act(WAIT, action(Arc::clone(&second), 1)).await;
        assert_eq!(answer, Err(Late::NotStarted));
        assert_eq!(start.elapsed().as_secs(), 50);

        // The first ends 10 seconds into this one's wait.
        let answer = turns.act(WAIT, action(Arc::clone(&second), 1)).await;
        assert_eq!(answer, Ok("done"));
        assert_eq!(start.elapsed().as_secs(), 61);
        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(second.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_that_takes_too_long_says_so() {
        let turns = ComputerTurns::default();
        let answer = turns.read(WAIT, action(Arc::default(), 60)).await;
        assert_eq!(answer, Err(Late::Unread));
        assert_eq!(answer.unwrap_err().slug(), ERROR_READ_FAILED);
    }

    #[test]
    fn a_wait_for_dispatched_work_is_no_longer_than_the_call_may_be() {
        let asked =
            |wait: Value| within_wait(json!({ "dispatch_id": "d1", "wait_ms": wait }), WAIT);
        assert_eq!(
            asked(json!(40_000)),
            json!({ "dispatch_id": "d1", "wait_ms": 25_000 })
        );
        assert_eq!(
            asked(json!("40000")),
            json!({ "dispatch_id": "d1", "wait_ms": 25_000 })
        );
        assert_eq!(
            asked(json!(0)),
            json!({ "dispatch_id": "d1", "wait_ms": 0 })
        );
        for (asks, waits) in [
            (json!("0"), 0),
            (json!(1.5), 1),
            (json!("2e3"), 2_000),
            (json!(-5), 0),
            (json!("NaN"), 25_000),
            (json!("soon"), 25_000),
            (Value::Null, 25_000),
        ] {
            assert_eq!(asked(asks.clone())["wait_ms"], waits, "{asks}");
        }
        let unsaid = within_wait(json!({ "dispatch_id": "d1" }), WAIT);
        assert_eq!(unsaid, json!({ "dispatch_id": "d1", "wait_ms": 25_000 }));
        assert_eq!(
            within_wait(json!({ "dispatch_id": "d1" }), None),
            json!({ "dispatch_id": "d1" })
        );
        assert_eq!(within_wait(Value::Null, WAIT), Value::Null);
    }
}
