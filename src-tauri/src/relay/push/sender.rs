//! Posting a push message to a subscription's push service, retrying what
//! the service says is temporary, and recording how it went. Nothing is
//! queued: a message that cannot be delivered now is dropped.

use std::time::Duration;

use async_trait::async_trait;
use codeg_relay_proto::{b64u_decode_array, b64u_encode};
use sea_orm::DatabaseConnection;

use super::vapid::VAPID_TOKEN_SECS;
use super::{ece, PushKind};
use crate::db::entities::relay_push_subscription;
use crate::db::service::relay_service;

/// How long a push service keeps a turn's end or error for an offline
/// browser: within a working session the news still helps; a day later the
/// person has long looked at the computer.
pub const TTL_SECS: u32 = 6 * 3_600;
/// How long it keeps a permission or question request: after an hour the
/// person has most likely answered at the computer, or the agent stopped
/// waiting.
pub const URGENT_TTL_SECS: u32 = 3_600;
/// The longest `Retry-After` a push waits for; a push service asking for
/// more (or for longer than the push's TTL) is not tried again.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);
/// `Topic` is at most this many base64url characters (RFC 8030 §5.4).
const TOPIC_MAX_CHARS: usize = 32;
/// One request, connection included.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// The headers that tell the push service how to treat a push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushOptions {
    /// `Urgency: high` (a person is being waited on).
    pub urgent: bool,
    /// `TTL`, in seconds.
    pub ttl: u32,
    /// `Topic`: a newer push with the same topic replaces one the push
    /// service still holds for an offline browser.
    pub topic: Option<String>,
}

impl PushOptions {
    /// By urgency alone, no topic (the test push).
    pub fn plain(urgent: bool) -> Self {
        Self {
            urgent,
            ttl: if urgent { URGENT_TTL_SECS } else { TTL_SECS },
            topic: None,
        }
    }

    /// An event's push: a phone that was offline gets one per kind and
    /// conversation, the latest.
    pub fn event(host_id: &str, kind: PushKind, conversation_id: i32) -> Self {
        Self {
            topic: Some(topic(host_id, kind, conversation_id)),
            ..Self::plain(kind.urgent())
        }
    }
}

/// The `Topic` of a push about `kind` in `conversation_id` of `host_id`: a
/// digest, so the push service learns which pushes belong together but not
/// the conversation. The host is in it because a self-hosted relay may serve
/// several Hosts' pages from one origin, and so one subscription.
pub fn topic(host_id: &str, kind: PushKind, conversation_id: i32) -> String {
    let input = format!("{host_id}\n{}\n{conversation_id}", kind.as_str());
    let digest = ring::digest::digest(&ring::digest::SHA256, input.as_bytes());
    // 24 bytes are 32 base64url characters, no padding.
    b64u_encode(&digest.as_ref()[..TOPIC_MAX_CHARS / 4 * 3])
}

/// One push request, ready to post.
#[derive(Debug, Clone)]
pub struct PushRequest {
    pub endpoint: String,
    /// `vapid t=…, k=…`.
    pub authorization: String,
    pub options: PushOptions,
    /// The `aes128gcm` body.
    pub body: Vec<u8>,
}

/// What the push service answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushResponse {
    pub status: u16,
    /// `Retry-After`, from now.
    pub retry_after: Option<Duration>,
}

impl From<u16> for PushResponse {
    fn from(status: u16) -> Self {
        Self {
            status,
            retry_after: None,
        }
    }
}

/// Where requests go. The process posts over HTTP; tests answer from a
/// script.
#[async_trait]
pub trait PushTransport: Send + Sync {
    /// The push service's answer, or a summary of the network error.
    async fn post(&self, request: &PushRequest) -> Result<PushResponse, String>;
}

/// Codeg's HTTP client for outside services: the user's proxy settings, no
/// redirects (an endpoint that redirects is a failure, not a hop), no
/// automatic resend.
pub struct HttpTransport;

#[async_trait]
impl PushTransport for HttpTransport {
    async fn post(&self, request: &PushRequest) -> Result<PushResponse, String> {
        let client =
            crate::harness::client::account_api_client(true).map_err(|error| error.to_string())?;
        let options = &request.options;
        let mut builder = client
            .post(request.endpoint.as_str())
            .timeout(SEND_TIMEOUT)
            .header("TTL", options.ttl.to_string())
            .header(reqwest::header::CONTENT_ENCODING, "aes128gcm")
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header(
                reqwest::header::AUTHORIZATION,
                request.authorization.as_str(),
            )
            .body(request.body.clone());
        if options.urgent {
            builder = builder.header("Urgency", "high");
        }
        if let Some(topic) = &options.topic {
            builder = builder.header("Topic", topic.as_str());
        }
        let response = builder.send().await.map_err(network_summary)?;
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| retry_after(value, chrono::Utc::now()));
        Ok(PushResponse {
            status: response.status().as_u16(),
            retry_after,
        })
    }
}

/// A `Retry-After` value (RFC 9110 §10.2.3): seconds, or an HTTP date (a
/// past one is no wait).
pub fn retry_after(value: &str, now: chrono::DateTime<chrono::Utc>) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(
        (at.with_timezone(&chrono::Utc) - now)
            .to_std()
            .unwrap_or(Duration::ZERO),
    )
}

/// A network error without the endpoint (its path is the subscription's
/// secret-ish id).
fn network_summary(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "the push service did not answer in time".to_string()
    } else if error.is_connect() {
        "could not connect to the push service".to_string()
    } else {
        format!("network error: {}", error.without_url())
    }
}

/// How a push ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// The push service took it (201).
    Delivered { status: u16 },
    /// The subscription is gone (404, 410) or no longer takes this Host's
    /// pushes (401, 403: e.g. made for another VAPID key): send nothing more
    /// to it until the device subscribes again.
    Expired { status: u16 },
    /// Anything else; `status` is `None` for a network or local error.
    Failed { status: Option<u16>, error: String },
    /// Never posted: relay access was switched off, or the subscription was
    /// replaced or removed, before the first try. Nothing to record.
    Withdrawn,
}

impl Delivery {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Delivered { status } | Self::Expired { status } => Some(*status),
            Self::Failed { status, .. } => *status,
            Self::Withdrawn => None,
        }
    }

    /// What `last_error` records, and the test push answers.
    pub fn error(&self) -> Option<String> {
        match self {
            Self::Delivered { .. } => None,
            Self::Expired { status } => Some(status_summary(*status)),
            Self::Failed { error, .. } => Some(error.clone()),
            Self::Withdrawn => {
                Some("not sent: relay access is off or the subscription changed".to_string())
            }
        }
    }
}

/// Retries after a temporary refusal (429, 5xx), waiting what the push
/// service asks for (`Retry-After`) when it asks for at most
/// [`MAX_RETRY_AFTER`] and the waits stay within the push's TTL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub retries: u32,
    /// The first wait; each next one doubles.
    pub base: Duration,
}

impl RetryPolicy {
    /// An event's push: three more tries, 1 s, 2 s, 4 s apart.
    pub const EVENT: Self = Self {
        retries: 3,
        base: Duration::from_secs(1),
    };
    /// The test push answers the person at once with what the service said.
    pub const ONCE: Self = Self {
        retries: 0,
        base: Duration::ZERO,
    };

    fn wait(&self, retry: u32) -> Duration {
        self.base.saturating_mul(1u32 << retry.min(16))
    }
}

/// What one answer means.
enum Step {
    Done(Delivery),
    /// Try again, after `after` if the push service said.
    Retry {
        delivery: Delivery,
        after: Option<Duration>,
    },
}

fn classify(result: Result<PushResponse, String>) -> Step {
    match result {
        Ok(PushResponse { status, .. }) if (200..300).contains(&status) => {
            Step::Done(Delivery::Delivered { status })
        }
        Ok(PushResponse {
            status: status @ (401 | 403 | 404 | 410),
            ..
        }) => Step::Done(Delivery::Expired { status }),
        Ok(PushResponse {
            status,
            retry_after,
        }) if status == 429 || (500..600).contains(&status) => Step::Retry {
            delivery: Delivery::Failed {
                status: Some(status),
                error: status_summary(status),
            },
            after: retry_after,
        },
        Ok(PushResponse { status, .. }) => Step::Done(Delivery::Failed {
            status: Some(status),
            error: status_summary(status),
        }),
        Err(error) => Step::Done(Delivery::Failed {
            status: None,
            error,
        }),
    }
}

/// `HTTP 410 Gone`.
pub fn status_summary(status: u16) -> String {
    let reason = reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|code| code.canonical_reason());
    match reason {
        Some(reason) => format!("HTTP {status} {reason}"),
        None => format!("HTTP {status}"),
    }
}

/// Posts `request`, retrying per `policy`. `may_post` is asked before every
/// try, the first included: relay access still on and the subscription still
/// the one to push to. Refused before the first try it is
/// [`Delivery::Withdrawn`]; before a retry, the last answer stands.
pub async fn deliver<F, Fut>(
    transport: &dyn PushTransport,
    request: &PushRequest,
    policy: RetryPolicy,
    mut may_post: F,
) -> Delivery
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let ttl = Duration::from_secs(request.options.ttl.into());
    let mut retry = 0;
    let mut waited = Duration::ZERO;
    let mut last = None;
    loop {
        if !may_post().await {
            return last.unwrap_or(Delivery::Withdrawn);
        }
        match classify(transport.post(request).await) {
            Step::Done(delivery) => return delivery,
            Step::Retry { delivery, after } => {
                if retry >= policy.retries {
                    return delivery;
                }
                let wait = match after {
                    // Later than the push is worth: give it up.
                    Some(after) if after > MAX_RETRY_AFTER || waited + after > ttl => {
                        return delivery;
                    }
                    Some(after) => after.max(policy.wait(retry)),
                    None => policy.wait(retry),
                };
                tokio::time::sleep(wait).await;
                waited += wait;
                last = Some(delivery);
                retry += 1;
            }
        }
    }
}

/// The request for `payload` to `subscription`: encrypted for it, signed
/// with this Host's VAPID key for the endpoint's origin, `subject` the
/// contact the push service sees.
pub async fn build_request(
    subscription: &relay_push_subscription::Model,
    payload: &[u8],
    options: &PushOptions,
    subject: &str,
    now_secs: i64,
) -> Result<PushRequest, String> {
    let ua_public: [u8; ece::P256_POINT_LEN] = b64u_decode_array(&subscription.p256dh)
        .map_err(|_| "the stored subscription key is unusable".to_string())?;
    let auth: [u8; ece::AUTH_SECRET_LEN] = b64u_decode_array(&subscription.auth)
        .map_err(|_| "the stored subscription secret is unusable".to_string())?;
    let body = ece::encrypt(&ua_public, &auth, payload).map_err(|error| error.to_string())?;
    let audience = endpoint_origin(&subscription.endpoint)?;
    let key = crate::relay::identity::vapid_key().await?;
    let authorization = key.authorization(&audience, now_secs + VAPID_TOKEN_SECS, subject)?;
    Ok(PushRequest {
        endpoint: subscription.endpoint.clone(),
        authorization,
        options: options.clone(),
        body,
    })
}

/// `https://host` of an endpoint: the token's audience.
pub fn endpoint_origin(endpoint: &str) -> Result<String, String> {
    let url = url::Url::parse(endpoint).map_err(|_| "the endpoint is not a URL".to_string())?;
    Ok(url.origin().ascii_serialization())
}

/// [`send_with`] by urgency alone, no topic (the test push).
pub async fn send(
    transport: &dyn PushTransport,
    db: &DatabaseConnection,
    subscription: &relay_push_subscription::Model,
    payload: &[u8],
    urgent: bool,
    subject: &str,
    policy: RetryPolicy,
) -> Delivery {
    let options = PushOptions::plain(urgent);
    send_with(
        transport,
        db,
        subscription,
        payload,
        &options,
        subject,
        policy,
    )
    .await
}

/// Builds, posts and records one push. The outcome is written only to this
/// very subscription: a replacement made meanwhile is left alone.
pub async fn send_with(
    transport: &dyn PushTransport,
    db: &DatabaseConnection,
    subscription: &relay_push_subscription::Model,
    payload: &[u8],
    options: &PushOptions,
    subject: &str,
    policy: RetryPolicy,
) -> Delivery {
    let now = chrono::Utc::now().timestamp();
    let may_post = move || may_post_to(db, subscription);
    let delivery = match build_request(subscription, payload, options, subject, now).await {
        Ok(request) => deliver(transport, &request, policy, may_post).await,
        Err(error) => Delivery::Failed {
            status: None,
            error,
        },
    };
    record(db, subscription, &delivery).await;
    delivery
}

/// Whether a push may (still) be posted to `subscription`: relay access is
/// on, and the device's subscription is still this one (same `created_at`
/// and endpoint, not expired). A check that fails says no.
async fn may_post_to(
    db: &DatabaseConnection,
    subscription: &relay_push_subscription::Model,
) -> bool {
    if !crate::relay::runtime().is_some_and(|runtime| runtime.relay_enabled()) {
        return false;
    }
    let device_id = subscription.device_id;
    match relay_service::get_push_subscription(db, device_id).await {
        Ok(Some(current)) => {
            current.created_at == subscription.created_at
                && current.endpoint == subscription.endpoint
                && current.expired_at.is_none()
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(device_id, "[relay] push subscription not checked: {error}");
            false
        }
    }
}

/// Writes the outcome to the subscription it was sent to: `last_ok_at`, or
/// `last_error` (and `expired_at` for a subscription that is gone or refuses
/// this Host's pushes). Nothing when the
/// device has since subscribed again or unsubscribed.
pub async fn record(
    db: &DatabaseConnection,
    subscription: &relay_push_subscription::Model,
    delivery: &Delivery,
) {
    let (device_id, created_at) = (subscription.device_id, subscription.created_at);
    let result = match delivery {
        Delivery::Delivered { .. } => {
            relay_service::record_push_ok(db, device_id, created_at).await
        }
        Delivery::Expired { status } => {
            relay_service::record_push_error(
                db,
                device_id,
                created_at,
                &status_summary(*status),
                true,
            )
            .await
        }
        Delivery::Failed { error, .. } => {
            relay_service::record_push_error(db, device_id, created_at, error, false).await
        }
        Delivery::Withdrawn => return,
    };
    if let Err(error) = result {
        tracing::warn!(device_id, "[relay] push result not recorded: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    /// Answers from a script, counting the requests.
    struct Scripted {
        answers: Mutex<VecDeque<Result<PushResponse, String>>>,
        posts: Mutex<u32>,
    }

    impl Scripted {
        fn new(answers: Vec<Result<u16, String>>) -> Self {
            Self::answering(
                answers
                    .into_iter()
                    .map(|answer| answer.map(PushResponse::from))
                    .collect(),
            )
        }

        fn answering(answers: Vec<Result<PushResponse, String>>) -> Self {
            Self {
                answers: Mutex::new(answers.into()),
                posts: Mutex::new(0),
            }
        }

        fn posts(&self) -> u32 {
            *self.posts.lock().unwrap()
        }
    }

    #[async_trait]
    impl PushTransport for Scripted {
        async fn post(&self, _request: &PushRequest) -> Result<PushResponse, String> {
            *self.posts.lock().unwrap() += 1;
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .expect("no more scripted answers")
        }
    }

    fn request() -> PushRequest {
        PushRequest {
            endpoint: "https://fcm.googleapis.com/fcm/send/x".into(),
            authorization: "vapid t=a.b.c, k=d".into(),
            options: PushOptions::plain(false),
            body: vec![1, 2, 3],
        }
    }

    const FAST: RetryPolicy = RetryPolicy {
        retries: 3,
        base: Duration::ZERO,
    };

    async fn current() -> bool {
        true
    }

    #[tokio::test]
    async fn created_is_delivered() {
        let transport = Scripted::new(vec![Ok(201)]);
        let delivery = deliver(&transport, &request(), FAST, current).await;
        assert_eq!(delivery, Delivery::Delivered { status: 201 });
        assert_eq!(delivery.error(), None);
        assert_eq!(transport.posts(), 1);
    }

    #[tokio::test]
    async fn gone_or_refused_expires_at_once() {
        for status in [401, 403, 404, 410] {
            let transport = Scripted::new(vec![Ok(status)]);
            let delivery = deliver(&transport, &request(), FAST, current).await;
            assert_eq!(delivery, Delivery::Expired { status });
            assert_eq!(delivery.status(), Some(status));
            assert!(delivery
                .error()
                .unwrap()
                .starts_with(&format!("HTTP {status}")));
            assert_eq!(transport.posts(), 1);
        }
    }

    #[tokio::test]
    async fn temporary_refusals_are_retried_three_times() {
        let transport = Scripted::new(vec![Ok(429), Ok(503), Ok(500), Ok(502)]);
        let delivery = deliver(&transport, &request(), FAST, current).await;
        assert_eq!(
            delivery,
            Delivery::Failed {
                status: Some(502),
                error: "HTTP 502 Bad Gateway".into(),
            }
        );
        assert_eq!(transport.posts(), 4);

        let transport = Scripted::new(vec![Ok(503), Ok(429), Ok(201)]);
        let delivery = deliver(&transport, &request(), FAST, current).await;
        assert_eq!(delivery, Delivery::Delivered { status: 201 });
        assert_eq!(transport.posts(), 3);

        // A gone subscription met while retrying ends it.
        let transport = Scripted::new(vec![Ok(500), Ok(410)]);
        let delivery = deliver(&transport, &request(), FAST, current).await;
        assert_eq!(delivery, Delivery::Expired { status: 410 });
        assert_eq!(transport.posts(), 2);
    }

    #[tokio::test]
    async fn other_refusals_and_network_errors_are_not_retried() {
        for answer in [Ok(400), Ok(413), Ok(301)] {
            let transport = Scripted::new(vec![answer.clone()]);
            let delivery = deliver(&transport, &request(), FAST, current).await;
            assert!(matches!(
                delivery,
                Delivery::Failed {
                    status: Some(_),
                    ..
                }
            ));
            assert_eq!(transport.posts(), 1, "{answer:?}");
        }
        let transport = Scripted::new(vec![Err("could not connect".into())]);
        let delivery = deliver(&transport, &request(), FAST, current).await;
        assert_eq!(
            delivery,
            Delivery::Failed {
                status: None,
                error: "could not connect".into(),
            }
        );
        assert_eq!(transport.posts(), 1);
    }

    fn asking(status: u16, secs: u64) -> Result<PushResponse, String> {
        Ok(PushResponse {
            status,
            retry_after: Some(Duration::from_secs(secs)),
        })
    }

    #[tokio::test]
    async fn a_short_retry_after_is_waited_for() {
        tokio::time::pause();
        let transport = Scripted::answering(vec![asking(429, 3), Ok(PushResponse::from(201))]);
        let started = tokio::time::Instant::now();
        let delivery = deliver(&transport, &request(), RetryPolicy::EVENT, current).await;
        assert_eq!(delivery, Delivery::Delivered { status: 201 });
        assert_eq!(transport.posts(), 2);
        // Retry-After over the first backoff (1 s).
        // The paused clock may add a tick on top of the wait.
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(3) && waited < Duration::from_secs(3) + Duration::from_millis(100),
            "waited {waited:?}"
        );
    }

    #[tokio::test]
    async fn a_retry_after_over_a_minute_gives_the_push_up() {
        tokio::time::pause();
        for answer in [asking(429, 61), asking(503, 3_600)] {
            let transport = Scripted::answering(vec![answer]);
            let delivery = deliver(&transport, &request(), FAST, current).await;
            assert!(matches!(
                delivery,
                Delivery::Failed {
                    status: Some(429 | 503),
                    ..
                }
            ));
            assert_eq!(transport.posts(), 1);
        }
        let transport = Scripted::answering(vec![asking(429, 60), Ok(PushResponse::from(201))]);
        let started = tokio::time::Instant::now();
        let delivery = deliver(&transport, &request(), FAST, current).await;
        assert_eq!(delivery, Delivery::Delivered { status: 201 });
        // The paused clock may add a tick on top of the wait.
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(60) && waited < Duration::from_secs(60) + Duration::from_millis(100),
            "waited {waited:?}"
        );
    }

    #[tokio::test]
    async fn retry_after_waits_stay_within_the_ttl() {
        tokio::time::pause();
        let mut short = request();
        short.options.ttl = 50;
        // 30 s, then 30 s more would outlive the push.
        let transport = Scripted::answering(vec![asking(503, 30), asking(503, 30)]);
        let delivery = deliver(&transport, &short, FAST, current).await;
        assert_eq!(delivery.status(), Some(503));
        assert_eq!(transport.posts(), 2);

        let transport = Scripted::answering(vec![asking(429, 51)]);
        let delivery = deliver(&transport, &short, FAST, current).await;
        assert_eq!(delivery.status(), Some(429));
        assert_eq!(transport.posts(), 1);
    }

    #[test]
    fn retry_after_in_seconds_or_as_a_date() {
        use chrono::TimeZone;
        let now = chrono::Utc.with_ymd_and_hms(2015, 10, 21, 7, 28, 0).unwrap();
        assert_eq!(retry_after("120", now), Some(Duration::from_secs(120)));
        assert_eq!(retry_after(" 0 ", now), Some(Duration::ZERO));
        assert_eq!(
            retry_after("Wed, 21 Oct 2015 07:28:05 GMT", now),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            retry_after("Wed, 21 Oct 2015 07:27:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_after("soon", now), None);
        assert_eq!(retry_after("-3", now), None);
    }

    #[test]
    fn urgent_pushes_live_an_hour_and_event_pushes_have_a_topic() {
        let plain = PushOptions::plain(false);
        assert_eq!((plain.ttl, plain.topic), (TTL_SECS, None));
        assert_eq!(PushOptions::plain(true).ttl, URGENT_TTL_SECS);

        let ask = PushOptions::event("h0st", PushKind::PermissionRequest, 7);
        assert!(ask.urgent);
        assert_eq!(ask.ttl, 3_600);
        let done = PushOptions::event("h0st", PushKind::TurnComplete, 7);
        assert!(!done.urgent);
        assert_eq!(done.ttl, TTL_SECS);

        let topic = ask.topic.unwrap();
        assert_eq!(topic.len(), 32);
        assert!(topic
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
        // Stable, and apart per kind, conversation and Host.
        assert_eq!(topic, super::topic("h0st", PushKind::PermissionRequest, 7));
        assert_ne!(topic, done.topic.unwrap());
        assert_ne!(topic, super::topic("h0st", PushKind::PermissionRequest, 8));
        assert_ne!(topic, super::topic("other", PushKind::PermissionRequest, 7));
    }

    #[tokio::test]
    async fn a_replaced_subscription_is_not_retried() {
        let transport = Scripted::new(vec![Ok(503)]);
        // Still current for the first try, no longer for the retry.
        let mut asked = 0;
        let may_post = || {
            asked += 1;
            let first = asked == 1;
            async move { first }
        };
        let delivery = deliver(&transport, &request(), FAST, may_post).await;
        assert_eq!(delivery.status(), Some(503));
        assert_eq!(transport.posts(), 1);
        assert_eq!(asked, 2);
    }

    #[tokio::test]
    async fn nothing_is_posted_once_relay_access_is_off_or_the_subscription_changed() {
        let transport = Scripted::new(vec![]);
        let delivery = deliver(&transport, &request(), FAST, || async { false }).await;
        assert_eq!(delivery, Delivery::Withdrawn);
        assert_eq!(delivery.status(), None);
        assert!(delivery.error().is_some());
        assert_eq!(transport.posts(), 0);
    }

    #[tokio::test]
    async fn the_test_push_tries_once() {
        let transport = Scripted::new(vec![Ok(503)]);
        let delivery = deliver(&transport, &request(), RetryPolicy::ONCE, current).await;
        assert_eq!(delivery.status(), Some(503));
        assert_eq!(transport.posts(), 1);
    }

    #[test]
    fn waits_double() {
        let policy = RetryPolicy::EVENT;
        assert_eq!(policy.wait(0), Duration::from_secs(1));
        assert_eq!(policy.wait(1), Duration::from_secs(2));
        assert_eq!(policy.wait(2), Duration::from_secs(4));
    }

    #[test]
    fn the_audience_is_the_endpoint_origin() {
        assert_eq!(
            endpoint_origin("https://fcm.googleapis.com/fcm/send/abc").unwrap(),
            "https://fcm.googleapis.com"
        );
        assert_eq!(
            endpoint_origin("https://web.push.apple.com/QOk9?x=1").unwrap(),
            "https://web.push.apple.com"
        );
    }
}
