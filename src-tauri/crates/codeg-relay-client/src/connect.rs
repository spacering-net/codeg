//! One Device connection to one relay (§5): open the WebSocket, send the
//! `pair`/`resume` hello, wait for `accepted`; then the Noise handshake
//! messages, each one binary frame.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use codeg_relay_proto::{close, DeviceAccepted, DeviceHello, MAX_NOISE_MESSAGE};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::types::RelayRoute;

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How one relay attempt ended before the tunnel was ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Attempt {
    /// The relay (or the Host through it) closed with this code.
    Closed(u16),
    /// The relay refused the upgrade with this HTTP status.
    HttpStatus(u16),
    Timeout(&'static str),
    Network(String),
    Protocol(String),
    /// msg2's identity is not the Host we connect to (§9.2).
    HostIdentity,
    /// The Host's own `auth.fail` (resume).
    AuthFail(String),
    /// The relay closed on an `account` hello as on a protocol error, before
    /// `accepted`: it predates account pairings.
    RelayOutdated,
}

/// What an [`Attempt`] means for the Device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    HostOffline,
    Credential,
    UnknownDevice,
    Superseded,
    OverLimit,
    RateLimited,
    Protocol,
    HostIdentity,
    FromHost,
    /// The Host cannot take an account pairing (4426).
    HostOutdated,
    RelayOutdated,
    Unreachable,
}

impl Attempt {
    pub(crate) fn kind(&self) -> Kind {
        match self {
            Attempt::Closed(code) => match *code {
                close::HOST_OFFLINE => Kind::HostOffline,
                close::BAD_CREDENTIAL => Kind::Credential,
                close::REFUSED => Kind::UnknownDevice,
                close::PAIR_SUPERSEDED => Kind::Superseded,
                close::OVER_LIMIT => Kind::OverLimit,
                close::HOST_OUTDATED => Kind::HostOutdated,
                close::RATE_LIMITED => Kind::RateLimited,
                close::PROTOCOL => Kind::Protocol,
                // Draining (4503), timeouts, anything else: another relay
                // may do.
                _ => Kind::Unreachable,
            },
            Attempt::HttpStatus(429 | 503) => Kind::RateLimited,
            Attempt::HttpStatus(_) | Attempt::Timeout(_) | Attempt::Network(_) => Kind::Unreachable,
            Attempt::Protocol(_) => Kind::Protocol,
            Attempt::HostIdentity => Kind::HostIdentity,
            Attempt::AuthFail(_) => Kind::FromHost,
            Attempt::RelayOutdated => Kind::RelayOutdated,
        }
    }

    pub(crate) fn describe(&self) -> String {
        match self {
            Attempt::Closed(code) => format!("closed with {code}"),
            Attempt::HttpStatus(status) => format!("refused with HTTP {status}"),
            Attempt::Timeout(what) => format!("timed out waiting for {what}"),
            Attempt::Network(message) => message.clone(),
            Attempt::Protocol(message) => format!("protocol error: {message}"),
            Attempt::HostIdentity => "wrong host identity".to_string(),
            Attempt::AuthFail(reason) => format!("the host answered auth.fail ({reason})"),
            Attempt::RelayOutdated => "the relay does not know account pairings".to_string(),
        }
    }
}

/// `wss://<relay>/v1/connect/<hostId>` (`ws://` for an `http://` relay).
pub(crate) fn device_url(relay_url: &str, host_id: &str) -> Result<String, Attempt> {
    let base = if let Some(rest) = relay_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = relay_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return Err(Attempt::Network(format!("not a relay origin: {relay_url}")));
    };
    Ok(format!(
        "{}/v1/connect/{host_id}",
        base.trim_end_matches('/')
    ))
}

/// The TLS client configuration: rustls with ring and the webpki roots,
/// so that it is the same on every platform (no native certificate store).
pub(crate) fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            // ring rather than aws-lc-rs: it builds for iOS and Android
            // without a C toolchain beyond the platform's.
            #[allow(deprecated)]
            let provider = rustls::crypto::ring::default_provider();
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .expect("the ring provider supports TLS 1.2 and 1.3")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

fn socket_config() -> WebSocketConfig {
    // One Noise message per frame (§9.2); a little slack for the relay's
    // text frames.
    WebSocketConfig::default()
        .max_message_size(Some(MAX_NOISE_MESSAGE + 1024))
        .max_frame_size(Some(MAX_NOISE_MESSAGE + 1024))
}

fn map_ws_error(error: tungstenite::Error) -> Attempt {
    match error {
        tungstenite::Error::Http(response) => Attempt::HttpStatus(response.status().as_u16()),
        other => Attempt::Network(other.to_string()),
    }
}

/// Opens the device connection and waits for `accepted`: the socket and the
/// relay's `connId`.
pub(crate) async fn connect_relay(
    relay: &RelayRoute,
    host_id: &str,
    hello: &DeviceHello,
    timeout: Duration,
) -> Result<(Socket, String), Attempt> {
    let url = device_url(&relay.url, host_id)?;
    let hello = serde_json::to_string(hello).map_err(|e| Attempt::Protocol(e.to_string()))?;
    let run = async {
        let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            url.as_str(),
            Some(socket_config()),
            true,
            Some(tokio_tungstenite::Connector::Rustls(tls_config())),
        )
        .await
        .map_err(map_ws_error)?;
        socket
            .send(Message::text(hello))
            .await
            .map_err(map_ws_error)?;
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let accepted: DeviceAccepted =
                        serde_json::from_str(text.as_str()).map_err(|_| {
                            Attempt::Protocol("the relay sent something other than accepted".into())
                        })?;
                    return Ok((socket, accepted.conn_id));
                }
                Some(Ok(Message::Binary(_))) => {
                    abandon(&mut socket, close::PROTOCOL).await;
                    return Err(Attempt::Protocol("binary frame before accepted".into()));
                }
                Some(Ok(Message::Close(frame))) => return Err(Attempt::Closed(close_code(frame))),
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(map_ws_error(error)),
                None => return Err(Attempt::Closed(ABNORMAL)),
            }
        }
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => Err(Attempt::Timeout("the relay to accept")),
    }
}

/// The next binary frame (a handshake message).
pub(crate) async fn next_binary(
    socket: &mut Socket,
    timeout: Duration,
) -> Result<Vec<u8>, Attempt> {
    let run = async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Binary(bytes))) => return Ok(bytes.to_vec()),
                Some(Ok(Message::Text(_))) => {
                    abandon(socket, close::PROTOCOL).await;
                    return Err(Attempt::Protocol("text frame after accepted".into()));
                }
                Some(Ok(Message::Close(frame))) => return Err(Attempt::Closed(close_code(frame))),
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(map_ws_error(error)),
                None => return Err(Attempt::Closed(ABNORMAL)),
            }
        }
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => {
            abandon(socket, close::TIMEOUT).await;
            Err(Attempt::Timeout("the handshake"))
        }
    }
}

pub(crate) async fn send_binary(socket: &mut Socket, bytes: Vec<u8>) -> Result<(), Attempt> {
    socket
        .send(Message::binary(bytes))
        .await
        .map_err(map_ws_error)
}

/// Closes with `code` without waiting long for the peer's answer.
pub(crate) async fn abandon(socket: &mut Socket, code: u16) {
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: "".into(),
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), socket.close(Some(frame))).await;
}

/// No close frame: the connection just ended.
pub(crate) const ABNORMAL: u16 = 1006;
const NO_STATUS: u16 = 1005;

pub(crate) fn close_code(frame: Option<CloseFrame>) -> u16 {
    frame.map_or(NO_STATUS, |frame| u16::from(frame.code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_relay_proto::close;

    #[test]
    fn device_urls() {
        assert_eq!(
            device_url("https://r.example", "h").unwrap(),
            "wss://r.example/v1/connect/h"
        );
        assert_eq!(
            device_url("http://127.0.0.1:9", "h").unwrap(),
            "ws://127.0.0.1:9/v1/connect/h"
        );
        assert!(device_url("ftp://x", "h").is_err());
    }

    #[test]
    fn close_codes_classify() {
        assert_eq!(
            Attempt::Closed(close::HOST_OFFLINE).kind(),
            Kind::HostOffline
        );
        assert_eq!(
            Attempt::Closed(close::PAIR_SUPERSEDED).kind(),
            Kind::Superseded
        );
        assert_eq!(Attempt::Closed(close::DRAINING).kind(), Kind::Unreachable);
        assert_eq!(
            Attempt::Closed(close::HOST_OUTDATED).kind(),
            Kind::HostOutdated
        );
        assert_eq!(Attempt::RelayOutdated.kind(), Kind::RelayOutdated);
        assert_eq!(Attempt::HttpStatus(503).kind(), Kind::RateLimited);
        assert_eq!(Attempt::HttpStatus(502).kind(), Kind::Unreachable);
    }

    #[test]
    fn tls_config_builds() {
        let _ = tls_config();
    }
}
