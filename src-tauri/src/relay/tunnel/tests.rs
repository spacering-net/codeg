//! A fake Device drives a tunnel over an in-memory WebSocket, with a real
//! Noise session, against a small router that authenticates like the relay
//! router does (bearer token).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{
    CloseFrame as RouterCloseFrame, Message as RouterMessage, WebSocket, WebSocketUpgrade,
};
use axum::extract::Request;
use axum::http::header::{self as hdr, HeaderMap, HeaderName};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use codeg_relay_proto::{
    generate_x25519_private_key, prologue, x25519_public_key, Ctrl, Flags, Frame, HttpOpen,
    NoiseInitiator, NoiseResponder, NoiseTransport, Op, RespOpen, WsAccept, WsClose, WsOpen,
    WsReject, CONN_WINDOW, MAX_TUNNEL_REASSEMBLY, MAX_WS_MESSAGE, STREAM_WINDOW,
};
use futures::{SinkExt, StreamExt};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use tokio_util::sync::CancellationToken;

use super::state::{Consumed, HttpIn, Pick, SharedBudget, State, StreamKind};
use super::{
    send_or_cancel, spawn_with_config, RelayDeviceId, Sent, Tunnel, TunnelConfig, TunnelOptions,
    DATA_CHUNK,
};

const TOKEN: &str = "internal-test-token";
/// The paired device the test tunnels serve.
const DEVICE: i32 = 42;
const BIG: usize = 1024 * 1024 + 123;
const WAIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- router

fn router() -> Router {
    Router::new()
        .route("/api/hello", get(hello))
        .route("/api/headers", get(echo_headers))
        .route("/api/device", get(device_id))
        .route("/api/echo", post(echo_body))
        .route("/api/big", get(big))
        .route("/api/empty", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/api/gzipped",
            get(|| async {
                (
                    [
                        (hdr::CONTENT_TYPE, "text/plain"),
                        (hdr::CONTENT_ENCODING, "gzip"),
                    ],
                    "not really gzip",
                )
            }),
        )
        .route(
            "/api/redirect",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(hdr::LOCATION, "http://relay.invalid/next?x=1#top")],
                )
            }),
        )
        .route(
            "/api/redirect-away",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(hdr::LOCATION, "https://example.com/elsewhere")],
                )
            }),
        )
        .route("/ws/events", get(ws_echo))
        .layer(middleware::from_fn(require_token))
}

async fn require_token(request: Request, next: Next) -> Response {
    let expected = format!("Bearer {TOKEN}");
    let authorized = request
        .headers()
        .get(hdr::AUTHORIZATION)
        .is_some_and(|value| value.as_bytes() == expected.as_bytes());
    if authorized {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn hello() -> impl IntoResponse {
    (
        [
            (hdr::CONTENT_TYPE, "text/plain"),
            (hdr::SET_COOKIE, "session=1"),
            (hdr::CONTENT_ENCODING, "identity"),
            (hdr::ETAG, "\"v1\""),
            (HeaderName::from_static("x-codeg-test"), "yes"),
        ],
        "hello",
    )
}

async fn echo_headers(headers: HeaderMap) -> Json<HashMap<String, String>> {
    Json(
        headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect(),
    )
}

/// The device the bridge says the request is from, or `none`.
async fn device_id(device: Option<Extension<RelayDeviceId>>) -> String {
    match device {
        Some(Extension(RelayDeviceId(id))) => id.to_string(),
        None => "none".to_owned(),
    }
}

async fn echo_body(body: Bytes) -> Vec<u8> {
    body.to_vec()
}

async fn big() -> Vec<u8> {
    (0..BIG).map(|i| (i % 251) as u8).collect()
}

/// Echoes text and binary messages; "close-me" makes it close with 4001,
/// "whoami" answers with the device the upgrade request carried.
async fn ws_echo(device: Option<Extension<RelayDeviceId>>, upgrade: WebSocketUpgrade) -> Response {
    let device = device.map(|Extension(RelayDeviceId(id))| id);
    upgrade
        .protocols(["codeg-events"])
        .on_upgrade(move |mut socket: WebSocket| async move {
            while let Some(Ok(message)) = socket.recv().await {
                let close_me =
                    matches!(&message, RouterMessage::Text(text) if text.as_str() == "close-me");
                let whoami =
                    matches!(&message, RouterMessage::Text(text) if text.as_str() == "whoami");
                let reply = if whoami {
                    let id = device.map_or_else(|| "none".to_owned(), |id| id.to_string());
                    RouterMessage::Text(id.into())
                } else if close_me {
                    RouterMessage::Close(Some(RouterCloseFrame {
                        code: 4001,
                        reason: "bye".into(),
                    }))
                } else if matches!(message, RouterMessage::Text(_) | RouterMessage::Binary(_)) {
                    message
                } else {
                    // Close replies go out while the socket keeps reading.
                    continue;
                };
                if socket.send(reply).await.is_err() {
                    break;
                }
            }
        })
}

// ---------------------------------------------------------------- device

enum Event {
    Frame(Frame),
    Closed(u16),
}

struct Device {
    ws: WebSocketStream<DuplexStream>,
    noise: NoiseTransport,
    credits: HashMap<u32, u64>,
    rekeys: usize,
    pings: usize,
    answer_pings: bool,
    /// Streams this Device reset: whatever still arrives for them is dropped.
    dropped: HashSet<u32>,
}

impl Device {
    async fn send(&mut self, frame: Frame) {
        let message = self.noise.encrypt_frame(&frame).expect("encrypt");
        self.ws
            .send(Message::Binary(message.into()))
            .await
            .expect("send");
    }

    async fn rekey(&mut self) {
        self.send(Frame::rekey()).await;
        self.noise.rekey_outgoing();
    }

    async fn reset(&mut self, id: u32) {
        self.dropped.insert(id);
        self.send(Frame::reset(id)).await;
    }

    /// The next frame worth looking at. REKEY is applied, PING answered
    /// (unless switched off) and CREDIT tallied on the way.
    async fn event(&mut self) -> Event {
        loop {
            if let Some(event) = self.step().await {
                return event;
            }
        }
    }

    /// Reads one message: `None` when it was handled here (a rekey, ping,
    /// credit, a frame of a dropped stream, a non-binary message).
    async fn step(&mut self) -> Option<Event> {
        let next = tokio::time::timeout(WAIT, self.ws.next())
            .await
            .expect("the host went quiet");
        let bytes = match next {
            Some(Ok(Message::Binary(bytes))) => bytes,
            Some(Ok(Message::Close(frame))) => {
                return Some(Event::Closed(
                    frame.map_or(1005, |frame| u16::from(frame.code)),
                ))
            }
            Some(Ok(_)) => return None,
            None | Some(Err(_)) => return Some(Event::Closed(1006)),
        };
        let frame = self.noise.decrypt_frame(&bytes).expect("decrypt");
        match frame.op {
            Op::Rekey => {
                self.noise.rekey_incoming();
                self.rekeys += 1;
            }
            Op::Ping => {
                self.pings += 1;
                if self.answer_pings {
                    let data = frame.ping_data().expect("ping");
                    self.send(Frame::pong(data)).await;
                }
            }
            Op::Credit => {
                let bytes = frame.credit_amount().expect("credit");
                *self.credits.entry(frame.stream).or_default() += u64::from(bytes);
            }
            _ if self.dropped.contains(&frame.stream) => {}
            _ => return Some(Event::Frame(frame)),
        }
        None
    }

    async fn frame(&mut self) -> Frame {
        match self.event().await {
            Event::Frame(frame) => frame,
            Event::Closed(code) => panic!("the tunnel closed with {code}"),
        }
    }

    async fn close_code(&mut self) -> u16 {
        loop {
            if let Event::Closed(code) = self.event().await {
                return code;
            }
        }
    }

    async fn http(
        &mut self,
        id: u32,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) {
        let open = HttpOpen {
            method: method.to_owned(),
            path: path.to_owned(),
            query: String::new(),
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        };
        let flags = if body.is_some() {
            Flags::NONE
        } else {
            Flags::FIN
        };
        self.send(Frame::json(Op::HttpOpen, flags, id, &open).unwrap())
            .await;
        if let Some(body) = body {
            let chunks: Vec<&[u8]> = body.chunks(50_000).collect();
            for (index, chunk) in chunks.iter().enumerate() {
                let flags = if index + 1 == chunks.len() {
                    Flags::FIN
                } else {
                    Flags::NONE
                };
                self.send(Frame::data(id, flags, chunk.to_vec())).await;
            }
            if chunks.is_empty() {
                self.send(Frame::data(id, Flags::FIN, Vec::new())).await;
            }
        }
    }

    /// `RESP_OPEN` and the whole body, crediting every DATA frame.
    async fn response(&mut self, id: u32) -> (RespOpen, Vec<u8>) {
        let head = self.frame().await;
        assert_eq!((head.op, head.stream), (Op::RespOpen, id));
        let open: RespOpen = head.parse_json().unwrap();
        let mut body = Vec::new();
        if head.flags.is_fin() {
            return (open, body);
        }
        loop {
            let frame = self.frame().await;
            assert_eq!((frame.op, frame.stream), (Op::Data, id));
            body.extend_from_slice(&frame.payload);
            if !frame.payload.is_empty() {
                self.send(Frame::credit(id, frame.payload.len() as u32))
                    .await;
            }
            if frame.flags.is_fin() {
                return (open, body);
            }
        }
    }

    async fn wait_credits(&mut self, id: u32, total: u64) {
        while self.credits.get(&id).copied().unwrap_or(0) < total {
            match self.step().await {
                None => {}
                Some(Event::Frame(frame)) => {
                    panic!("unexpected {:?} on {}", frame.op, frame.stream)
                }
                Some(Event::Closed(code)) => panic!("the tunnel closed with {code}"),
            }
        }
        assert_eq!(self.credits.get(&id).copied(), Some(total));
    }

    async fn open_ws(&mut self, id: u32, path: &str, protocols: &[&str]) -> Frame {
        let open = WsOpen {
            path: path.to_owned(),
            query: "client=1".to_owned(),
            protocols: protocols.iter().map(|p| (*p).to_owned()).collect(),
        };
        self.send(Frame::json(Op::WsOpen, Flags::NONE, id, &open).unwrap())
            .await;
        let answer = self.frame().await;
        assert_eq!(answer.stream, id);
        answer
    }

    async fn open_events(&mut self, id: u32) {
        let accept = self.open_ws(id, "/ws/events", &["codeg-events"]).await;
        assert_eq!(accept.op, Op::WsAccept);
        assert_eq!(
            accept.parse_json::<WsAccept>().unwrap().protocol.as_deref(),
            Some("codeg-events")
        );
    }
}

// ---------------------------------------------------------------- harness

fn noise_pair() -> (NoiseTransport, NoiseTransport) {
    let host_static = generate_x25519_private_key();
    let host_public = x25519_public_key(&host_static).unwrap();
    let device_static = generate_x25519_private_key();
    let prologue = prologue("host-id", "conn-1");
    let mut initiator = NoiseInitiator::resume(&device_static, &host_public, &prologue).unwrap();
    let mut responder = NoiseResponder::resume(&host_static, &prologue).unwrap();
    let msg1 = initiator.write_msg1(b"{}").unwrap();
    responder.read_msg1(&msg1).unwrap();
    let msg2 = responder.write_msg2(b"{}").unwrap();
    initiator.read_msg2(&msg2).unwrap();
    (
        responder.into_transport().unwrap(),
        initiator.into_transport().unwrap(),
    )
}

struct Harness {
    tunnel: Tunnel,
    ctrl: mpsc::UnboundedReceiver<Ctrl>,
    device: Device,
}

async fn start(config: TunnelConfig, ready: bool) -> Harness {
    start_with_buffer(config, ready, 1 << 20).await
}

/// `buffer`: what each direction of the in-memory socket holds before a
/// write waits for the other side to read.
async fn start_with_buffer(config: TunnelConfig, ready: bool, buffer: usize) -> Harness {
    let (host_io, device_io) = tokio::io::duplex(buffer);
    let host = WebSocketStream::from_raw_socket(host_io, Role::Client, None).await;
    let device = WebSocketStream::from_raw_socket(device_io, Role::Server, None).await;
    let (host_noise, device_noise) = noise_pair();
    let (tunnel, ctrl) = spawn_with_config(
        host,
        host_noise,
        TunnelOptions {
            conn_id: "conn-1".to_owned(),
            device_label: "test device".to_owned(),
        },
        config,
    );
    if ready {
        tunnel.set_ready(router(), TOKEN.to_owned(), DEVICE);
    }
    Harness {
        tunnel,
        ctrl,
        device: Device {
            ws: device,
            noise: device_noise,
            credits: HashMap::new(),
            rekeys: 0,
            pings: 0,
            answer_pings: true,
            dropped: HashSet::new(),
        },
    }
}

fn header<'a>(head: &'a RespOpen, name: &str) -> Option<&'a str> {
    head.headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
}

// ---------------------------------------------------------------- HTTP

#[tokio::test]
async fn get_streams_the_body_and_filters_response_headers() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(1, "GET", "/api/hello", &[], None).await;
    let (head, body) = t.device.response(1).await;
    assert_eq!(head.status, 200);
    assert_eq!(body, b"hello");
    assert_eq!(header(&head, "content-type"), Some("text/plain"));
    assert_eq!(header(&head, "etag"), Some("\"v1\""));
    assert_eq!(header(&head, "x-codeg-test"), Some("yes"));
    assert_eq!(header(&head, "set-cookie"), None);
    assert_eq!(header(&head, "content-encoding"), None);
}

#[tokio::test]
async fn head_and_no_content_answer_without_a_body() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(1, "HEAD", "/api/hello", &[], None).await;
    let head = t.device.frame().await;
    assert_eq!((head.op, head.stream), (Op::RespOpen, 1));
    assert!(head.flags.is_fin());
    assert_eq!(head.parse_json::<RespOpen>().unwrap().status, 200);

    t.device.http(3, "GET", "/api/empty", &[], None).await;
    let head = t.device.frame().await;
    assert_eq!((head.op, head.stream), (Op::RespOpen, 3));
    assert!(head.flags.is_fin());
    assert_eq!(head.parse_json::<RespOpen>().unwrap().status, 204);
}

#[tokio::test]
async fn request_headers_are_filtered_and_the_bridge_authenticates() {
    let mut t = start(TunnelConfig::default(), true).await;
    let headers = [
        ("Authorization", "Bearer device-chosen"),
        ("Cookie", "a=b"),
        ("Accept", "application/json"),
        ("X-Codeg-Client", "shell"),
        ("Host", "evil.example"),
        ("Accept-Encoding", "br"),
        ("X-Forwarded-For", "203.0.113.9"),
    ];
    t.device
        .http(1, "GET", "/api/headers", &headers, None)
        .await;
    let (head, body) = t.device.response(1).await;
    assert_eq!(head.status, 200);
    let seen: HashMap<String, String> = serde_json::from_slice(&body).unwrap();
    let expected_auth = format!("Bearer {TOKEN}");
    assert_eq!(
        seen.get("authorization").map(String::as_str),
        Some(expected_auth.as_str())
    );
    assert_eq!(seen.get("host").map(String::as_str), Some("relay.invalid"));
    assert_eq!(
        seen.get("accept-encoding").map(String::as_str),
        Some("identity")
    );
    assert_eq!(
        seen.get("accept").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        seen.get("x-codeg-client").map(String::as_str),
        Some("shell")
    );
    assert!(!seen.contains_key("cookie"));
    assert!(!seen.contains_key("x-forwarded-for"));
}

#[tokio::test]
async fn the_device_may_ask_for_gzip_and_nothing_else() {
    let mut t = start(TunnelConfig::default(), true).await;
    let cases: [(&[(&str, &str)], &str); 5] = [
        (&[("Accept-Encoding", "gzip, br")], "gzip"),
        (&[("Accept-Encoding", "GZIP;q=0.5")], "gzip"),
        (&[("Accept-Encoding", "gzip;q=0")], "identity"),
        (&[("Accept-Encoding", "br, zstd")], "identity"),
        // Part of an encoded body is no part of the file.
        (
            &[("Accept-Encoding", "gzip"), ("Range", "bytes=0-1")],
            "identity",
        ),
    ];
    for (i, (headers, expected)) in cases.into_iter().enumerate() {
        let id = 1 + 2 * i as u32;
        t.device
            .http(id, "GET", "/api/headers", headers, None)
            .await;
        let (head, body) = t.device.response(id).await;
        assert_eq!(head.status, 200);
        let seen: HashMap<String, String> = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            seen.get("accept-encoding").map(String::as_str),
            Some(expected),
            "{headers:?}"
        );
    }
}

#[tokio::test]
async fn a_gzip_encoding_passes_back_only_when_it_was_asked_for() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device
        .http(
            1,
            "GET",
            "/api/gzipped",
            &[("Accept-Encoding", "gzip")],
            None,
        )
        .await;
    let (head, _) = t.device.response(1).await;
    assert_eq!(header(&head, "content-encoding"), Some("gzip"));

    t.device.http(3, "GET", "/api/gzipped", &[], None).await;
    let (head, _) = t.device.response(3).await;
    assert_eq!(header(&head, "content-encoding"), None);

    // Only gzip, even when asked for it.
    t.device
        .http(5, "GET", "/api/hello", &[("Accept-Encoding", "gzip")], None)
        .await;
    let (head, body) = t.device.response(5).await;
    assert_eq!(body, b"hello");
    assert_eq!(header(&head, "content-encoding"), None);
}

#[tokio::test]
async fn every_request_carries_the_tunnels_device() {
    let mut t = start(TunnelConfig::default(), true).await;
    // A header cannot claim another device: only the bridge sets it.
    t.device
        .http(
            1,
            "GET",
            "/api/device",
            &[("X-Codeg-Relay-Device", "7")],
            None,
        )
        .await;
    let (head, body) = t.device.response(1).await;
    assert_eq!(head.status, 200);
    assert_eq!(body, DEVICE.to_string().as_bytes());

    // The WebSocket upgrade carries it too.
    t.device.open_events(3).await;
    t.device
        .send(Frame::data(3, Flags::FIN, b"whoami".to_vec()))
        .await;
    let answer = t.device.frame().await;
    assert_eq!((answer.op, answer.stream), (Op::Data, 3));
    assert_eq!(answer.payload, DEVICE.to_string().as_bytes());
}

#[tokio::test]
async fn a_request_body_in_several_frames_is_credited_as_read() {
    let mut t = start(TunnelConfig::default(), true).await;
    let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();
    t.device
        .http(
            1,
            "POST",
            "/api/echo",
            &[("Content-Type", "application/octet-stream")],
            Some(&payload),
        )
        .await;
    let (head, body) = t.device.response(1).await;
    assert_eq!(head.status, 200);
    assert_eq!(body, payload);
    t.device.wait_credits(1, payload.len() as u64).await;
}

#[tokio::test]
async fn a_content_length_that_does_not_match_is_refused() {
    let mut t = start(TunnelConfig::default(), true).await;
    // No body announced, yet a length.
    t.device
        .http(1, "GET", "/api/hello", &[("Content-Length", "5")], None)
        .await;
    let head = t.device.frame().await;
    assert!(head.flags.is_fin());
    assert_eq!(head.parse_json::<RespOpen>().unwrap().status, 400);
}

#[tokio::test]
async fn a_location_on_the_host_becomes_relative() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(1, "GET", "/api/redirect", &[], None).await;
    let (head, _) = t.device.response(1).await;
    assert_eq!(head.status, 302);
    assert_eq!(header(&head, "location"), Some("/next?x=1#top"));

    t.device
        .http(3, "GET", "/api/redirect-away", &[], None)
        .await;
    let (head, _) = t.device.response(3).await;
    assert_eq!(
        header(&head, "location"),
        Some("https://example.com/elsewhere")
    );
}

#[test]
fn relative_location_rules() {
    use super::http::relative_location;
    assert_eq!(relative_location("/a?b"), "/a?b");
    assert_eq!(relative_location("next"), "next");
    assert_eq!(relative_location("http://relay.invalid"), "/");
    assert_eq!(relative_location("HTTPS://Relay.Invalid:8443/x"), "/x");
    assert_eq!(relative_location("//relay.invalid/y?z=1"), "/y?z=1");
    // Never a scheme-relative path out of a host-relative one.
    assert_eq!(
        relative_location("http://relay.invalid//evil.example/x"),
        "/evil.example/x"
    );
    assert_eq!(
        relative_location("https://example.com/x"),
        "https://example.com/x"
    );
}

#[tokio::test]
async fn an_upgrade_through_http_open_is_refused() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device
        .http(
            1,
            "GET",
            "/ws/events",
            &[("Upgrade", "websocket"), ("Connection", "Upgrade")],
            None,
        )
        .await;
    let head = t.device.frame().await;
    assert_eq!((head.op, head.stream), (Op::RespOpen, 1));
    assert!(head.flags.is_fin());
    assert_eq!(head.parse_json::<RespOpen>().unwrap().status, 400);
}

// ---------------------------------------------------------------- flow control

#[tokio::test]
async fn the_stream_window_holds_data_back_until_credited() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(1, "GET", "/api/big", &[], None).await;
    let head = t.device.frame().await;
    assert_eq!(head.op, Op::RespOpen);
    let window = STREAM_WINDOW as usize;
    let mut received = Vec::new();
    // Without credit the Host sends what fits the stream window …
    while received.len() <= window - DATA_CHUNK {
        let frame = t.device.frame().await;
        assert_eq!((frame.op, frame.stream), (Op::Data, 1));
        received.extend_from_slice(&frame.payload);
    }
    assert!(received.len() <= window, "{} bytes", received.len());
    // … and then nothing.
    let more = tokio::time::timeout(Duration::from_millis(300), t.device.event()).await;
    assert!(more.is_err(), "the Host sent beyond the window");

    t.device.send(Frame::credit(1, received.len() as u32)).await;
    loop {
        let frame = t.device.frame().await;
        assert_eq!((frame.op, frame.stream), (Op::Data, 1));
        received.extend_from_slice(&frame.payload);
        if !frame.payload.is_empty() {
            t.device
                .send(Frame::credit(1, frame.payload.len() as u32))
                .await;
        }
        if frame.flags.is_fin() {
            break;
        }
    }
    let expected: Vec<u8> = (0..BIG).map(|i| (i % 251) as u8).collect();
    assert_eq!(received, expected);
}

#[tokio::test]
async fn a_sender_stalled_without_credit_closes_the_tunnel() {
    let config = TunnelConfig {
        credit_stall: Duration::from_millis(300),
        ..TunnelConfig::default()
    };
    let mut t = start(config, true).await;
    t.device.http(1, "GET", "/api/big", &[], None).await;
    assert_eq!(t.device.close_code().await, 4408);
    let closed = t.tunnel.closed().await;
    assert_eq!((closed.code, closed.remote), (4408, false));
}

#[tokio::test]
async fn a_device_reset_abandons_the_stream_only() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(1, "GET", "/api/big", &[], None).await;
    let head = t.device.frame().await;
    assert_eq!(head.op, Op::RespOpen);
    t.device.reset(1).await;
    t.device.http(3, "GET", "/api/hello", &[], None).await;
    let (head, body) = t.device.response(3).await;
    assert_eq!(head.status, 200);
    assert_eq!(body, b"hello");
    // A late RESET or CREDIT for the released stream is no error.
    t.device.send(Frame::reset(1)).await;
    t.device.send(Frame::credit(1, 10)).await;
    t.device.http(5, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.response(5).await.0.status, 200);
}

#[tokio::test]
async fn a_socket_that_takes_nothing_closes_the_tunnel() {
    let config = TunnelConfig {
        write_timeout: Duration::from_millis(300),
        ..TunnelConfig::default()
    };
    let mut t = start_with_buffer(config, true, 4096).await;
    t.device.http(1, "GET", "/api/big", &[], None).await;
    // The Device never reads: the Host's writes back up and time out (the
    // close frame cannot go out either, so this waits out the close flush).
    let closed = tokio::time::timeout(WAIT, t.tunnel.closed())
        .await
        .expect("the tunnel stayed open");
    assert_eq!((closed.code, closed.remote), (4408, false));
}

#[tokio::test]
async fn streams_over_the_limit_are_refused_and_the_tunnel_goes_on() {
    let config = TunnelConfig {
        max_streams: 2,
        ..TunnelConfig::default()
    };
    let mut t = start(config, true).await;
    // Two responses held open by their windows, never credited.
    t.device.dropped.extend([1, 3]);
    t.device.http(1, "GET", "/api/big", &[], None).await;
    t.device.http(3, "GET", "/api/big", &[], None).await;

    // HTTP over the limit is reset; its request DATA is still credited.
    t.device
        .http(5, "POST", "/api/echo", &[], Some(&b"abc"[..]))
        .await;
    let reset = t.device.frame().await;
    assert_eq!((reset.op, reset.stream), (Op::Reset, 5));
    t.device.wait_credits(5, 3).await;

    // A WebSocket over the limit is rejected with 503.
    let answer = t.device.open_ws(7, "/ws/events", &["codeg-events"]).await;
    assert_eq!(answer.op, Op::WsReject);
    assert_eq!(answer.parse_json::<WsReject>().unwrap().status, 503);

    // A released stream frees its place.
    t.device.reset(1).await;
    t.device.http(9, "GET", "/api/hello", &[], None).await;
    let (head, body) = t.device.response(9).await;
    assert_eq!(head.status, 200);
    assert_eq!(body, b"hello");
}

fn bare_state(consumed: mpsc::UnboundedSender<Consumed>) -> State {
    State::new(
        consumed,
        MAX_WS_MESSAGE,
        MAX_TUNNEL_REASSEMBLY,
        std::sync::Arc::new(SharedBudget::new(MAX_TUNNEL_REASSEMBLY)),
        16,
    )
}

fn http_kind() -> StreamKind {
    StreamKind::Http(HttpIn { body: None })
}

#[test]
fn progress_on_another_stream_does_not_hide_a_stall() {
    let limit = Duration::from_secs(30);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = bare_state(tx);
    assert!(state
        .open_stream(1, http_kind(), CancellationToken::new(), true)
        .unwrap());
    // Four 60 000-byte frames fit the stream window, the fifth does not.
    for _ in 0..5 {
        assert!(state.push(1, Frame::data(1, Flags::NONE, vec![0; 60_000]), None, false));
    }
    let t0 = Instant::now();
    for _ in 0..4 {
        assert!(matches!(state.pick(t0, limit), Pick::Send(frame) if frame.stream == 1));
    }
    assert!(matches!(
        state.pick(t0, limit),
        Pick::Wait(Some(deadline)) if deadline == t0 + limit
    ));

    // Another stream keeps sending; stream 1's stall goes on regardless.
    assert!(state
        .open_stream(3, http_kind(), CancellationToken::new(), true)
        .unwrap());
    for _ in 0..2 {
        assert!(state.push(3, Frame::data(3, Flags::NONE, vec![0; 10]), None, false));
    }
    assert!(matches!(
        state.pick(t0 + limit / 2, limit),
        Pick::Send(frame) if frame.stream == 3
    ));
    // Stream 3 could still send, but stream 1 has waited the whole limit.
    assert!(matches!(state.pick(t0 + limit, limit), Pick::Stalled));
}

#[test]
fn frames_ahead_of_data_do_not_hide_a_stall() {
    let limit = Duration::from_secs(30);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = bare_state(tx);
    assert!(state
        .open_stream(1, http_kind(), CancellationToken::new(), true)
        .unwrap());
    for _ in 0..5 {
        assert!(state.push(1, Frame::data(1, Flags::NONE, vec![0; 60_000]), None, false));
    }
    let t0 = Instant::now();
    for _ in 0..4 {
        assert!(matches!(state.pick(t0, limit), Pick::Send(frame) if frame.stream == 1));
    }
    assert!(matches!(state.pick(t0, limit), Pick::Wait(Some(_))));
    // A steady supply of PONGs ahead of DATA.
    state.push_priority(Frame::pong([0; 8]));
    assert!(matches!(state.pick(t0 + limit / 2, limit), Pick::Send(frame) if frame.op == Op::Pong));
    state.push_priority(Frame::pong([0; 8]));
    assert!(matches!(state.pick(t0 + limit, limit), Pick::Stalled));
}

#[test]
fn a_stall_that_begins_behind_frames_ahead_of_data_is_timed() {
    let limit = Duration::from_secs(30);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = bare_state(tx);
    assert!(state
        .open_stream(1, http_kind(), CancellationToken::new(), true)
        .unwrap());
    for _ in 0..5 {
        assert!(state.push(1, Frame::data(1, Flags::NONE, vec![0; 60_000]), None, false));
    }
    let t0 = Instant::now();
    for _ in 0..4 {
        assert!(matches!(state.pick(t0, limit), Pick::Send(frame) if frame.stream == 1));
    }
    // The fifth frame is blocked, but a PONG is always waiting ahead of it:
    // the writer never gets as far as the streams.
    for step in 0..2 {
        state.push_priority(Frame::pong([0; 8]));
        assert!(matches!(
            state.pick(t0 + limit / 2 * step, limit),
            Pick::Send(frame) if frame.op == Op::Pong
        ));
    }
    state.push_priority(Frame::pong([0; 8]));
    assert!(matches!(state.pick(t0 + limit, limit), Pick::Stalled));
}

#[test]
fn refusals_piling_up_end_the_tunnel() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = bare_state(tx);
    let mut id = 1;
    for _ in 0..16 {
        assert!(state
            .open_stream(id, http_kind(), CancellationToken::new(), true)
            .unwrap());
        id += 2;
    }
    // Refused while the writer has not sent the earlier refusals yet.
    for _ in 0..16 {
        assert!(!state
            .open_stream(id, http_kind(), CancellationToken::new(), true)
            .unwrap());
        id += 2;
    }
    let fail = state
        .open_stream(id, http_kind(), CancellationToken::new(), true)
        .expect_err("a backlog as long as the limit ends the tunnel");
    assert_eq!(fail.code, 4400);
}

#[test]
fn credit_owed_by_a_released_stream_survives_many_resets() {
    let limit = Duration::from_secs(30);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = bare_state(tx);
    assert!(state
        .open_stream(1, http_kind(), CancellationToken::new(), true)
        .unwrap());
    assert!(state.push(1, Frame::data(1, Flags::FIN, vec![0; 100]), None, true));
    assert!(matches!(
        state.pick(Instant::now(), limit),
        Pick::Send(frame) if frame.stream == 1
    ));
    // Both directions are done: the stream is released, 100 bytes owed.
    assert_eq!(state.conn_window(), CONN_WINDOW - 100);
    for id in (3..20_000u32).step_by(2) {
        assert!(state
            .open_stream(id, http_kind(), CancellationToken::new(), true)
            .unwrap());
        assert!(state.reset_stream(id));
    }
    state.on_credit(1, 100).unwrap();
    assert_eq!(state.conn_window(), CONN_WINDOW);
}

// ---------------------------------------------------------------- WebSocket

#[tokio::test]
async fn websocket_messages_echo_and_close_both_ways() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.open_events(1).await;

    t.device
        .send(Frame::data(1, Flags::FIN, b"hi".to_vec()))
        .await;
    let echo = t.device.frame().await;
    assert_eq!(
        (echo.op, echo.stream, echo.flags),
        (Op::Data, 1, Flags::FIN)
    );
    assert_eq!(echo.payload, b"hi");

    t.device
        .send(Frame::data(1, Flags::BINARY, vec![1, 2, 3]))
        .await;
    t.device
        .send(Frame::data(1, Flags::BINARY | Flags::FIN, vec![4, 5]))
        .await;
    let echo = t.device.frame().await;
    assert_eq!(echo.flags, Flags::BINARY | Flags::FIN);
    assert_eq!(echo.payload, [1, 2, 3, 4, 5]);
    t.device.wait_credits(1, 7).await;

    // The route closes: its code and reason reach the Device.
    t.device
        .send(Frame::data(1, Flags::FIN, b"close-me".to_vec()))
        .await;
    let close = t.device.frame().await;
    assert_eq!((close.op, close.stream), (Op::WsClose, 1));
    assert_eq!(
        close.parse_json::<WsClose>().unwrap(),
        WsClose {
            code: 4001,
            reason: "bye".to_owned()
        }
    );
    let answer = WsClose {
        code: 4001,
        reason: "bye".to_owned(),
    };
    t.device
        .send(Frame::json(Op::WsClose, Flags::NONE, 1, &answer).unwrap())
        .await;

    // The tunnel goes on; the closed stream is gone for good.
    t.device.http(3, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.response(3).await.0.status, 200);
    t.device
        .send(Frame::data(1, Flags::FIN, b"late".to_vec()))
        .await;
    assert_eq!(t.device.close_code().await, 4400);
}

#[tokio::test]
async fn a_device_close_is_answered_by_the_route() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.open_events(1).await;
    let close = WsClose {
        code: 1000,
        reason: "done".to_owned(),
    };
    t.device
        .send(Frame::json(Op::WsClose, Flags::NONE, 1, &close).unwrap())
        .await;
    let answer = t.device.frame().await;
    assert_eq!((answer.op, answer.stream), (Op::WsClose, 1));
    assert_eq!(answer.parse_json::<WsClose>().unwrap().code, 1000);
}

#[tokio::test]
async fn websocket_paths_outside_the_list_are_rejected() {
    let mut t = start(TunnelConfig::default(), true).await;
    for (id, path) in [(1, "/ws/other"), (3, "/api/hello")] {
        let answer = t.device.open_ws(id, path, &[]).await;
        assert_eq!(answer.op, Op::WsReject);
        assert_eq!(answer.parse_json::<WsReject>().unwrap().status, 404);
    }
    // Without a subprotocol the upgrade still works, with none chosen.
    let answer = t.device.open_ws(5, "/ws/events", &[]).await;
    assert_eq!(answer.op, Op::WsAccept);
    assert_eq!(answer.parse_json::<WsAccept>().unwrap().protocol, None);
}

#[tokio::test]
async fn a_websocket_message_over_the_limit_closes_the_tunnel() {
    let config = TunnelConfig {
        max_ws_message: 100_000,
        ..TunnelConfig::default()
    };
    let mut t = start(config, true).await;
    t.device.open_events(1).await;
    t.device
        .send(Frame::data(1, Flags::BINARY, vec![0; 60_000]))
        .await;
    t.device
        .send(Frame::data(1, Flags::BINARY, vec![0; 60_000]))
        .await;
    assert_eq!(t.device.close_code().await, 4413);
}

#[tokio::test]
async fn partial_messages_over_the_tunnel_budget_close_the_tunnel() {
    let config = TunnelConfig {
        max_reassembly: 100_000,
        ..TunnelConfig::default()
    };
    let mut t = start(config, true).await;
    t.device.open_events(1).await;
    t.device.open_events(3).await;
    t.device
        .send(Frame::data(1, Flags::BINARY, vec![0; 60_000]))
        .await;
    t.device
        .send(Frame::data(3, Flags::BINARY, vec![0; 60_000]))
        .await;
    assert_eq!(t.device.close_code().await, 4413);
}

#[tokio::test]
async fn the_tunnels_together_stay_within_the_shared_budget() {
    let shared = std::sync::Arc::new(SharedBudget::new(100_000));
    let config = TunnelConfig {
        shared_reassembly: shared.clone(),
        ..TunnelConfig::default()
    };
    let mut first = start(config.clone(), true).await;
    let mut second = start(config, true).await;
    first.device.open_events(1).await;
    second.device.open_events(1).await;
    first
        .device
        .send(Frame::data(1, Flags::BINARY, vec![0; 60_000]))
        .await;
    // The first tunnel holds its partial message …
    let deadline = Instant::now() + WAIT;
    while shared.used() < 60_000 {
        assert!(Instant::now() < deadline, "the first partial was not held");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // … so the second one, within its own limit, finds the budget used up.
    second
        .device
        .send(Frame::data(1, Flags::BINARY, vec![0; 60_000]))
        .await;
    assert_eq!(second.device.close_code().await, 4413);
    // The first goes on, and gives everything back when it ends.
    first.device.http(3, "GET", "/api/hello", &[], None).await;
    assert_eq!(first.device.response(3).await.0.status, 200);
    first.tunnel.close(1000, "done");
    first.tunnel.closed().await;
    assert_eq!(shared.used(), 0);
}

#[tokio::test]
async fn a_tunnel_is_proven_by_the_first_frame_that_decrypts() {
    let mut t = start(TunnelConfig::default(), true).await;
    assert!(!t.tunnel.proven());
    t.device.send(Frame::ping(1u64.to_be_bytes())).await;
    assert!(tokio::time::timeout(WAIT, t.tunnel.wait_proven())
        .await
        .unwrap());
    assert!(t.tunnel.proven());
}

#[tokio::test]
async fn a_tunnel_that_ends_unproven_says_so() {
    let mut t = start(TunnelConfig::default(), true).await;
    // Garbage that does not decrypt: the tunnel closes, never proven.
    t.device
        .ws
        .send(Message::Binary(vec![0u8; 64].into()))
        .await
        .unwrap();
    assert!(!tokio::time::timeout(WAIT, t.tunnel.wait_proven())
        .await
        .unwrap());
    assert!(!t.tunnel.proven());
}

// ---------------------------------------------------------------- transport

#[tokio::test]
async fn rekey_in_both_directions_mid_stream() {
    let config = TunnelConfig {
        rekey_after_bytes: 8 * 1024,
        ..TunnelConfig::default()
    };
    let mut t = start(config, true).await;
    let payload: Vec<u8> = (0..150_000u32).map(|i| (i % 241) as u8).collect();
    let open = HttpOpen {
        method: "POST".to_owned(),
        path: "/api/echo".to_owned(),
        query: String::new(),
        headers: Vec::new(),
    };
    t.device
        .send(Frame::json(Op::HttpOpen, Flags::NONE, 1, &open).unwrap())
        .await;
    let chunks: Vec<&[u8]> = payload.chunks(50_000).collect();
    for (index, chunk) in chunks.iter().enumerate() {
        if index > 0 {
            // The Host must switch its receiving key exactly here.
            t.device.rekey().await;
        }
        let flags = if index + 1 == chunks.len() {
            Flags::FIN
        } else {
            Flags::NONE
        };
        t.device.send(Frame::data(1, flags, chunk.to_vec())).await;
    }
    let (head, body) = t.device.response(1).await;
    assert_eq!(head.status, 200);
    assert_eq!(body, payload);
    assert!(
        t.device.rekeys >= 2,
        "the Host rekeyed {} times",
        t.device.rekeys
    );
}

#[tokio::test]
async fn a_stream_before_ready_closes_with_4400() {
    let mut t = start(TunnelConfig::default(), false).await;
    t.device.http(1, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.close_code().await, 4400);
    let closed = t.tunnel.closed().await;
    assert_eq!((closed.code, closed.remote), (4400, false));
    assert!(t.tunnel.is_closed());
}

#[tokio::test]
async fn ctrl_flows_both_ways_before_ready() {
    let mut t = start(TunnelConfig::default(), false).await;
    let bye = Ctrl::Bye {
        reason: "update_shell".to_owned(),
    };
    t.device.send(Frame::ctrl(&bye).unwrap()).await;
    let forwarded = tokio::time::timeout(WAIT, t.ctrl.recv()).await.unwrap();
    assert_eq!(forwarded, Some(bye));

    t.tunnel.send_ctrl(Ctrl::PairPending);
    let frame = t.device.frame().await;
    assert_eq!(frame.parse_ctrl().unwrap(), Ctrl::PairPending);
}

#[tokio::test]
async fn host_only_ctrl_from_the_device_closes_with_4400() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device
        .send(Frame::ctrl(&Ctrl::PairPending).unwrap())
        .await;
    assert_eq!(t.device.close_code().await, 4400);
}

#[tokio::test]
async fn stream_ids_must_be_odd_and_increasing() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(3, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.response(3).await.0.status, 200);
    t.device.http(1, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.close_code().await, 4400);

    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(2, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.close_code().await, 4400);
}

#[tokio::test]
async fn silence_closes_the_tunnel_and_pongs_keep_it_open() {
    let config = TunnelConfig {
        ping_interval: Duration::from_millis(100),
        idle_timeout: Duration::from_millis(400),
        ..TunnelConfig::default()
    };
    let mut t = start(config.clone(), true).await;
    // Answering pings keeps it alive well past the idle timeout.
    let quiet = tokio::time::timeout(Duration::from_millis(1_000), t.device.event()).await;
    assert!(quiet.is_err());
    assert!(!t.tunnel.is_closed());
    assert!(t.device.pings >= 2);

    let mut t = start(config, true).await;
    t.device.answer_pings = false;
    assert_eq!(t.device.close_code().await, 4408);
    assert!(t.device.pings >= 1);
    assert_eq!(t.tunnel.closed().await.code, 4408);
}

#[tokio::test]
async fn every_ping_is_answered_at_once() {
    // Before ready too.
    let mut t = start(TunnelConfig::default(), false).await;
    for n in 0..3u64 {
        t.device.send(Frame::ping(n.to_be_bytes())).await;
        let pong = t.device.frame().await;
        assert_eq!(pong.op, Op::Pong);
        assert_eq!(pong.ping_data().unwrap(), n.to_be_bytes());
    }

    // Ahead of response data waiting for the window.
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.http(1, "GET", "/api/big", &[], None).await;
    let head = t.device.frame().await;
    assert_eq!(head.op, Op::RespOpen);
    let mut received = 0;
    while received <= STREAM_WINDOW as usize - DATA_CHUNK {
        let frame = t.device.frame().await;
        assert_eq!((frame.op, frame.stream), (Op::Data, 1));
        received += frame.payload.len();
    }
    t.device.send(Frame::ping(7u64.to_be_bytes())).await;
    let pong = tokio::time::timeout(Duration::from_secs(1), t.device.frame())
        .await
        .expect("the PONG came at once");
    assert_eq!(pong.op, Op::Pong);
    assert_eq!(pong.ping_data().unwrap(), 7u64.to_be_bytes());
}

#[tokio::test]
async fn presence_before_ready_closes_with_4400() {
    let mut t = start(TunnelConfig::default(), false).await;
    t.device
        .send(Frame::ctrl(&Ctrl::Presence { visible: true }).unwrap())
        .await;
    assert_eq!(t.device.close_code().await, 4400);
    assert!(!t.tunnel.visible());
}

#[tokio::test]
async fn presence_after_ready_is_tracked() {
    let mut t = start(TunnelConfig::default(), true).await;
    assert!(!t.tunnel.visible());
    for visible in [true, false, true] {
        let presence = Ctrl::Presence { visible };
        t.device.send(Frame::ctrl(&presence).unwrap()).await;
        let forwarded = tokio::time::timeout(WAIT, t.ctrl.recv()).await.unwrap();
        assert_eq!(forwarded, Some(presence));
        assert_eq!(t.tunnel.visible(), visible);
    }
    // The tunnel goes on.
    t.device.http(1, "GET", "/api/hello", &[], None).await;
    assert_eq!(t.device.response(1).await.0.status, 200);
}

#[tokio::test]
async fn a_shutdown_closes_without_bye() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.tunnel.close(1001, "shutdown");
    match t.device.event().await {
        Event::Closed(code) => assert_eq!(code, 1001),
        Event::Frame(frame) => panic!("{:?} came before the close", frame.op),
    }
}

#[tokio::test]
async fn close_sends_bye_then_the_code() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.tunnel.close(1000, "revoked");
    let frame = t.device.frame().await;
    assert_eq!(
        frame.parse_ctrl().unwrap(),
        Ctrl::Bye {
            reason: "revoked".to_owned()
        }
    );
    assert_eq!(t.device.close_code().await, 1000);
    let closed = t.tunnel.closed().await;
    assert_eq!((closed.code, closed.remote), (1000, false));
    // The CTRL receiver ends with the tunnel.
    assert_eq!(
        tokio::time::timeout(WAIT, t.ctrl.recv()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn closing_never_drops_a_sealed_message() {
    // Closing races the send. Whichever wins, the socket took the message
    // or it comes back to go out with the last words: dropped, it would
    // leave everything sealed after it (the `bye`) unreadable.
    let cancel = CancellationToken::new();
    cancel.cancel();
    for _ in 0..64 {
        let mut sink: Vec<Message> = Vec::new();
        let message = vec![7u8; 16];
        match send_or_cancel(&cancel, WAIT, &mut sink, message.clone()).await {
            Sent::Closing(Some(held)) => {
                assert!(sink.is_empty());
                assert_eq!(held, message);
            }
            Sent::Yes | Sent::Closing(None) => {
                assert_eq!(sink, vec![Message::Binary(message.into())]);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_close_while_a_send_waits_still_delivers_it_and_the_bye() {
    // A socket that holds little: the Host's writer waits on it mid-body.
    let mut t = start_with_buffer(TunnelConfig::default(), true, 4096).await;
    t.device.http(1, "GET", "/api/big", &[], None).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    t.tunnel.close(1000, "revoked");
    // Every frame still decrypts (the one the writer had sealed went out
    // first), and the bye comes before the close.
    let mut bye = false;
    loop {
        match t.device.event().await {
            Event::Frame(frame) if frame.op == Op::Ctrl => {
                assert_eq!(
                    frame.parse_ctrl().unwrap(),
                    Ctrl::Bye {
                        reason: "revoked".to_owned()
                    }
                );
                bye = true;
            }
            Event::Frame(frame) => assert_eq!(frame.stream, 1, "{:?}", frame.op),
            Event::Closed(code) => {
                assert_eq!(code, 1000);
                break;
            }
        }
    }
    assert!(bye, "the bye went missing");
}

#[tokio::test]
async fn a_closed_tunnel_keeps_its_socket_until_the_close_is_answered() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.tunnel.close(1000, "revoked");
    // Reported at once, not after the other side's answer.
    tokio::time::timeout(WAIT, t.tunnel.closed()).await.unwrap();
    // What the Device had under way still finds the socket open. Dropped
    // there, a TCP socket is reset and takes the bye down with it.
    for _ in 0..3 {
        t.device.send(Frame::pong([0u8; 8])).await;
        tokio::task::yield_now().await;
    }
    let frame = t.device.frame().await;
    assert_eq!(
        frame.parse_ctrl().unwrap(),
        Ctrl::Bye {
            reason: "revoked".to_owned()
        }
    );
    assert_eq!(t.device.close_code().await, 1000);
    // Reading on answers the close, and the Host lets go.
    let end = tokio::time::timeout(WAIT, t.device.ws.next())
        .await
        .unwrap();
    assert!(!matches!(end, Some(Ok(_))), "{end:?}");
}

#[tokio::test]
async fn the_device_closing_ends_the_tunnel() {
    let mut t = start(TunnelConfig::default(), true).await;
    t.device.open_events(1).await;
    t.device.ws.close(None).await.unwrap();
    let closed = tokio::time::timeout(WAIT, t.tunnel.closed()).await.unwrap();
    assert!(closed.remote);
}

#[tokio::test]
async fn dropping_the_handle_closes_the_tunnel() {
    let Harness {
        tunnel, mut device, ..
    } = start(TunnelConfig::default(), true).await;
    drop(tunnel);
    assert_eq!(device.close_code().await, 1001);
}
