//! APNs: HTTP/2 with an ES256 provider token (design §3.4).

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;

use crate::b64::{b64_encode, hex_encode};
use crate::handle::Target;
use crate::jwt::Es256Key;
use crate::metrics::{Metrics, CREDENTIAL_REFRESH};
use crate::status::AuthHealth;
use crate::upstream::{
    client_builder, log_reason, network_error_kind, retry_after, unix_now, Answer, Message, Verdict,
};
use crate::PushError;

pub const PRODUCTION_URL: &str = "https://api.push.apple.com";
pub const SANDBOX_URL: &str = "https://api.sandbox.push.apple.com";
/// The app's bundle id: Debug and release builds share it, only the
/// environment differs (kept in the handle's target).
pub const DEFAULT_TOPIC: &str = "app.codeg.ios";

/// Localization keys of the visible fallback the phone shows when its
/// Notification Service Extension cannot decrypt (it replaces them when it
/// can). Neither Apple nor the gateway sees any content.
const TITLE_LOC_KEY: &str = "PUSH_TITLE";
const BODY_LOC_KEY: &str = "PUSH_FALLBACK";

/// The `.p8` key and the ids Apple issued with it.
#[derive(Debug)]
pub struct ApnsCredentials {
    pub key: Es256Key,
    /// The key's Key ID (the JWT header's `kid`).
    pub key_id: String,
    /// The Team ID (the JWT's `iss`).
    pub team_id: String,
    /// `apns-topic`.
    pub topic: String,
}

impl ApnsCredentials {
    pub fn new(
        p8: &str,
        key_id: &str,
        team_id: &str,
        topic: &str,
    ) -> Result<ApnsCredentials, PushError> {
        let field = |value: &str, name: &'static str| {
            let value = value.trim();
            if value.is_empty() {
                Err(PushError::Apns(format!("{name} must not be empty")))
            } else {
                Ok(value.to_owned())
            }
        };
        Ok(ApnsCredentials {
            key: Es256Key::from_pem(p8).map_err(|error| PushError::Apns(error.to_string()))?,
            key_id: field(key_id, "--apns-key-id")?,
            team_id: field(team_id, "--apns-team-id")?,
            topic: field(topic, "--apns-topic")?,
        })
    }

    pub fn load(
        p8: &Path,
        key_id: &str,
        team_id: &str,
        topic: &str,
    ) -> Result<ApnsCredentials, PushError> {
        let pem = std::fs::read_to_string(p8).map_err(|source| PushError::Io {
            path: p8.to_owned(),
            source,
        })?;
        ApnsCredentials::new(&pem, key_id, team_id, topic)
    }
}

/// A provider token and when it was signed.
struct ProviderToken {
    jwt: String,
    minted: Instant,
}

/// APNs' error body.
#[derive(Deserialize)]
struct ErrorBody {
    reason: Option<String>,
}

pub(crate) struct Apns {
    credentials: ApnsCredentials,
    client: reqwest::Client,
    production_url: String,
    sandbox_url: String,
    /// Apple wants a new token every 20 to 60 minutes and refuses one
    /// refreshed more often than every 20.
    refresh: Duration,
    token: Mutex<Option<ProviderToken>>,
    pub health: AuthHealth,
}

/// What APNs' answer means (design §3.3). Only a 410 confirms the token is
/// gone; every other 4xx may be ours (a token of the other environment
/// comes back as 400 `BadDeviceToken`), so the computer must keep the
/// subscription.
pub(crate) fn classify(status: u16, reason: Option<&str>) -> Answer {
    match status {
        200..=299 => Answer::Verdict(Verdict::Delivered),
        410 => Answer::Verdict(Verdict::Gone),
        429 => Answer::Verdict(Verdict::Throttled(None)),
        403 if reason == Some("ExpiredProviderToken") => Answer::CredentialExpired,
        400..=499 => Answer::Verdict(Verdict::Config),
        503 => Answer::Verdict(Verdict::Unavailable(None)),
        _ => Answer::Verdict(Verdict::Error),
    }
}

/// The JSON APNs gets: only localization keys in `alert` (the NSE needs an
/// alert and `mutable-content` to run), the ciphertext in `e`.
pub(crate) fn payload(message: &Message) -> serde_json::Value {
    json!({
        "aps": {
            "alert": {"title-loc-key": TITLE_LOC_KEY, "loc-key": BODY_LOC_KEY},
            "mutable-content": 1,
            "sound": "default",
        },
        "e": b64_encode(&message.body),
    })
}

/// `apns-expiration`: when APNs stops trying. 0 means once, not stored.
pub(crate) fn expiration(ttl: u32, now: u64) -> u64 {
    if ttl == 0 {
        0
    } else {
        now + u64::from(ttl)
    }
}

impl Apns {
    pub fn new(
        credentials: ApnsCredentials,
        url_override: Option<&str>,
        timeout: Duration,
        refresh: Duration,
    ) -> Result<Apns, PushError> {
        // HTTP/2 only: over TLS that is ALPN `h2` (what APNs requires); a
        // test override on plain http:// speaks h2c.
        let client = client_builder(timeout)
            .http2_prior_knowledge()
            // One connection per host, kept warm between pushes.
            .http2_keep_alive_interval(Duration::from_secs(60))
            .http2_keep_alive_while_idle(true)
            .pool_idle_timeout(None::<Duration>)
            .build()
            .map_err(|error| PushError::Http(error.to_string()))?;
        let base = |default: &str| {
            url_override
                .unwrap_or(default)
                .trim_end_matches('/')
                .to_owned()
        };
        Ok(Apns {
            credentials,
            client,
            production_url: base(PRODUCTION_URL),
            sandbox_url: base(SANDBOX_URL),
            refresh,
            token: Mutex::new(None),
            health: AuthHealth::default(),
        })
    }

    /// The cached provider token, or a new one when it is `refresh` old.
    pub fn provider_token(&self, now: Instant, metrics: &Metrics) -> Option<String> {
        let mut slot = self.token.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(token) = slot.as_ref() {
            if now.saturating_duration_since(token.minted) < self.refresh {
                return Some(token.jwt.clone());
            }
        }
        let header = json!({"alg": "ES256", "kid": self.credentials.key_id});
        let claims = json!({"iss": self.credentials.team_id, "iat": unix_now()});
        match self.credentials.key.sign(&header, &claims) {
            Ok(jwt) => {
                metrics.inc(
                    CREDENTIAL_REFRESH,
                    &[("platform", "apns"), ("outcome", "ok")],
                );
                tracing::debug!(
                    target: "codeg_lib::push_gateway::apns",
                    "signed a new provider token"
                );
                *slot = Some(ProviderToken {
                    jwt: jwt.clone(),
                    minted: now,
                });
                Some(jwt)
            }
            Err(error) => {
                metrics.inc(
                    CREDENTIAL_REFRESH,
                    &[("platform", "apns"), ("outcome", "error")],
                );
                tracing::error!(
                    target: "codeg_lib::push_gateway::apns",
                    %error,
                    "cannot sign a provider token"
                );
                None
            }
        }
    }

    /// Drops `rejected` if it is still the cached token, so the next call
    /// signs a new one (concurrent sends that saw the same rejection sign
    /// only one).
    fn invalidate(&self, rejected: &str) {
        let mut slot = self.token.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|token| token.jwt == rejected) {
            *slot = None;
        }
    }

    fn url(&self, target: Target, token: &[u8]) -> String {
        let base = match target {
            Target::ApnsSandbox => &self.sandbox_url,
            _ => &self.production_url,
        };
        format!("{base}/3/device/{}", hex_encode(token))
    }

    /// Sends once more after an expired provider token; never more.
    pub async fn send(
        &self,
        target: Target,
        token: &[u8],
        message: &Message,
        metrics: &Metrics,
    ) -> Verdict {
        let mut refreshed = false;
        loop {
            let Some(jwt) = self.provider_token(Instant::now(), metrics) else {
                self.health.failed(Instant::now(), "sign");
                return Verdict::NoCredentials;
            };
            let (status, reason, wait) =
                match self.post(&jwt, target, token, message, metrics).await {
                    Ok(answer) => answer,
                    Err(kind) => {
                        tracing::warn!(
                            target: "codeg_lib::push_gateway::apns",
                            error = kind,
                            "APNs request failed"
                        );
                        return Verdict::Error;
                    }
                };
            let now = Instant::now();
            match status {
                403 => self.health.failed(now, auth_label(reason.as_deref())),
                500..=599 => {}
                _ => self.health.ok(now),
            }
            match classify(status, reason.as_deref()) {
                Answer::CredentialExpired if !refreshed => {
                    tracing::info!(
                        target: "codeg_lib::push_gateway::apns",
                        "APNs says the provider token expired; signing a new one"
                    );
                    self.invalidate(&jwt);
                    refreshed = true;
                }
                Answer::CredentialExpired => {
                    warn_config(status, reason.as_deref());
                    return Verdict::Config;
                }
                Answer::Verdict(Verdict::Config) => {
                    warn_config(status, reason.as_deref());
                    return Verdict::Config;
                }
                Answer::Verdict(Verdict::Throttled(_)) => return Verdict::Throttled(wait),
                Answer::Verdict(Verdict::Unavailable(_)) => return Verdict::Unavailable(wait),
                Answer::Verdict(verdict) => return verdict,
            }
        }
    }

    /// One request: `(status, reason, retry-after)`, or the kind of network
    /// failure.
    async fn post(
        &self,
        jwt: &str,
        target: Target,
        token: &[u8],
        message: &Message,
        metrics: &Metrics,
    ) -> Result<(u16, Option<String>, Option<u64>), &'static str> {
        let mut request = self
            .client
            .post(self.url(target, token))
            .bearer_auth(jwt)
            .header("apns-push-type", "alert")
            .header("apns-topic", &self.credentials.topic)
            .header("apns-priority", if message.urgent { "10" } else { "5" })
            .header(
                "apns-expiration",
                expiration(message.ttl, unix_now()).to_string(),
            )
            .json(&payload(message));
        if let Some(topic) = &message.topic {
            request = request.header("apns-collapse-id", topic);
        }
        let started = Instant::now();
        let result = request.send().await;
        metrics.observe_upstream("apns", started.elapsed());
        let response = result.map_err(|error| network_error_kind(&error))?;
        let status = response.status().as_u16();
        let wait = retry_after(response.headers());
        let reason = if response.status().is_success() {
            None
        } else {
            response
                .json::<ErrorBody>()
                .await
                .ok()
                .and_then(|body| body.reason)
        };
        Ok((status, reason, wait))
    }
}

/// The `/status` label of a 403.
fn auth_label(reason: Option<&str>) -> &'static str {
    match reason {
        Some("ExpiredProviderToken") => "ExpiredProviderToken",
        Some("InvalidProviderToken") => "InvalidProviderToken",
        Some("MissingProviderToken") => "MissingProviderToken",
        Some("BadEnvironmentKeyInToken") => "BadEnvironmentKeyInToken",
        Some("Forbidden") => "Forbidden",
        _ => "403",
    }
}

fn warn_config(status: u16, reason: Option<&str>) {
    tracing::warn!(
        target: "codeg_lib::push_gateway::apns",
        status,
        reason = log_reason(reason),
        "APNs refused the request for a reason that may be our configuration"
    );
}

#[cfg(test)]
mod tests {
    use ring::signature::ECDSA_P256_SHA256_FIXED;

    use super::*;
    use crate::jwt::{generate_p8, verify::verify};

    fn apns(refresh: Duration) -> Apns {
        let credentials =
            ApnsCredentials::new(&generate_p8(), "KEYID12345", "9L8S788XMV", DEFAULT_TOPIC)
                .unwrap();
        Apns::new(credentials, None, Duration::from_secs(5), refresh).unwrap()
    }

    #[test]
    fn the_whole_apns_table() {
        use Answer::{CredentialExpired, Verdict as V};
        for (status, reason, expected) in [
            (200, None, V(Verdict::Delivered)),
            (410, Some("Unregistered"), V(Verdict::Gone)),
            (410, Some("ExpiredToken"), V(Verdict::Gone)),
            (429, Some("TooManyRequests"), V(Verdict::Throttled(None))),
            (403, Some("ExpiredProviderToken"), CredentialExpired),
            (403, Some("InvalidProviderToken"), V(Verdict::Config)),
            (403, Some("MissingProviderToken"), V(Verdict::Config)),
            (403, Some("BadCertificateEnvironment"), V(Verdict::Config)),
            (403, None, V(Verdict::Config)),
            (400, Some("BadDeviceToken"), V(Verdict::Config)),
            (400, Some("DeviceTokenNotForTopic"), V(Verdict::Config)),
            (400, Some("BadTopic"), V(Verdict::Config)),
            (400, Some("TopicDisallowed"), V(Verdict::Config)),
            (400, Some("BadCollapseId"), V(Verdict::Config)),
            (404, Some("BadPath"), V(Verdict::Config)),
            (405, Some("MethodNotAllowed"), V(Verdict::Config)),
            (413, Some("PayloadTooLarge"), V(Verdict::Config)),
            (500, Some("InternalServerError"), V(Verdict::Error)),
            (502, None, V(Verdict::Error)),
            (
                503,
                Some("ServiceUnavailable"),
                V(Verdict::Unavailable(None)),
            ),
            (503, Some("Shutdown"), V(Verdict::Unavailable(None))),
        ] {
            assert_eq!(classify(status, reason), expected, "{status} {reason:?}");
        }
    }

    #[test]
    fn payload_carries_only_loc_keys_and_the_ciphertext() {
        let message = Message {
            body: vec![0xfb; 4],
            ttl: 3600,
            urgent: true,
            topic: Some("abc".into()),
        };
        assert_eq!(
            payload(&message),
            json!({
                "aps": {
                    "alert": {"title-loc-key": "PUSH_TITLE", "loc-key": "PUSH_FALLBACK"},
                    "mutable-content": 1,
                    "sound": "default",
                },
                "e": "+/v7+w==",
            })
        );
    }

    #[test]
    fn expiration_is_now_plus_ttl() {
        assert_eq!(expiration(3600, 1_000), 4_600);
        assert_eq!(expiration(0, 1_000), 0);
    }

    #[test]
    fn urls_follow_the_environment() {
        let apns = apns(Duration::from_secs(2400));
        assert_eq!(
            apns.url(Target::ApnsProduction, &[0xab, 0x01]),
            "https://api.push.apple.com/3/device/ab01"
        );
        assert_eq!(
            apns.url(Target::ApnsSandbox, &[0xab, 0x01]),
            "https://api.sandbox.push.apple.com/3/device/ab01"
        );
    }

    #[test]
    fn provider_token_is_signed_cached_and_refreshed() {
        let apns = apns(Duration::from_secs(40 * 60));
        let metrics = Metrics::default();
        let start = Instant::now();
        let first = apns.provider_token(start, &metrics).unwrap();
        let public = apns.credentials.key.public_key();
        let (header, claims) = verify(&first, &ECDSA_P256_SHA256_FIXED, &public).unwrap();
        assert_eq!(header, json!({"alg": "ES256", "kid": "KEYID12345"}));
        assert_eq!(claims["iss"], "9L8S788XMV");
        let iat = claims["iat"].as_u64().unwrap();
        assert!(iat.abs_diff(unix_now()) < 60);

        // Reused for 40 minutes.
        let later = start + Duration::from_secs(39 * 60);
        assert_eq!(apns.provider_token(later, &metrics).unwrap(), first);
        assert_eq!(
            metrics.get(
                CREDENTIAL_REFRESH,
                &[("platform", "apns"), ("outcome", "ok")]
            ),
            1
        );
        // Then a new one.
        let renewed = apns
            .provider_token(start + Duration::from_secs(40 * 60), &metrics)
            .unwrap();
        assert_ne!(renewed, first);
        assert_eq!(
            metrics.get(
                CREDENTIAL_REFRESH,
                &[("platform", "apns"), ("outcome", "ok")]
            ),
            2
        );

        // Invalidating a token that is no longer cached changes nothing;
        // invalidating the cached one makes the next call sign.
        apns.invalidate(&first);
        let now = start + Duration::from_secs(41 * 60);
        assert_eq!(apns.provider_token(now, &metrics).unwrap(), renewed);
        apns.invalidate(&renewed);
        assert_ne!(apns.provider_token(now, &metrics).unwrap(), renewed);
    }

    #[test]
    fn credentials_need_their_ids() {
        assert!(ApnsCredentials::new(&generate_p8(), " ", "TEAM", DEFAULT_TOPIC).is_err());
        assert!(ApnsCredentials::new(&generate_p8(), "KEY", "", DEFAULT_TOPIC).is_err());
        assert!(ApnsCredentials::new("not a key", "KEY", "TEAM", DEFAULT_TOPIC).is_err());
    }
}
