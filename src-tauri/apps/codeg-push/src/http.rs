//! The gateway's HTTP surface (design §3.3, §3.6): `/v1/register`,
//! `/v1/send`, `/healthz`, `/status`, and `/metrics` on its own listener.

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::http::header::{
    HeaderValue, CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::{BodyExt as _, LengthLimitError, Limited};
use ring::digest::{digest, SHA256};
use serde_json::json;
use tokio::time::Instant;

use crate::handle::Opened;
use crate::limits::{ip_key, retry_after_secs};
use crate::metrics::{RATE_LIMITED, REGISTER, SEND};
use crate::request::{parse_register, parse_send, RegisterError, SendError};
use crate::upstream::{unix_now, Verdict};
use crate::Gateway;

const X_FORWARDED_FOR: &str = "x-forwarded-for";
/// `Retry-After` when neither a bucket nor the upstream says how long.
const DEFAULT_RETRY_AFTER: u64 = 5;

/// The client address the per-address limits count: the socket peer, or
/// with `--trust-proxy` the rightmost `X-Forwarded-For` entry (the one the
/// proxy in front appended). Never logged.
pub(crate) struct ClientIp(pub IpAddr);

pub(crate) fn rightmost_forwarded_for(headers: &HeaderMap) -> Option<IpAddr> {
    let last = headers.get_all(X_FORWARDED_FOR).iter().next_back()?;
    let entry = last.to_str().ok()?.rsplit(',').next()?.trim();
    entry
        .parse::<IpAddr>()
        .ok()
        .or_else(|| entry.parse::<SocketAddr>().ok().map(|addr| addr.ip()))
}

impl FromRequestParts<Arc<Gateway>> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        gateway: &Arc<Gateway>,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let forwarded = if gateway.trust_proxy {
            rightmost_forwarded_for(&parts.headers)
        } else {
            None
        };
        Ok(ClientIp(
            forwarded
                .or(peer)
                .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        ))
    }
}

/// A JSON answer, `Retry-After` with it when given.
fn answer(status: StatusCode, body: serde_json::Value, retry_after: Option<u64>) -> Response {
    let mut response = (status, Json(body)).into_response();
    if let Some(secs) = retry_after {
        if let Ok(value) = HeaderValue::from_str(&secs.to_string()) {
            response.headers_mut().insert(RETRY_AFTER, value);
        }
    }
    response
}

fn error(status: StatusCode, code: &'static str) -> Response {
    answer(status, json!({"error": code}), None)
}

fn limited(wait: Duration) -> Response {
    answer(
        StatusCode::TOO_MANY_REQUESTS,
        json!({"error": "rate_limited"}),
        Some(retry_after_secs(wait)),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyError {
    TooLarge,
    /// The client stopped sending, or took too long.
    Incomplete,
}

/// The request body, at most `max` bytes within `timeout`.
async fn read_body(body: Body, max: usize, timeout: Duration) -> Result<Bytes, BodyError> {
    match tokio::time::timeout(timeout, Limited::new(body, max).collect()).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(error)) if error.downcast_ref::<LengthLimitError>().is_some() => {
            Err(BodyError::TooLarge)
        }
        Ok(Err(_)) | Err(_) => Err(BodyError::Incomplete),
    }
}

fn body_error(failure: BodyError) -> (Response, &'static str) {
    match failure {
        BodyError::TooLarge => (
            error(StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            "too_large",
        ),
        BodyError::Incomplete => (error(StatusCode::BAD_REQUEST, "bad_request"), "bad_request"),
    }
}

async fn register(
    State(gateway): State<Arc<Gateway>>,
    ClientIp(ip): ClientIp,
    body: Body,
) -> Response {
    let (response, platform, outcome) = register_inner(&gateway, ip, body).await;
    gateway
        .metrics
        .inc(REGISTER, &[("platform", platform), ("outcome", outcome)]);
    tracing::debug!(
        target: "codeg_lib::push_gateway::http",
        platform,
        outcome,
        "register"
    );
    response
}

/// The answer, and the `platform` and `outcome` labels.
async fn register_inner(
    gateway: &Gateway,
    ip: IpAddr,
    body: Body,
) -> (Response, &'static str, &'static str) {
    if let Err(wait) = gateway.register_ip.try_acquire(&ip_key(ip), Instant::now()) {
        gateway
            .metrics
            .inc(RATE_LIMITED, &[("scope", "register_ip")]);
        return (limited(wait), "unknown", "rate_limited");
    }
    let tuning = &gateway.tuning;
    let bytes = match read_body(body, tuning.max_body, tuning.body_read_timeout).await {
        Ok(bytes) => bytes,
        Err(failure) => {
            let (response, outcome) = body_error(failure);
            return (response, "unknown", outcome);
        }
    };
    match parse_register(&bytes) {
        Ok(registration) => {
            let issued_at = u32::try_from(unix_now()).unwrap_or(u32::MAX);
            let handle =
                gateway
                    .handle_keys()
                    .seal(registration.target, &registration.token, issued_at);
            (
                answer(StatusCode::OK, json!({"handle": handle}), None),
                registration.target.platform(),
                "ok",
            )
        }
        Err((RegisterError::BadToken, platform)) => (
            error(StatusCode::BAD_REQUEST, "bad_token"),
            platform,
            "bad_token",
        ),
        Err((RegisterError::BadRequest, platform)) => (
            error(StatusCode::BAD_REQUEST, "bad_request"),
            platform,
            "bad_request",
        ),
    }
}

/// The per-handle bucket's key: a digest, so the limiter holds no handle.
fn handle_key(handle: &str) -> [u8; 16] {
    let hash = digest(&SHA256, handle.as_bytes());
    let mut key = [0u8; 16];
    key.copy_from_slice(&hash.as_ref()[..16]);
    key
}

async fn send(State(gateway): State<Arc<Gateway>>, ClientIp(ip): ClientIp, body: Body) -> Response {
    let started = Instant::now();
    let (response, platform, outcome) = send_inner(&gateway, ip, body).await;
    gateway
        .metrics
        .inc(SEND, &[("platform", platform), ("outcome", outcome)]);
    tracing::debug!(
        target: "codeg_lib::push_gateway::http",
        platform,
        outcome,
        status = response.status().as_u16(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "send"
    );
    response
}

/// The answer, and the `platform` and `outcome` labels.
async fn send_inner(
    gateway: &Gateway,
    ip: IpAddr,
    body: Body,
) -> (Response, &'static str, &'static str) {
    if let Err(wait) = gateway.send_ip.try_acquire(&ip_key(ip), Instant::now()) {
        gateway.metrics.inc(RATE_LIMITED, &[("scope", "send_ip")]);
        return (limited(wait), "unknown", "rate_limited");
    }
    let tuning = &gateway.tuning;
    let bytes = match read_body(body, tuning.max_body, tuning.body_read_timeout).await {
        Ok(bytes) => bytes,
        Err(failure) => {
            let (response, outcome) = body_error(failure);
            return (response, "unknown", outcome);
        }
    };
    let request = match parse_send(&bytes) {
        Ok(request) => request,
        Err(SendError::TooLarge) => {
            return (
                error(StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
                "unknown",
                "too_large",
            )
        }
        Err(SendError::BadRequest) => {
            return (
                error(StatusCode::BAD_REQUEST, "bad_request"),
                "unknown",
                "bad_request",
            )
        }
    };
    // A handle that does not open never will: 410 lets the computer drop
    // the subscription, and the phone subscribes again when next opened.
    let opened: Opened = match gateway.handle_keys().open(&request.handle) {
        Ok(opened) => opened,
        Err(_) => {
            return (
                error(StatusCode::GONE, "handle_invalid"),
                "unknown",
                "handle_invalid",
            )
        }
    };
    let platform = opened.target.platform();
    if let Err(wait) = gateway
        .send_handle
        .try_acquire(&handle_key(&request.handle), Instant::now())
    {
        gateway
            .metrics
            .inc(RATE_LIMITED, &[("scope", "send_handle")]);
        return (limited(wait), platform, "rate_limited");
    }
    let Ok(_permit) = gateway.inflight.try_acquire() else {
        gateway.metrics.inc(RATE_LIMITED, &[("scope", "inflight")]);
        return (
            answer(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "busy"}),
                Some(1),
            ),
            platform,
            "busy",
        );
    };
    let verdict = gateway.deliver(&opened, &request.message).await;
    (verdict_response(verdict), platform, verdict.outcome())
}

/// The gateway's answer for an upstream verdict (design §3.3).
pub(crate) fn verdict_response(verdict: Verdict) -> Response {
    let retry = |wait: Option<u64>| Some(wait.unwrap_or(DEFAULT_RETRY_AFTER));
    match verdict {
        Verdict::Delivered => answer(StatusCode::CREATED, json!({}), None),
        Verdict::Gone => error(StatusCode::GONE, "gone"),
        Verdict::Throttled(wait) => answer(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": "rate_limited"}),
            retry(wait),
        ),
        Verdict::Config => answer(
            StatusCode::BAD_GATEWAY,
            json!({"error": "upstream_config"}),
            retry(None),
        ),
        Verdict::NoCredentials => answer(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "unavailable"}),
            retry(None),
        ),
        Verdict::Unavailable(wait) => answer(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "unavailable"}),
            retry(wait),
        ),
        Verdict::Error => answer(
            StatusCode::BAD_GATEWAY,
            json!({"error": "upstream"}),
            retry(None),
        ),
    }
}

/// Alive, and the handle keys parsed (the gateway does not start
/// otherwise). Docker's health check.
async fn healthz() -> Response {
    "ok\n".into_response()
}

/// Whether APNs and FCM accept our credentials; 503 when one of them
/// refused every time in the last five minutes.
async fn status(State(gateway): State<Arc<Gateway>>) -> Response {
    let (healthy, report) = gateway.status();
    let code = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(report)).into_response()
}

async fn metrics(State(gateway): State<Arc<Gateway>>) -> Response {
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        gateway.render_metrics(),
    )
        .into_response()
}

async fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found")
}

/// Nothing here is cacheable or meant to be sniffed.
async fn common_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

pub fn app(gateway: Arc<Gateway>) -> Router {
    Router::new()
        .route("/v1/register", post(register))
        .route("/v1/send", post(send))
        .route("/healthz", get(healthz))
        .route("/status", get(status))
        .fallback(not_found)
        .layer(axum::middleware::map_response(common_headers))
        .with_state(gateway)
}

/// The router of `--metrics-listen`.
pub fn metrics_app(gateway: Arc<Gateway>) -> Router {
    Router::new()
        .route("/metrics", get(metrics))
        .fallback(not_found)
        .layer(axum::middleware::map_response(common_headers))
        .with_state(gateway)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body_json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn the_gateway_side_of_the_table() {
        for (verdict, status, code, retry_after) in [
            (Verdict::Delivered, 201, None, None),
            (Verdict::Gone, 410, Some("gone"), None),
            (
                Verdict::Throttled(Some(30)),
                429,
                Some("rate_limited"),
                Some("30"),
            ),
            (
                Verdict::Throttled(None),
                429,
                Some("rate_limited"),
                Some("5"),
            ),
            (Verdict::Config, 502, Some("upstream_config"), Some("5")),
            (Verdict::NoCredentials, 503, Some("unavailable"), Some("5")),
            (
                Verdict::Unavailable(Some(9)),
                503,
                Some("unavailable"),
                Some("9"),
            ),
            (Verdict::Error, 502, Some("upstream"), Some("5")),
        ] {
            let response = verdict_response(verdict);
            assert_eq!(response.status().as_u16(), status, "{verdict:?}");
            assert_eq!(
                response
                    .headers()
                    .get(RETRY_AFTER)
                    .map(|value| value.to_str().unwrap().to_owned())
                    .as_deref(),
                retry_after,
                "{verdict:?}"
            );
            let body = body_json(response).await;
            match code {
                Some(code) => assert_eq!(body, json!({"error": code})),
                None => assert_eq!(body, json!({})),
            }
            // No configuration problem ever reaches the computer as a 4xx
            // (its classify treats 401/403/404/410 as expired).
            if matches!(verdict, Verdict::Config | Verdict::NoCredentials) {
                assert!(status >= 500);
            }
        }
    }

    #[test]
    fn forwarded_for_takes_the_rightmost_entry() {
        let mut headers = HeaderMap::new();
        headers.append(
            X_FORWARDED_FOR,
            HeaderValue::from_static("1.1.1.1, 2.2.2.2"),
        );
        headers.append(
            X_FORWARDED_FOR,
            HeaderValue::from_static("3.3.3.3, 4.4.4.4"),
        );
        assert_eq!(
            rightmost_forwarded_for(&headers),
            Some("4.4.4.4".parse().unwrap())
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            X_FORWARDED_FOR,
            HeaderValue::from_static("[2001:db8::1]:443"),
        );
        assert_eq!(
            rightmost_forwarded_for(&headers),
            Some("2001:db8::1".parse().unwrap())
        );
        headers.insert(X_FORWARDED_FOR, HeaderValue::from_static("garbage"));
        assert_eq!(rightmost_forwarded_for(&headers), None);
    }

    #[test]
    fn handle_keys_are_digests() {
        assert_eq!(handle_key("h1.a"), handle_key("h1.a"));
        assert_ne!(handle_key("h1.a"), handle_key("h1.b"));
    }

    #[tokio::test]
    async fn bodies_are_limited() {
        let ok = read_body(Body::from("12345"), 5, Duration::from_secs(1)).await;
        assert_eq!(ok.unwrap(), Bytes::from_static(b"12345"));
        let big = read_body(Body::from("123456"), 5, Duration::from_secs(1)).await;
        assert_eq!(big.unwrap_err(), BodyError::TooLarge);
    }
}
