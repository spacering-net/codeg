//! A scripted relay for the link tests: `GET /v1`, the control login of
//! protocol §3.1 (checking the proof of possession against its own origin),
//! then whatever the test sends; data connections report their ticket.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use codeg_relay_proto::{
    b64u_decode, b64u_decode_array, b64u_encode, host_id_from_pk, verify_pop, Credential,
    DataTicket, HostToRelay, Limits, RelayToHost,
};
use rand::RngCore;
use tokio::sync::mpsc;

/// What the relay saw, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Seen {
    /// A login reached `auth` (whether or not it was accepted).
    Login(Credential),
    /// A control frame after `ready` (pings are answered, not reported).
    Frame(HostToRelay),
    Data {
        conn_id: String,
        ticket: String,
    },
    /// A control connection ended.
    Closed,
}

pub(super) enum Auth {
    AccessKey(String),
    /// Any SRN token is accepted.
    Srn,
}

enum Out {
    Text(String),
    Close(u16),
}

struct Shared {
    origin: String,
    auth: Auth,
    v1: Mutex<(u16, String)>,
    expires_at: Mutex<Option<i64>>,
    seen: mpsc::UnboundedSender<Seen>,
    current: Mutex<Option<mpsc::UnboundedSender<Out>>>,
    logins: AtomicUsize,
    /// The `cont` of every login that reached `auth`, in order.
    conts: Mutex<Vec<Option<String>>>,
    /// Refuses new control connections like a draining relay.
    draining: AtomicBool,
}

pub(super) struct FakeRelay {
    /// `http://127.0.0.1:<port>`.
    pub origin: String,
    shared: Arc<Shared>,
    seen: mpsc::UnboundedReceiver<Seen>,
    server: tokio::task::JoinHandle<()>,
}

pub(super) fn v1_body(protocol: u32, features: &[&str], auth: &str) -> String {
    serde_json::json!({
        "protocol": protocol,
        "features": features,
        "auth": auth,
        "version": "0.1.0-test",
    })
    .to_string()
}

impl FakeRelay {
    pub async fn start(auth: Auth) -> FakeRelay {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let body = match auth {
            Auth::AccessKey(_) => v1_body(1, &["access-key", "shell", "drain"], "access-key"),
            Auth::Srn => v1_body(1, &["srn-token", "shell", "drain"], "srn"),
        };
        let (seen_tx, seen_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            origin: origin.clone(),
            auth,
            v1: Mutex::new((200, body)),
            expires_at: Mutex::new(None),
            seen: seen_tx,
            current: Mutex::new(None),
            logins: AtomicUsize::new(0),
            conts: Mutex::new(Vec::new()),
            draining: AtomicBool::new(false),
        });
        let app = Router::new()
            .route("/v1", get(v1))
            .route("/v1/host", get(control))
            .route("/v1/host/data/{conn_id}", get(data))
            .with_state(shared.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        FakeRelay {
            origin,
            shared,
            seen: seen_rx,
            server,
        }
    }

    /// Logins that reached `auth`.
    pub fn logins(&self) -> usize {
        self.shared.logins.load(Ordering::SeqCst)
    }

    /// The continuation keys the logins that reached `auth` carried.
    pub fn conts(&self) -> Vec<Option<String>> {
        self.shared.conts.lock().unwrap().clone()
    }

    pub fn set_v1(&self, status: u16, body: &str) {
        *self.shared.v1.lock().unwrap() = (status, body.to_string());
    }

    /// Refuse the next control connections as a draining relay does: an
    /// `error` frame and a draining close before any challenge.
    pub fn set_draining(&self, draining: bool) {
        self.shared.draining.store(draining, Ordering::SeqCst);
    }

    /// `ready.expiresAt` of the next logins.
    pub fn set_expires_at(&self, expires_at: Option<i64>) {
        *self.shared.expires_at.lock().unwrap() = expires_at;
    }

    /// Sends a frame on the current control connection.
    pub fn send(&self, frame: &RelayToHost) {
        self.send_raw(serde_json::to_string(frame).unwrap());
    }

    pub fn send_raw(&self, text: String) {
        let current = self.shared.current.lock().unwrap().clone();
        current
            .expect("a control connection")
            .send(Out::Text(text))
            .unwrap();
    }

    /// Closes the current control connection with `code`.
    pub fn close(&self, code: u16) {
        let current = self.shared.current.lock().unwrap().clone();
        current
            .expect("a control connection")
            .send(Out::Close(code))
            .unwrap();
    }

    pub async fn next_seen(&mut self) -> Seen {
        tokio::time::timeout(Duration::from_secs(10), self.seen.recv())
            .await
            .expect("the relay saw something in time")
            .expect("the relay is running")
    }

    /// The next thing seen that `wanted` accepts; others are skipped.
    pub async fn wait_seen(&mut self, wanted: impl Fn(&Seen) -> bool) -> Seen {
        loop {
            let seen = self.next_seen().await;
            if wanted(&seen) {
                return seen;
            }
        }
    }

    /// The next control frame after `ready`, skipping logins and closes.
    pub async fn next_frame(&mut self) -> HostToRelay {
        match self.wait_seen(|seen| matches!(seen, Seen::Frame(_))).await {
            Seen::Frame(frame) => frame,
            _ => unreachable!(),
        }
    }
}

impl Drop for FakeRelay {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn v1(State(shared): State<Arc<Shared>>) -> Response {
    let (status, body) = shared.v1.lock().unwrap().clone();
    (
        StatusCode::from_u16(status).unwrap(),
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

async fn control(State(shared): State<Arc<Shared>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| control_session(shared, socket))
}

async fn data(
    State(shared): State<Arc<Shared>>,
    Path(conn_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        if let Some(Ok(Message::Text(text))) = socket.recv().await {
            if let Ok(ticket) = serde_json::from_str::<DataTicket>(text.as_str()) {
                let _ = shared.seen.send(Seen::Data {
                    conn_id,
                    ticket: ticket.ticket,
                });
            }
        }
    })
}

async fn recv_frame(socket: &mut WebSocket) -> Option<HostToRelay> {
    loop {
        match socket.recv().await? {
            Ok(Message::Text(text)) => return serde_json::from_str(text.as_str()).ok(),
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            _ => return None,
        }
    }
}

async fn send_frame(socket: &mut WebSocket, frame: &RelayToHost) {
    let text = serde_json::to_string(frame).unwrap();
    let _ = socket.send(Message::Text(text.into())).await;
}

async fn reject(socket: &mut WebSocket, code: &str) {
    send_frame(
        socket,
        &RelayToHost::Error {
            code: code.to_string(),
            message: String::new(),
        },
    )
    .await;
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: codeg_relay_proto::close::BAD_CREDENTIAL,
            reason: "".into(),
        })))
        .await;
}

async fn control_session(shared: Arc<Shared>, mut socket: WebSocket) {
    if shared.draining.load(Ordering::SeqCst) {
        send_frame(
            &mut socket,
            &RelayToHost::Error {
                code: codeg_relay_proto::code::DRAINING.to_string(),
                message: "the relay is shutting down".to_string(),
            },
        )
        .await;
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: codeg_relay_proto::close::DRAINING,
                reason: "".into(),
            })))
            .await;
        // Until the Host answers the close, as the relay does.
        while let Some(Ok(message)) = socket.recv().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
        return;
    }
    let Some(HostToRelay::Hello { host_pk, .. }) = recv_frame(&mut socket).await else {
        return;
    };
    let Ok(pk) = b64u_decode_array::<32>(&host_pk) else {
        return;
    };
    let mut nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    send_frame(
        &mut socket,
        &RelayToHost::Challenge {
            nonce: b64u_encode(nonce),
        },
    )
    .await;
    let Some(HostToRelay::Auth { sig, cred, cont }) = recv_frame(&mut socket).await else {
        return;
    };
    shared.conts.lock().unwrap().push(cont);
    shared.logins.fetch_add(1, Ordering::SeqCst);
    let signed = b64u_decode(&sig).is_ok_and(|sig| verify_pop(&pk, &shared.origin, &nonce, &sig));
    let accepted = match (&shared.auth, &cred) {
        (Auth::AccessKey(expected), Credential::AccessKey { key }) => key == expected,
        (Auth::Srn, Credential::Srn { .. }) => true,
        _ => false,
    };
    let presented_token = matches!(cred, Credential::Srn { .. });
    let _ = shared.seen.send(Seen::Login(cred));
    if !signed {
        reject(&mut socket, "bad_signature").await;
        return;
    }
    if !accepted {
        let code = if presented_token {
            "bad_token"
        } else {
            "bad_key"
        };
        reject(&mut socket, code).await;
        return;
    }

    // Reachable by the test before the Host hears `ready`.
    let (out_tx, mut out_rx) = mpsc::unbounded_channel();
    *shared.current.lock().unwrap() = Some(out_tx);
    let expires_at = *shared.expires_at.lock().unwrap();
    send_frame(
        &mut socket,
        &RelayToHost::Ready {
            host_id: host_id_from_pk(&pk),
            limits: Limits::ACCESS_KEY_DEFAULT,
            features: vec!["shell".into(), "drain".into()],
            expires_at,
        },
    )
    .await;

    loop {
        tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<HostToRelay>(text.as_str()) {
                        Ok(HostToRelay::Ping { n }) => {
                            send_frame(&mut socket, &RelayToHost::Pong { n }).await;
                        }
                        Ok(frame) => {
                            let _ = shared.seen.send(Seen::Frame(frame));
                        }
                        Err(_) => break,
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            out = out_rx.recv() => match out {
                Some(Out::Text(text)) => {
                    let _ = socket.send(Message::Text(text.into())).await;
                }
                Some(Out::Close(code)) => {
                    let _ = socket
                        .send(Message::Close(Some(CloseFrame { code, reason: "".into() })))
                        .await;
                    break;
                }
                None => break,
            },
        }
    }
    let _ = shared.seen.send(Seen::Closed);
}

/// A plain HTTP server answering every request `404`: not a relay.
pub(super) async fn not_found_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = Router::new().fallback(|| async { StatusCode::NOT_FOUND });
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (origin, server)
}

/// An origin nothing listens on.
pub(super) async fn closed_origin() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}
