//! Checking a self-hosted relay link before it is saved: `GET /v1`, then a
//! login with a throw-away identity, so the person learns what is wrong
//! (not a relay, wrong version, wrong mode, key refused, certificate) at the
//! moment they paste the link.

use std::error::Error as _;
use std::time::Duration;

use codeg_relay_proto::{
    feature, normalize_origin, AccessKey, Credential, HostIdentity, Limits, V1Info,
    PROTOCOL_VERSION,
};

use super::control::{close_politely, login, NORMAL_CLOSE};
use super::{is_loopback_origin, ws_url, OwnRelayProblem};

const PROBE_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// `GET /v1` is a few hundred bytes; anything far larger is not a relay.
const MAX_INFO_BYTES: usize = 64 * 1024;

/// What the check found on a working relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOk {
    /// Normalized origin.
    pub origin: String,
    /// The relay's software version (informational).
    pub version: String,
    /// `GET /v1` features.
    pub features: Vec<String>,
    /// What the relay granted the throw-away login.
    pub limits: Limits,
    /// The relay serves the Shell (can be a pairing link's origin).
    pub shell: bool,
}

/// Checks the self-hosted relay at `origin` with the access key `key`,
/// reaching it the way its link will (`LinkConfig::use_proxy`).
pub async fn probe_own_relay(
    origin: &str,
    key: &str,
    use_proxy: bool,
) -> Result<ProbeOk, OwnRelayProblem> {
    let origin = normalize_origin(origin).map_err(|_| OwnRelayProblem::InvalidLink)?;
    let key = AccessKey::parse(key).map_err(|_| OwnRelayProblem::InvalidLink)?;
    if origin.starts_with("http://") && !is_loopback_origin(&origin) {
        return Err(OwnRelayProblem::NotHttps);
    }
    let info = fetch_info(&origin, use_proxy).await?;
    if !info.has_feature(feature::ACCESS_KEY) {
        return Err(OwnRelayProblem::NoAccessKeyMode);
    }

    let identity = HostIdentity::generate().map_err(|_| OwnRelayProblem::Unreachable)?;
    let url = ws_url(&origin, "/v1/host").map_err(|_| OwnRelayProblem::NotHttps)?;
    let credential = Credential::AccessKey {
        key: key.as_str().to_string(),
    };
    // A throw-away login: nothing to take over later, so no continuation key.
    let (mut socket, ok) = login(&url, &origin, use_proxy, &identity, credential, None)
        .await
        .map_err(|fail| {
            tracing::info!(%origin, ?fail, "[relay] checking a self-hosted relay failed");
            fail.for_probe()
        })?;
    close_politely(&mut socket, NORMAL_CLOSE, "checked").await;
    Ok(ProbeOk {
        shell: info.has_feature(feature::SHELL),
        origin,
        version: info.version,
        features: info.features,
        limits: ok.limits,
    })
}

/// `GET <origin>/v1`, no redirects: with `use_proxy`, through the person's
/// proxy like the app's other HTTP clients (reqwest's system proxy, which
/// the WebSocket that follows uses too), else directly; a relay on this
/// computer always directly.
async fn fetch_info(origin: &str, use_proxy: bool) -> Result<V1Info, OwnRelayProblem> {
    let mut builder = reqwest::Client::builder();
    if !use_proxy || is_loopback_origin(origin) {
        builder = builder.no_proxy();
    }
    fetch_info_with(origin, builder).await
}

/// [`fetch_info`] with the proxy `builder` was given.
pub(super) async fn fetch_info_with(
    origin: &str,
    builder: reqwest::ClientBuilder,
) -> Result<V1Info, OwnRelayProblem> {
    let builder = builder
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_HTTP_TIMEOUT);
    let client = builder.build().map_err(|_| OwnRelayProblem::Unreachable)?;
    let mut response = client
        .get(format!("{origin}/v1"))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| {
            tracing::info!(%origin, error = %error_chain(&error), "[relay] GET /v1 failed");
            request_problem(&error)
        })?;
    let status = response.status();
    if status.is_server_error() {
        return Err(OwnRelayProblem::Unreachable);
    }
    if !status.is_success() {
        return Err(OwnRelayProblem::NotARelay);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| request_problem(&error))?
    {
        if body.len() + chunk.len() > MAX_INFO_BYTES {
            return Err(OwnRelayProblem::NotARelay);
        }
        body.extend_from_slice(&chunk);
    }
    parse_info(&body)
}

/// Reads `GET /v1`: another protocol version is told apart from "not a relay
/// at all" before the rest of the document is required.
pub(super) fn parse_info(body: &[u8]) -> Result<V1Info, OwnRelayProblem> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| OwnRelayProblem::NotARelay)?;
    let protocol = value
        .get("protocol")
        .and_then(serde_json::Value::as_u64)
        .ok_or(OwnRelayProblem::NotARelay)?;
    if protocol != u64::from(PROTOCOL_VERSION) {
        return Err(OwnRelayProblem::UnsupportedVersion);
    }
    serde_json::from_value(value).map_err(|_| OwnRelayProblem::NotARelay)
}

fn request_problem(error: &reqwest::Error) -> OwnRelayProblem {
    if error.is_redirect() {
        OwnRelayProblem::NotARelay
    } else if error.source().is_some_and(looks_like_tls) {
        OwnRelayProblem::Certificate
    } else {
        OwnRelayProblem::Unreachable
    }
}

/// reqwest does not type TLS failures; the TLS backends name them in their
/// messages (`certificate verify failed`, `The certificate was not
/// trusted`, `invalid peer certificate`, …). Only the causes are read:
/// reqwest's own message carries the URL, whose host could contain "tls".
fn looks_like_tls(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        let text = error.to_string().to_ascii_lowercase();
        if ["certificate", "x509", "ssl", "tls"]
            .iter()
            .any(|needle| text.contains(needle))
        {
            return true;
        }
        current = error.source();
    }
    false
}

fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut current = error.source();
    while let Some(error) = current {
        text.push_str(": ");
        text.push_str(&error.to_string());
        current = error.source();
    }
    text
}
