//! The two kinds of push subscription, and whether the way to a
//! subscription's device is open right now.
//!
//! A push only goes where the device could open what it is told about:
//!
//! - a Web Push subscription (a relay Shell's browser) while relay access is
//!   on, as before;
//! - a native subscription while one of its phone's ways in is open: relay
//!   access for the phone's relay devices, direct access (this computer's web
//!   service listening) for its direct-access devices. A phone reached only
//!   directly needs no relay, and no relay identity either.
//!
//! A phone is its device group (`web::device_groups`) or the device alone,
//! and no push goes to it while a relay tunnel of any of its relay devices
//! says the page is visible. A direct-access page has no tunnel to say so:
//! the app itself holds back a push for the computer it is showing.

use std::sync::{Arc, Weak};

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;

use super::gateway::GatewayTransport;
use super::sender::{HttpTransport, PushTransport};
use super::{wants, PushKind};
use crate::db::entities::{native_push_subscription, relay_push_subscription};
use crate::db::error::DbError;
use crate::db::service::push_service::{self, Phone, PhoneBook, PushDevice};
use crate::db::service::relay_service;
use crate::relay::runtime::RelayRuntime;

/// One subscription pushes may go to.
#[derive(Debug, Clone, PartialEq)]
pub enum Subscription {
    /// A relay Shell's browser (Web Push).
    Web(relay_push_subscription::Model),
    /// The Codeg app on a phone, through Codeg's push gateway.
    Native(native_push_subscription::Model),
}

/// A subscription's identity for the send gaps and the test push: a Web Push
/// subscription by its relay device (one each), a native one by its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SubKey {
    Web(i32),
    Native(i32),
}

impl Subscription {
    pub fn key(&self) -> SubKey {
        match self {
            Self::Web(row) => SubKey::Web(row.device_id),
            Self::Native(row) => SubKey::Native(row.id),
        }
    }

    pub fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }

    /// The device that made it; `None` only for a native row breaking the
    /// table's CHECK.
    pub fn device(&self) -> Option<PushDevice> {
        match self {
            Self::Web(row) => Some(PushDevice::Relay(row.device_id)),
            Self::Native(row) => push_service::device_of(row),
        }
    }

    /// The stored JSON array of the events to push.
    pub fn events(&self) -> &str {
        match self {
            Self::Web(row) => &row.events,
            Self::Native(row) => &row.events,
        }
    }

    pub fn hide_content(&self) -> bool {
        match self {
            Self::Web(row) => row.hide_content,
            Self::Native(row) => row.hide_content,
        }
    }

    pub fn expired(&self) -> bool {
        match self {
            Self::Web(row) => row.expired_at.is_some(),
            Self::Native(row) => row.expired_at.is_some(),
        }
    }

    /// When it was made (last replaced): a push decided for it goes to
    /// nothing made since.
    pub fn created_at(&self) -> DateTime<Utc> {
        match self {
            Self::Web(row) => row.created_at,
            Self::Native(row) => row.created_at,
        }
    }

    /// Base64url of the subscriber's P-256 key and auth secret.
    pub fn keys(&self) -> (&str, &str) {
        match self {
            Self::Web(row) => (&row.p256dh, &row.auth),
            Self::Native(row) => (&row.p256dh, &row.auth),
        }
    }

    /// Whether `other` is this very subscription, not one made since.
    fn same_as(&self, other: &Subscription) -> bool {
        match (self, other) {
            (Self::Web(a), Self::Web(b)) => {
                a.device_id == b.device_id && a.created_at == b.created_at
            }
            (Self::Native(a), Self::Native(b)) => a.id == b.id && a.created_at == b.created_at,
            _ => false,
        }
    }
}

/// What the process says about the ways in, right now.
pub trait Ways: Send + Sync {
    /// The notifier goes on (the relay runtime it was started by is there).
    fn alive(&self) -> bool {
        true
    }
    /// Some relay is switched on (SpaceRing or a self-hosted one).
    fn relay_on(&self) -> bool;
    /// Direct access is listening: the desktop's web service runs, or this
    /// is codeg-server.
    fn direct_on(&self) -> bool;
    /// A proven ready tunnel of this relay device says its page is visible.
    fn relay_device_visible(&self, device_id: i32) -> bool;
    /// This Host's relay identity, if it has one yet.
    fn host_id(&self) -> Option<String>;
    /// This Host's page on SpaceRing (`RelayRuntime::page_origin`).
    fn page_origin(&self) -> Option<String>;
}

/// The process's own ways in: the relay runtime's state and the web
/// service's listener.
struct LiveWays {
    runtime: Weak<RelayRuntime>,
}

impl Ways for LiveWays {
    fn alive(&self) -> bool {
        self.runtime.strong_count() > 0
    }

    fn relay_on(&self) -> bool {
        self.runtime
            .upgrade()
            .is_some_and(|runtime| runtime.relay_enabled())
    }

    fn direct_on(&self) -> bool {
        crate::web::runtime::shared_web_runtime()
            .is_some_and(|web| crate::web::direct_access_info(&web.state).is_some())
    }

    fn relay_device_visible(&self, device_id: i32) -> bool {
        self.runtime
            .upgrade()
            .is_some_and(|runtime| runtime.device_visible(device_id))
    }

    fn host_id(&self) -> Option<String> {
        self.runtime.upgrade()?.host_id()
    }

    fn page_origin(&self) -> Option<String> {
        self.runtime.upgrade()?.page_origin()
    }
}

/// Which ways in are open at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenWays {
    pub relay: bool,
    pub direct: bool,
}

impl OpenWays {
    pub fn of(ways: &dyn Ways) -> Self {
        Self {
            relay: ways.relay_on(),
            direct: ways.direct_on(),
        }
    }

    pub fn any(self) -> bool {
        self.relay || self.direct
    }
}

/// Whether the way to `subscription`'s device is open: relay access for Web
/// Push; for a native subscription, the way in of any device of its `phone`
/// (`None`: the device is gone). A Web Push subscription has only its relay
/// device's way.
pub fn way_in_open(subscription: &Subscription, phone: Option<&Phone>, open: OpenWays) -> bool {
    match subscription {
        Subscription::Web(_) => open.relay,
        Subscription::Native(_) => phone.is_some_and(|phone| {
            (open.relay && !phone.relay.is_empty()) || (open.direct && !phone.direct.is_empty())
        }),
    }
}

/// Whether the phone of `subscription` is looking at Codeg: a tunnel of any
/// of its relay devices says its page is visible.
pub fn phone_visible(
    subscription: &Subscription,
    phone: Option<&Phone>,
    visible: &dyn Fn(i32) -> bool,
) -> bool {
    match phone {
        Some(phone) => phone.relay.iter().any(|id| visible(*id)),
        None => match subscription {
            Subscription::Web(row) => visible(row.device_id),
            Subscription::Native(_) => false,
        },
    }
}

/// Where pushes go, and what says the way to a device is open: the
/// process's own, or a test's.
#[derive(Clone)]
pub struct PushEnv {
    pub ways: Arc<dyn Ways>,
    /// Posts Web Push to a browser's push service.
    pub web: Arc<dyn PushTransport>,
    /// Posts to Codeg's push gateway.
    pub gateway: Arc<dyn PushTransport>,
}

impl PushEnv {
    /// The notifier's: the relay runtime that started it, the real push
    /// services and gateway.
    pub(crate) fn live(runtime: Weak<RelayRuntime>) -> Self {
        Self {
            ways: Arc::new(LiveWays { runtime }),
            web: Arc::new(HttpTransport),
            gateway: Arc::new(GatewayTransport::live()),
        }
    }

    /// A request handler's: the process's relay runtime, if it runs yet.
    pub(crate) fn current() -> Self {
        let runtime = crate::relay::runtime()
            .map(|runtime| Arc::downgrade(&runtime))
            .unwrap_or_default();
        Self::live(runtime)
    }

    /// The transport for `subscription`'s kind.
    pub fn transport(&self, subscription: &Subscription) -> &dyn PushTransport {
        match subscription {
            Subscription::Web(_) => self.web.as_ref(),
            Subscription::Native(_) => self.gateway.as_ref(),
        }
    }
}

/// Every subscription pushes may go to (not expired), both kinds, and every
/// device's phone, read at once.
pub(crate) struct Snapshot {
    pub subscriptions: Vec<Subscription>,
    phones: PhoneBook,
}

impl Snapshot {
    pub async fn read(db: &DatabaseConnection) -> Result<Self, DbError> {
        let web = relay_service::list_push_subscriptions(db).await?;
        let native = push_service::list_subscriptions(db).await?;
        let phones = push_service::phone_book(db).await?;
        Ok(Self {
            subscriptions: web
                .into_iter()
                .map(Subscription::Web)
                .chain(native.into_iter().map(Subscription::Native))
                .collect(),
            phones,
        })
    }

    #[cfg(test)]
    pub fn of(subscriptions: Vec<Subscription>, phones: PhoneBook) -> Self {
        Self {
            subscriptions,
            phones,
        }
    }

    fn phone(&self, subscription: &Subscription) -> Option<Phone> {
        self.phones.phone_of(subscription.device()?)
    }

    /// Whether a push of `kind` goes to `subscription` now: not expired, one
    /// of its events, the way to its phone open, and its phone not looking
    /// at Codeg.
    pub fn takes(
        &self,
        subscription: &Subscription,
        kind: PushKind,
        open: OpenWays,
        visible: &dyn Fn(i32) -> bool,
    ) -> bool {
        let phone = self.phone(subscription);
        !subscription.expired()
            && wants(subscription.events(), kind)
            && way_in_open(subscription, phone.as_ref(), open)
            && !phone_visible(subscription, phone.as_ref(), visible)
    }

    /// `held` as it stands now: `None` once replaced or removed.
    pub fn current(&self, held: &Subscription) -> Option<&Subscription> {
        self.subscriptions.iter().find(|sub| sub.same_as(held))
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at() -> DateTime<Utc> {
        Utc.timestamp_opt(1_765_000_000, 0).unwrap()
    }

    fn web(device_id: i32) -> Subscription {
        Subscription::Web(relay_push_subscription::Model {
            id: device_id,
            device_id,
            endpoint: "https://fcm.googleapis.com/fcm/send/x".into(),
            p256dh: "p".into(),
            auth: "a".into(),
            events: r#"["turn_complete","permission_request"]"#.into(),
            hide_content: false,
            created_at: at(),
            last_ok_at: None,
            last_error: None,
            last_error_at: None,
            expired_at: None,
        })
    }

    fn native(id: i32, device: PushDevice) -> Subscription {
        let (relay_device_id, direct_device_id) = match device {
            PushDevice::Relay(id) => (Some(id), None),
            PushDevice::Direct(id) => (None, Some(id)),
        };
        Subscription::Native(native_push_subscription::Model {
            id,
            relay_device_id,
            direct_device_id,
            platform: "apns".into(),
            handle: "h1.x".into(),
            p256dh: "p".into(),
            auth: "a".into(),
            events: r#"["turn_complete","permission_request"]"#.into(),
            hide_content: false,
            created_at: at(),
            last_ok_at: None,
            last_error: None,
            last_error_at: None,
            expired_at: None,
        })
    }

    const RELAY_ONLY: OpenWays = OpenWays {
        relay: true,
        direct: false,
    };
    const DIRECT_ONLY: OpenWays = OpenWays {
        relay: false,
        direct: true,
    };
    const NONE: OpenWays = OpenWays {
        relay: false,
        direct: false,
    };

    fn nobody(_: i32) -> bool {
        false
    }

    /// Relay devices 1 (phone "g", with direct device 10) and 2 (alone);
    /// direct devices 10 (phone "g") and 11 (alone).
    fn phones() -> PhoneBook {
        PhoneBook::with(&[(1, Some("g")), (2, None)], &[(10, Some("g")), (11, None)])
    }

    #[test]
    fn each_kind_goes_its_own_way() {
        let snapshot = Snapshot::of(vec![], phones());
        let direct_alone = native(1, PushDevice::Direct(11));
        let relay_alone = native(2, PushDevice::Relay(2));
        let grouped = native(3, PushDevice::Direct(10));
        let browser = web(2);
        let kind = PushKind::TurnComplete;

        // Direct access only: the phones reached directly, nothing else.
        assert!(snapshot.takes(&direct_alone, kind, DIRECT_ONLY, &nobody));
        assert!(snapshot.takes(&grouped, kind, DIRECT_ONLY, &nobody));
        assert!(!snapshot.takes(&relay_alone, kind, DIRECT_ONLY, &nobody));
        assert!(!snapshot.takes(&browser, kind, DIRECT_ONLY, &nobody));

        // Relay access only: the relay devices' phones and Web Push.
        assert!(!snapshot.takes(&direct_alone, kind, RELAY_ONLY, &nobody));
        assert!(snapshot.takes(&grouped, kind, RELAY_ONLY, &nobody));
        assert!(snapshot.takes(&relay_alone, kind, RELAY_ONLY, &nobody));
        assert!(snapshot.takes(&browser, kind, RELAY_ONLY, &nobody));

        for sub in [&direct_alone, &relay_alone, &grouped, &browser] {
            assert!(!snapshot.takes(sub, kind, NONE, &nobody));
        }
        // A device gone meanwhile: no way to it.
        let gone = native(4, PushDevice::Direct(99));
        assert!(!snapshot.takes(&gone, kind, DIRECT_ONLY, &nobody));
    }

    #[test]
    fn a_visible_page_on_any_way_in_of_the_phone_holds_its_push() {
        let snapshot = Snapshot::of(vec![], phones());
        let visible = |id: i32| id == 1;
        let both = OpenWays {
            relay: true,
            direct: true,
        };
        let kind = PushKind::PermissionRequest;
        // The phone's relay device shows Codeg: its direct device's
        // subscription waits too.
        assert!(!snapshot.takes(&native(1, PushDevice::Direct(10)), kind, both, &visible));
        assert!(!snapshot.takes(&web(1), kind, both, &visible));
        // Another phone does not.
        assert!(snapshot.takes(&native(2, PushDevice::Direct(11)), kind, both, &visible));
        assert!(snapshot.takes(&web(2), kind, both, &visible));
    }

    #[test]
    fn expired_or_unwanted_takes_nothing() {
        let snapshot = Snapshot::of(vec![], phones());
        let mut expired = native(1, PushDevice::Direct(11));
        if let Subscription::Native(row) = &mut expired {
            row.expired_at = Some(at());
        }
        assert!(!snapshot.takes(&expired, PushKind::TurnComplete, DIRECT_ONLY, &nobody));
        let fresh = native(2, PushDevice::Direct(11));
        assert!(!snapshot.takes(&fresh, PushKind::Error, DIRECT_ONLY, &nobody));
    }

    #[test]
    fn a_held_push_finds_only_its_own_subscription() {
        let mut replaced = native(1, PushDevice::Direct(11));
        if let Subscription::Native(row) = &mut replaced {
            row.created_at = at() + chrono::Duration::seconds(1);
        }
        let snapshot = Snapshot::of(vec![replaced, web(2)], phones());
        assert!(snapshot
            .current(&native(1, PushDevice::Direct(11)))
            .is_none());
        assert!(snapshot.current(&web(2)).is_some());
        assert!(snapshot.current(&native(2, PushDevice::Relay(2))).is_none());
        assert_eq!(web(2).key(), SubKey::Web(2));
        assert_eq!(native(7, PushDevice::Relay(2)).key(), SubKey::Native(7));
    }
}
