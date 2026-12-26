//! Push to the devices of the Codeg app and of the relay Shell: this Host
//! posts an encrypted message for each device that subscribed, so a phone
//! hears about a finished turn or a waiting permission request while the
//! page is closed. Two kinds of subscription ([`Subscription`]):
//!
//! - Web Push: a relay Shell's browser subscribed (`relay_push_subscription`);
//!   the message goes straight to the browser's push service.
//! - Native: the Codeg mobile app subscribed (`native_push_subscription`),
//!   through a relay or directly; the message goes to Codeg's push gateway
//!   ([`gateway`]), which hands it to APNs or FCM.
//!
//! - [`vapid`] — this Host's VAPID key and the request token.
//! - [`ece`] — RFC 8291 message encryption; the push service and the gateway
//!   carry only ciphertext.
//! - [`subscription`] — what a device may subscribe with.
//! - [`sender`] — posting, retries, recording the outcome.
//! - [`gateway`] — posting to Codeg's push gateway.
//! - [`ways`] — the two kinds of subscription and whether the way to the
//!   device is open.
//! - `notifier` — the `PushNotifier`: agent events off the ACP bus and the
//!   conversations that stop and ask what to go on with, gated by the way to
//!   each device being open, the kind of conversation, page visibility and the
//!   send gaps.
//!
//! Web Push is managed only by requests that came through a relay tunnel
//! (`web::handlers::push`); the Codeg app's devices, relay or direct-access,
//! manage a native subscription.

pub mod ece;
pub mod gateway;
mod notifier;
pub mod sender;
pub mod subscription;
pub mod vapid;
pub mod ways;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use codeg_acp::sources::stops;
use codeg_protocol::agent::OutReason;
use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::db::entities::{native_push_subscription, relay_push_subscription};
use crate::db::service::relay_service;
use crate::relay::runtime::RelayRuntime;
pub use ways::{PushEnv, SubKey, Subscription};

/// Longest payload, in bytes, before encryption.
pub const PAYLOAD_MAX_BYTES: usize = 1024;
/// A title longer than this many characters is cut.
const TITLE_MAX_CHARS: usize = 120;
const AGENT_MAX_CHARS: usize = 64;
const SOURCE_MAX_CHARS: usize = 64;
/// One test push per subscription in this window.
pub const TEST_GAP: Duration = Duration::from_secs(10);
/// `sub` of the request token when no relay in use has an `https` origin
/// (RFC 8292 §2.1: a `mailto:` or `https:` contact; some push services
/// refuse a token without one): Codeg's own site, the software's contact
/// rather than a relay operator's.
const FALLBACK_SUBJECT: &str = "https://codeg.app";

/// What a push is about. The names are the Codeg page's notification events
/// (`NOTIFY_EVENT_IDS`), plus `test`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PushKind {
    TurnComplete,
    PermissionRequest,
    QuestionRequest,
    Error,
    Test,
}

impl PushKind {
    /// The kinds a device can subscribe to, in the order a fresh
    /// subscription lists them.
    pub const EVENTS: [PushKind; 4] = [
        PushKind::TurnComplete,
        PushKind::PermissionRequest,
        PushKind::QuestionRequest,
        PushKind::Error,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TurnComplete => "turn_complete",
            Self::PermissionRequest => "permission_request",
            Self::QuestionRequest => "question_request",
            Self::Error => "error",
            Self::Test => "test",
        }
    }

    /// A subscribable event by name (`test` is not one).
    pub fn from_event_name(name: &str) -> Option<Self> {
        Self::EVENTS.into_iter().find(|kind| kind.as_str() == name)
    }

    /// Someone is being waited on: always pushed, ahead of the rest, and
    /// kept by the push service only an hour.
    pub fn urgent(self) -> bool {
        matches!(self, Self::PermissionRequest | Self::QuestionRequest)
    }

    /// Delivered at once (`Urgency: high`, which APNs and FCM deliver
    /// without holding it back to save power): someone is being waited on,
    /// the turn they were waiting for has ended, or they just asked for a
    /// test. An error is routine.
    pub fn immediate(self) -> bool {
        self.urgent() || matches!(self, Self::TurnComplete | Self::Test)
    }
}

/// Whether a subscription's stored `events` (a JSON array) include `kind`.
pub(crate) fn wants(events_json: &str, kind: PushKind) -> bool {
    serde_json::from_str::<Vec<String>>(events_json)
        .is_ok_and(|events| events.iter().any(|name| name == kind.as_str()))
}

/// The request token's `sub`: the origin of the relay the pages come from.
/// SpaceRing's page origin (`page_origin`) only while SpaceRing is on;
/// otherwise the first enabled self-hosted relay with an `https` origin, so
/// a Host that only uses its own relay never names SpaceRing to push
/// services.
pub(crate) fn subject_of(
    page_origin: Option<String>,
    srn_enabled: bool,
    own_relays: &[(bool, &str)],
) -> String {
    if let Some(origin) = page_origin.filter(|_| srn_enabled) {
        return origin;
    }
    own_relays
        .iter()
        .filter(|(enabled, _)| *enabled)
        .filter_map(|(_, url)| url::Url::parse(url).ok())
        .find(|url| url.scheme() == "https")
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|| FALLBACK_SUBJECT.to_string())
}

/// [`subject_of`] with the settings read from `db`; `page_origin` is
/// `RelayRuntime::page_origin`.
pub(crate) async fn subject(db: &DatabaseConnection, page_origin: Option<String>) -> String {
    let srn_enabled = relay_service::get_relay_srn_enabled(db)
        .await
        .unwrap_or(false);
    let endpoints = relay_service::list_relay_endpoints(db)
        .await
        .unwrap_or_default();
    let own: Vec<(bool, &str)> = endpoints
        .iter()
        .map(|endpoint| (endpoint.enabled, endpoint.url.as_str()))
        .collect();
    subject_of(page_origin, srn_enabled, &own)
}

/// What a push says about its conversation.
#[derive(Debug, Clone, Default)]
pub struct About {
    pub title: Option<String>,
    pub agent: Option<String>,
    /// Set when what is asked is what a stopped conversation goes on with.
    pub stopped: Option<Stopped>,
}

/// Why a conversation can't go on with what it ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub reason: OutReason,
    /// The name of what it ran on, when it has one.
    pub source: Option<String>,
}

#[derive(Serialize)]
struct Payload<'a> {
    v: u8,
    #[serde(rename = "hostId", skip_serializing_if = "Option::is_none")]
    host_id: Option<&'a str>,
    kind: &'static str,
    #[serde(rename = "conversationId", skip_serializing_if = "Option::is_none")]
    conversation_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<OutReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// Unix seconds (the relay protocol's convention for the Shell).
    at: i64,
}

/// The push payload: `{v:1, hostId?, kind, conversationId?, title?, agent?,
/// reason?, source?, at}` (`at` in Unix seconds), at most
/// [`PAYLOAD_MAX_BYTES`].
/// `hostId` is this Host's relay identity: always there for Web Push; a
/// native push carries it when this Host has one (the app tells the Host by
/// the key that opens the message, so a Host with direct access only, and
/// no relay identity, leaves it out). With `hide_content` the title, the
/// agent and the source stay on this Host; otherwise a title too long to fit
/// is cut.
pub fn build_payload(
    host_id: Option<&str>,
    kind: PushKind,
    conversation_id: Option<i32>,
    about: &About,
    hide_content: bool,
    at: i64,
) -> Vec<u8> {
    let shown = |text: &Option<String>, max: usize| {
        text.as_deref()
            .filter(|_| !hide_content)
            .map(|text| text.trim().chars().take(max).collect::<String>())
            .filter(|text| !text.is_empty())
    };
    let mut payload = Payload {
        v: 1,
        host_id,
        kind: kind.as_str(),
        conversation_id,
        title: shown(&about.title, TITLE_MAX_CHARS),
        agent: shown(&about.agent, AGENT_MAX_CHARS),
        reason: about.stopped.as_ref().map(|stopped| stopped.reason),
        source: about
            .stopped
            .as_ref()
            .and_then(|stopped| shown(&stopped.source, SOURCE_MAX_CHARS)),
        at,
    };
    loop {
        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
        if bytes.len() <= PAYLOAD_MAX_BYTES {
            return bytes;
        }
        // Escaped control characters can make even a short title long:
        // halve it, then drop it, then the agent and the source.
        if let Some(title) = payload.title.take() {
            let keep = title.chars().count() / 2;
            if keep > 0 {
                payload.title = Some(title.chars().take(keep).collect());
            }
        } else if payload.agent.take().is_none() && payload.source.take().is_none() {
            return bytes;
        }
    }
}

/// Which kind of subscription a [`PushStatus`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PushStatusKind {
    /// Web Push (`push_subscribe`); also what a device without a native
    /// subscription is told about.
    Web,
    /// The Codeg app's subscription (`push_native_subscribe`).
    Native,
}

/// `push_get_status` and the other push routes' answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushStatus {
    pub subscribed: bool,
    /// The subscribed events; every event when not subscribed (what a new
    /// subscription would start with).
    pub events: Vec<String>,
    pub hide_content: bool,
    /// Unix ms.
    pub last_ok_at: Option<i64>,
    pub last_error: Option<PushLastError>,
    /// The push service said the subscription is gone or no longer takes
    /// this Host's pushes: subscribe again.
    pub expired: bool,
    pub kind: PushStatusKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushLastError {
    pub message: String,
    /// Unix ms.
    pub at: i64,
}

/// What a status shows of a stored subscription, of either kind.
struct StoredSubscription<'a> {
    events: &'a str,
    hide_content: bool,
    last_ok_at: Option<chrono::DateTime<chrono::Utc>>,
    last_error: Option<&'a String>,
    last_error_at: Option<chrono::DateTime<chrono::Utc>>,
    expired_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl PushStatus {
    /// The status of a Web Push subscription, or of none.
    pub fn of(subscription: Option<&relay_push_subscription::Model>) -> Self {
        Self::stored(
            PushStatusKind::Web,
            subscription.map(|sub| StoredSubscription {
                events: &sub.events,
                hide_content: sub.hide_content,
                last_ok_at: sub.last_ok_at,
                last_error: sub.last_error.as_ref(),
                last_error_at: sub.last_error_at,
                expired_at: sub.expired_at,
            }),
        )
    }

    /// The status of a native subscription.
    pub fn of_native(subscription: &native_push_subscription::Model) -> Self {
        Self::stored(
            PushStatusKind::Native,
            Some(StoredSubscription {
                events: &subscription.events,
                hide_content: subscription.hide_content,
                last_ok_at: subscription.last_ok_at,
                last_error: subscription.last_error.as_ref(),
                last_error_at: subscription.last_error_at,
                expired_at: subscription.expired_at,
            }),
        )
    }

    fn stored(kind: PushStatusKind, subscription: Option<StoredSubscription<'_>>) -> Self {
        let Some(sub) = subscription else {
            return Self {
                subscribed: false,
                events: PushKind::EVENTS
                    .iter()
                    .map(|kind| kind.as_str().to_string())
                    .collect(),
                hide_content: false,
                last_ok_at: None,
                last_error: None,
                expired: false,
                kind,
            };
        };
        Self {
            subscribed: true,
            events: serde_json::from_str(sub.events).unwrap_or_default(),
            hide_content: sub.hide_content,
            last_ok_at: sub.last_ok_at.map(|at| at.timestamp_millis()),
            last_error: sub.last_error.cloned().map(|message| PushLastError {
                message,
                at: sub
                    .last_error_at
                    .map(|at| at.timestamp_millis())
                    .unwrap_or_default(),
            }),
            expired: sub.expired_at.is_some(),
            kind,
        }
    }
}

/// `push_test`'s answer: what the push service said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushTestResult {
    pub ok: bool,
    pub status: Option<u16>,
    pub error: Option<String>,
}

impl From<&sender::Delivery> for PushTestResult {
    fn from(delivery: &sender::Delivery) -> Self {
        Self {
            ok: matches!(delivery, sender::Delivery::Delivered { .. }),
            status: delivery.status(),
            error: delivery.error(),
        }
    }
}

/// When each subscription last had a test push.
#[derive(Debug, Default)]
pub(crate) struct TestGate {
    last: HashMap<SubKey, Instant>,
}

impl TestGate {
    /// Whether `key` may have a test push now; claims it when it may.
    pub(crate) fn claim(&mut self, key: SubKey, now: Instant) -> bool {
        if self
            .last
            .get(&key)
            .is_some_and(|last| now.saturating_duration_since(*last) < TEST_GAP)
        {
            return false;
        }
        self.last
            .retain(|_, last| now.saturating_duration_since(*last) < TEST_GAP);
        self.last.insert(key, now);
        true
    }
}

/// The process's [`TestGate`].
pub(crate) fn claim_test(key: SubKey) -> bool {
    static GATE: OnceLock<Mutex<TestGate>> = OnceLock::new();
    GATE.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .claim(key, Instant::now())
}

/// Starts the `PushNotifier` on the ACP event bus. Returns at once; the
/// notifier stops when `runtime` is gone. It runs whether relay access is on
/// or not: a native subscription made over direct access needs no relay.
pub fn start(runtime: Weak<RelayRuntime>, db: DatabaseConnection) {
    let Some(bus) = runtime
        .upgrade()
        .and_then(|runtime| runtime.acp_event_bus())
    else {
        tracing::warn!("[relay] no ACP event bus: push notifications are off");
        return;
    };
    let events = bus.subscribe();
    let env = PushEnv::live(runtime);
    tokio::spawn(notifier::run(env, db, events, stops::asks()));
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::{json, Value};

    use super::*;

    fn parse(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    fn about(title: &str, agent: &str) -> About {
        About {
            title: Some(title.to_string()),
            agent: Some(agent.to_string()),
            stopped: None,
        }
    }

    #[test]
    fn the_payload_carries_host_kind_and_conversation() {
        let bytes = build_payload(
            Some("h0st"),
            PushKind::PermissionRequest,
            Some(7),
            &about("  Fix the build  ", "Claude Code"),
            false,
            1_765_000_000,
        );
        assert_eq!(
            parse(&bytes),
            json!({"v": 1, "hostId": "h0st", "kind": "permission_request",
                   "conversationId": 7, "title": "Fix the build",
                   "agent": "Claude Code", "at": 1_765_000_000i64})
        );
    }

    #[test]
    fn hidden_content_leaves_title_and_agent_out() {
        let bytes = build_payload(
            Some("h0st"),
            PushKind::TurnComplete,
            Some(7),
            &about("secret plans", "Codex"),
            true,
            1,
        );
        assert_eq!(
            parse(&bytes),
            json!({"v": 1, "hostId": "h0st", "kind": "turn_complete",
                   "conversationId": 7, "at": 1})
        );
        let nothing = About::default();
        let test = build_payload(Some("h0st"), PushKind::Test, None, &nothing, true, 1);
        assert_eq!(
            parse(&test),
            json!({"v": 1, "hostId": "h0st", "kind": "test", "at": 1})
        );
    }

    /// A Host with direct access only has no relay identity: a native push
    /// leaves `hostId` out and is otherwise the same.
    #[test]
    fn a_payload_without_a_relay_identity_has_no_host_id() {
        let bytes = build_payload(
            None,
            PushKind::QuestionRequest,
            Some(7),
            &about("Fix the build", "Codex"),
            false,
            1_765_000_000,
        );
        assert_eq!(
            parse(&bytes),
            json!({"v": 1, "kind": "question_request", "conversationId": 7,
                   "title": "Fix the build", "agent": "Codex", "at": 1_765_000_000i64})
        );
    }

    #[test]
    fn a_stopped_conversation_says_why_and_what_it_ran_on() {
        let stopped = About {
            stopped: Some(Stopped {
                reason: OutReason::UsageLimit,
                source: Some(" Work ".to_string()),
            }),
            ..about("Fix the build", "Codex")
        };
        let payload = |hide| {
            let kind = PushKind::QuestionRequest;
            parse(&build_payload(None, kind, Some(7), &stopped, hide, 1))
        };
        assert_eq!(
            payload(false),
            json!({"v": 1, "kind": "question_request", "conversationId": 7,
                   "title": "Fix the build", "agent": "Codex",
                   "reason": "usage_limit", "source": "Work", "at": 1})
        );
        // Why says nothing of what is worked on or with whom.
        assert_eq!(
            payload(true),
            json!({"v": 1, "kind": "question_request", "conversationId": 7,
                   "reason": "usage_limit", "at": 1})
        );
    }

    #[test]
    fn the_payload_stays_within_a_kibibyte() {
        let host = "a".repeat(52);
        let long = "题".repeat(5_000);
        let bytes = build_payload(
            Some(&host),
            PushKind::Error,
            Some(i32::MAX),
            &about(&long, &long),
            false,
            i64::MAX,
        );
        assert!(bytes.len() <= PAYLOAD_MAX_BYTES, "{}", bytes.len());
        let value = parse(&bytes);
        assert_eq!(
            value["title"].as_str().unwrap().chars().count(),
            TITLE_MAX_CHARS
        );
        assert_eq!(
            value["agent"].as_str().unwrap().chars().count(),
            AGENT_MAX_CHARS
        );

        // Control characters escape to six bytes each.
        let control = "\u{1}".repeat(TITLE_MAX_CHARS);
        let host = "a".repeat(300);
        let bytes = build_payload(
            Some(&host),
            PushKind::Error,
            Some(1),
            &about(&control, "Codex"),
            false,
            1,
        );
        assert!(bytes.len() <= PAYLOAD_MAX_BYTES, "{}", bytes.len());
        let value = parse(&bytes);
        assert_eq!(value["hostId"], json!(host));
        assert_eq!(value["agent"], json!("Codex"));
        assert!(value["title"].as_str().unwrap().chars().count() < TITLE_MAX_CHARS);

        let stopped = About {
            stopped: Some(Stopped {
                reason: OutReason::NoBalance,
                source: Some(control.clone()),
            }),
            ..about(&control, &control)
        };
        let kind = PushKind::QuestionRequest;
        let bytes = build_payload(Some(&host), kind, Some(1), &stopped, false, 1);
        assert!(bytes.len() <= PAYLOAD_MAX_BYTES, "{}", bytes.len());
        assert_eq!(parse(&bytes)["reason"], json!("no_balance"));
    }

    #[test]
    fn kinds_by_name() {
        for kind in PushKind::EVENTS {
            assert_eq!(PushKind::from_event_name(kind.as_str()), Some(kind));
        }
        assert_eq!(PushKind::from_event_name("test"), None);
        assert_eq!(PushKind::from_event_name("work_task"), None);
        assert!(PushKind::PermissionRequest.urgent());
        assert!(PushKind::QuestionRequest.urgent());
        assert!(!PushKind::TurnComplete.urgent());
        assert!(!PushKind::Error.urgent());
        assert!(PushKind::PermissionRequest.immediate());
        assert!(PushKind::QuestionRequest.immediate());
        assert!(PushKind::TurnComplete.immediate());
        assert!(PushKind::Test.immediate());
        assert!(!PushKind::Error.immediate());
        assert!(wants(r#"["error","turn_complete"]"#, PushKind::Error));
        assert!(!wants(r#"["error"]"#, PushKind::TurnComplete));
        assert!(!wants("not json", PushKind::Error));
    }

    #[test]
    fn the_subject_is_the_relay_in_use() {
        let page = || Some("https://h.kr.relay.codeg.app".to_string());
        let own = [
            (false, "https://off.example.com"),
            (true, "http://127.0.0.1:8787"),
            (true, "https://relay.example.com"),
            (true, "https://second.example.com"),
        ];
        assert_eq!(
            subject_of(page(), true, &own),
            "https://h.kr.relay.codeg.app"
        );
        // SpaceRing off: the first enabled self-hosted relay on https.
        assert_eq!(
            subject_of(page(), false, &own),
            "https://relay.example.com"
        );
        assert_eq!(subject_of(None, true, &own), "https://relay.example.com");
        // Nothing on https: never SpaceRing.
        assert_eq!(subject_of(page(), false, &own[..2]), "https://codeg.app");
        assert_eq!(subject_of(None, false, &[]), "https://codeg.app");
        assert!(!FALLBACK_SUBJECT.contains("spacering"));
    }

    #[test]
    fn status_reports_the_subscription() {
        let unsubscribed = PushStatus::of(None);
        assert!(!unsubscribed.subscribed);
        assert_eq!(unsubscribed.events.len(), 4);

        let at = chrono::Utc.timestamp_opt(1_765_000_000, 0).unwrap();
        let model = relay_push_subscription::Model {
            id: 1,
            device_id: 2,
            endpoint: "https://fcm.googleapis.com/x".into(),
            p256dh: "p".into(),
            auth: "a".into(),
            events: r#"["error"]"#.into(),
            hide_content: true,
            created_at: at,
            last_ok_at: Some(at),
            last_error: Some("HTTP 410 Gone".into()),
            last_error_at: Some(at),
            expired_at: Some(at),
        };
        let status = PushStatus::of(Some(&model));
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            json!({"subscribed": true, "events": ["error"], "hideContent": true,
                   "lastOkAt": 1_765_000_000_000i64,
                   "lastError": {"message": "HTTP 410 Gone", "at": 1_765_000_000_000i64},
                   "expired": true, "kind": "web"})
        );
        assert_eq!(
            serde_json::to_value(PushStatus::of(None)).unwrap()["kind"],
            json!("web")
        );

        let native = native_push_subscription::Model {
            id: 3,
            relay_device_id: None,
            direct_device_id: Some(4),
            platform: "fcm".into(),
            handle: "h1.x".into(),
            p256dh: "p".into(),
            auth: "a".into(),
            events: r#"["turn_complete"]"#.into(),
            hide_content: false,
            created_at: at,
            last_ok_at: Some(at),
            last_error: None,
            last_error_at: None,
            expired_at: None,
        };
        assert_eq!(
            serde_json::to_value(PushStatus::of_native(&native)).unwrap(),
            json!({"subscribed": true, "events": ["turn_complete"], "hideContent": false,
                   "lastOkAt": 1_765_000_000_000i64, "lastError": null,
                   "expired": false, "kind": "native"})
        );
    }

    #[test]
    fn a_test_push_per_subscription_every_ten_seconds() {
        let mut gate = TestGate::default();
        let t0 = Instant::now();
        assert!(gate.claim(SubKey::Web(1), t0));
        assert!(gate.claim(SubKey::Web(2), t0));
        // A native subscription's id is not a relay device's.
        assert!(gate.claim(SubKey::Native(1), t0));
        assert!(!gate.claim(SubKey::Web(1), t0 + Duration::from_secs(9)));
        assert!(!gate.claim(SubKey::Native(1), t0 + Duration::from_secs(9)));
        assert!(gate.claim(SubKey::Web(1), t0 + TEST_GAP));
    }

    #[test]
    fn test_results_follow_the_delivery() {
        use sender::Delivery;
        assert_eq!(
            PushTestResult::from(&Delivery::Delivered { status: 201 }),
            PushTestResult {
                ok: true,
                status: Some(201),
                error: None
            }
        );
        assert_eq!(
            PushTestResult::from(&Delivery::Expired { status: 410 }),
            PushTestResult {
                ok: false,
                status: Some(410),
                error: Some("HTTP 410 Gone".into())
            }
        );
        assert_eq!(
            PushTestResult::from(&Delivery::Failed {
                status: None,
                error: "could not connect".into()
            }),
            PushTestResult {
                ok: false,
                status: None,
                error: Some("could not connect".into())
            }
        );
    }
}
