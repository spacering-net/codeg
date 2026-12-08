//! When a credential location may be asked again (plan §7).
//!
//! Kept per location, not per token: a CLI renewing its own token must not end
//! a wait the endpoint imposed. Time is passed in, so the rules are testable.

use chrono::{DateTime, Duration, Utc};

/// Claude's OAuth usage endpoint answers 429 readily and often with
/// `Retry-After: 0` or nothing: each 429 in a row waits longer (paseo
/// `rate-limit.ts`).
const CLAUDE_429_FLOOR_MINS: [i64; 4] = [5, 15, 30, 60];
const CLAUDE_429_MAX_MINS: i64 = 60;
const FIRST_FAILURE_WAIT_SECS: i64 = 30;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gate {
    pub last_attempt: Option<DateTime<Utc>>,
    pub retry_at: Option<DateTime<Utc>>,
    failures: u32,
    claude_429_strikes: u32,
}

impl Gate {
    /// Whether a read may start now: past any wait, and at least
    /// `min_interval` after the last attempt — whoever asks, the user included.
    pub fn may_attempt(&self, now: DateTime<Utc>, min_interval: Duration) -> bool {
        if self.retry_at.is_some_and(|until| until > now) {
            return false;
        }
        !self
            .last_attempt
            .is_some_and(|last| now - last < min_interval)
    }

    pub fn started(&mut self, now: DateTime<Utc>) {
        self.last_attempt = Some(now);
    }

    pub fn succeeded(&mut self) {
        self.failures = 0;
        self.claude_429_strikes = 0;
        self.retry_at = None;
    }

    /// A failed read: 30 s, doubling, never longer than the refresh interval,
    /// never shorter than the endpoint's `Retry-After`.
    pub fn failed(
        &mut self,
        now: DateTime<Utc>,
        interval: Duration,
        retry_after_secs: u64,
    ) -> DateTime<Utc> {
        self.failures = self.failures.saturating_add(1);
        let doubling = FIRST_FAILURE_WAIT_SECS
            .saturating_mul(1i64 << (self.failures - 1).min(20))
            .min(interval.num_seconds().max(FIRST_FAILURE_WAIT_SECS));
        let wait = doubling.max(retry_after_secs.min(i64::MAX as u64) as i64);
        let until = now + Duration::seconds(wait);
        self.retry_at = Some(until);
        until
    }

    /// Claude's usage endpoint said 429: 5 / 15 / 30 / 60 minutes for the
    /// first / second / third / later one in a row, or `Retry-After` when that
    /// is longer, capped at an hour.
    pub fn claude_rate_limited(
        &mut self,
        now: DateTime<Utc>,
        retry_after_secs: u64,
    ) -> DateTime<Utc> {
        self.failures = self.failures.saturating_add(1);
        self.claude_429_strikes = self.claude_429_strikes.saturating_add(1);
        let index = (self.claude_429_strikes as usize).min(CLAUDE_429_FLOOR_MINS.len()) - 1;
        let floor = CLAUDE_429_FLOOR_MINS[index] * 60;
        let wait = floor
            .max(retry_after_secs.min(i64::MAX as u64) as i64)
            .min(CLAUDE_429_MAX_MINS * 60);
        let until = now + Duration::seconds(wait);
        self.retry_at = Some(until);
        until
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn the_minimum_interval_holds_for_every_caller() {
        let mut gate = Gate::default();
        assert!(gate.may_attempt(at(0), Duration::seconds(60)));
        gate.started(at(0));
        gate.succeeded();
        assert!(!gate.may_attempt(at(59), Duration::seconds(60)));
        assert!(gate.may_attempt(at(60), Duration::seconds(60)));
    }

    #[test]
    fn failures_double_from_thirty_seconds_up_to_the_interval() {
        let mut gate = Gate::default();
        let interval = Duration::minutes(10);
        assert_eq!(gate.failed(at(0), interval, 0), at(30));
        assert_eq!(gate.failed(at(0), interval, 0), at(60));
        assert_eq!(gate.failed(at(0), interval, 0), at(120));
        for _ in 0..10 {
            gate.failed(at(0), interval, 0);
        }
        assert_eq!(gate.retry_at, Some(at(600)));
        // A longer Retry-After wins.
        assert_eq!(gate.failed(at(0), interval, 900), at(900));
        gate.succeeded();
        assert_eq!(gate.failed(at(0), interval, 0), at(30));
    }

    #[test]
    fn claude_429s_climb_the_ladder_and_reset_on_success() {
        let mut gate = Gate::default();
        assert_eq!(gate.claude_rate_limited(at(0), 0), at(5 * 60));
        assert!(!gate.may_attempt(at(299), Duration::zero()));
        assert!(gate.may_attempt(at(300), Duration::zero()));
        assert_eq!(gate.claude_rate_limited(at(0), 0), at(15 * 60));
        assert_eq!(gate.claude_rate_limited(at(0), 0), at(30 * 60));
        assert_eq!(gate.claude_rate_limited(at(0), 0), at(60 * 60));
        assert_eq!(gate.claude_rate_limited(at(0), 0), at(60 * 60));
        // Retry-After: 0 changes nothing; a long one is capped at the hour.
        assert_eq!(gate.claude_rate_limited(at(0), 7200), at(60 * 60));
        gate.succeeded();
        assert_eq!(gate.claude_rate_limited(at(0), 0), at(5 * 60));
        // A Retry-After above the floor wins below the cap.
        gate.succeeded();
        assert_eq!(gate.claude_rate_limited(at(0), 600), at(600));
    }
}
