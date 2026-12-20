//! Codeg's push gateway (`push.codeg.app`): the Codeg app's phones get their
//! pushes through it. The gateway holds no state; the app registered its
//! APNs or FCM token there for a `handle` (the token sealed with the
//! gateway's key), and this Host posts the handle and an `aes128gcm` message
//! encrypted for the app's key, exactly as for Web Push, to `/v1/send`. The
//! gateway hands the ciphertext to APNs or FCM; neither it nor they can read
//! the message.
//!
//! The gateway answers in Web Push's terms, so [`sender`](super::sender)'s
//! rules apply as they are: `201` delivered, `410` the phone's token or the
//! handle is gone (the subscription expires), `429`/`502`/`503` (with
//! `Retry-After`) tried again, `400`/`413` failed.

use async_trait::async_trait;
use codeg_relay_proto::b64u_encode;
use serde::Serialize;

use super::sender::{
    answer, network_summary, PushRequest, PushResponse, PushTarget, PushTransport,
};

/// Where the Host posts native pushes.
pub const GATEWAY_SEND_URL: &str = "https://push.codeg.app/v1/send";
/// One request, connection included.
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// `POST /v1/send`'s body.
#[derive(Debug, Serialize)]
struct SendBody<'a> {
    handle: &'a str,
    /// Base64url of the `aes128gcm` message.
    body: String,
    ttl: u32,
    urgent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<&'a str>,
}

/// The JSON posted for `request`; `None` for a request that is not the
/// gateway's.
fn send_body(request: &PushRequest) -> Option<SendBody<'_>> {
    let PushTarget::Gateway { handle } = &request.target else {
        return None;
    };
    Some(SendBody {
        handle,
        body: b64u_encode(&request.body),
        ttl: request.options.ttl,
        urgent: request.options.urgent,
        topic: request.options.topic.as_deref(),
    })
}

/// Posts to the gateway with Codeg's HTTP client for outside services (the
/// user's proxy settings, no redirects, no automatic resend).
#[derive(Debug, Clone)]
pub struct GatewayTransport {
    url: String,
}

impl GatewayTransport {
    /// The gateway at `url` (its `/v1/send`).
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into() }
    }

    /// The process's gateway: [`GATEWAY_SEND_URL`], or what a test set
    /// ([`set_gateway_url_for_tests`]).
    pub fn live() -> Self {
        #[cfg(any(test, feature = "test-utils"))]
        if let Some(url) = TEST_URL.get() {
            return Self::new(url.clone());
        }
        Self::new(GATEWAY_SEND_URL)
    }
}

#[cfg(any(test, feature = "test-utils"))]
static TEST_URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Points this process's native pushes at a gateway of a test's (a fake one
/// on loopback). The first call wins.
#[cfg(any(test, feature = "test-utils"))]
pub fn set_gateway_url_for_tests(url: impl Into<String>) {
    let _ = TEST_URL.set(url.into());
}

#[async_trait]
impl PushTransport for GatewayTransport {
    async fn post(&self, request: &PushRequest) -> Result<PushResponse, String> {
        let body =
            send_body(request).ok_or_else(|| "not a request for the push gateway".to_string())?;
        // Only the real gateway is held to https; a test's runs on loopback.
        let https_only = self.url.starts_with("https://");
        let client = crate::harness::client::account_api_client(https_only)
            .map_err(|error| error.to_string())?;
        let response = client
            .post(self.url.as_str())
            .timeout(SEND_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(network_summary)?;
        Ok(answer(&response))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{json, Value};

    use super::*;
    use crate::relay::push::sender::{deliver, Delivery, PushOptions, RetryPolicy};

    fn request(options: PushOptions) -> PushRequest {
        PushRequest {
            target: PushTarget::Gateway {
                handle: "h1.AQID".into(),
            },
            options,
            body: vec![0xfb, 0xff, 0x01],
        }
    }

    #[test]
    fn the_body_is_the_send_contract() {
        let options = PushOptions {
            urgent: true,
            ttl: 3_600,
            topic: Some("dG9waWM".into()),
        };
        let body = serde_json::to_value(send_body(&request(options)).unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"handle": "h1.AQID", "body": "-_8B", "ttl": 3600, "urgent": true,
                   "topic": "dG9waWM"})
        );
        let web = PushRequest {
            target: PushTarget::WebPush {
                endpoint: "https://fcm.googleapis.com/x".into(),
                authorization: "vapid t=a, k=b".into(),
            },
            options: PushOptions::plain(false),
            body: vec![1],
        };
        assert!(send_body(&web).is_none());
    }

    /// A gateway on loopback answering from a script, keeping what it got.
    async fn fake_gateway(
        answers: Vec<(u16, Option<&'static str>)>,
    ) -> (String, Arc<Mutex<Vec<Value>>>) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(answers));
        let app = Router::new().route(
            "/v1/send",
            post({
                let got = got.clone();
                move |headers: HeaderMap, Json(body): Json<Value>| {
                    let got = got.clone();
                    let answers = answers.clone();
                    async move {
                        assert_eq!(
                            headers.get("content-type").and_then(|v| v.to_str().ok()),
                            Some("application/json")
                        );
                        got.lock().unwrap().push(body);
                        let (status, retry_after) = answers.lock().unwrap().remove(0);
                        let status = StatusCode::from_u16(status).unwrap();
                        let mut response = (status, Json(json!({}))).into_response();
                        if let Some(after) = retry_after {
                            response
                                .headers_mut()
                                .insert("retry-after", after.parse().unwrap());
                        }
                        response
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/v1/send"), got)
    }

    const FAST: RetryPolicy = RetryPolicy {
        retries: 3,
        base: Duration::ZERO,
    };

    async fn current() -> bool {
        true
    }

    async fn deliver_through(answers: Vec<(u16, Option<&'static str>)>) -> (Delivery, usize) {
        let (url, got) = fake_gateway(answers).await;
        let transport = GatewayTransport::new(url);
        let delivery = deliver(
            &transport,
            &request(PushOptions::plain(false)),
            FAST,
            current,
        )
        .await;
        let posts = got.lock().unwrap().len();
        (delivery, posts)
    }

    #[tokio::test]
    async fn the_gateways_answers_follow_the_web_push_rules() {
        let (delivery, posts) = deliver_through(vec![(201, None)]).await;
        assert_eq!((delivery, posts), (Delivery::Delivered { status: 201 }, 1));

        // The token or handle is gone: the subscription expires at once.
        let (delivery, posts) = deliver_through(vec![(410, None)]).await;
        assert_eq!((delivery, posts), (Delivery::Expired { status: 410 }, 1));

        // Limits and upstream trouble are tried again, as asked.
        let (delivery, posts) = deliver_through(vec![
            (429, Some("0")),
            (503, Some("0")),
            (502, None),
            (201, None),
        ])
        .await;
        assert_eq!((delivery, posts), (Delivery::Delivered { status: 201 }, 4));
        let (delivery, posts) =
            deliver_through(vec![(502, None), (503, None), (503, None), (502, None)]).await;
        assert_eq!(delivery.status(), Some(502));
        assert_eq!(posts, 4);

        // A request the gateway refuses is not.
        for status in [400, 413] {
            let (delivery, posts) = deliver_through(vec![(status, None)]).await;
            assert!(
                matches!(delivery, Delivery::Failed { status: Some(s), .. } if s == status),
                "{status}: {delivery:?}"
            );
            assert_eq!(posts, 1);
        }
    }

    #[tokio::test]
    async fn what_the_gateway_gets_is_the_handle_and_the_message() {
        let (url, got) = fake_gateway(vec![(201, None)]).await;
        let options = PushOptions {
            urgent: false,
            ttl: 21_600,
            topic: Some("abc".into()),
        };
        let response = GatewayTransport::new(url)
            .post(&request(options))
            .await
            .unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(
            got.lock().unwrap().as_slice(),
            [
                json!({"handle": "h1.AQID", "body": "-_8B", "ttl": 21600, "urgent": false,
                    "topic": "abc"})
            ]
        );
    }

    #[tokio::test]
    async fn the_gateway_never_gets_a_web_push_request() {
        let web = PushRequest {
            target: PushTarget::WebPush {
                endpoint: "https://fcm.googleapis.com/x".into(),
                authorization: "vapid t=a, k=b".into(),
            },
            options: PushOptions::plain(false),
            body: vec![1],
        };
        assert!(GatewayTransport::new("http://127.0.0.1:9/v1/send")
            .post(&web)
            .await
            .is_err());
        assert_eq!(GatewayTransport::live().url, GATEWAY_SEND_URL);
    }
}
