//! Forwarding a page's request through the computer's relay tunnel.
//!
//! The tunnel authenticates this phone itself (its Noise key), so nothing of
//! the page's credentials goes along: of the request headers only those the
//! computer's relay bridge reads at all (docs/relay-protocol.md §11) are
//! sent, and cookies stay behind. The answer comes back without cookies and
//! with redirects already relative. A WebSocket is answered here (the page's
//! handshake is completed by the listener) and its messages are carried as
//! the tunnel's WebSocket messages.

use std::sync::Arc;

use codeg_relay_client::{HttpRequest, Tunnel, WsMessage};
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use http::header::{self, HeaderMap, HeaderValue};
use http::StatusCode;
use http_body_util::{BodyDataStream, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::forward::{has_body, is_hop_by_hop, never_sent, unreachable, RESPONSE_DROPPED};
use super::guard::is_websocket_upgrade;
use super::{full, AppInfo, Body, BoxError, Target};
use crate::relay::RelayConnection;

/// The request headers the relay bridge forwards to the computer (§11);
/// everything else would be dropped there anyway.
fn bridged_request_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "content-length"
            | "accept"
            | "accept-language"
            | "accept-encoding"
            | "range"
            | "if-none-match"
            | "if-modified-since"
            | "if-range"
    ) || name.starts_with("x-codeg-")
}

fn request_headers(incoming: &HeaderMap) -> Vec<(String, String)> {
    incoming
        .iter()
        .filter(|(name, _)| bridged_request_header(name.as_str()))
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|v| (name.as_str().to_string(), v.to_string()))
        })
        .collect()
}

pub(super) fn response_headers(headers: &[(String, String)]) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let Ok(name) = header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        if is_hop_by_hop(&name)
            || RESPONSE_DROPPED.contains(&name.as_str())
            || name == header::SET_COOKIE
        {
            continue;
        }
        if let Ok(value) = HeaderValue::from_str(value) {
            out.append(name, value);
        }
    }
    out
}

pub(super) async fn forward(
    app: &AppInfo,
    connection: &Arc<RelayConnection>,
    target: &Target,
    req: Request<Incoming>,
) -> Response<Body> {
    let tunnel = match connection.tunnel_for_page().await {
        Ok(tunnel) => tunnel,
        Err(err) => {
            tracing::warn!(target: "codeg_mobile::proxy", "no tunnel to {}: {err}", target.host_id);
            return never_sent(unreachable(
                app,
                target,
                req.headers(),
                relay_error_code(err.code()),
            ));
        }
    };
    if is_websocket_upgrade(req.headers()) {
        return websocket(app, target, tunnel, req).await;
    }
    let request = HttpRequest {
        method: req.method().as_str().to_string(),
        path: req.uri().path().to_string(),
        query: req.uri().query().unwrap_or_default().to_string(),
        headers: request_headers(req.headers()),
    };
    let headers = req.headers().clone();
    let body = has_body(req.headers()).then(|| {
        let stream = BodyDataStream::new(req.into_body()).map_err(std::io::Error::other);
        Box::pin(stream) as codeg_relay_client::BodyStream
    });
    let res = match tunnel.http(request, body).await {
        Ok(res) => res,
        Err(err) => {
            tracing::warn!(target: "codeg_mobile::proxy", "tunnel request failed: {err}");
            return unreachable(app, target, &headers, relay_error_code(err.code()));
        }
    };
    let mut builder = Response::builder().status(res.status);
    if let Some(out) = builder.headers_mut() {
        *out = response_headers(&res.headers);
    }
    let stream = res
        .body
        .map_ok(Frame::data)
        .map_err(|err| -> BoxError { Box::new(err) });
    builder
        .body(http_body_util::BodyExt::boxed_unsync(StreamBody::new(stream)))
        .unwrap_or_else(|_| Response::new(full("")))
}

/// What the launcher is told when the page's own document could not be
/// loaded ([`unreachable`]).
pub(super) fn relay_error_code(code: &str) -> &'static str {
    match code {
        "revoked" => "revoked",
        "host_offline" => "host_offline",
        _ => "unreachable",
    }
}

fn websocket_protocols(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

async fn websocket(
    app: &AppInfo,
    target: &Target,
    tunnel: Tunnel,
    mut req: Request<Incoming>,
) -> Response<Body> {
    let Some(key) = req.headers().get(header::SEC_WEBSOCKET_KEY).cloned() else {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(full("missing Sec-WebSocket-Key"))
            .expect("static response");
    };
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or_default().to_string();
    let protocols = websocket_protocols(req.headers());
    let socket = match tunnel.websocket(&path, &query, protocols).await {
        Ok(socket) => socket,
        Err(codeg_relay_client::Error::WsRejected { status }) => {
            return Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
                .body(full(""))
                .expect("static response");
        }
        Err(err) => {
            tracing::warn!(target: "codeg_mobile::proxy", "tunnel WebSocket failed: {err}");
            return unreachable(app, target, req.headers(), relay_error_code(err.code()));
        }
    };
    let on_upgrade = hyper::upgrade::on(&mut req);
    let mut builder = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "websocket")
        .header(
            header::SEC_WEBSOCKET_ACCEPT,
            derive_accept_key(key.as_bytes()),
        );
    if let Some(protocol) = socket.protocol.as_deref() {
        builder = builder.header(header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    tokio::spawn(async move {
        let upgraded = match on_upgrade.await {
            Ok(io) => io,
            Err(err) => {
                tracing::debug!(target: "codeg_mobile::proxy", "page's WebSocket: {err}");
                return;
            }
        };
        let page = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
        splice(page, socket).await;
    });
    builder.body(full("")).expect("static response")
}

/// Carries messages both ways until either side closes.
async fn splice(
    page: WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>,
    socket: codeg_relay_client::WebSocket,
) {
    let (mut page_tx, mut page_rx) = page.split();
    let codeg_relay_client::WebSocket {
        sender: mut tunnel_tx,
        receiver: mut tunnel_rx,
        ..
    } = socket;
    let up = async {
        while let Some(message) = page_rx.next().await {
            let message = match message {
                Ok(Message::Text(text)) => WsMessage::Text(text.to_string()),
                Ok(Message::Binary(bytes)) => WsMessage::Binary(bytes),
                Ok(Message::Close(frame)) => {
                    let (code, reason) = frame
                        .map(|f| (u16::from(f.code), f.reason.to_string()))
                        .unwrap_or((1000, String::new()));
                    let _ = tunnel_tx.send(WsMessage::Close { code, reason }).await;
                    return;
                }
                // Pings are answered by the page's socket itself.
                Ok(_) => continue,
                Err(_) => {
                    let _ = tunnel_tx
                        .send(WsMessage::Close {
                            code: 1001,
                            reason: String::new(),
                        })
                        .await;
                    return;
                }
            };
            if tunnel_tx.send(message).await.is_err() {
                return;
            }
        }
    };
    let down = async {
        while let Some(message) = tunnel_rx.recv().await {
            let message = match message {
                WsMessage::Text(text) => Message::text(text),
                WsMessage::Binary(bytes) => Message::binary(bytes),
                WsMessage::Close { code, reason } => {
                    let _ = page_tx
                        .send(Message::Close(Some(CloseFrame {
                            code: CloseCode::from(code),
                            reason: reason.into(),
                        })))
                        .await;
                    return;
                }
            };
            if page_tx.send(message).await.is_err() {
                return;
            }
        }
        // The tunnel ended: the page reconnects on its own.
        let _ = page_tx
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Away,
                reason: "".into(),
            })))
            .await;
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bridged_request_headers_go_through_the_tunnel() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("x-codeg-timeout-ms", HeaderValue::from_static("5000"));
        // The arguments of a call whose body is audio.
        headers.insert("x-codeg-args", HeaderValue::from_static("%7B%7D"));
        headers.insert("cookie", HeaderValue::from_static("codeg_native_41000=s"));
        headers.insert("authorization", HeaderValue::from_static("Bearer x"));
        headers.insert("origin", HeaderValue::from_static("http://127.0.0.1:41000"));
        let names: Vec<String> = request_headers(&headers).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["content-type", "x-codeg-timeout-ms", "x-codeg-args"]);
    }

    #[test]
    fn cookies_and_site_wide_headers_never_reach_the_page() {
        let headers = response_headers(&[
            ("content-type".into(), "text/html".into()),
            ("set-cookie".into(), "a=b".into()),
            ("clear-site-data".into(), "\"*\"".into()),
            ("connection".into(), "close".into()),
        ]);
        assert_eq!(headers.len(), 1);
        assert!(headers.contains_key("content-type"));
    }

    #[test]
    fn websocket_protocols_are_split_and_trimmed() {
        let mut headers = HeaderMap::new();
        headers.insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("a, b"));
        assert_eq!(websocket_protocols(&headers), ["a", "b"]);
    }
}
