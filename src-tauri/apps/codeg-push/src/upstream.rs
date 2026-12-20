//! What APNs and FCM have in common: the message the gateway forwards and
//! what an upstream answer means for the computer that sent it (design
//! §3.3).

use std::fmt;
use std::time::Duration;

use axum::http::HeaderMap;

/// Longest upstream `Retry-After` passed on. Computers give up on waits over
/// 60 s anyway; this only keeps absurd values out.
const RETRY_AFTER_MAX_SECS: u64 = 3600;

/// One notification: the computer's aes128gcm ciphertext and how to send
/// it. `Debug` leaves the ciphertext out.
#[derive(Clone)]
pub(crate) struct Message {
    pub body: Vec<u8>,
    pub ttl: u32,
    pub urgent: bool,
    /// The collapse key (`apns-collapse-id`, FCM data `t`): at most 32
    /// base64url characters, already checked.
    pub topic: Option<String>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("body_len", &self.body.len())
            .field("ttl", &self.ttl)
            .field("urgent", &self.urgent)
            .finish_non_exhaustive()
    }
}

/// What an upstream's answer means, in the gateway's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// 201.
    Delivered,
    /// 410 `gone`: the platform confirmed the token is no longer valid.
    Gone,
    /// 429: the platform throttles; its `Retry-After` when it gave one.
    Throttled(Option<u64>),
    /// 502 `upstream_config`: refused for something that may be ours
    /// (credentials, topic, environment, project). Never 4xx, so the
    /// computer keeps the subscription.
    Config,
    /// 503 `unavailable`, counted as `upstream_config`: no usable
    /// credentials (the platform is not configured, or Google refuses our
    /// service account).
    NoCredentials,
    /// 503 `unavailable`: the platform says it is unavailable, or our
    /// credentials cannot be fetched right now.
    Unavailable(Option<u64>),
    /// 502 `upstream`: another 5xx, a network error or a timeout.
    Error,
}

impl Verdict {
    /// The `outcome` label of `push_send_total`.
    pub fn outcome(self) -> &'static str {
        match self {
            Verdict::Delivered => "delivered",
            Verdict::Gone => "gone",
            Verdict::Throttled(_) => "upstream_throttled",
            Verdict::Config | Verdict::NoCredentials => "upstream_config",
            Verdict::Unavailable(_) | Verdict::Error => "upstream_error",
        }
    }
}

/// An answer before credential handling: our credentials were refused as
/// expired, so the gateway refreshes them and sends once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Verdict(Verdict),
    CredentialExpired,
}

/// A `Retry-After` in seconds (the HTTP-date form is not used by APNs or
/// FCM and is ignored).
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(axum::http::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|secs| secs.min(RETRY_AFTER_MAX_SECS))
}

/// An upstream reason code fit for a log line: `BadDeviceToken`,
/// `SENDER_ID_MISMATCH`. Anything else (it would come from the network) is
/// replaced, so a log never carries text an upstream echoed back.
pub(crate) fn log_reason(reason: Option<&str>) -> &str {
    match reason {
        Some(reason)
            if !reason.is_empty()
                && reason.len() <= 64
                && reason
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') =>
        {
            reason
        }
        Some(_) => "other",
        None => "none",
    }
}

/// A network failure, described without its URL (APNs URLs carry the device
/// token).
pub(crate) fn network_error_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() || error.is_decode() {
        "body"
    } else {
        "request"
    }
}

/// Seconds since the Unix epoch.
pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// The HTTP client both platforms build on: no proxy from the environment
/// (the gateway talks to APNs and Google directly), bounded waits.
pub(crate) fn client_builder(timeout: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .user_agent(concat!("codeg-push/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(timeout.min(Duration::from_secs(5)))
        .timeout(timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn retry_after_takes_seconds_only() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert("retry-after", HeaderValue::from_static("30"));
        assert_eq!(retry_after(&headers), Some(30));
        headers.insert("retry-after", HeaderValue::from_static("999999"));
        assert_eq!(retry_after(&headers), Some(3600));
        headers.insert(
            "retry-after",
            HeaderValue::from_static("Wed, 21 Oct 2026 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn reasons_are_logged_only_when_they_look_like_codes() {
        assert_eq!(log_reason(Some("BadDeviceToken")), "BadDeviceToken");
        assert_eq!(log_reason(Some("SENDER_ID_MISMATCH")), "SENDER_ID_MISMATCH");
        assert_eq!(log_reason(Some("token abc is bad")), "other");
        assert_eq!(log_reason(Some(&"A".repeat(65))), "other");
        assert_eq!(log_reason(None), "none");
    }

    #[test]
    fn outcomes() {
        assert_eq!(Verdict::Config.outcome(), "upstream_config");
        assert_eq!(Verdict::NoCredentials.outcome(), "upstream_config");
        assert_eq!(Verdict::Unavailable(None).outcome(), "upstream_error");
        assert_eq!(Verdict::Throttled(Some(1)).outcome(), "upstream_throttled");
    }

    #[test]
    fn message_debug_hides_the_ciphertext() {
        let message = Message {
            body: b"ciphertext-bytes".to_vec(),
            ttl: 60,
            urgent: true,
            topic: Some("topic".into()),
        };
        let text = format!("{message:?}");
        assert!(!text.contains("ciphertext"), "{text}");
        assert!(!text.contains("topic"), "{text}");
    }
}
