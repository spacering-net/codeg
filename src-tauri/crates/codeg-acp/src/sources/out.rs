//! What stops a source beside its usage figures: a service that is down, an
//! account without balance. Kept while Codeg runs, so that a pick passes such
//! a source over instead of trying it again; work nobody watches tries an
//! account without balance once more after a while ([`is_due`]). A usage limit
//! is `usage_limits`', a login or a key that was refused is `readiness`'.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use codeg_protocol::agent::{AgentInstanceId, LastRoute, OutReason};

use super::route;
use crate::db::service::agent_instance_service;
use crate::db::AppDatabase;
use crate::models::model_provider::host_of;
use crate::web::event_bridge::EventEmitter;

/// How long a service that failed is passed over.
const SERVICE_PAUSE_MINUTES: i64 = 10;
/// How long after it failed an account without balance is due again.
const UNPAID_PAUSE_MINUTES: i64 = 60;

/// Why a source can't be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    pub reason: OutReason,
    /// When it is expected back, when that is known.
    pub until: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct Marks {
    /// Services by [`service_of`], and until when each is passed over.
    services: HashMap<String, DateTime<Utc>>,
    /// Services whose pause somebody waits out ([`wait_out`]).
    waited_out: HashSet<String>,
    /// Accounts by [`account_of`], and when each failed last because nothing is
    /// left of it.
    unpaid: HashMap<String, DateTime<Utc>>,
}

static MARKS: LazyLock<Mutex<Marks>> = LazyLock::new(Mutex::default);

/// The service a source talks to: every source on it is down with it, so
/// another login of the same vendor doesn't help.
fn service_of(id: &AgentInstanceId, route: Option<&LastRoute>) -> String {
    if let Some(url) = route.and_then(|route| route.base_url.as_deref()) {
        return host_of(url).unwrap_or_else(|| url.trim_end_matches('/').to_owned());
    }
    let provider = route.and_then(|route| route.provider.as_deref());
    format!("{}/{}", id.kind().as_wire(), provider.unwrap_or_default())
}

/// The account that pays: a key wherever it is used, a login by its source.
fn account_of(id: &AgentInstanceId, route: Option<&LastRoute>) -> String {
    match route.and_then(|route| route.credential.as_deref()) {
        Some(credential) => credential.to_owned(),
        None => id.to_string(),
    }
}

impl Marks {
    fn mark(
        &mut self,
        id: &AgentInstanceId,
        route: Option<&LastRoute>,
        reason: OutReason,
        now: DateTime<Utc>,
    ) {
        match reason {
            OutReason::ServiceDown => {
                let until = now + Duration::minutes(SERVICE_PAUSE_MINUTES);
                self.services.insert(service_of(id, route), until);
            }
            OutReason::NoBalance => {
                self.unpaid.insert(account_of(id, route), now);
            }
            _ => {}
        }
    }

    fn wait_out(&mut self, id: &AgentInstanceId, route: Option<&LastRoute>) -> bool {
        self.waited_out.insert(service_of(id, route))
    }

    fn pause(
        &mut self,
        id: &AgentInstanceId,
        route: Option<&LastRoute>,
        now: DateTime<Utc>,
    ) -> Pause {
        let service = service_of(id, route);
        let until = self.services.get(&service).copied();
        if let Some(left) = until.and_then(|until| (until - now).to_std().ok()) {
            if !left.is_zero() {
                return Pause::Lasts(left);
            }
        }
        self.waited_out.remove(&service);
        match self.services.remove(&service) {
            Some(_) => Pause::Over,
            None => Pause::Cleared,
        }
    }

    fn clear(&mut self, id: &AgentInstanceId, route: Option<&LastRoute>) -> bool {
        let service = self.services.remove(&service_of(id, route)).is_some();
        let account = self.unpaid.remove(&account_of(id, route)).is_some();
        service || account
    }

    fn find(
        &mut self,
        id: &AgentInstanceId,
        route: Option<&LastRoute>,
        topped_up: impl FnOnce(DateTime<Utc>) -> bool,
        now: DateTime<Utc>,
    ) -> Option<Out> {
        let account = account_of(id, route);
        if let Some(since) = self.unpaid.get(&account) {
            if !topped_up(*since) {
                return Some(Out {
                    reason: OutReason::NoBalance,
                    until: None,
                });
            }
            self.unpaid.remove(&account);
        }
        let until = *self.services.get(&service_of(id, route))?;
        (until > now).then_some(Out {
            reason: OutReason::ServiceDown,
            until: Some(until),
        })
    }

    fn is_due(&self, id: &AgentInstanceId, route: Option<&LastRoute>, now: DateTime<Utc>) -> bool {
        self.unpaid
            .get(&account_of(id, route))
            .is_some_and(|failed| *failed + Duration::minutes(UNPAID_PAUSE_MINUTES) <= now)
    }
}

/// A turn on `id` ended on `reason`; only a service that is down and an
/// account without balance are kept here.
pub fn mark(id: &AgentInstanceId, route: Option<&LastRoute>, reason: OutReason) {
    lock().mark(id, route, reason, Utc::now());
}

/// How it stands with the pause of a service, for who waits it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pause {
    /// It is passed over that much longer, unless something changes.
    Lasts(std::time::Duration),
    /// The time is up.
    Over,
    /// It is known to work again.
    Cleared,
}

/// Whether the caller is to wait out the pause of `id`'s service: nobody does
/// yet. They ask with [`pause`] until it no longer lasts.
pub(super) fn wait_out(id: &AgentInstanceId, route: Option<&LastRoute>) -> bool {
    lock().wait_out(id, route)
}

/// See [`wait_out`].
pub(super) fn pause(id: &AgentInstanceId, route: Option<&LastRoute>) -> Pause {
    lock().pause(id, route, Utc::now())
}

/// Tell the lists that show what is kept against `id`, which leads to `route`,
/// or that it is over: its own agent's, and those with a source on the same
/// service or account.
pub(super) async fn announce(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    id: &AgentInstanceId,
    route: Option<&LastRoute>,
) {
    super::announce(emitter, id.kind());
    // Without either it is known by the agent's name.
    if route.is_none_or(|route| route.base_url.is_none() && route.credential.is_none()) {
        return;
    }
    let rows = match agent_instance_service::list_rows(&db.conn, None, false).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::sources::out", %id, %error,
                "the other agents on its service were not looked for");
            return;
        }
    };
    let (service, account) = (service_of(id, route), account_of(id, route));
    let mut told = vec![id.kind()];
    for row in rows.iter().filter(|row| row.enabled) {
        let Ok(other) = agent_instance_service::id_of(row) else {
            continue;
        };
        if told.contains(&other.kind()) {
            continue;
        }
        let route = route::route_of(db, data_dir, &other).await;
        let route = route.as_ref();
        if service_of(&other, route) == service || account_of(&other, route) == account {
            super::announce(emitter, other.kind());
            told.push(other.kind());
        }
    }
}

/// Have the time be up that the service of `id` is passed over.
#[cfg(test)]
pub(super) fn end_pause(id: &AgentInstanceId, route: Option<&LastRoute>) {
    lock().services.insert(service_of(id, route), Utc::now());
}

/// A turn on `id` went through, or the user says it can be used again. Whether
/// anything was kept against it.
pub fn clear(id: &AgentInstanceId, route: Option<&LastRoute>) -> bool {
    lock().clear(id, route)
}

/// Whether anything is kept here at all.
pub fn any() -> bool {
    let marks = lock();
    !marks.services.is_empty() || !marks.unpaid.is_empty()
}

/// Whether `id` is out for one of these reasons. `topped_up`: whether there is
/// money again, by what was read after the time given.
pub fn find(
    id: &AgentInstanceId,
    route: Option<&LastRoute>,
    topped_up: impl FnOnce(DateTime<Utc>) -> bool,
) -> Option<Out> {
    lock().find(id, route, topped_up, Utc::now())
}

/// Whether `id`, whose account has no balance, may be tried again by work that
/// nobody watches: nobody is there to say that it was topped up. Each failure
/// puts that off again.
pub fn is_due(id: &AgentInstanceId, route: Option<&LastRoute>) -> bool {
    lock().is_due(id, route, Utc::now())
}

fn lock() -> std::sync::MutexGuard<'static, Marks> {
    MARKS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().unwrap()
    }

    fn at(base_url: Option<&str>, credential: Option<&str>) -> LastRoute {
        LastRoute {
            base_url: base_url.map(str::to_owned),
            credential: credential.map(str::to_owned),
            ..LastRoute::default()
        }
    }

    fn find(
        marks: &mut Marks,
        id: &AgentInstanceId,
        route: Option<&LastRoute>,
        now: DateTime<Utc>,
    ) -> Option<Out> {
        marks.find(id, route, |_| false, now)
    }

    #[test]
    fn a_service_that_is_down_takes_every_source_on_it_along() {
        let mut marks = Marks::default();
        let now = Utc::now();
        let official = at(None, None);
        marks.mark(
            &id("claude_code"),
            Some(&official),
            OutReason::ServiceDown,
            now,
        );
        let out = find(&mut marks, &id("claude_code@work"), Some(&official), now);
        assert_eq!(out.map(|out| out.reason), Some(OutReason::ServiceDown));
        // Another vendor's login and another address go on.
        assert_eq!(find(&mut marks, &id("codex"), Some(&official), now), None);
        let elsewhere = at(Some("https://open.bigmodel.cn/api/anthropic"), Some("k1"));
        assert_eq!(
            find(&mut marks, &id("claude_code@zhipu"), Some(&elsewhere), now),
            None
        );
        let later = now + Duration::minutes(SERVICE_PAUSE_MINUTES);
        assert_eq!(
            find(&mut marks, &id("claude_code@work"), Some(&official), later),
            None
        );
    }

    #[test]
    fn one_waits_out_a_pause_however_often_the_service_fails_again() {
        let mut marks = Marks::default();
        let (one, other) = (id("codex@one"), id("codex@other"));
        let (now, pause) = (Utc::now(), Duration::minutes(SERVICE_PAUSE_MINUTES));
        marks.mark(&one, None, OutReason::ServiceDown, now);
        assert!(marks.wait_out(&one, None));
        // It fails again meanwhile, and once more after it was tried by hand.
        let later = now + pause / 2;
        for cleared in [false, true] {
            if cleared {
                assert!(marks.clear(&one, None));
            }
            marks.mark(&one, None, OutReason::ServiceDown, later);
            assert!(!marks.wait_out(&other, None), "{cleared}");
        }
        let left = (pause / 2).to_std().unwrap();
        assert_eq!(marks.pause(&one, None, now + pause), Pause::Lasts(left));
        assert_eq!(marks.pause(&one, None, later + pause), Pause::Over);
        // The next failure is waited out by whoever hears of it, up to where
        // the service works again.
        marks.mark(&one, None, OutReason::ServiceDown, later + pause);
        assert!(marks.wait_out(&other, None));
        assert!(marks.clear(&one, None));
        assert_eq!(marks.pause(&other, None, later + pause), Pause::Cleared);
        assert!(marks.wait_out(&one, None));
    }

    #[test]
    fn one_service_serves_several_kinds_at_different_paths() {
        let mut marks = Marks::default();
        let now = Utc::now();
        marks.mark(
            &id("claude_code@glm"),
            Some(&at(Some("https://open.bigmodel.cn/api/anthropic"), None)),
            OutReason::ServiceDown,
            now,
        );
        let codex = at(Some("https://open.bigmodel.cn/api/coding/paas/v4/"), None);
        assert!(find(&mut marks, &id("codex@glm"), Some(&codex), now).is_some());
        assert!(marks.clear(&id("codex@glm"), Some(&codex)));
        assert_eq!(find(&mut marks, &id("codex@glm"), Some(&codex), now), None);
        assert!(!marks.clear(&id("codex@glm"), Some(&codex)), "nothing is left");
    }

    #[test]
    fn an_empty_balance_is_due_again_an_hour_after_the_last_failure() {
        let mut marks = Marks::default();
        let (one, now) = (id("codex@one"), Utc::now());
        let hour = Duration::minutes(UNPAID_PAUSE_MINUTES);
        assert!(!marks.is_due(&one, None, now), "it has balance");
        marks.mark(&one, None, OutReason::NoBalance, now);
        assert!(!marks.is_due(&one, None, now + hour - Duration::seconds(1)));
        assert!(marks.is_due(&one, None, now + hour));
        // It stays out for everyone else, and a failed try begins the next hour.
        assert!(find(&mut marks, &one, None, now + hour).is_some());
        marks.mark(&one, None, OutReason::NoBalance, now + hour);
        assert!(!marks.is_due(&one, None, now + hour));
        assert!(marks.is_due(&one, None, now + hour + hour));
    }

    #[test]
    fn an_empty_balance_holds_for_its_key_until_it_is_cleared() {
        let mut marks = Marks::default();
        let now = Utc::now();
        let paid_with = |key| at(Some("https://api.example.com"), Some(key));
        marks.mark(
            &id("codex@one"),
            Some(&paid_with("k1")),
            OutReason::NoBalance,
            now,
        );
        let much_later = now + Duration::days(3);
        let out = find(&mut marks, &id("claude_code@one"), Some(&paid_with("k1")), much_later);
        assert_eq!(
            out,
            Some(Out {
                reason: OutReason::NoBalance,
                until: None
            })
        );
        assert_eq!(find(&mut marks, &id("codex@two"), Some(&paid_with("k2")), now), None);
        // Money again, by a read after it ran out.
        let (one, route) = (id("codex@one"), paid_with("k1"));
        assert!(marks.find(&one, Some(&route), |since| since > now, now).is_some());
        assert_eq!(marks.find(&one, Some(&route), |since| since == now, now), None);
        assert_eq!(find(&mut marks, &one, Some(&route), now), None);
        marks.mark(&one, Some(&route), OutReason::NoBalance, now);
        marks.clear(&one, Some(&route));
        assert_eq!(find(&mut marks, &id("codex@one"), Some(&paid_with("k1")), now), None);
        // Nothing else is kept here.
        marks.mark(&id("codex@one"), None, OutReason::UsageLimit, now);
        assert_eq!(find(&mut marks, &id("codex@one"), None, now), None);
    }
}
