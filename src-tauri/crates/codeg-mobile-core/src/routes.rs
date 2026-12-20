//! Adding a computer's other route by itself: the user scans one code, and
//! the phone asks the computer for the other way in (`/api/native/*` on the
//! computer, `web::handlers::native_routes`).
//!
//! - Reached through a relay, the phone asks through its tunnel for direct
//!   access ([`direct_route`]): a device token and the addresses to use it
//!   at.
//! - Reached directly, it asks for a relay pairing of its own
//!   ([`relay_route`]), made for a Noise key it generated first; pairing with
//!   it needs no approval.
//!
//! The computer puts the new device into the phone's device group, so it
//! lists the phone once and removing it removes every way in. A request
//! moments after the user allowed the phone is granted at once; later ones
//! the computer asks its user about, and the call waits for the answer.

use std::time::Duration;

use codeg_relay_client::Tunnel;
use serde::Deserialize;
use url::Url;

use crate::direct::{classify, endpoint, is_device_token, DirectError};

/// The computer may ask its user (five minutes); the phone waits a little
/// longer.
const APPROVAL_WAIT: Duration = Duration::from_secs(330);

/// A relay pairing the computer made for this phone alone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayGrant {
    /// The pairing link (`<shell>/#pair=…`), for
    /// `codeg_relay_client::begin_pairing`.
    pub link: String,
    /// Unix ms.
    pub expires_at: i64,
    #[serde(default)]
    pub relay_host_id: Option<String>,
}

/// Direct access the computer made for this phone.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectGrant {
    pub name: String,
    /// Its base addresses, best first.
    pub urls: Vec<String>,
    /// This phone's entry among the computer's direct-access devices.
    pub id: i32,
    /// The device token (`cdt_…`).
    pub token: String,
    #[serde(default)]
    pub relay_host_id: Option<String>,
}

impl std::fmt::Debug for DirectGrant {
    // The token is a credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectGrant")
            .field("name", &self.name)
            .field("urls", &self.urls)
            .field("id", &self.id)
            .field("relay_host_id", &self.relay_host_id)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Refusal {
    #[serde(default)]
    error: String,
}

/// What a refusal of `/api/native/*` means here.
fn refused(path: &str, status: u16, body: &[u8]) -> DirectError {
    let reason = serde_json::from_slice::<Refusal>(body)
        .map(|r| r.error)
        .unwrap_or_default();
    match (status, reason.as_str()) {
        (401, _) | (403, "not_allowed") => DirectError::Unauthorized,
        (403, _) => DirectError::Denied,
        (404, "relay_off") => DirectError::RelayOff,
        (404, "direct_off") => DirectError::DirectOff,
        (408, _) => DirectError::ApprovalTimeout,
        (409, _) => DirectError::DevicesFull,
        (429, _) => DirectError::Busy,
        (503, _) => DirectError::NoOnlineRelay,
        _ => DirectError::NotCodeg(format!("{path} answered {status}")),
    }
}

/// Asks the computer reached directly at `base` (with this phone's device
/// `token`) for a relay pairing made for the Noise key `noise_pk` (base64url
/// of its public half).
pub async fn relay_route(
    client: &reqwest::Client,
    base: &Url,
    token: &str,
    noise_pk: &str,
) -> Result<RelayGrant, DirectError> {
    const PATH: &str = "/api/native/relay-route";
    let res = client
        .post(endpoint(base, PATH)?)
        .bearer_auth(token)
        .header("x-requested-with", "XMLHttpRequest")
        .timeout(APPROVAL_WAIT)
        .json(&serde_json::json!({ "noisePk": noise_pk }))
        .send()
        .await
        .map_err(classify)?;
    let status = res.status().as_u16();
    let body = res.bytes().await.map_err(classify)?;
    if status != 200 {
        return Err(refused(PATH, status, &body));
    }
    serde_json::from_slice(&body).map_err(|err| DirectError::NotCodeg(format!("{PATH}: {err}")))
}

/// Asks the computer at the other end of `tunnel` for direct access.
pub async fn direct_route(tunnel: &Tunnel) -> Result<DirectGrant, DirectError> {
    const PATH: &str = "/api/native/direct-route";
    let (status, body) = tokio::time::timeout(
        APPROVAL_WAIT,
        crate::relay::post_json(tunnel, PATH, &serde_json::json!({})),
    )
    .await
    .map_err(|_| DirectError::ApprovalTimeout)??;
    if status != 200 {
        return Err(refused(PATH, status, &body));
    }
    let grant: DirectGrant = serde_json::from_slice(&body)
        .map_err(|err| DirectError::NotCodeg(format!("{PATH}: {err}")))?;
    if !is_device_token(&grant.token) || grant.urls.is_empty() {
        return Err(DirectError::NotCodeg(format!("{PATH}: no usable grant")));
    }
    Ok(grant)
}

/// Asks the computer at the other end of `tunnel` to forget this phone:
/// what removing a computer reached only through a relay does. The tunnel
/// closes soon after.
pub async fn forget(tunnel: &Tunnel) -> Result<(), DirectError> {
    const PATH: &str = "/api/native/forget";
    let (status, body) = crate::relay::post_json(tunnel, PATH, &serde_json::json!({})).await?;
    if status != 200 {
        return Err(refused(PATH, status, &body));
    }
    Ok(())
}

/// Tells the computer at the other end of `tunnel` (reached as this phone's
/// relay device) that this phone's direct-access device is the one with
/// `direct_token`: the computer groups the two, listing them once and
/// revoking them together. Holding both is the proof that they are one
/// phone. Asking again changes nothing.
pub async fn group(tunnel: &Tunnel, direct_token: &str) -> Result<(), DirectError> {
    const PATH: &str = "/api/native/group";
    let body = serde_json::json!({ "directToken": direct_token });
    let (status, body) = crate::relay::post_json(tunnel, PATH, &body).await?;
    if status != 200 {
        return Err(refused(PATH, status, &body));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_read_as_what_the_launcher_says() {
        let cases: [(u16, &str, &str); 10] = [
            (403, "denied", "denied"),
            (403, "not_allowed", "unauthorized"),
            (401, "", "unauthorized"),
            (404, "relay_off", "relay_off"),
            (404, "direct_off", "direct_off"),
            (408, "timeout", "approval_timeout"),
            (409, "devices_full", "devices_full"),
            (429, "busy", "busy"),
            (503, "no_online_relay", "no_online_relay"),
            (500, "failed", "not_codeg"),
        ];
        for (status, reason, code) in cases {
            let body = serde_json::json!({ "error": reason }).to_string();
            assert_eq!(
                refused("/x", status, body.as_bytes()).code(),
                code,
                "{status} {reason}"
            );
        }
    }

    #[test]
    fn a_direct_grant_does_not_show_its_token() {
        let grant = DirectGrant {
            name: "Mac".into(),
            urls: vec!["http://10.0.0.2:3080".into()],
            id: 3,
            token: "cdt_secret".into(),
            relay_host_id: None,
        };
        assert!(!format!("{grant:?}").contains("cdt_secret"));
    }

    mod against_a_fake_computer {
        use super::super::*;
        use axum::http::{HeaderMap, StatusCode};
        use axum::{routing::post, Json, Router};

        async fn serve(router: Router) -> Url {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Url::parse(&format!("http://{addr}")).unwrap()
        }

        #[tokio::test]
        async fn asks_for_a_relay_pairing_for_its_key() {
            let router = Router::new().route(
                "/api/native/relay-route",
                post(
                    |headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default();
                        if auth != "Bearer cdt_phone" || body["noisePk"] != "the-key" {
                            return Err(StatusCode::FORBIDDEN);
                        }
                        Ok(Json(serde_json::json!({
                            "link": "https://relay.example/#pair=x",
                            "expiresAt": 5,
                            "relayHostId": "hid",
                        })))
                    },
                ),
            );
            let base = serve(router).await;
            let client = crate::direct::api_client();
            let grant = relay_route(&client, &base, "cdt_phone", "the-key")
                .await
                .unwrap();
            assert_eq!(grant.link, "https://relay.example/#pair=x");
            assert_eq!(grant.relay_host_id.as_deref(), Some("hid"));
            let err = relay_route(&client, &base, "cdt_other", "the-key")
                .await
                .unwrap_err();
            assert_eq!(err, DirectError::Denied);
        }
    }
}
