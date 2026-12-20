//! Test clients for an in-process relay: a Host (control and data
//! connections) and Devices, speaking the relay protocol with
//! tokio-tungstenite.

// Each test module uses a different subset of these helpers.
#![allow(dead_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codeg_relay::{start_local, Config, LocalRelay, Tuning};
use codeg_relay_proto::{
    b64u_encode, normalize_origin, ConnKind, Credential, DeviceEntry, HostIdentity, HostToRelay,
    PairingSecret, RelayToHost,
};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How long a test waits for any single frame.
pub const STEP: Duration = Duration::from_secs(10);

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs() as i64
}

/// Protocol timeouts, shortened where a test would otherwise wait for
/// seconds; per-IP limits off unless a test turns them on (every test
/// client shares 127.0.0.1).
pub fn tuning() -> Tuning {
    Tuning {
        host_first_frame: Duration::from_secs(5),
        device_first_frame: Duration::from_secs(5),
        ticket_ttl: Duration::from_secs(5),
        drain_grace: Duration::from_secs(2),
        preauth_concurrent_per_ip: 0,
        preauth_new_per_minute_per_ip: 0,
        ..Tuning::default()
    }
}

pub fn config() -> Config {
    let mut config = Config::new("http://127.0.0.1:1");
    config.tuning = tuning();
    config
}

pub async fn start(config: Config) -> LocalRelay {
    start_local(config).await.expect("relay starts")
}

pub async fn connect(relay: &LocalRelay, path: &str) -> Ws {
    let (ws, _) = connect_async(relay.ws_url(path))
        .await
        .expect("websocket upgrade");
    ws
}

pub async fn connect_with_headers(
    relay: &LocalRelay,
    path: &str,
    headers: &[(&'static str, &str)],
) -> Ws {
    let mut request = relay.ws_url(path).into_client_request().expect("request");
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(*name, HeaderValue::from_str(value).expect("header value"));
    }
    let (ws, _) = connect_async(request).await.expect("websocket upgrade");
    ws
}

/// A WebSocket the relay refuses before the upgrade: the HTTP status.
pub async fn connect_refused(
    relay: &LocalRelay,
    path: &str,
    headers: &[(&'static str, &str)],
) -> u16 {
    let mut request = relay.ws_url(path).into_client_request().expect("request");
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(*name, HeaderValue::from_str(value).expect("header value"));
    }
    match connect_async(request).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => response.status().as_u16(),
        Err(other) => panic!("expected an HTTP refusal, got {other:?}"),
        Ok(_) => panic!("expected an HTTP refusal of {path}, got an upgrade"),
    }
}

pub async fn send<T: Serialize>(ws: &mut Ws, value: &T) {
    let text = serde_json::to_string(value).expect("json");
    ws.send(Message::text(text)).await.expect("send");
}

pub async fn send_binary(ws: &mut Ws, bytes: Vec<u8>) {
    ws.send(Message::binary(bytes)).await.expect("send binary");
}

/// Next data frame, skipping WebSocket pings/pongs.
async fn next_data(ws: &mut Ws) -> Message {
    loop {
        let message = tokio::time::timeout(STEP, ws.next())
            .await
            .expect("frame in time")
            .expect("socket open")
            .expect("socket ok");
        match message {
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
            other => return other,
        }
    }
}

/// Next JSON text frame.
pub async fn recv_value(ws: &mut Ws) -> serde_json::Value {
    match next_data(ws).await {
        Message::Text(text) => serde_json::from_str(text.as_str()).expect("json frame"),
        other => panic!("expected a text frame, got {other:?}"),
    }
}

/// Next relay control frame, skipping the relay's heartbeat pings.
pub async fn recv_relay(ws: &mut Ws) -> RelayToHost {
    loop {
        let value = recv_value(ws).await;
        let frame: RelayToHost = serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("not a relay frame ({e}): {value}"));
        if !matches!(frame, RelayToHost::Ping { .. }) {
            return frame;
        }
    }
}

pub async fn recv_binary(ws: &mut Ws) -> Vec<u8> {
    match next_data(ws).await {
        Message::Binary(bytes) => bytes.to_vec(),
        other => panic!("expected a binary frame, got {other:?}"),
    }
}

/// Reads until the close frame and returns its code.
pub async fn recv_close(ws: &mut Ws) -> u16 {
    loop {
        match next_data(ws).await {
            Message::Close(Some(CloseFrame { code, .. })) => return u16::from(code),
            Message::Close(None) => return 1005,
            Message::Text(text) if text.as_str().contains("\"t\":\"ping\"") => continue,
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

pub async fn expect_close(ws: &mut Ws, code: u16) {
    assert_eq!(recv_close(ws).await, code);
}

/// The socket ends (close frame with any code, or a dropped connection)
/// within [`STEP`].
pub async fn expect_end(ws: &mut Ws) {
    let ended = tokio::time::timeout(STEP, async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "socket did not end");
}

/// Expects `{"t":"error","code":…}` then a close with `close`.
pub async fn expect_error(ws: &mut Ws, code: &str, close: u16) {
    match recv_relay(ws).await {
        RelayToHost::Error { code: got, .. } => assert_eq!(got, code),
        other => panic!("expected error {code}, got {other:?}"),
    }
    expect_close(ws, close).await;
}

/// Sends `hello`, answers the challenge with a proof for `sign_origin`
/// signed by `signer`, and presents `cred`. Returns the socket right after
/// `auth` was sent.
pub async fn start_login(
    relay: &LocalRelay,
    identity: &HostIdentity,
    signer: &HostIdentity,
    sign_origin: &str,
    cred: Credential,
) -> Ws {
    start_login_cont(relay, identity, signer, sign_origin, cred, None).await
}

/// [`start_login`] with the `auth` frame's continuation key.
pub async fn start_login_cont(
    relay: &LocalRelay,
    identity: &HostIdentity,
    signer: &HostIdentity,
    sign_origin: &str,
    cred: Credential,
    cont: Option<String>,
) -> Ws {
    let login = LoginFrames {
        cred,
        cont,
        caps: Vec::new(),
    };
    start_login_with(relay, identity, signer, sign_origin, login).await
}

/// What a Host puts in its `hello` and `auth` besides the proof.
pub struct LoginFrames {
    pub cred: Credential,
    pub cont: Option<String>,
    pub caps: Vec<String>,
}

/// [`start_login`] with every field of `hello` and `auth`.
pub async fn start_login_with(
    relay: &LocalRelay,
    identity: &HostIdentity,
    signer: &HostIdentity,
    sign_origin: &str,
    login: LoginFrames,
) -> Ws {
    let LoginFrames { cred, cont, caps } = login;
    let mut ws = connect(relay, "/v1/host").await;
    send(
        &mut ws,
        &HostToRelay::Hello {
            v: 1,
            host_pk: b64u_encode(identity.ed25519_pk()),
            caps,
        },
    )
    .await;
    let nonce = match recv_relay(&mut ws).await {
        RelayToHost::Challenge { nonce } => codeg_relay_proto::b64u_decode(&nonce).expect("nonce"),
        other => panic!("expected challenge, got {other:?}"),
    };
    assert_eq!(nonce.len(), 32);
    let origin = normalize_origin(sign_origin).expect("origin");
    let sig = signer.sign_pop(&origin, &nonce);
    send(
        &mut ws,
        &HostToRelay::Auth {
            sig: b64u_encode(sig),
            cred,
            cont,
        },
    )
    .await;
    ws
}

pub fn access_key_cred(relay: &LocalRelay) -> Credential {
    Credential::AccessKey {
        key: relay.access_key().expect("access-key relay").to_owned(),
    }
}

pub struct Host {
    pub ws: Ws,
    pub identity: HostIdentity,
    pub host_id: String,
    pub ready: RelayToHost,
    ping_n: u64,
}

impl Host {
    /// Waits until the relay processed every frame sent before (frames on a
    /// control connection are handled in order).
    pub async fn sync(&mut self) {
        self.ping_n += 1;
        let n = self.ping_n;
        send(&mut self.ws, &HostToRelay::Ping { n }).await;
        match recv_relay(&mut self.ws).await {
            RelayToHost::Pong { n: got } => assert_eq!(got, n),
            other => panic!("expected pong, got {other:?}"),
        }
    }

    pub async fn arm(&mut self, secret: &PairingSecret, exp: i64) {
        send(
            &mut self.ws,
            &HostToRelay::PairArm {
                gate_hash: secret.gate_hash_b64u(),
                exp,
            },
        )
        .await;
        self.sync().await;
    }

    /// Syncs an empty device list and expects it accepted.
    pub async fn first_sync(&mut self) {
        match self.sync_devices(0, Vec::new()).await {
            RelayToHost::DevicesSynced { rev: 0 } => {}
            other => panic!("expected devices.synced, got {other:?}"),
        }
    }

    pub async fn sync_devices(&mut self, rev: u64, devices: Vec<DeviceEntry>) -> RelayToHost {
        send(&mut self.ws, &HostToRelay::DevicesSync { rev, devices }).await;
        recv_relay(&mut self.ws).await
    }

    pub async fn expect_conn_open(&mut self) -> ConnOpen {
        match recv_relay(&mut self.ws).await {
            RelayToHost::ConnOpen {
                conn_id,
                ticket,
                kind,
                tag,
            } => ConnOpen {
                conn_id,
                ticket,
                kind,
                tag,
            },
            other => panic!("expected conn.open, got {other:?}"),
        }
    }

    pub async fn expect_conn_gone(&mut self, conn_id: &str) {
        match recv_relay(&mut self.ws).await {
            RelayToHost::ConnGone { conn_id: got } => assert_eq!(got, conn_id),
            other => panic!("expected conn.gone, got {other:?}"),
        }
    }
}

pub struct ConnOpen {
    pub conn_id: String,
    pub ticket: String,
    pub kind: ConnKind,
    pub tag: Option<String>,
}

/// A continuation key as the `auth` frame carries it.
pub fn cont_key(n: u8) -> String {
    b64u_encode([n; 32])
}

/// Logs in with `identity` and expects `ready`; no `devices.sync` yet, so
/// Devices still hear that the Host is offline.
pub async fn login_unsynced(
    relay: &LocalRelay,
    identity: HostIdentity,
    cred: Credential,
    cont: Option<String>,
) -> Host {
    let login = LoginFrames {
        cred,
        cont,
        caps: Vec::new(),
    };
    login_frames_unsynced(relay, identity, login).await
}

/// [`login_unsynced`] with every field of `hello` and `auth`.
pub async fn login_frames_unsynced(
    relay: &LocalRelay,
    identity: HostIdentity,
    login: LoginFrames,
) -> Host {
    let origin = relay.origin().to_owned();
    let mut ws = start_login_with(relay, &identity, &identity, &origin, login).await;
    let ready = recv_relay(&mut ws).await;
    let host_id = identity.host_id();
    match &ready {
        RelayToHost::Ready { host_id: got, .. } => assert_eq!(got, &host_id),
        other => panic!("expected ready, got {other:?}"),
    }
    Host {
        ws,
        identity,
        host_id,
        ready,
        ping_n: 0,
    }
}

/// Logs in with `identity`, expects `ready` and syncs an empty device list
/// (what a Host does right after `ready`).
pub async fn login_as(relay: &LocalRelay, identity: HostIdentity, cred: Credential) -> Host {
    login_cont(relay, identity, cred, None).await
}

/// [`login_as`] with a continuation key.
pub async fn login_cont(
    relay: &LocalRelay,
    identity: HostIdentity,
    cred: Credential,
    cont: Option<String>,
) -> Host {
    let mut host = login_unsynced(relay, identity, cred, cont).await;
    host.first_sync().await;
    host
}

/// A fresh Host logged in with the relay's access key.
pub async fn login(relay: &LocalRelay) -> Host {
    let cred = access_key_cred(relay);
    login_as(relay, HostIdentity::generate().expect("identity"), cred).await
}

pub async fn device_pair(relay: &LocalRelay, host_id: &str, secret: &PairingSecret) -> Ws {
    let mut ws = connect(relay, &format!("/v1/connect/{host_id}")).await;
    send(
        &mut ws,
        &serde_json::json!({"t": "pair", "v": 1, "gate": b64u_encode(secret.gate())}),
    )
    .await;
    ws
}

/// A Device's account pairing hello with a SpaceRing pairing ticket.
pub async fn device_account(relay: &LocalRelay, host_id: &str, ticket: &str) -> Ws {
    let mut ws = connect(relay, &format!("/v1/connect/{host_id}")).await;
    send(
        &mut ws,
        &serde_json::json!({"t": "account", "v": 1, "ticket": ticket}),
    )
    .await;
    ws
}

pub async fn device_resume(relay: &LocalRelay, host_id: &str, tag: &str, token: &[u8]) -> Ws {
    let mut ws = connect(relay, &format!("/v1/connect/{host_id}")).await;
    send(
        &mut ws,
        &serde_json::json!({"t": "resume", "v": 1, "tag": tag, "token": b64u_encode(token)}),
    )
    .await;
    ws
}

pub async fn open_data(relay: &LocalRelay, conn_id: &str, ticket: &str) -> Ws {
    let mut ws = connect(relay, &format!("/v1/host/data/{conn_id}")).await;
    send(
        &mut ws,
        &serde_json::json!({"t": "ticket", "ticket": ticket}),
    )
    .await;
    ws
}

pub async fn expect_accepted(device: &mut Ws, conn_id: &str) {
    let value = recv_value(device).await;
    assert_eq!(value["t"], "accepted", "{value}");
    assert_eq!(value["connId"], conn_id, "{value}");
}

/// A spliced pairing connection: `(device, data, conn_id)`.
pub async fn splice_pairing(relay: &LocalRelay, host: &mut Host) -> (Ws, Ws, String) {
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;
    assert_eq!(open.kind, ConnKind::Pair);
    let data = open_data(relay, &open.conn_id, &open.ticket).await;
    expect_accepted(&mut device, &open.conn_id).await;
    (device, data, open.conn_id)
}

/// Waits until the relay's metrics contain `line` (a whole line).
pub async fn wait_metric(relay: &LocalRelay, line: &str) {
    let want = format!("{line}\n");
    let deadline = tokio::time::Instant::now() + STEP;
    loop {
        let text = relay.relay().render_metrics();
        if text.contains(&want) {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "never {line}: {text}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the relay counts `n` Hosts online.
pub async fn wait_hosts_online(relay: &LocalRelay, n: usize) {
    wait_metric(relay, &format!("codeg_relay_hosts_online {n}")).await;
}

/// Closes a client socket cleanly.
pub async fn close_client(ws: &mut Ws, code: u16) {
    let _ = ws
        .send(Message::Close(Some(CloseFrame {
            code: code.into(),
            reason: "".into(),
        })))
        .await;
}
