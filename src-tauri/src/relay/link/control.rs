//! Dialing a relay and logging in on its control connection (protocol §3.1),
//! shared by the links and the self-hosted relay check.

use std::time::Duration;

use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, close, code, host_cap, Credential, HostIdentity, HostToRelay,
    Limits, RelayToHost, MAX_CONTROL_FRAME, MAX_NOISE_MESSAGE, PROTOCOL_VERSION,
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::client::proxy::matcher::Matcher;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::UrlError;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use super::proxy::{self, Route};
use super::{error_code, DataSocket, LinkError, OwnRelayProblem};

/// TCP, TLS and the WebSocket upgrade.
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// `hello` to `ready`.
pub(super) const LOGIN_TIMEOUT: Duration = Duration::from_secs(15);
/// WebSocket close code for an ordinary end.
pub(super) const NORMAL_CLOSE: u16 = 1000;
/// The detail of a link that another login of the same Host identity
/// replaced on its relay, and that stopped.
pub(super) const REPLACED_MESSAGE: &str = "another connection with this computer's relay identity took over on this relay; turn this relay off and on again to reconnect here";
/// The same, while the link tries again once (most likely a late login of
/// this computer's own previous connection).
pub(super) const REPLACED_RETRY_MESSAGE: &str = "another connection with this computer's relay identity took over on this relay; trying again shortly";
/// What this Host understands beyond the protocol's first version, sent in
/// `hello.caps` so a relay can gate newer frames on them: the `drain`
/// frame, `auth.refresh` / `auth.ok`, `devices.sync` / `devices.rejected`,
/// and the continuation key of `auth.cont`. SpaceRing logins add
/// [`host_cap::ACCOUNT`] ([`hello_caps`]).
pub(super) const HOST_CAPS: [&str; 4] = host_cap::ALL;
/// How long a polite close may take before the socket is just dropped.
pub(super) const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// `hello.caps` for a login with `cred`: [`HOST_CAPS`], and on a SpaceRing
/// login also `account` — this Host takes account pairings (protocol §8.5),
/// which only SpaceRing's relays route, and only to a Host that said so. A
/// self-hosted relay never hears it.
pub(super) fn hello_caps(cred: &Credential) -> Vec<String> {
    let account = matches!(cred, Credential::Srn { .. }).then_some(host_cap::ACCOUNT);
    HOST_CAPS
        .iter()
        .copied()
        .chain(account)
        .map(str::to_string)
        .collect()
}

/// What `ready` granted.
#[derive(Debug, Clone)]
pub(super) struct LoginOk {
    pub limits: Limits,
    pub features: Vec<String>,
    pub expires_at: Option<i64>,
}

/// How a dial failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DialFailure {
    Tls,
    Network,
    /// The server answered the upgrade with this status.
    HttpStatus(u16),
    /// The server answered, but not as a WebSocket server.
    NotWebSocket,
    /// The address itself is unusable.
    Invalid,
}

/// The longest `Retry-After` taken from a relay: a larger one (or a
/// misconfigured relay) must not park the link for hours.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(300);

/// A `Retry-After` in seconds (the HTTP-date form is not used by relays and
/// is ignored), at most [`RETRY_AFTER_MAX`].
pub(super) fn parse_retry_after(value: &str) -> Option<Duration> {
    let seconds: u64 = value.trim().parse().ok()?;
    Some(Duration::from_secs(seconds).min(RETRY_AFTER_MAX))
}

/// Why a control or data connection did not get (or stay) where it should.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Fail {
    Dial {
        failure: DialFailure,
        detail: String,
        /// The refused upgrade's `Retry-After` (a relay over its admission
        /// limits answers 429 or 503 with one).
        retry_after: Option<Duration>,
    },
    Timeout(&'static str),
    /// The relay closed the connection; `relay_error` is the `error` frame
    /// that came before the close, if any.
    Closed {
        code: Option<u16>,
        reason: String,
        relay_error: Option<(String, String)>,
    },
    /// The peer sent something the protocol does not allow.
    Protocol(String),
    /// The connection broke after the upgrade.
    Broken(String),
}

/// What to do after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Retry {
    Backoff,
    /// The relay drained a session that was online: straight back.
    Immediate,
    /// The relay refused the login because it drains: report it as
    /// draining (SpaceRing's driver moves to another node), then back off.
    Draining,
    /// Another login of this Host identity took the relay's one control
    /// connection: the runner decides whether this was its own late login
    /// (try again after a while) or another process (stop).
    Replaced,
    Stop,
}

/// Which credential a login used: decides what a 4401 means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CredKind {
    AccessKey,
    Srn,
}

impl Fail {
    fn from_dial(error: WsError) -> Fail {
        let mut retry_after = None;
        let (failure, detail) = match error {
            WsError::Tls(error) => (DialFailure::Tls, error.to_string()),
            WsError::Io(error) => (DialFailure::Network, error.to_string()),
            WsError::Http(response) => {
                let status = response.status().as_u16();
                retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_retry_after);
                (DialFailure::HttpStatus(status), format!("HTTP {status}"))
            }
            WsError::HttpFormat(error) => (DialFailure::NotWebSocket, error.to_string()),
            WsError::Protocol(error) => (DialFailure::NotWebSocket, error.to_string()),
            WsError::Url(error) => (DialFailure::Invalid, error.to_string()),
            other => (DialFailure::Network, other.to_string()),
        };
        Fail::Dial {
            failure,
            detail,
            retry_after,
        }
    }

    /// What the relay itself answered with: its close code, or the HTTP
    /// status of a refused upgrade.
    pub(super) fn status(&self) -> Option<u16> {
        match self {
            Fail::Dial {
                failure: DialFailure::HttpStatus(status),
                ..
            } => Some(*status),
            Fail::Closed {
                code: close_code, ..
            } => *close_code,
            _ => None,
        }
    }

    /// The link's reading. `logged_in`: the failure ended a session that had
    /// reached `ready` (a protocol slip then is the relay's, not a sign that
    /// it is no relay at all). The error carries [`Fail::status`].
    pub(super) fn for_link(&self, cred: CredKind, logged_in: bool) -> (LinkError, Retry) {
        let (error, retry) = self.reading(cred, logged_in);
        match self.status() {
            Some(status) => (error.with_status(status), retry),
            None => (error, retry),
        }
    }

    fn reading(&self, cred: CredKind, logged_in: bool) -> (LinkError, Retry) {
        match self {
            Fail::Dial {
                failure,
                detail,
                retry_after,
            } => {
                let code = match failure {
                    DialFailure::Tls | DialFailure::Network => error_code::UNREACHABLE,
                    DialFailure::HttpStatus(status) if *status >= 500 || *status == 408 => {
                        error_code::UNREACHABLE
                    }
                    DialFailure::HttpStatus(429) => error_code::OTHER,
                    DialFailure::HttpStatus(_) | DialFailure::NotWebSocket => {
                        error_code::NOT_A_RELAY
                    }
                    DialFailure::Invalid => error_code::OTHER,
                };
                let error = LinkError::new(code, detail.clone());
                let error = match retry_after {
                    Some(wait) => error.with_retry_after(*wait),
                    None => error,
                };
                (error, Retry::Backoff)
            }
            Fail::Timeout(what) => (
                LinkError::new(error_code::UNREACHABLE, format!("timed out {what}")),
                Retry::Backoff,
            ),
            Fail::Broken(detail) => (
                LinkError::new(error_code::UNREACHABLE, detail.clone()),
                Retry::Backoff,
            ),
            Fail::Protocol(detail) => {
                let code = if logged_in {
                    error_code::OTHER
                } else {
                    error_code::NOT_A_RELAY
                };
                (LinkError::new(code, detail.clone()), Retry::Backoff)
            }
            Fail::Closed {
                code: close_code,
                reason,
                relay_error,
            } => closed_for_link(*close_code, reason, relay_error.as_ref(), cred, logged_in),
        }
    }

    /// A data connection's reading (it fails only while dialing or sending
    /// the ticket, never on a relay close).
    pub(super) fn for_data(&self) -> LinkError {
        self.for_link(CredKind::Srn, true).0
    }

    /// The self-hosted relay check's reading.
    pub(super) fn for_probe(&self) -> OwnRelayProblem {
        match self {
            Fail::Dial { failure, .. } => match failure {
                DialFailure::Tls => OwnRelayProblem::Certificate,
                DialFailure::Network => OwnRelayProblem::Unreachable,
                // 429: a relay over its admission limits (before the
                // upgrade) — busy, not something else.
                DialFailure::HttpStatus(status)
                    if *status >= 500 || *status == 408 || *status == 429 =>
                {
                    OwnRelayProblem::Unreachable
                }
                DialFailure::HttpStatus(_) | DialFailure::NotWebSocket => {
                    OwnRelayProblem::NotARelay
                }
                DialFailure::Invalid => OwnRelayProblem::InvalidLink,
            },
            Fail::Timeout(_) | Fail::Broken(_) => OwnRelayProblem::Unreachable,
            Fail::Protocol(_) => OwnRelayProblem::NotARelay,
            Fail::Closed {
                code: close_code,
                relay_error,
                ..
            } => {
                let relay_code = relay_error.as_ref().map(|(code, _)| code.as_str());
                if relay_code == Some(code::BAD_KEY) || *close_code == Some(close::BAD_CREDENTIAL) {
                    OwnRelayProblem::KeyRejected
                } else if relay_code == Some(code::PROTOCOL) || *close_code == Some(close::PROTOCOL)
                {
                    // The relay did not understand this Host's login.
                    OwnRelayProblem::UnsupportedVersion
                } else {
                    OwnRelayProblem::Unreachable
                }
            }
        }
    }

    /// The relay rejected an SRN token (the cached one is then dropped).
    pub(super) fn rejects_token(&self) -> bool {
        match self {
            Fail::Closed {
                code: close_code,
                relay_error,
                ..
            } => {
                let relay_code = relay_error.as_ref().map(|(code, _)| code.as_str());
                matches!(
                    relay_code,
                    Some(code::BAD_TOKEN) | Some(code::TOKEN_EXPIRED)
                ) || (relay_code.is_none() && *close_code == Some(close::BAD_CREDENTIAL))
            }
            _ => false,
        }
    }
}

fn closed_for_link(
    close_code: Option<u16>,
    reason: &str,
    relay_error: Option<&(String, String)>,
    cred: CredKind,
    logged_in: bool,
) -> (LinkError, Retry) {
    let detail = match (relay_error, close_code) {
        (Some((code, message)), _) if !message.is_empty() => format!("{code}: {message}"),
        (Some((code, _)), _) => code.clone(),
        (None, Some(close_code)) if !reason.is_empty() => format!("closed {close_code}: {reason}"),
        (None, Some(close_code)) => format!("closed {close_code}"),
        (None, None) => "the relay closed the connection".to_string(),
    };
    let relay_code = relay_error.map(|(code, _)| code.as_str());
    let error = |code: &'static str| LinkError::new(code, detail.clone());

    // Another login of this Host identity took the relay's one control
    // connection. Logging in again would take it back and drop that login's
    // devices, and two processes would go on replacing each other; but a
    // late login of this link's own predecessor looks the same. The runner
    // tells the two apart (`Retry::Replaced`).
    if relay_code == Some(code::REPLACED) || close_code == Some(close::REPLACED) {
        return (
            LinkError::new(error_code::OTHER, REPLACED_MESSAGE),
            Retry::Replaced,
        );
    }
    // A draining relay: an online session goes straight to another one; a
    // refused login backs off like any refusal, so the many Hosts a relay
    // turns away at once do not come back in step.
    let draining = if logged_in {
        Retry::Immediate
    } else {
        Retry::Draining
    };

    // The `error` frame says more than the close code; read it first.
    match relay_code {
        Some(code::BAD_KEY) => return (error(error_code::KEY_REJECTED), Retry::Stop),
        Some(code::HOST_LIMIT) if cred == CredKind::Srn => {
            // Too many of the account's computers on this relay right now:
            // one of them leaving frees the place.
            return (error(error_code::SRN_HOST_LIMIT), Retry::Backoff);
        }
        Some(code::DRAINING) => return (error(error_code::OTHER), draining),
        Some(_) => return (error(error_code::OTHER), Retry::Backoff),
        None => {}
    }
    match close_code {
        Some(close::BAD_CREDENTIAL) => match cred {
            CredKind::AccessKey => (error(error_code::KEY_REJECTED), Retry::Stop),
            // A refused token is replaced by a new one on the next attempt.
            CredKind::Srn => (error(error_code::OTHER), Retry::Backoff),
        },
        Some(close::OVER_LIMIT) if cred == CredKind::Srn => {
            (error(error_code::SRN_HOST_LIMIT), Retry::Backoff)
        }
        Some(close::DRAINING) => (error(error_code::OTHER), draining),
        Some(1000) | Some(1001) | Some(1006) | None => {
            (error(error_code::UNREACHABLE), Retry::Backoff)
        }
        Some(_) => (error(error_code::OTHER), Retry::Backoff),
    }
}

/// Control connections carry JSON frames of at most 16 KiB.
pub(super) fn control_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_CONTROL_FRAME))
        .max_frame_size(Some(MAX_CONTROL_FRAME))
}

/// Data connections carry one Noise message (≤ 65535 bytes) per frame.
pub(super) fn data_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_NOISE_MESSAGE))
        .max_frame_size(Some(MAX_NOISE_MESSAGE))
}

/// Opens a WebSocket to `url` (`ws(s)://…`): with `use_proxy`, through the
/// person's proxy when the settings name one for it (`proxy`), else
/// directly. Redirects are never followed: any answer but `101` is a
/// failure.
pub(super) async fn dial(
    url: &str,
    config: WebSocketConfig,
    use_proxy: bool,
) -> Result<DataSocket, Fail> {
    dial_with(url, config, &proxy::matcher_for(use_proxy)).await
}

/// [`dial`] under the proxy settings `proxies`.
pub(super) async fn dial_with(
    url: &str,
    config: WebSocketConfig,
    proxies: &Matcher,
) -> Result<DataSocket, Fail> {
    let request = url.into_client_request().map_err(Fail::from_dial)?;
    let uri = request.uri();
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => return Err(Fail::from_dial(WsError::Url(UrlError::UnsupportedUrlScheme))),
    };
    let host = uri
        .host()
        .ok_or_else(|| Fail::from_dial(WsError::Url(UrlError::NoHostName)))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let route = proxy::route(proxies, &host, port, tls);
    let connect = async {
        if matches!(route, Route::Direct) {
            return tokio_tungstenite::connect_async_with_config(request, Some(config), true)
                .await
                .map(|(socket, _response)| socket);
        }
        let stream = proxy::tunnel(&route, &host, port)
            .await
            .map_err(WsError::Io)?;
        tokio_tungstenite::client_async_tls_with_config(request, stream, Some(config), None)
            .await
            .map(|(socket, _response)| socket)
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Err(_) => Err(Fail::Timeout("connecting")),
        Ok(Err(error)) => Err(Fail::from_dial(error)),
        Ok(Ok(socket)) => Ok(socket),
    }
}

/// Dials `ws_url` (`<origin as ws(s)>/v1/host`) and logs in as `identity`,
/// proving possession for `origin` (normalized). `cont` is the link's
/// continuation key (none for a throw-away login); `use_proxy` as for
/// [`dial`].
pub(super) async fn login(
    ws_url: &str,
    origin: &str,
    use_proxy: bool,
    identity: &HostIdentity,
    cred: Credential,
    cont: Option<String>,
) -> Result<(DataSocket, LoginOk), Fail> {
    let mut socket = dial(ws_url, control_config(), use_proxy).await?;
    match tokio::time::timeout(
        LOGIN_TIMEOUT,
        handshake(&mut socket, origin, identity, cred, cont),
    )
    .await
    {
        Ok(Ok(ok)) => Ok((socket, ok)),
        Ok(Err(fail)) => {
            if matches!(fail, Fail::Protocol(_)) {
                close_politely(&mut socket, close::PROTOCOL, "protocol error").await;
            }
            Err(fail)
        }
        Err(_) => Err(Fail::Timeout("logging in")),
    }
}

async fn handshake(
    socket: &mut DataSocket,
    origin: &str,
    identity: &HostIdentity,
    cred: Credential,
    cont: Option<String>,
) -> Result<LoginOk, Fail> {
    send(
        socket,
        &HostToRelay::Hello {
            v: PROTOCOL_VERSION,
            host_pk: b64u_encode(identity.ed25519_pk()),
            caps: hello_caps(&cred),
        },
    )
    .await?;
    let mut relay_error = None;
    let nonce = loop {
        match recv(socket, &relay_error).await? {
            RelayToHost::Challenge { nonce } => {
                break b64u_decode_array::<32>(&nonce)
                    .map_err(|_| Fail::Protocol("the challenge nonce is not 32 bytes".into()))?
            }
            // A refusal before any challenge (a draining relay); its close
            // follows and carries it.
            RelayToHost::Error { code, message } => relay_error = Some((code, message)),
            other => {
                return Err(Fail::Protocol(format!(
                    "expected a challenge, got {}",
                    frame_name(&other)
                )))
            }
        }
    };
    let sig = identity.sign_pop(origin, &nonce);
    send(
        socket,
        &HostToRelay::Auth {
            sig: b64u_encode(sig),
            cred,
            cont,
        },
    )
    .await?;
    loop {
        match recv(socket, &relay_error).await? {
            RelayToHost::Ready {
                host_id,
                limits,
                features,
                expires_at,
            } => {
                if host_id != identity.host_id() {
                    return Err(Fail::Protocol(
                        "the relay logged in a different host id".into(),
                    ));
                }
                return Ok(LoginOk {
                    limits,
                    features,
                    expires_at,
                });
            }
            RelayToHost::Error { code, message } => relay_error = Some((code, message)),
            RelayToHost::Ping { n } => send(socket, &HostToRelay::Pong { n }).await?,
            RelayToHost::Pong { .. } => {}
            other => {
                return Err(Fail::Protocol(format!(
                    "expected ready, got {}",
                    frame_name(&other)
                )))
            }
        }
    }
}

/// Sends one control frame.
pub(super) async fn send(socket: &mut DataSocket, frame: &HostToRelay) -> Result<(), Fail> {
    let text = serde_json::to_string(frame)
        .map_err(|error| Fail::Protocol(format!("could not encode a frame: {error}")))?;
    socket
        .send(Message::text(text))
        .await
        .map_err(|error| Fail::Broken(error.to_string()))
}

/// The next control frame. WebSocket pings and pongs are skipped (tungstenite
/// answers pings itself); a close becomes [`Fail::Closed`] carrying the last
/// `error` frame.
pub(super) async fn recv(
    socket: &mut DataSocket,
    relay_error: &Option<(String, String)>,
) -> Result<RelayToHost, Fail> {
    loop {
        let Some(message) = socket.next().await else {
            return Err(closed(None, String::new(), relay_error));
        };
        match parse_message(message, relay_error)? {
            Some(frame) => return Ok(frame),
            None => continue,
        }
    }
}

/// One received WebSocket message as a control frame; `None` for messages
/// that carry none (WebSocket pings and pongs).
pub(super) fn parse_message(
    message: Result<Message, WsError>,
    relay_error: &Option<(String, String)>,
) -> Result<Option<RelayToHost>, Fail> {
    match message {
        Ok(Message::Text(text)) => serde_json::from_str::<RelayToHost>(&text)
            .map(Some)
            .map_err(|error| Fail::Protocol(format!("unreadable control frame: {error}"))),
        Ok(Message::Binary(_)) => Err(Fail::Protocol(
            "binary frame on the control connection".into(),
        )),
        Ok(Message::Close(frame)) => Err(match frame {
            Some(frame) => closed(
                Some(u16::from(frame.code)),
                frame.reason.to_string(),
                relay_error,
            ),
            None => closed(None, String::new(), relay_error),
        }),
        Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => Ok(None),
        Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
            Err(closed(None, String::new(), relay_error))
        }
        Err(WsError::Capacity(error)) => Err(Fail::Protocol(error.to_string())),
        Err(error) => Err(Fail::Broken(error.to_string())),
    }
}

fn closed(code: Option<u16>, reason: String, relay_error: &Option<(String, String)>) -> Fail {
    Fail::Closed {
        code,
        reason,
        relay_error: relay_error.clone(),
    }
}

/// Sends a close frame and waits briefly for the relay's answer.
pub(super) async fn close_politely(socket: &mut DataSocket, code: u16, reason: &str) {
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: reason.into(),
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
        if socket.close(Some(frame)).await.is_err() {
            return;
        }
        // Read until the relay's close (or the end) so the TCP connection
        // ends cleanly.
        while let Some(Ok(_)) = socket.next().await {}
    })
    .await;
}

pub(super) fn frame_name(frame: &RelayToHost) -> &'static str {
    match frame {
        RelayToHost::Challenge { .. } => "challenge",
        RelayToHost::Ready { .. } => "ready",
        RelayToHost::Error { .. } => "error",
        RelayToHost::DevicesSynced { .. } => "devices.synced",
        RelayToHost::DevicesRejected { .. } => "devices.rejected",
        RelayToHost::AuthOk { .. } => "auth.ok",
        RelayToHost::ConnOpen { .. } => "conn.open",
        RelayToHost::ConnGone { .. } => "conn.gone",
        RelayToHost::Drain { .. } => "drain",
        RelayToHost::Ping { .. } => "ping",
        RelayToHost::Pong { .. } => "pong",
    }
}
