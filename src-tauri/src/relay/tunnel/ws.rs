//! The WebSocket half of the bridge. The app's WebSocket routes need a real
//! upgrade, so each `WS_OPEN` gets an in-memory connection: one end is served
//! by hyper with the app router, the other end is a WebSocket client that
//! upgrades through it. The router's handlers (`web/ws.rs`, the browser
//! tunnel) run exactly as for a direct connection; this side only moves
//! messages between that client and the tunnel stream.

use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use codeg_relay_proto::{Flags, WsClose, WsOpen, STREAM_WINDOW};
use futures::{SinkExt, StreamExt};
use http::header::{AUTHORIZATION, HOST, SEC_WEBSOCKET_PROTOCOL};
use http::{HeaderValue, Request, Uri};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, Semaphore};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request as ClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::WebSocketStream;
use tokio_util::sync::CancellationToken;

use super::state::WsInbound;
use super::{push_data, truncate_reason, Inner, RelayDeviceId};
use crate::web::relay_guard::RELAY_HOST;

/// Buffer of each direction of the in-memory connection.
const DUPLEX_CAPACITY: usize = 64 * 1024;
/// How long the router has to answer the upgrade.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the router has to answer a Device's close before the Host
/// answers it itself.
const CLOSE_ECHO_TIMEOUT: Duration = Duration::from_secs(5);
/// A subprotocol carrying the direct-access token (`web/auth.rs`). A Device
/// never needs one, the bridge authenticates the upgrade itself.
const TOKEN_PROTOCOL_PREFIX: &str = "codeg-token.";
/// RFC 6455 close code reported when no status code was present.
const NO_STATUS: u16 = 1005;

/// The app router behind the in-memory connection: the upgrade request
/// reaches it carrying the tunnel's device, the same extension the HTTP half
/// inserts.
#[derive(Clone)]
pub(super) struct DeviceRouter {
    pub router: Router,
    pub device: RelayDeviceId,
}

impl tower_service::Service<Request<Incoming>> for DeviceRouter {
    type Response = <Router as tower_service::Service<Request<Incoming>>>::Response;
    type Error = Infallible;
    type Future = <Router as tower_service::Service<Request<Incoming>>>::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        <Router as tower_service::Service<Request<Incoming>>>::poll_ready(&mut self.router, cx)
    }

    fn call(&mut self, mut request: Request<Incoming>) -> Self::Future {
        request.extensions_mut().insert(self.device);
        <Router as tower_service::Service<Request<Incoming>>>::call(&mut self.router, request)
    }
}

/// The task of one WebSocket stream.
pub(super) async fn run(
    inner: Arc<Inner>,
    id: u32,
    open: WsOpen,
    router: DeviceRouter,
    bearer: HeaderValue,
    max_message: usize,
    cancel: CancellationToken,
) {
    let (client_io, server_io) = tokio::io::duplex(DUPLEX_CAPACITY);
    let server_cancel = cancel.clone();
    tokio::spawn(async move {
        let mut builder = http1::Builder::new();
        // No timer is installed on this in-memory connection; the handshake
        // is bounded by the client side instead.
        builder.header_read_timeout(None::<Duration>);
        let connection = builder
            .serve_connection(TokioIo::new(server_io), TowerToHyperService::new(router))
            .with_upgrades();
        tokio::select! {
            _ = server_cancel.cancelled() => {}
            result = connection => {
                if let Err(err) = result {
                    tracing::debug!("[RELAY] stream {id}: in-memory connection ended: {err}");
                }
            }
        }
    });
    tokio::select! {
        _ = cancel.cancelled() => {}
        _ = session(&inner, id, &open, &bearer, max_message, client_io) => {}
    }
}

/// The upgrade request: the path and query the Device asked for, the
/// in-process bearer the relay router accepts (the same header the direct
/// path's `auth::require_auth` checks), `host: relay.invalid`, and the
/// Device's subprotocols minus any token-carrying one.
fn handshake_request(open: &WsOpen, bearer: &HeaderValue) -> Result<ClientRequest, u16> {
    const BAD_REQUEST: u16 = 400;
    if open.query.contains('#') {
        return Err(BAD_REQUEST);
    }
    let target = if open.query.is_empty() {
        format!("ws://{RELAY_HOST}{}", open.path)
    } else {
        format!("ws://{RELAY_HOST}{}?{}", open.path, open.query)
    };
    let uri: Uri = target.parse().map_err(|_| BAD_REQUEST)?;
    let mut request = uri.into_client_request().map_err(|_| BAD_REQUEST)?;
    let protocols: Vec<&str> = open
        .protocols
        .iter()
        .map(|protocol| protocol.trim())
        .filter(|protocol| !protocol.is_empty() && !protocol.starts_with(TOKEN_PROTOCOL_PREFIX))
        .collect();
    if !protocols.iter().all(|protocol| is_token(protocol)) {
        return Err(BAD_REQUEST);
    }
    let headers = request.headers_mut();
    headers.insert(AUTHORIZATION, bearer.clone());
    headers.insert(HOST, HeaderValue::from_static(RELAY_HOST));
    if !protocols.is_empty() {
        let value = HeaderValue::from_str(&protocols.join(", ")).map_err(|_| BAD_REQUEST)?;
        headers.insert(SEC_WEBSOCKET_PROTOCOL, value);
    }
    Ok(request)
}

/// An HTTP token (RFC 9110), which is what a subprotocol name must be.
fn is_token(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

async fn session(
    inner: &Arc<Inner>,
    id: u32,
    open: &WsOpen,
    bearer: &HeaderValue,
    max_message: usize,
    io: DuplexStream,
) {
    let request = match handshake_request(open, bearer) {
        Ok(request) => request,
        Err(status) => {
            inner.with_state(|state| state.ws_reject(id, status));
            return;
        }
    };
    let config = WebSocketConfig::default().max_message_size(Some(max_message));
    let handshake = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::client_async_with_config(request, io, Some(config)),
    )
    .await;
    let (socket, response) = match handshake {
        Ok(Ok(done)) => done,
        Ok(Err(WsError::Http(response))) => {
            let status = response.status().as_u16();
            let status = if (400..=599).contains(&status) {
                status
            } else {
                502
            };
            inner.with_state(|state| state.ws_reject(id, status));
            return;
        }
        Ok(Err(err)) => {
            tracing::debug!("[RELAY] stream {id}: WebSocket upgrade failed: {err}");
            inner.with_state(|state| state.ws_reject(id, 502));
            return;
        }
        Err(_) => {
            inner.with_state(|state| state.ws_reject(id, 504));
            return;
        }
    };
    let protocol = response
        .headers()
        .get(SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (tx, rx) = mpsc::unbounded_channel();
    if !inner.with_state(|state| state.ws_accept(id, protocol, tx)) {
        return;
    }
    pump(inner, id, socket, rx).await;
}

/// A close frame the router's socket may be sent; `None` for the codes that
/// only describe a close (1005, 1006, 1015) or are not valid at all.
fn close_frame(code: u16, reason: &str) -> Option<CloseFrame> {
    let code = CloseCode::from(code);
    code.is_allowed().then(|| CloseFrame {
        code,
        reason: truncate_reason(reason).into(),
    })
}

/// Moves messages both ways until the stream is released (which cancels
/// this task) or the router's socket is gone.
async fn pump(
    inner: &Inner,
    id: u32,
    socket: WebSocketStream<DuplexStream>,
    mut inbound: mpsc::UnboundedReceiver<WsInbound>,
) {
    let (mut sink, mut stream) = socket.split();
    let queue = Arc::new(Semaphore::new(STREAM_WINDOW as usize));

    let outbound = async {
        while let Some(item) = stream.next().await {
            let delivered = match item {
                Ok(Message::Text(text)) => {
                    push_data(inner, id, text.as_bytes(), Flags::NONE, true, false, &queue).await
                }
                Ok(Message::Binary(bytes)) => {
                    push_data(inner, id, &bytes, Flags::BINARY, true, false, &queue).await
                }
                Ok(Message::Close(frame)) => {
                    let (code, reason) = match frame {
                        Some(frame) => (u16::from(frame.code), frame.reason.as_str().to_owned()),
                        None => (NO_STATUS, String::new()),
                    };
                    inner.with_state(|state| state.ws_close_local(id, code, &reason));
                    // Keep reading: the client answers the close while it
                    // reads, and the stream ends after that.
                    true
                }
                Ok(_) => true,
                Err(err) => {
                    tracing::debug!("[RELAY] stream {id}: router WebSocket failed: {err}");
                    break;
                }
            };
            if !delivered {
                return;
            }
        }
        // Gone without a close frame: the Device sees 1006.
        if !inner.with_state(|state| state.ws_closed_locally(id)) {
            inner.with_state(|state| state.reset_stream(id));
        }
    };

    let incoming = async {
        while let Some(event) = inbound.recv().await {
            match event {
                WsInbound::Message(message, consumed) => {
                    if sink.send(message).await.is_err() {
                        break;
                    }
                    drop(consumed);
                }
                WsInbound::Close(WsClose { code, reason }) => {
                    let _ = sink.send(Message::Close(close_frame(code, &reason))).await;
                    // The router's answer reaches the Device through
                    // `outbound`; one that never comes is answered here.
                    tokio::time::sleep(CLOSE_ECHO_TIMEOUT).await;
                    inner.with_state(|state| state.ws_close_local(id, code, &reason));
                    break;
                }
            }
        }
    };

    tokio::join!(outbound, incoming);
}
