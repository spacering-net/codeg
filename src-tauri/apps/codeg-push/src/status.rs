//! What `/status` reports: whether APNs and FCM accept our credentials
//! (design §3.6). Monitoring alerts on its 503.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;

/// The last good and bad word on one platform's credentials.
#[derive(Default)]
pub(crate) struct AuthHealth {
    state: Mutex<HealthState>,
}

#[derive(Default, Clone, Copy)]
struct HealthState {
    last_ok: Option<Instant>,
    last_failure: Option<Instant>,
    /// What failed last (an upstream reason code or our own label).
    last_error: Option<&'static str>,
}

/// One platform in `/status`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformStatus {
    pub configured: bool,
    /// The last word on the credentials: `ok`, `failed`, `unknown` (nothing
    /// tried yet) or `disabled` (not configured).
    pub auth: &'static str,
    /// Every attempt of the last five minutes was refused (at least one was
    /// made): `/status` answers 503.
    pub failing: bool,
    pub last_ok_seconds_ago: Option<u64>,
    pub last_failure_seconds_ago: Option<u64>,
    pub last_error: Option<&'static str>,
}

impl PlatformStatus {
    pub(crate) fn disabled() -> PlatformStatus {
        PlatformStatus {
            configured: false,
            auth: "disabled",
            failing: false,
            last_ok_seconds_ago: None,
            last_failure_seconds_ago: None,
            last_error: None,
        }
    }
}

/// `GET /status`.
#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    /// `ok`, or `failing` when a platform is (the answer is then 503).
    pub status: &'static str,
    pub version: &'static str,
    pub apns: PlatformStatus,
    pub fcm: PlatformStatus,
}

impl AuthHealth {
    fn state(&self) -> std::sync::MutexGuard<'_, HealthState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn ok(&self, now: Instant) {
        self.state().last_ok = Some(now);
    }

    pub fn failed(&self, now: Instant, what: &'static str) {
        let mut state = self.state();
        state.last_failure = Some(now);
        state.last_error = Some(what);
    }

    pub fn report(&self, now: Instant, window: Duration) -> PlatformStatus {
        let state = *self.state();
        let within =
            |at: Option<Instant>| at.is_some_and(|at| now.saturating_duration_since(at) <= window);
        let auth = match (state.last_ok, state.last_failure) {
            (None, None) => "unknown",
            (Some(_), None) => "ok",
            (None, Some(_)) => "failed",
            (Some(ok), Some(failure)) if ok >= failure => "ok",
            (Some(_), Some(_)) => "failed",
        };
        let ago = |at: Option<Instant>| at.map(|at| now.saturating_duration_since(at).as_secs());
        PlatformStatus {
            configured: true,
            auth,
            failing: within(state.last_failure) && !within(state.last_ok),
            last_ok_seconds_ago: ago(state.last_ok),
            last_failure_seconds_ago: ago(state.last_failure),
            last_error: state.last_error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(300);

    #[test]
    fn failing_only_when_every_recent_attempt_failed() {
        let health = AuthHealth::default();
        let start = Instant::now();
        let report = health.report(start, WINDOW);
        assert_eq!((report.auth, report.failing), ("unknown", false));

        health.ok(start);
        assert_eq!(health.report(start, WINDOW).auth, "ok");

        // A failure after a success within the window: the last word is a
        // failure, but not every recent attempt failed.
        let t1 = start + Duration::from_secs(60);
        health.failed(t1, "InvalidProviderToken");
        let report = health.report(t1, WINDOW);
        assert_eq!((report.auth, report.failing), ("failed", false));
        assert_eq!(report.last_error, Some("InvalidProviderToken"));

        // Five minutes after the last success, failures alone remain.
        let t2 = start + Duration::from_secs(301);
        health.failed(t2, "InvalidProviderToken");
        let report = health.report(t2, WINDOW);
        assert!(report.failing);
        assert_eq!(report.last_ok_seconds_ago, Some(301));
        assert_eq!(report.last_failure_seconds_ago, Some(0));

        // A success recovers at once.
        let t3 = t2 + Duration::from_secs(1);
        health.ok(t3);
        let report = health.report(t3, WINDOW);
        assert_eq!((report.auth, report.failing), ("ok", false));

        // Failures older than the window no longer alert, but the last
        // word stays a failure.
        let quiet = AuthHealth::default();
        quiet.failed(start, "oauth_refused");
        assert!(quiet.report(start, WINDOW).failing);
        let later = quiet.report(start + Duration::from_secs(400), WINDOW);
        assert_eq!((later.auth, later.failing), ("failed", false));
    }
}
