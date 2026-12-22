//! Reaching a computer's web service directly: on the LAN, or at an HTTPS
//! address of its own.
//!
//! Pairing takes the computer's shared access token once and exchanges it for
//! a device token of this phone's own (`cdt_…`), which is all the phone keeps:
//! the computer can then remove this phone alone, and the shared token is
//! never stored here.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

/// The computer's device tokens start with this.
pub const DEVICE_TOKEN_PREFIX: &str = "cdt_";
/// The probe and the pairing calls give up after this long.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// `POST /api/direct/pair` waits up to five minutes for the user on the
/// computer; the phone waits a little longer than that.
const APPROVAL_WAIT: Duration = Duration::from_secs(330);

/// Why a computer could not be added or opened. `code` is what the launcher
/// keys its message on; `detail` is for the diagnostics line under it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirectError {
    #[error("not a web address: {0}")]
    InvalidUrl(String),
    #[error("plain http needs the user's consent")]
    PlaintextNotAccepted,
    #[error("the computer could not be reached: {0}")]
    Unreachable(String),
    /// The phone kept Codeg off the local network: the user did not allow
    /// it to reach devices there (iOS: Settings, Codeg, Local Network;
    /// Android 17 and later: the app's "Nearby devices" permission).
    #[error("the phone keeps Codeg off the local network: {0}")]
    LocalNetworkDenied(String),
    #[error("the computer's certificate is not trusted: {0}")]
    Certificate(String),
    #[error("the computer did not accept the token")]
    Unauthorized,
    #[error("the computer has as many devices as it takes")]
    DevicesFull,
    #[error("the computer runs Codeg {version}, too old for this app")]
    HostTooOld { version: String },
    #[error("the address does not answer like Codeg: {0}")]
    NotCodeg(String),
    #[error("the computer's user did not allow this phone")]
    Denied,
    #[error("nobody answered the request on the computer in time")]
    ApprovalTimeout,
    #[error("the pairing code was used or has expired")]
    LinkExpired,
    #[error("too many attempts; wait a minute")]
    RateLimited,
    #[error("direct access is off on the computer")]
    DirectOff,
    #[error("relay access is off on the computer")]
    RelayOff,
    #[error("none of the computer's relays is online")]
    NoOnlineRelay,
    #[error("the computer is already asking its user about this phone")]
    Busy,
}

impl DirectError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "invalid_url",
            Self::PlaintextNotAccepted => "plaintext_not_accepted",
            Self::Unreachable(_) => "unreachable",
            Self::LocalNetworkDenied(_) => "local_network",
            Self::Certificate(_) => "certificate",
            Self::Unauthorized => "unauthorized",
            Self::DevicesFull => "devices_full",
            Self::HostTooOld { .. } => "host_too_old",
            Self::NotCodeg(_) => "not_codeg",
            Self::Denied => "denied",
            Self::ApprovalTimeout => "approval_timeout",
            Self::LinkExpired => "link_expired",
            Self::RateLimited => "rate_limited",
            Self::DirectOff => "direct_off",
            Self::RelayOff => "relay_off",
            Self::NoOnlineRelay => "no_online_relay",
            Self::Busy => "busy",
        }
    }
}

/// Turns what the user typed or scanned into the computer's base URL:
/// `http://` when no scheme is given, no credentials in it, no query or
/// fragment, no trailing slash. A path is kept (a computer behind a reverse
/// proxy under `/codeg`).
pub fn normalize_base_url(input: &str) -> Result<Url, DirectError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DirectError::InvalidUrl(String::new()));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme)
        .map_err(|err| DirectError::InvalidUrl(format!("{input}: {err}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(DirectError::InvalidUrl(format!("{input}: not http(s)")));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(DirectError::InvalidUrl(format!("{input}: no host")));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DirectError::InvalidUrl(format!(
            "{input}: credentials in the address"
        )));
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(&path);
    Ok(url)
}

/// `base` without its trailing slash: what [`crate::hosts::DirectRoute`]
/// keeps and what request paths are appended to.
pub fn base_string(base: &Url) -> String {
    base.as_str().trim_end_matches('/').to_string()
}

/// How long [`probe_client`] waits for the computer to take the connection:
/// on the same network it does at once, so longer means "not here".
pub const QUICK_CONNECT: Duration = Duration::from_millis(300);

/// The client the pairing calls use. TLS by rustls with the public roots;
/// a self-signed computer is refused (certificate pinning comes with the
/// launcher's fingerprint confirmation).
pub fn api_client() -> reqwest::Client {
    api_client_for(&format!("CodegMobile/{}", env!("CARGO_PKG_VERSION")))
}

/// [`api_client`] that names the phone as `user_agent` (what the computer
/// lists the phone as, [`crate::device::user_agent`]).
pub fn api_client_for(user_agent: &str) -> reqwest::Client {
    client(user_agent, CALL_TIMEOUT)
}

/// A client for trying the direct route before the relay: it gives up on a
/// computer that does not take the connection within [`QUICK_CONNECT`].
pub fn probe_client(user_agent: &str) -> reqwest::Client {
    client(user_agent, QUICK_CONNECT)
}

fn client(user_agent: &str, connect_timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(connect_timeout)
        .timeout(CALL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        // Phones have no proxy environment; a developer machine running the
        // tests often does, and it must not swallow loopback calls.
        .no_proxy()
        .build()
        .expect("a reqwest client with static settings builds")
}

/// What `/api/health` says about the computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHealth {
    pub version: String,
    /// The [`crate::NATIVE_CONTRACT`] the computer's `/mobile` page speaks;
    /// zero when it does not say (older than the app).
    #[serde(default)]
    pub native_contract: u32,
    /// The computer's relay identity, when it has one: the same computer
    /// as a relay pairing with this `hostId`.
    #[serde(default)]
    pub relay_host_id: Option<String>,
}

pub(crate) fn endpoint(base: &Url, path: &str) -> Result<Url, DirectError> {
    Url::parse(&format!("{}{path}", base_string(base)))
        .map_err(|err| DirectError::InvalidUrl(err.to_string()))
}

/// `EHOSTUNREACH` on Apple's systems.
const EHOSTUNREACH_APPLE: i32 = 65;

/// Whether a failed connection is the phone's local network privacy at work.
///
/// On iOS a socket connect to the local network fails with `EHOSTUNREACH`
/// while the user has not allowed the app there, the first time too (the
/// system's question shows meanwhile; Apple TN3179). The same errno can mean
/// a real routing failure, so only addresses on the local network count.
/// Android's looks like a computer that is off
/// ([`crate::local_network::is_refused`]).
pub fn is_local_network_denied(err: &reqwest::Error) -> bool {
    (cfg!(target_os = "ios") && local_network_refusal(err)) || crate::local_network::is_refused(err)
}

fn local_network_refusal(err: &reqwest::Error) -> bool {
    let Some(host) = err.url().and_then(Url::host) else {
        return false;
    };
    let mut source = std::error::Error::source(err);
    while let Some(inner) = source {
        if let Some(io) = inner.downcast_ref::<std::io::Error>() {
            if io.raw_os_error() == Some(EHOSTUNREACH_APPLE) {
                return is_local_host(&host);
            }
        }
        source = inner.source();
    }
    false
}

/// A private, link-local or `.local` address: what iOS counts as the local
/// network.
pub(crate) fn is_local_host(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(ip) => ip.is_private() || ip.is_link_local(),
        // Unique local (fc00::/7) and link-local (fe80::/10).
        url::Host::Ipv6(ip) => {
            let first = ip.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        url::Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name.ends_with(".local")
        }
    }
}

pub(crate) fn classify(err: reqwest::Error) -> DirectError {
    if is_local_network_denied(&err) {
        return DirectError::LocalNetworkDenied(err.to_string());
    }
    // rustls reports an untrusted certificate as an io error under the
    // connect error; its text is the only portable way to tell.
    let mut text = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("certificate") || lower.contains("unknownissuer") {
        DirectError::Certificate(text)
    } else {
        DirectError::Unreachable(text)
    }
}

/// Asks the computer who it is, with `token` (shared or a device's). Also
/// tells a computer too old for this app.
pub async fn probe(
    client: &reqwest::Client,
    base: &Url,
    token: &str,
) -> Result<HostHealth, DirectError> {
    let res = client
        .post(endpoint(base, "/api/health")?)
        .bearer_auth(token)
        .header("x-requested-with", "XMLHttpRequest")
        .json(&serde_json::json!({}))
        .send()
        .await
        .map_err(classify)?;
    match res.status().as_u16() {
        200 => {}
        401 => return Err(DirectError::Unauthorized),
        status => {
            return Err(DirectError::NotCodeg(format!(
                "/api/health answered {status}"
            )))
        }
    }
    let health: HostHealth = res
        .json()
        .await
        .map_err(|err| DirectError::NotCodeg(format!("/api/health: {err}")))?;
    if health.native_contract < crate::NATIVE_CONTRACT {
        return Err(DirectError::HostTooOld {
            version: health.version,
        });
    }
    Ok(health)
}

/// The device token and entry the computer made for this phone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredDevice {
    pub id: i32,
    pub token: String,
    #[serde(default)]
    pub relay_host_id: Option<String>,
}

/// Adds this phone to the computer's direct-access devices with the shared
/// access token.
pub async fn register(
    client: &reqwest::Client,
    base: &Url,
    shared_token: &str,
    device_name: &str,
) -> Result<RegisteredDevice, DirectError> {
    let res = client
        .post(endpoint(base, "/api/direct_devices_register")?)
        .bearer_auth(shared_token)
        .header("x-requested-with", "XMLHttpRequest")
        .json(&serde_json::json!({ "name": device_name }))
        .send()
        .await
        .map_err(classify)?;
    match res.status().as_u16() {
        200 => {}
        // A device token here, or a wrong token: either way not one that adds
        // devices.
        401 | 403 => return Err(DirectError::Unauthorized),
        409 => return Err(DirectError::DevicesFull),
        status => {
            return Err(DirectError::NotCodeg(format!(
                "/api/direct_devices_register answered {status}"
            )))
        }
    }
    let device: RegisteredDevice = res
        .json()
        .await
        .map_err(|err| DirectError::NotCodeg(format!("/api/direct_devices_register: {err}")))?;
    if !is_device_token(&device.token) {
        return Err(DirectError::NotCodeg(
            "no device token in the answer".into(),
        ));
    }
    Ok(device)
}

/// Removes this phone from the computer's devices, with its own token.
pub async fn unregister(
    client: &reqwest::Client,
    base: &Url,
    device_token: &str,
    device_id: i32,
) -> Result<(), DirectError> {
    let res = client
        .post(endpoint(base, "/api/direct_devices_remove")?)
        .bearer_auth(device_token)
        .header("x-requested-with", "XMLHttpRequest")
        .json(&serde_json::json!({ "id": device_id }))
        .send()
        .await
        .map_err(classify)?;
    match res.status().as_u16() {
        200 | 204 => Ok(()),
        // Already gone: the token no longer works.
        401 => Ok(()),
        status => Err(DirectError::NotCodeg(format!(
            "/api/direct_devices_remove answered {status}"
        ))),
    }
}

/// Largest JSON answer [`post_json`] reads.
const MAX_JSON_ANSWER: usize = 64 * 1024;

/// `POST path` with a JSON `body` to the computer at `base`, as this
/// phone's device (`device_token`): the status and the answer's bytes (at
/// most 64 KiB). The direct twin of [`crate::relay::post_json`].
pub async fn post_json(
    client: &reqwest::Client,
    base: &Url,
    device_token: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<(u16, Vec<u8>), DirectError> {
    let mut res = client
        .post(endpoint(base, path)?)
        .bearer_auth(device_token)
        .header("x-requested-with", "XMLHttpRequest")
        .json(body)
        .send()
        .await
        .map_err(classify)?;
    let status = res.status().as_u16();
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(classify)? {
        if data.len() + chunk.len() > MAX_JSON_ANSWER {
            return Err(DirectError::NotCodeg(format!("{path}: too large")));
        }
        data.extend_from_slice(&chunk);
    }
    Ok((status, data))
}

pub fn is_device_token(token: &str) -> bool {
    token.len() > DEVICE_TOKEN_PREFIX.len() && token.starts_with(DEVICE_TOKEN_PREFIX)
}

/// The outcome of pairing: what to keep for the computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub base: Url,
    pub health: HostHealth,
    pub device_token: String,
    /// None when the user gave a device token rather than the shared one:
    /// the phone then does not know its entry on the computer.
    pub device_id: Option<i32>,
}

impl Paired {
    /// The computer's relay identity, if it has one.
    pub fn relay_host_id(&self) -> Option<&str> {
        self.health.relay_host_id.as_deref()
    }
}

/// Checks the computer and exchanges `token` for this phone's device token.
/// A device token given here is kept as is. Plain `http://` only with
/// `accept_plaintext`.
pub async fn pair(
    client: &reqwest::Client,
    address: &str,
    token: &str,
    device_name: &str,
    accept_plaintext: bool,
) -> Result<Paired, DirectError> {
    let base = normalize_base_url(address)?;
    if base.scheme() == "http" && !accept_plaintext {
        return Err(DirectError::PlaintextNotAccepted);
    }
    let token = token.trim();
    if token.is_empty() {
        return Err(DirectError::Unauthorized);
    }
    // First, so a computer too old for the app gains no device entry.
    let health = probe(client, &base, token).await?;
    if is_device_token(token) {
        return Ok(Paired {
            base,
            health,
            device_token: token.to_string(),
            device_id: None,
        });
    }
    let device = register(client, &base, token, device_name).await?;
    Ok(Paired {
        base,
        health,
        device_token: device.token,
        device_id: Some(device.id),
    })
}

/// `GET /api/direct/pair`: answers without credentials, so the phone can
/// tell which of a computer's addresses it reaches.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairProbe {
    codeg: u32,
    #[serde(default)]
    native_contract: u32,
}

async fn probe_pairing(client: &reqwest::Client, base: Url) -> Result<Url, DirectError> {
    let res = client
        .get(endpoint(&base, "/api/direct/pair")?)
        .header("x-requested-with", "XMLHttpRequest")
        .send()
        .await
        .map_err(classify)?;
    match res.status().as_u16() {
        200 => {}
        404 => return Err(DirectError::DirectOff),
        status => {
            return Err(DirectError::NotCodeg(format!(
                "/api/direct/pair answered {status}"
            )))
        }
    }
    let probe: PairProbe = res
        .json()
        .await
        .map_err(|err| DirectError::NotCodeg(format!("/api/direct/pair: {err}")))?;
    if probe.codeg != 1 {
        return Err(DirectError::NotCodeg("/api/direct/pair: not Codeg".into()));
    }
    if probe.native_contract < crate::NATIVE_CONTRACT {
        return Err(DirectError::HostTooOld {
            version: String::new(),
        });
    }
    Ok(base)
}

/// The first of `urls` (normalized base URLs) that answers like Codeg. When
/// none does, the most telling failure: an untrusted certificate or a
/// computer too old says more than "unreachable".
pub async fn reachable_address(
    client: &reqwest::Client,
    urls: &[String],
) -> Result<Url, DirectError> {
    use futures_util::stream::{FuturesUnordered, StreamExt};
    let mut attempts: FuturesUnordered<_> = urls
        .iter()
        .filter_map(|u| normalize_base_url(u).ok())
        .map(|base| probe_pairing(client, base))
        .collect();
    if attempts.is_empty() {
        return Err(DirectError::InvalidUrl(urls.join(", ")));
    }
    let mut best: Option<DirectError> = None;
    while let Some(result) = attempts.next().await {
        match result {
            Ok(base) => return Ok(base),
            Err(err) => {
                let rank = |e: &DirectError| match e {
                    DirectError::Unreachable(_) | DirectError::InvalidUrl(_) => 0,
                    DirectError::NotCodeg(_) => 1,
                    _ => 2,
                };
                if best.as_ref().is_none_or(|b| rank(&err) > rank(b)) {
                    best = Some(err);
                }
            }
        }
    }
    Err(best.unwrap_or_else(|| DirectError::Unreachable(urls.join(", "))))
}

/// Pairs with a scanned invitation ([`crate::pair_link::DirectInvite`]): the
/// first reachable address, then `POST /api/direct/pair` with the one-time
/// code, which answers once the user allowed (or denied) this phone on the
/// computer. Plain `http://` only with `accept_plaintext` (asked before the
/// code is spent).
pub async fn pair_with_code(
    client: &reqwest::Client,
    urls: &[String],
    code: &str,
    device_name: &str,
    accept_plaintext: bool,
) -> Result<Paired, DirectError> {
    let base = reachable_address(client, urls).await?;
    if base.scheme() == "http" && !accept_plaintext {
        return Err(DirectError::PlaintextNotAccepted);
    }
    let res = client
        .post(endpoint(&base, "/api/direct/pair")?)
        .header("x-requested-with", "XMLHttpRequest")
        .timeout(APPROVAL_WAIT)
        .json(&serde_json::json!({ "code": code, "name": device_name }))
        .send()
        .await
        .map_err(classify)?;
    match res.status().as_u16() {
        200 => {}
        403 => return Err(DirectError::Denied),
        404 => return Err(DirectError::DirectOff),
        408 => return Err(DirectError::ApprovalTimeout),
        409 => return Err(DirectError::DevicesFull),
        410 => return Err(DirectError::LinkExpired),
        429 => return Err(DirectError::RateLimited),
        status => {
            return Err(DirectError::NotCodeg(format!(
                "/api/direct/pair answered {status}"
            )))
        }
    }
    let device: RegisteredDevice = res
        .json()
        .await
        .map_err(|err| DirectError::NotCodeg(format!("/api/direct/pair: {err}")))?;
    if !is_device_token(&device.token) {
        return Err(DirectError::NotCodeg(
            "no device token in the answer".into(),
        ));
    }
    let health = probe(client, &base, &device.token).await?;
    Ok(Paired {
        base,
        health,
        device_token: device.token,
        device_id: Some(device.id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_what_the_user_types() {
        let cases = [
            ("192.168.1.5:3080", "http://192.168.1.5:3080"),
            ("  http://192.168.1.5:3080/  ", "http://192.168.1.5:3080"),
            (
                "https://codeg.example.com/codeg/",
                "https://codeg.example.com/codeg",
            ),
            (
                "https://codeg.example.com/?a=1#x",
                "https://codeg.example.com",
            ),
            ("mac.local:3080", "http://mac.local:3080"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                base_string(&normalize_base_url(input).unwrap()),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn refuses_what_is_not_a_web_address() {
        for input in [
            "",
            "ftp://x",
            "http://user:pw@10.0.0.2",
            "http://",
            "javascript:alert(1)",
        ] {
            assert!(
                matches!(normalize_base_url(input), Err(DirectError::InvalidUrl(_))),
                "{input}"
            );
        }
    }

    #[test]
    fn tells_local_network_addresses() {
        let host = |h: &str| {
            let url = Url::parse(&format!("http://{h}:3080")).unwrap();
            is_local_host(&url.host().unwrap())
        };
        for local in [
            "192.168.1.5",
            "10.0.0.2",
            "172.16.3.4",
            "169.254.1.1",
            "[fd00::1]",
            "[fe80::1]",
            "mac.local",
            "Mac.Local.",
        ] {
            assert!(host(local), "{local}");
        }
        for remote in [
            "8.8.8.8",
            "codeg.example.com",
            "[2001:db8::1]",
            "100.64.0.1",
        ] {
            assert!(!host(remote), "{remote}");
        }
    }

    #[test]
    fn tells_device_tokens() {
        assert!(is_device_token("cdt_abc"));
        assert!(!is_device_token("cdt_"));
        assert!(!is_device_token("shared"));
    }

    mod against_a_fake_computer {
        use super::super::*;
        use axum::http::{HeaderMap, StatusCode};
        use axum::{routing::post, Json, Router};

        const SHARED: &str = "shared-token";

        async fn health(headers: HeaderMap) -> Result<Json<serde_json::Value>, StatusCode> {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if auth == format!("Bearer {SHARED}") || auth == "Bearer cdt_device" {
                Ok(Json(
                    serde_json::json!({"status": "ok", "version": "0.57.0", "nativeContract": 1}),
                ))
            } else {
                Err(StatusCode::UNAUTHORIZED)
            }
        }

        async fn register(headers: HeaderMap) -> Result<Json<serde_json::Value>, StatusCode> {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if auth == format!("Bearer {SHARED}") {
                Ok(Json(serde_json::json!({"id": 7, "token": "cdt_device"})))
            } else {
                Err(StatusCode::FORBIDDEN)
            }
        }

        async fn serve(router: Router) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            format!("{addr}")
        }

        fn computer() -> Router {
            Router::new()
                .route("/api/health", post(health))
                .route("/api/direct_devices_register", post(register))
        }

        #[tokio::test]
        async fn exchanges_the_shared_token_for_a_device_token() {
            let addr = serve(computer()).await;
            let paired = pair(&api_client(), &addr, SHARED, "Codeg iOS", true)
                .await
                .unwrap();
            assert_eq!(paired.device_token, "cdt_device");
            assert_eq!(paired.device_id, Some(7));
            assert_eq!(paired.health.version, "0.57.0");
        }

        /// `/api/direct/pair` of a computer whose user answers `answer`.
        fn inviting(answer: StatusCode) -> Router {
            use axum::routing::get;
            computer().route(
                "/api/direct/pair",
                get(|| async { Json(serde_json::json!({"codeg": 1, "nativeContract": 1})) }).post(
                    move |Json(body): Json<serde_json::Value>| async move {
                        if body["code"] != "the-code" || body["name"] != "Codeg iOS" {
                            return Err(StatusCode::GONE);
                        }
                        if answer != StatusCode::OK {
                            return Err(answer);
                        }
                        Ok(Json(serde_json::json!({"id": 9, "token": "cdt_device"})))
                    },
                ),
            )
        }

        #[tokio::test]
        async fn pairs_with_a_scanned_code_at_the_first_reachable_address() {
            let addr = serve(inviting(StatusCode::OK)).await;
            let gone = {
                let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                l.local_addr().unwrap().port()
            };
            let urls = [format!("http://127.0.0.1:{gone}"), format!("http://{addr}")];
            let paired = pair_with_code(&api_client(), &urls, "the-code", "Codeg iOS", true)
                .await
                .unwrap();
            assert_eq!(base_string(&paired.base), format!("http://{addr}"));
            assert_eq!(paired.device_token, "cdt_device");
            assert_eq!(paired.device_id, Some(9));
            assert_eq!(paired.health.version, "0.57.0");
        }

        #[tokio::test]
        async fn asks_before_spending_the_code_over_plain_http() {
            let addr = serve(inviting(StatusCode::OK)).await;
            let urls = [format!("http://{addr}")];
            let err = pair_with_code(&api_client(), &urls, "the-code", "Codeg iOS", false)
                .await
                .unwrap_err();
            assert_eq!(err, DirectError::PlaintextNotAccepted);
        }

        #[tokio::test]
        async fn tells_what_the_computer_answered() {
            for (status, code) in [
                (StatusCode::FORBIDDEN, "denied"),
                (StatusCode::REQUEST_TIMEOUT, "approval_timeout"),
                (StatusCode::GONE, "link_expired"),
                (StatusCode::CONFLICT, "devices_full"),
                (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            ] {
                let addr = serve(inviting(status)).await;
                let urls = [format!("http://{addr}")];
                let err = pair_with_code(&api_client(), &urls, "the-code", "Codeg iOS", true)
                    .await
                    .unwrap_err();
                assert_eq!(err.code(), code, "{status}");
            }
            let addr = serve(computer()).await;
            let err = pair_with_code(&api_client(), &[format!("http://{addr}")], "c", "n", true)
                .await
                .unwrap_err();
            assert_eq!(err.code(), "direct_off");
        }

        #[tokio::test]
        async fn keeps_a_device_token_as_is() {
            let addr = serve(computer()).await;
            let paired = pair(&api_client(), &addr, "cdt_device", "x", true)
                .await
                .unwrap();
            assert_eq!(paired.device_token, "cdt_device");
            assert_eq!(paired.device_id, None);
        }

        #[tokio::test]
        async fn plain_http_needs_consent() {
            let addr = serve(computer()).await;
            let err = pair(&api_client(), &addr, SHARED, "x", false)
                .await
                .unwrap_err();
            assert_eq!(err, DirectError::PlaintextNotAccepted);
        }

        #[tokio::test]
        async fn a_wrong_token_is_unauthorized() {
            let addr = serve(computer()).await;
            let err = pair(&api_client(), &addr, "nope", "x", true)
                .await
                .unwrap_err();
            assert_eq!(err, DirectError::Unauthorized);
        }

        #[tokio::test]
        async fn a_computer_without_the_native_contract_is_too_old() {
            async fn old() -> Json<serde_json::Value> {
                Json(serde_json::json!({"status": "ok", "version": "0.55.0"}))
            }
            let addr = serve(Router::new().route("/api/health", post(old))).await;
            let err = pair(&api_client(), &addr, SHARED, "x", true)
                .await
                .unwrap_err();
            assert_eq!(
                err,
                DirectError::HostTooOld {
                    version: "0.55.0".into()
                }
            );
        }

        #[tokio::test]
        async fn nothing_listening_is_unreachable() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            let err = pair(&api_client(), &addr.to_string(), SHARED, "x", true)
                .await
                .unwrap_err();
            assert_eq!(err.code(), "unreachable");
        }
    }
}
