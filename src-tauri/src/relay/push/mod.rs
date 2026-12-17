//! Web Push to the devices paired through a relay: this Host posts an
//! encrypted message straight to the push service of each device that
//! subscribed, so a phone hears about a finished turn or a waiting
//! permission request while the Shell page is closed.
//!
//! - [`vapid`] — this Host's VAPID key and the request token.
//! - [`ece`] — RFC 8291 message encryption; the push service carries only
//!   ciphertext.
//! - [`subscription`] — what a device may subscribe with.
//! - [`sender`] — posting, retries, recording the outcome.
//! - `notifier` — the `PushNotifier`: agent events off the ACP bus, gated by
//!   relay access being on, the kind of conversation, page visibility and
//!   the send gaps.
//!
//! Only requests that came through a relay tunnel manage a subscription
//! (`web::handlers::push`): the tunnel's device is the one subscribed.

pub mod ece;
mod notifier;
pub mod sender;
pub mod subscription;
pub mod vapid;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::db::entities::relay_push_subscription;
use crate::db::service::relay_service;
use crate::relay::runtime::RelayRuntime;

/// Longest payload, in bytes, before encryption.
pub const PAYLOAD_MAX_BYTES: usize = 1024;
/// A title longer than this many characters is cut.
const TITLE_MAX_CHARS: usize = 120;
const AGENT_MAX_CHARS: usize = 64;
/// One test push per device in this window.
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

    /// Someone is being waited on: `Urgency: high`.
    pub fn urgent(self) -> bool {
        matches!(self, Self::PermissionRequest | Self::QuestionRequest)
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

#[derive(Serialize)]
struct Payload<'a> {
    v: u8,
    #[serde(rename = "hostId")]
    host_id: &'a str,
    kind: &'static str,
    #[serde(rename = "conversationId", skip_serializing_if = "Option::is_none")]
    conversation_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    /// Unix seconds (the relay protocol's convention for the Shell).
    at: i64,
}

/// The push payload: `{v:1, hostId, kind, conversationId, title?, agent?,
/// at}` (`at` in Unix seconds), at most [`PAYLOAD_MAX_BYTES`]. With
/// `hide_content` the title and agent stay on this Host; otherwise a title
/// too long to fit is cut.
pub fn build_payload(
    host_id: &str,
    kind: PushKind,
    conversation_id: Option<i32>,
    title: Option<&str>,
    agent: Option<&str>,
    hide_content: bool,
    at: i64,
) -> Vec<u8> {
    let shown = |text: Option<&str>, max: usize| {
        text.filter(|_| !hide_content)
            .map(|text| text.trim().chars().take(max).collect::<String>())
            .filter(|text| !text.is_empty())
    };
    let mut payload = Payload {
        v: 1,
        host_id,
        kind: kind.as_str(),
        conversation_id,
        title: shown(title, TITLE_MAX_CHARS),
        agent: shown(agent, AGENT_MAX_CHARS),
        at,
    };
    loop {
        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
        if bytes.len() <= PAYLOAD_MAX_BYTES {
            return bytes;
        }
        // Escaped control characters can make even a short title long:
        // halve it, then drop it, then the agent.
        if let Some(title) = payload.title.take() {
            let keep = title.chars().count() / 2;
            if keep > 0 {
                payload.title = Some(title.chars().take(keep).collect());
            }
        } else if payload.agent.take().is_none() {
            return bytes;
        }
    }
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushLastError {
    pub message: String,
    /// Unix ms.
    pub at: i64,
}

impl PushStatus {
    pub fn of(subscription: Option<&relay_push_subscription::Model>) -> Self {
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
            };
        };
        Self {
            subscribed: true,
            events: serde_json::from_str(&sub.events).unwrap_or_default(),
            hide_content: sub.hide_content,
            last_ok_at: sub.last_ok_at.map(|at| at.timestamp_millis()),
            last_error: sub.last_error.clone().map(|message| PushLastError {
                message,
                at: sub
                    .last_error_at
                    .map(|at| at.timestamp_millis())
                    .unwrap_or_default(),
            }),
            expired: sub.expired_at.is_some(),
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

/// When each device last sent a test push.
#[derive(Debug, Default)]
pub(crate) struct TestGate {
    last: HashMap<i32, Instant>,
}

impl TestGate {
    /// Whether `device_id` may send a test push now; claims it when it may.
    pub(crate) fn claim(&mut self, device_id: i32, now: Instant) -> bool {
        if self
            .last
            .get(&device_id)
            .is_some_and(|last| now.saturating_duration_since(*last) < TEST_GAP)
        {
            return false;
        }
        self.last
            .retain(|_, last| now.saturating_duration_since(*last) < TEST_GAP);
        self.last.insert(device_id, now);
        true
    }
}

/// The process's [`TestGate`].
pub(crate) fn claim_test(device_id: i32) -> bool {
    static GATE: OnceLock<Mutex<TestGate>> = OnceLock::new();
    GATE.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .claim(device_id, Instant::now())
}

/// Starts the `PushNotifier` on the ACP event bus. Returns at once; the
/// notifier stops when `runtime` is gone.
pub fn start(runtime: Weak<RelayRuntime>, db: DatabaseConnection) {
    let Some(bus) = runtime
        .upgrade()
        .and_then(|runtime| runtime.acp_event_bus())
    else {
        tracing::warn!("[relay] no ACP event bus: push notifications are off");
        return;
    };
    let events = bus.subscribe();
    tokio::spawn(notifier::run(runtime, db, events));
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::{json, Value};

    use super::*;

    fn parse(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    #[test]
    fn the_payload_carries_host_kind_and_conversation() {
        let bytes = build_payload(
            "h0st",
            PushKind::PermissionRequest,
            Some(7),
            Some("  Fix the build  "),
            Some("Claude Code"),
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
            "h0st",
            PushKind::TurnComplete,
            Some(7),
            Some("secret plans"),
            Some("Codex"),
            true,
            1,
        );
        assert_eq!(
            parse(&bytes),
            json!({"v": 1, "hostId": "h0st", "kind": "turn_complete",
                   "conversationId": 7, "at": 1})
        );
        let test = build_payload("h0st", PushKind::Test, None, None, None, true, 1);
        assert_eq!(
            parse(&test),
            json!({"v": 1, "hostId": "h0st", "kind": "test", "at": 1})
        );
    }

    #[test]
    fn the_payload_stays_within_a_kibibyte() {
        let host = "a".repeat(52);
        let long = "题".repeat(5_000);
        let bytes = build_payload(
            &host,
            PushKind::Error,
            Some(i32::MAX),
            Some(&long),
            Some(&long),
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
            &host,
            PushKind::Error,
            Some(1),
            Some(&control),
            Some("Codex"),
            false,
            1,
        );
        assert!(bytes.len() <= PAYLOAD_MAX_BYTES, "{}", bytes.len());
        let value = parse(&bytes);
        assert_eq!(value["hostId"], json!(host));
        assert_eq!(value["agent"], json!("Codex"));
        assert!(value["title"].as_str().unwrap().chars().count() < TITLE_MAX_CHARS);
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
                   "expired": true})
        );
    }

    #[test]
    fn a_test_push_per_device_every_ten_seconds() {
        let mut gate = TestGate::default();
        let t0 = Instant::now();
        assert!(gate.claim(1, t0));
        assert!(gate.claim(2, t0));
        assert!(!gate.claim(1, t0 + Duration::from_secs(9)));
        assert!(gate.claim(1, t0 + TEST_GAP));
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
