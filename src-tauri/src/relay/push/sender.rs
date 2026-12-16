//! Posting a push message to a subscription's push service, retrying what
//! the service says is temporary, and recording how it went. Nothing is
//! queued: a message that cannot be delivered now is dropped.

use std::time::Duration;

use async_trait::async_trait;
use codeg_relay_proto::b64u_decode_array;
use sea_orm::DatabaseConnection;

use super::ece;
use super::vapid::VAPID_TOKEN_SECS;
use crate::db::entities::relay_push_subscription;
use crate::db::service::relay_service;

/// How long a push service keeps a message for an offline browser.
pub const TTL_SECS: u32 = 86_400;
/// One request, connection included.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// One push request, ready to post.
#[derive(Debug, Clone)]
pub struct PushRequest {
    pub endpoint: String,
    /// `vapid t=…, k=…`.
    pub authorization: String,
    /// `Urgency: high` (a person is being waited on).
    pub urgent: bool,
    /// The `aes128gcm` body.
    pub body: Vec<u8>,
}

/// Where requests go. The process posts over HTTP; tests answer from a
/// script.
#[async_trait]
pub trait PushTransport: Send + Sync {
    /// The push service's HTTP status, or a summary of the network error.
    async fn post(&self, request: &PushRequest) -> Result<u16, String>;
}

/// Codeg's HTTP client for outside services: the user's proxy settings, no
/// redirects (an endpoint that redirects is a failure, not a hop), no
/// automatic resend.
pub struct HttpTransport;

#[async_trait]
impl PushTransport for HttpTransport {
    async fn post(&self, request: &PushRequest) -> Result<u16, String> {
        let client =
            crate::harness::client::account_api_client(true).map_err(|error| error.to_string())?;
        let mut builder = client
            .post(request.endpoint.as_str())
            .timeout(SEND_TIMEOUT)
            .header("TTL", TTL_SECS.to_string())
            .header(reqwest::header::CONTENT_ENCODING, "aes128gcm")
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header(
                reqwest::header::AUTHORIZATION,
                request.authorization.as_str(),
            )
            .body(request.body.clone());
        if request.urgent {
            builder = builder.header("Urgency", "high");
        }
        let response = builder.send().await.map_err(network_summary)?;
        Ok(response.status().as_u16())
    }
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
    /// The subscription is gone (404, 410): send nothing more to it.
    Expired { status: u16 },
    /// Anything else; `status` is `None` for a network or local error.
    Failed { status: Option<u16>, error: String },
}

impl Delivery {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Delivered { status } | Self::Expired { status } => Some(*status),
            Self::Failed { status, .. } => *status,
        }
    }

    /// What `last_error` records, and the test push answers.
    pub fn error(&self) -> Option<String> {
        match self {
            Self::Delivered { .. } => None,
            Self::Expired { status } => Some(status_summary(*status)),
            Self::Failed { error, .. } => Some(error.clone()),
        }
    }
}

/// Retries after a temporary refusal (429, 5xx).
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
    Retry(Delivery),
}

fn classify(result: Result<u16, String>) -> Step {
    match result {
        Ok(status) if (200..300).contains(&status) => Step::Done(Delivery::Delivered { status }),
        Ok(status @ (404 | 410)) => Step::Done(Delivery::Expired { status }),
        Ok(status) if status == 429 || (500..600).contains(&status) => {
            Step::Retry(Delivery::Failed {
                status: Some(status),
                error: status_summary(status),
            })
        }
        Ok(status) => Step::Done(Delivery::Failed {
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

/// Posts `request`, retrying per `policy` while `still_current` says the
/// subscription is still the one to push to (a device that subscribed
/// again or unsubscribed meanwhile gets no more tries).
pub async fn deliver<F, Fut>(
    transport: &dyn PushTransport,
    request: &PushRequest,
    policy: RetryPolicy,
    mut still_current: F,
) -> Delivery
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut retry = 0;
    loop {
        match classify(transport.post(request).await) {
            Step::Done(delivery) => return delivery,
            Step::Retry(delivery) => {
                if retry >= policy.retries {
                    return delivery;
                }
                tokio::time::sleep(policy.wait(retry)).await;
                if !still_current().await {
                    return delivery;
                }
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
    urgent: bool,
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
        urgent,
        body,
    })
}

/// `https://host` of an endpoint: the token's audience.
pub fn endpoint_origin(endpoint: &str) -> Result<String, String> {
    let url = url::Url::parse(endpoint).map_err(|_| "the endpoint is not a URL".to_string())?;
    Ok(url.origin().ascii_serialization())
}

/// Builds, posts and records one push. The outcome is written only to this
/// very subscription: a replacement made meanwhile is left alone.
pub async fn send(
    transport: &dyn PushTransport,
    db: &DatabaseConnection,
    subscription: &relay_push_subscription::Model,
    payload: &[u8],
    urgent: bool,
    subject: &str,
    policy: RetryPolicy,
) -> Delivery {
    let now = chrono::Utc::now().timestamp();
    let (device_id, created_at) = (subscription.device_id, subscription.created_at);
    // A failed check does not show the subscription was replaced.
    let still_current = move || async move {
        relay_service::push_subscription_is_current(db, device_id, created_at)
            .await
            .unwrap_or(true)
    };
    let delivery = match build_request(subscription, payload, urgent, subject, now).await {
        Ok(request) => deliver(transport, &request, policy, still_current).await,
        Err(error) => Delivery::Failed {
            status: None,
            error,
        },
    };
    record(db, subscription, &delivery).await;
    delivery
}

/// Writes the outcome to the subscription it was sent to: `last_ok_at`, or
/// `last_error` (and `expired_at` for a gone subscription). Nothing when the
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
        answers: Mutex<VecDeque<Result<u16, String>>>,
        posts: Mutex<u32>,
    }

    impl Scripted {
        fn new(answers: Vec<Result<u16, String>>) -> Self {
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
        async fn post(&self, _request: &PushRequest) -> Result<u16, String> {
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
            urgent: false,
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
    async fn gone_expires_at_once() {
        for status in [404, 410] {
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
        for answer in [Ok(400), Ok(403), Ok(413), Ok(301)] {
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

    #[tokio::test]
    async fn a_replaced_subscription_is_not_retried() {
        let transport = Scripted::new(vec![Ok(503)]);
        let delivery = deliver(&transport, &request(), FAST, || async { false }).await;
        assert_eq!(delivery.status(), Some(503));
        assert_eq!(transport.posts(), 1);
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
