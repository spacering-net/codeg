//! What the phone asks a computer about its push subscription, over the
//! route the computer is reached by ([`Link`]):
//!
//! - `POST /api/push_get_status`: the subscription as it stands
//!   (`PushStatus`).
//! - `POST /api/push_native_subscribe` `{handle, platform, p256dh, auth,
//!   events, hideContent}`: subscribes (or updates) this phone; answers
//!   `PushStatus`.
//! - `POST /api/push_unsubscribe`: removes it; answers `PushStatus`.
//!
//! `PushStatus` is `{subscribed, events, hideContent, lastOkAt, lastError,
//! expired, kind}`. The page gets it as the computer gave it
//! ([`Status::raw`]); the phone reads the few fields it acts on.

use codeg_relay_client::Tunnel;
use serde::Deserialize;
use url::Url;

use super::PushError;
use crate::direct::{self, DirectError};

pub const STATUS_PATH: &str = "/api/push_get_status";
pub const SUBSCRIBE_PATH: &str = "/api/push_native_subscribe";
pub const UNSUBSCRIBE_PATH: &str = "/api/push_unsubscribe";

/// A way to a computer for these calls.
#[derive(Clone)]
pub enum Link {
    /// Its web service, as this phone's direct-access device.
    Direct {
        client: reqwest::Client,
        base: Url,
        token: String,
    },
    /// Its end-to-end encrypted tunnel through a relay, as this phone's
    /// relay device.
    Relay(Tunnel),
}

impl std::fmt::Debug for Link {
    // Never the token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct { base, .. } => f.debug_tuple("Direct").field(&base.as_str()).finish(),
            Self::Relay(_) => f.write_str("Relay"),
        }
    }
}

impl Link {
    async fn post(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<(u16, Vec<u8>), DirectError> {
        match self {
            Self::Direct {
                client,
                base,
                token,
            } => direct::post_json(client, base, token, path, body).await,
            Self::Relay(tunnel) => crate::relay::post_json(tunnel, path, body).await,
        }
    }
}

/// What the computer said of this phone's subscription.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// The computer's `PushStatus`, untouched.
    pub raw: serde_json::Value,
    pub subscribed: bool,
    /// The events subscribed to (every event when not subscribed: what a
    /// new subscription starts with).
    pub events: Vec<String>,
    pub hide_content: bool,
    /// The gateway told the computer the handle no longer works.
    pub expired: bool,
    /// `native` or `web`.
    pub kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusFields {
    #[serde(default)]
    subscribed: bool,
    #[serde(default)]
    events: Vec<String>,
    #[serde(default)]
    hide_content: bool,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    kind: Option<String>,
}

impl Status {
    fn parse(path: &str, body: &[u8]) -> Result<Self, PushError> {
        let raw: serde_json::Value = serde_json::from_slice(body)
            .map_err(|err| DirectError::NotCodeg(format!("{path}: {err}")))?;
        let fields: StatusFields = serde_json::from_value(raw.clone())
            .map_err(|err| DirectError::NotCodeg(format!("{path}: {err}")))?;
        Ok(Self {
            raw,
            subscribed: fields.subscribed,
            events: fields.events,
            hide_content: fields.hide_content,
            expired: fields.expired,
            kind: fields.kind,
        })
    }

    /// A native subscription the computer still sends to.
    pub fn is_live_native(&self) -> bool {
        self.subscribed && !self.expired && self.kind.as_deref() == Some("native")
    }
}

/// The subscription the phone hands a computer.
#[derive(Clone)]
pub struct NativeSubscription<'a> {
    pub handle: &'a str,
    /// `apns` or `fcm`.
    pub platform: &'a str,
    /// The key's public half (base64url, 65 bytes).
    pub p256dh: &'a str,
    /// base64url, 16 bytes.
    pub auth: &'a str,
    pub events: &'a [String],
    pub hide_content: bool,
}

#[derive(Deserialize)]
struct Refusal {
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// What a refusal of a `push_*` call means here.
fn refused(path: &str, status: u16, body: &[u8]) -> PushError {
    let refusal = serde_json::from_slice::<Refusal>(body).ok();
    let detail = refusal
        .as_ref()
        .and_then(|r| r.detail.clone().or_else(|| r.message.clone()))
        .unwrap_or_default();
    match (status, detail.as_str()) {
        (401, _) => PushError::Computer(DirectError::Unauthorized),
        // A Codeg before native push: it serves only relay devices' Web
        // Push, or has no such route.
        (403, "push_relay_only") => PushError::HostUnsupported,
        (404 | 405, _) if refusal.is_none() || path == SUBSCRIBE_PATH => PushError::HostUnsupported,
        _ => PushError::Refused {
            status,
            detail: if detail.is_empty() {
                format!("{path} answered {status}")
            } else {
                detail
            },
        },
    }
}

async fn call(link: &Link, path: &str, body: serde_json::Value) -> Result<Status, PushError> {
    let (status, bytes) = link.post(path, &body).await?;
    if status != 200 {
        return Err(refused(path, status, &bytes));
    }
    Status::parse(path, &bytes)
}

pub async fn status(link: &Link) -> Result<Status, PushError> {
    call(link, STATUS_PATH, serde_json::json!({})).await
}

pub async fn subscribe(
    link: &Link,
    subscription: &NativeSubscription<'_>,
) -> Result<Status, PushError> {
    let body = serde_json::json!({
        "handle": subscription.handle,
        "platform": subscription.platform,
        "p256dh": subscription.p256dh,
        "auth": subscription.auth,
        "events": subscription.events,
        "hideContent": subscription.hide_content,
    });
    call(link, SUBSCRIBE_PATH, body).await
}

pub async fn unsubscribe(link: &Link) -> Result<Status, PushError> {
    call(link, UNSUBSCRIBE_PATH, serde_json::json!({})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_computer_says() {
        let body = serde_json::json!({
            "subscribed": true,
            "events": ["turn_complete"],
            "hideContent": true,
            "lastOkAt": 5,
            "lastError": null,
            "expired": false,
            "kind": "native",
        });
        let status = Status::parse("/x", body.to_string().as_bytes()).unwrap();
        assert!(status.is_live_native());
        assert_eq!(status.events, ["turn_complete"]);
        assert!(status.hide_content);
        assert_eq!(status.raw, body);
        let web = Status::parse("/x", br#"{"subscribed":true,"events":[],"kind":"web"}"#).unwrap();
        assert!(!web.is_live_native());
        let expired = Status::parse(
            "/x",
            br#"{"subscribed":true,"expired":true,"kind":"native"}"#,
        )
        .unwrap();
        assert!(!expired.is_live_native());
        assert!(Status::parse("/x", b"<html>").is_err());
    }

    #[test]
    fn refusals_read_as_what_they_mean() {
        let error = |status: u16, body: &str| refused(SUBSCRIBE_PATH, status, body.as_bytes());
        assert!(matches!(
            error(
                403,
                r#"{"code":"permission_denied","message":"x","detail":"push_relay_only"}"#
            ),
            PushError::HostUnsupported
        ));
        assert!(matches!(error(404, ""), PushError::HostUnsupported));
        assert!(matches!(
            error(401, ""),
            PushError::Computer(DirectError::Unauthorized)
        ));
        match error(
            400,
            r#"{"code":"invalid_input","message":"m","detail":"bad_handle"}"#,
        ) {
            PushError::Refused { status, detail } => {
                assert_eq!((status, detail.as_str()), (400, "bad_handle"))
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            refused(
                STATUS_PATH,
                404,
                br#"{"code":"not_found","message":"x","detail":"push_not_subscribed"}"#
            ),
            PushError::Refused { status: 404, .. }
        ));
    }
}
