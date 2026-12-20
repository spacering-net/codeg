//! FCM HTTP v1 (design §3.4): data-only messages to a Firebase
//! Installation ID, authorized with an OAuth access token the service
//! account's RS256 assertion buys.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::b64::b64_encode;
use crate::jwt::Rs256Key;
use crate::metrics::{Metrics, CREDENTIAL_REFRESH};
use crate::status::AuthHealth;
use crate::upstream::{
    client_builder, log_reason, network_error_kind, retry_after, unix_now, Answer, Message, Verdict,
};
use crate::PushError;

pub const FCM_URL: &str = "https://fcm.googleapis.com";
pub const OAUTH_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// Lifetime of the signed assertion (Google's maximum).
const ASSERTION_SECS: u64 = 3600;

/// The fields of a service-account JSON key the gateway uses.
#[derive(Deserialize)]
struct ServiceAccountFile {
    project_id: String,
    client_email: String,
    private_key: String,
    #[serde(default)]
    private_key_id: Option<String>,
    #[serde(default)]
    token_uri: Option<String>,
}

/// A Google service account allowed to send through FCM. `Debug` shows no
/// key.
pub struct ServiceAccount {
    pub project_id: String,
    pub client_email: String,
    pub private_key_id: Option<String>,
    pub token_uri: String,
    key: Rs256Key,
}

impl fmt::Debug for ServiceAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceAccount")
            .field("project_id", &self.project_id)
            .field("client_email", &self.client_email)
            .finish_non_exhaustive()
    }
}

impl ServiceAccount {
    pub fn parse(json: &[u8]) -> Result<ServiceAccount, PushError> {
        let file: ServiceAccountFile = serde_json::from_slice(json)
            .map_err(|error| PushError::Fcm(format!("not a service-account JSON key: {error}")))?;
        let non_empty = |value: String, name: &str| {
            if value.trim().is_empty() {
                Err(PushError::Fcm(format!("{name} is empty")))
            } else {
                Ok(value.trim().to_owned())
            }
        };
        let project_id = non_empty(file.project_id, "project_id")?;
        // It goes into the send URL's path.
        if !project_id.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.' || byte == b':'
        }) {
            return Err(PushError::Fcm(
                "project_id has unexpected characters".into(),
            ));
        }
        Ok(ServiceAccount {
            project_id,
            client_email: non_empty(file.client_email, "client_email")?,
            private_key_id: file.private_key_id.filter(|id| !id.trim().is_empty()),
            token_uri: file
                .token_uri
                .filter(|uri| !uri.trim().is_empty())
                .unwrap_or_else(|| OAUTH_URL.to_owned()),
            key: Rs256Key::from_pem(&file.private_key)
                .map_err(|error| PushError::Fcm(format!("private_key: {error}")))?,
        })
    }

    pub fn load(path: &Path) -> Result<ServiceAccount, PushError> {
        let bytes = std::fs::read(path).map_err(|source| PushError::Io {
            path: path.to_owned(),
            source,
        })?;
        ServiceAccount::parse(&bytes)
    }

    /// The signed assertion exchanged for an access token at `audience`.
    fn assertion(&self, audience: &str, now: u64) -> Option<String> {
        let mut header = json!({"alg": "RS256", "typ": "JWT"});
        if let Some(kid) = &self.private_key_id {
            header["kid"] = json!(kid);
        }
        let claims = json!({
            "iss": self.client_email,
            "scope": SCOPE,
            "aud": audience,
            "iat": now,
            "exp": now + ASSERTION_SECS,
        });
        self.key.sign(&header, &claims).ok()
    }
}

/// Why no access token is at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenFailure {
    /// Google refused the service account (4xx): ours to fix.
    Refused,
    /// Network error, 5xx, an unreadable answer: may pass.
    Unreachable,
}

#[derive(Default)]
struct TokenState {
    token: Option<AccessToken>,
    /// The last failed fetch, which is reused for `failure_backoff` so an
    /// outage does not turn every send into a token request.
    failure: Option<(Instant, TokenFailure)>,
}

struct AccessToken {
    value: String,
    expires: Instant,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

/// FCM's error body: `{"error": {"status": ..., "details": [{"@type":
/// ".../google.firebase.fcm.v1.FcmError", "errorCode": "UNREGISTERED"}]}}`.
#[derive(Deserialize)]
struct ErrorBody {
    error: Option<ErrorDetail>,
}

#[derive(Deserialize)]
struct ErrorDetail {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    details: Vec<serde_json::Value>,
}

impl ErrorBody {
    /// The FCM `errorCode`, else the Google API `status`.
    fn code(self) -> Option<String> {
        let error = self.error?;
        error
            .details
            .iter()
            .find_map(|detail| detail.get("errorCode")?.as_str().map(str::to_owned))
            .or(error.status)
    }
}

/// What FCM's answer means (design §3.3). Only 404 `UNREGISTERED` confirms
/// the installation is gone; every other 4xx may be ours (a wrong project,
/// a revoked key, a malformed request).
pub(crate) fn classify(status: u16, code: Option<&str>) -> Answer {
    match status {
        200..=299 => Answer::Verdict(Verdict::Delivered),
        404 if code == Some("UNREGISTERED") => Answer::Verdict(Verdict::Gone),
        429 => Answer::Verdict(Verdict::Throttled(None)),
        401 => Answer::CredentialExpired,
        400..=499 => Answer::Verdict(Verdict::Config),
        503 => Answer::Verdict(Verdict::Unavailable(None)),
        _ => Answer::Verdict(Verdict::Error),
    }
}

/// The FCM request: data only (the app decrypts and shows the notification
/// itself, in the foreground and the background alike), no collapse key
/// (FCM keeps only four per app instance; the app's notification tag `t`
/// does that job).
pub(crate) fn request_body(fid: &str, message: &Message) -> serde_json::Value {
    let mut data = json!({"e": b64_encode(&message.body)});
    if let Some(topic) = &message.topic {
        data["t"] = json!(topic);
    }
    json!({
        "message": {
            "fid": fid,
            "data": data,
            "android": {
                "priority": if message.urgent { "HIGH" } else { "NORMAL" },
                "ttl": format!("{}s", message.ttl),
            },
        }
    })
}

pub(crate) struct Fcm {
    account: ServiceAccount,
    client: reqwest::Client,
    send_url: String,
    oauth_url: String,
    /// How long an access token is used (Google's last an hour).
    token_lifetime: Duration,
    failure_backoff: Duration,
    /// Held across a fetch, so concurrent sends wait for one fetch.
    state: Mutex<TokenState>,
    pub health: AuthHealth,
}

impl Fcm {
    pub fn new(
        account: ServiceAccount,
        fcm_url: Option<&str>,
        oauth_url: Option<&str>,
        timeout: Duration,
        token_lifetime: Duration,
        failure_backoff: Duration,
    ) -> Result<Fcm, PushError> {
        let client = client_builder(timeout)
            .build()
            .map_err(|error| PushError::Http(error.to_string()))?;
        let send_url = format!(
            "{}/v1/projects/{}/messages:send",
            fcm_url.unwrap_or(FCM_URL).trim_end_matches('/'),
            account.project_id
        );
        let oauth_url = oauth_url
            .map(str::to_owned)
            .unwrap_or_else(|| account.token_uri.clone());
        Ok(Fcm {
            account,
            client,
            send_url,
            oauth_url,
            token_lifetime,
            failure_backoff,
            state: Mutex::new(TokenState::default()),
            health: AuthHealth::default(),
        })
    }

    /// A valid access token: the cached one, or a fresh one.
    async fn access_token(&self, metrics: &Metrics) -> Result<String, TokenFailure> {
        let mut state = self.state.lock().await;
        let now = Instant::now();
        if let Some(token) = &state.token {
            if now < token.expires {
                return Ok(token.value.clone());
            }
        }
        if let Some((at, failure)) = state.failure {
            if now.saturating_duration_since(at) < self.failure_backoff {
                return Err(failure);
            }
        }
        match self.fetch_token().await {
            Ok((value, expires_in)) => {
                metrics.inc(
                    CREDENTIAL_REFRESH,
                    &[("platform", "fcm"), ("outcome", "ok")],
                );
                tracing::debug!(
                    target: "codeg_lib::push_gateway::fcm",
                    "fetched a new access token"
                );
                let now = Instant::now();
                self.health.ok(now);
                state.failure = None;
                state.token = Some(AccessToken {
                    value: value.clone(),
                    expires: now + token_life(self.token_lifetime, expires_in),
                });
                Ok(value)
            }
            Err((failure, label)) => {
                metrics.inc(
                    CREDENTIAL_REFRESH,
                    &[("platform", "fcm"), ("outcome", "error")],
                );
                tracing::warn!(
                    target: "codeg_lib::push_gateway::fcm",
                    error = label,
                    "cannot get an FCM access token"
                );
                let now = Instant::now();
                self.health.failed(now, label);
                state.token = None;
                state.failure = Some((now, failure));
                Err(failure)
            }
        }
    }

    /// Fetches at start and whenever the token runs out, so `/status` knows
    /// about the service account before the first push needs it.
    pub async fn keep_token_fresh(&self, metrics: &Metrics) {
        loop {
            let _ = self.access_token(metrics).await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }

    /// Drops `rejected` if it is still the cached token.
    async fn invalidate(&self, rejected: &str) {
        let mut state = self.state.lock().await;
        if state
            .token
            .as_ref()
            .is_some_and(|token| token.value == rejected)
        {
            state.token = None;
        }
    }

    /// `(access token, expires_in)`, or why not with a `/status` label.
    async fn fetch_token(&self) -> Result<(String, Option<u64>), (TokenFailure, &'static str)> {
        let assertion = self
            .account
            .assertion(&self.oauth_url, unix_now())
            .ok_or((TokenFailure::Refused, "sign"))?;
        let response = self
            .client
            .post(&self.oauth_url)
            .form(&[
                ("grant_type", GRANT_TYPE),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|error| (TokenFailure::Unreachable, network_error_kind(&error)))?;
        let status = response.status();
        if status.is_client_error() {
            return Err((TokenFailure::Refused, "oauth_refused"));
        }
        if !status.is_success() {
            return Err((TokenFailure::Unreachable, "oauth_unavailable"));
        }
        let answer: TokenAnswer = response
            .json()
            .await
            .map_err(|_| (TokenFailure::Unreachable, "oauth_answer"))?;
        if answer.access_token.is_empty() {
            return Err((TokenFailure::Unreachable, "oauth_answer"));
        }
        Ok((answer.access_token, answer.expires_in))
    }

    /// Sends once more after FCM refused the access token; never more.
    pub async fn send(&self, fid: &str, message: &Message, metrics: &Metrics) -> Verdict {
        let body = request_body(fid, message);
        let mut refreshed = false;
        loop {
            let token = match self.access_token(metrics).await {
                Ok(token) => token,
                Err(TokenFailure::Refused) => return Verdict::NoCredentials,
                Err(TokenFailure::Unreachable) => return Verdict::Unavailable(None),
            };
            let started = Instant::now();
            let result = self
                .client
                .post(&self.send_url)
                .bearer_auth(&token)
                .json(&body)
                .send()
                .await;
            metrics.observe_upstream("fcm", started.elapsed());
            let response = match result {
                Ok(response) => response,
                Err(error) => {
                    tracing::warn!(
                        target: "codeg_lib::push_gateway::fcm",
                        error = network_error_kind(&error),
                        "FCM request failed"
                    );
                    return Verdict::Error;
                }
            };
            let status = response.status().as_u16();
            let wait = retry_after(response.headers());
            let code = if response.status().is_success() {
                None
            } else {
                response
                    .json::<ErrorBody>()
                    .await
                    .ok()
                    .and_then(ErrorBody::code)
            };
            let now = Instant::now();
            match status {
                401 | 403 => self.health.failed(now, auth_label(status, code.as_deref())),
                500..=599 => {}
                _ => self.health.ok(now),
            }
            match classify(status, code.as_deref()) {
                Answer::CredentialExpired if !refreshed => {
                    tracing::info!(
                        target: "codeg_lib::push_gateway::fcm",
                        "FCM refused the access token; fetching a new one"
                    );
                    self.invalidate(&token).await;
                    refreshed = true;
                }
                Answer::CredentialExpired | Answer::Verdict(Verdict::Config) => {
                    tracing::warn!(
                        target: "codeg_lib::push_gateway::fcm",
                        status,
                        reason = log_reason(code.as_deref()),
                        "FCM refused the request for a reason that may be our configuration"
                    );
                    return Verdict::Config;
                }
                Answer::Verdict(Verdict::Throttled(_)) => return Verdict::Throttled(wait),
                Answer::Verdict(Verdict::Unavailable(_)) => return Verdict::Unavailable(wait),
                Answer::Verdict(verdict) => return verdict,
            }
        }
    }
}

/// How long to use a token: `lifetime`, but never past what Google said
/// less a minute.
fn token_life(lifetime: Duration, expires_in: Option<u64>) -> Duration {
    match expires_in {
        Some(secs) if secs > 120 => lifetime.min(Duration::from_secs(secs - 60)),
        Some(secs) => lifetime.min(Duration::from_secs(secs / 2)),
        None => lifetime,
    }
}

/// The `/status` label of a 401 or 403.
fn auth_label(status: u16, code: Option<&str>) -> &'static str {
    match (status, code) {
        (_, Some("SENDER_ID_MISMATCH")) => "SENDER_ID_MISMATCH",
        (_, Some("THIRD_PARTY_AUTH_ERROR")) => "THIRD_PARTY_AUTH_ERROR",
        (_, Some("PERMISSION_DENIED")) => "PERMISSION_DENIED",
        (401, _) => "UNAUTHENTICATED",
        _ => "403",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_keys::{service_account_json, TEST_RSA_PEM};

    #[test]
    fn the_whole_fcm_table() {
        use Answer::{CredentialExpired, Verdict as V};
        for (status, code, expected) in [
            (200, None, V(Verdict::Delivered)),
            (404, Some("UNREGISTERED"), V(Verdict::Gone)),
            (404, Some("NOT_FOUND"), V(Verdict::Config)),
            (404, None, V(Verdict::Config)),
            (429, Some("QUOTA_EXCEEDED"), V(Verdict::Throttled(None))),
            (401, Some("UNAUTHENTICATED"), CredentialExpired),
            (401, Some("THIRD_PARTY_AUTH_ERROR"), CredentialExpired),
            (403, Some("SENDER_ID_MISMATCH"), V(Verdict::Config)),
            (403, Some("THIRD_PARTY_AUTH_ERROR"), V(Verdict::Config)),
            (403, Some("PERMISSION_DENIED"), V(Verdict::Config)),
            (400, Some("INVALID_ARGUMENT"), V(Verdict::Config)),
            (400, Some("UNREGISTERED"), V(Verdict::Config)),
            (500, Some("INTERNAL"), V(Verdict::Error)),
            (503, Some("UNAVAILABLE"), V(Verdict::Unavailable(None))),
        ] {
            assert_eq!(classify(status, code), expected, "{status} {code:?}");
        }
    }

    #[test]
    fn error_codes_come_from_the_fcm_detail_first() {
        let body: ErrorBody = serde_json::from_value(json!({
            "error": {
                "code": 404,
                "status": "NOT_FOUND",
                "details": [
                    {"@type": "type.googleapis.com/google.rpc.BadRequest"},
                    {"@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                     "errorCode": "UNREGISTERED"}
                ]
            }
        }))
        .unwrap();
        assert_eq!(body.code().as_deref(), Some("UNREGISTERED"));
        let body: ErrorBody =
            serde_json::from_value(json!({"error": {"status": "INVALID_ARGUMENT"}})).unwrap();
        assert_eq!(body.code().as_deref(), Some("INVALID_ARGUMENT"));
    }

    #[test]
    fn request_is_data_only_with_fid_and_priority() {
        let message = Message {
            body: vec![0xfb; 4],
            ttl: 3600,
            urgent: true,
            topic: Some("tp".into()),
        };
        assert_eq!(
            request_body("fid-1", &message),
            json!({"message": {
                "fid": "fid-1",
                "data": {"e": "+/v7+w==", "t": "tp"},
                "android": {"priority": "HIGH", "ttl": "3600s"},
            }})
        );
        let quiet = Message {
            urgent: false,
            topic: None,
            ttl: 21600,
            ..message
        };
        let body = request_body("fid-1", &quiet);
        assert_eq!(body["message"]["android"]["priority"], "NORMAL");
        assert_eq!(body["message"]["android"]["ttl"], "21600s");
        assert_eq!(body["message"]["data"], json!({"e": "+/v7+w=="}));
        assert!(body["message"].get("notification").is_none());
        assert!(body["message"]["android"].get("collapse_key").is_none());
        assert!(body["message"].get("token").is_none());
    }

    #[test]
    fn token_life_is_capped_by_google() {
        let fifty = Duration::from_secs(50 * 60);
        assert_eq!(token_life(fifty, Some(3599)), fifty);
        assert_eq!(token_life(fifty, Some(1800)), Duration::from_secs(1740));
        assert_eq!(token_life(fifty, Some(100)), Duration::from_secs(50));
        assert_eq!(token_life(fifty, None), fifty);
    }

    #[test]
    fn service_account_is_parsed_and_signs_assertions() {
        use ring::signature::RSA_PKCS1_2048_8192_SHA256;

        let account =
            ServiceAccount::parse(service_account_json("proj-1", None).as_bytes()).unwrap();
        assert_eq!(account.project_id, "proj-1");
        assert_eq!(account.token_uri, OAUTH_URL);
        let assertion = account.assertion(OAUTH_URL, 1_000).unwrap();
        let public = Rs256Key::from_pem(TEST_RSA_PEM).unwrap().public_key();
        let (header, claims) =
            crate::jwt::verify::verify(&assertion, &RSA_PKCS1_2048_8192_SHA256, &public).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["kid"], "test-key-id");
        assert_eq!(
            claims,
            json!({
                "iss": "sender@proj-1.iam.gserviceaccount.com",
                "scope": SCOPE,
                "aud": OAUTH_URL,
                "iat": 1_000,
                "exp": 4_600,
            })
        );
        assert!(!format!("{account:?}").contains("PRIVATE"));

        assert!(ServiceAccount::parse(b"{}").is_err());
        assert!(ServiceAccount::parse(service_account_json("a/b", None).as_bytes()).is_err());
    }
}
