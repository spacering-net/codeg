//! A relay in process (`codeg_relay::start_local`, access-key mode) and a
//! small fake Host written with `codeg-relay-proto`: it logs in, arms
//! pairing gates, syncs its devices, answers pairing and resume handshakes
//! and serves a few test routes through the tunnel, checking the Device's
//! side of the protocol (stream ids, windows, the open-stream limit) as it
//! goes. Account pairings (§8.5) go through a stand-in relay of their own
//! ([`FakeHost::account_relay`]): the relay in process does not admit them.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codeg_relay::{start_local, Config, LocalRelay};
use codeg_relay_proto::{
    b64u_decode, b64u_encode, close, normalize_origin, prologue, reason, sas_code, ConnKind,
    Credential, Ctrl, DataTicket, DeviceAccepted, DeviceEntry, DeviceHello, Flags, Frame,
    HostIdentity, HostToRelay, HttpOpen, LinkRelay, Msg1Account, Msg1Pair, Msg1Resume, Msg2,
    NoiseResponder, NoiseTransport, Op, PairingLink, PairingSecret, RelayToHost, RespOpen,
    WsAccept, WsClose, WsOpen, WsReject, CONN_WINDOW, PROTOCOL_VERSION, STREAM_WINDOW,
};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_hdr_async, connect_async, MaybeTlsStream, WebSocketStream};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub const HOST_NAME: &str = "Fake Host";
pub const HOST_VERSION: &str = "9.9.9-test";
pub const BUILD_ID: &str = "test-build";
/// `/hold` answers once this many are held at once.
pub const HOLD_TARGET: usize = 128;
/// The longest a test waits for one step.
pub const STEP: Duration = Duration::from_secs(20);
const HOST_CHUNK: usize = 32 * 1024;

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64
}

/// A relay on 127.0.0.1 with a fresh access key and no per-address limits.
pub async fn start_relay() -> LocalRelay {
    let mut config = Config::new("http://127.0.0.1");
    config.tuning.preauth_concurrent_per_ip = 0;
    config.tuning.preauth_new_per_minute_per_ip = 0;
    config.tuning.gate_failures_per_minute_per_ip = 0;
    start_local(config).await.expect("the relay starts")
}

/// A relay with the default per-address limits (pairing gate failures
/// among them).
pub async fn start_limited_relay() -> LocalRelay {
    start_local(Config::new("http://127.0.0.1"))
        .await
        .expect("the relay starts")
}

pub async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    match tokio::time::timeout(STEP, future).await {
        Ok(value) => value,
        Err(_) => panic!("timed out: {what}"),
    }
}

// ─── What the Host reports to the test ──────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    StreamOpened {
        id: u32,
        path: String,
    },
    Reset(u32),
    Presence(bool),
    Rekey,
    Pong,
    WsCloseReceived(u16),
    Bye(String),
    /// The Device broke a rule the Host checks.
    Violation(String),
}

/// A pairing waiting for the person at the Host.
pub struct Approval {
    pub sas: String,
    pub device_name: String,
    decide: oneshot::Sender<bool>,
}

impl Approval {
    pub fn allow(self) {
        let _ = self.decide.send(true);
    }

    pub fn deny(self) {
        let _ = self.decide.send(false);
    }
}

/// Orders for the live tunnels.
#[derive(Debug, Clone)]
pub enum TunnelCmd {
    Ctrl(Ctrl),
    Rekey,
    Ping,
    /// Stop answering anything.
    Silence,
    /// Release the next chunk of `/stream`.
    Continue,
    /// Close the data connection with this code.
    Close(u16),
}

#[derive(Clone)]
struct DeviceRecord {
    tag: String,
    token_hash: String,
    noise_pk: [u8; 32],
}

struct Shared {
    identity: HostIdentity,
    host_id: String,
    secret: Mutex<Option<PairingSecret>>,
    secret_used: Mutex<bool>,
    devices: Mutex<Vec<DeviceRecord>>,
    /// The relay list pushed in `pair.ok` / `relays.update`.
    advertised: Mutex<Vec<LinkRelay>>,
    approvals: mpsc::UnboundedSender<Approval>,
    events: mpsc::UnboundedSender<HostEvent>,
    tunnels: Mutex<Vec<mpsc::UnboundedSender<TunnelCmd>>>,
    controls: Mutex<Vec<mpsc::UnboundedSender<ControlCmd>>>,
    rev: AtomicU64,
    /// Hang up right after `pair.ok`, before `ready`.
    drop_before_ready: std::sync::atomic::AtomicBool,
    max_open: AtomicUsize,
    streams_seen: AtomicUsize,
    /// The account pairing ticket the Host takes next, and the device key
    /// it must name; spent by the first msg1 that shows it.
    account_ticket: Mutex<Option<(String, String)>>,
}

enum ControlCmd {
    Arm(String, oneshot::Sender<()>),
    Sync(u64, Vec<DeviceEntry>, oneshot::Sender<()>),
}

/// The fake Host, logged in to one or more relays.
pub struct FakeHost {
    shared: Arc<Shared>,
    pub relays: Vec<LinkRelay>,
    origins: Vec<String>,
    pub approvals: mpsc::UnboundedReceiver<Approval>,
    pub events: mpsc::UnboundedReceiver<HostEvent>,
}

impl FakeHost {
    pub async fn start(relays: &[&LocalRelay]) -> FakeHost {
        let identity = HostIdentity::generate().expect("identity");
        let host_id = identity.host_id();
        let (approvals_tx, approvals) = mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::unbounded_channel();
        let links: Vec<LinkRelay> = relays
            .iter()
            .enumerate()
            .map(|(index, relay)| LinkRelay {
                id: format!("own-{index}"),
                url: relay.origin().to_string(),
            })
            .collect();
        let shared = Arc::new(Shared {
            identity,
            host_id,
            secret: Mutex::new(None),
            secret_used: Mutex::new(false),
            devices: Mutex::new(Vec::new()),
            advertised: Mutex::new(links.clone()),
            approvals: approvals_tx,
            events: events_tx,
            tunnels: Mutex::new(Vec::new()),
            controls: Mutex::new(Vec::new()),
            rev: AtomicU64::new(0),
            drop_before_ready: std::sync::atomic::AtomicBool::new(false),
            max_open: AtomicUsize::new(0),
            streams_seen: AtomicUsize::new(0),
            account_ticket: Mutex::new(None),
        });
        for relay in relays {
            let ws = login(relay, &shared.identity).await;
            let (tx, rx) = mpsc::unbounded_channel();
            shared.controls.lock().unwrap().push(tx);
            tokio::spawn(control_loop(ws, rx, shared.clone(), relay.ws_url("")));
        }
        let host = FakeHost {
            shared,
            relays: links,
            origins: relays.iter().map(|r| r.origin().to_string()).collect(),
            approvals,
            events,
        };
        host.sync_devices().await;
        host
    }

    /// Pairings from now on hang up between `pair.ok` and `ready`.
    pub fn drop_before_ready(&self) {
        self.shared.drop_before_ready.store(true, Ordering::SeqCst);
    }

    pub fn host_id(&self) -> String {
        self.shared.host_id.clone()
    }

    /// The Host's X25519 Noise key, as a SpaceRing account's list gives it.
    pub fn noise_pk(&self) -> [u8; 32] {
        self.shared.identity.noise_pk()
    }

    /// The Host takes `ticket` for one account pairing of the device whose
    /// Noise key is `device_pk` (b64u): what checking a real ticket's
    /// signature, `hid`, `dpk` and `jti` comes down to.
    pub fn expect_ticket(&self, ticket: &str, device_pk: &str) {
        *self.shared.account_ticket.lock().unwrap() =
            Some((ticket.to_string(), device_pk.to_string()));
    }

    /// A stand-in for a relay that admits account pairings to this Host
    /// (§5): it answers the `account` hello by `mode`, and when it admits
    /// one it is the Host's end of the connection itself. It logs the path
    /// and ticket of every hello.
    pub async fn account_relay(&self, mode: AccountRelayMode) -> FakeAccountRelay {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let shared = self.shared.clone();
        let log = seen.clone();
        tokio::spawn(async move {
            let mut n = 0u64;
            while let Ok((tcp, _)) = listener.accept().await {
                n += 1;
                let shared = shared.clone();
                let log = log.clone();
                tokio::spawn(account_conn(tcp, shared, mode, format!("acct-{n}"), log));
            }
        });
        FakeAccountRelay { url, seen }
    }

    /// Draws a pairing secret, arms every relay with it and returns links
    /// to it: one listing every relay, then one per relay.
    pub async fn pairing_links(&self, exp: i64) -> (String, Vec<String>) {
        let secret = PairingSecret::generate();
        let gate_hash = secret.gate_hash_b64u();
        let mk = |relays: Vec<LinkRelay>| {
            PairingLink::new(
                self.shared.host_id.clone(),
                &self.shared.identity.noise_pk(),
                &secret,
                relays,
                HOST_NAME.to_string(),
                exp,
            )
            .encode(&self.origins[0])
        };
        let all = mk(self.relays.clone());
        let each = self.relays.iter().map(|r| mk(vec![r.clone()])).collect();
        *self.shared.secret.lock().unwrap() = Some(secret);
        *self.shared.secret_used.lock().unwrap() = false;
        let controls = self.shared.controls.lock().unwrap().clone();
        for control in controls {
            let (tx, rx) = oneshot::channel();
            let _ = control.send(ControlCmd::Arm(gate_hash.clone(), tx));
            within("arming the gate", rx).await.expect("armed");
        }
        (all, each)
    }

    pub async fn pairing_link(&self) -> String {
        self.pairing_links(unix_now() + 300).await.0
    }

    pub async fn approval(&mut self) -> Approval {
        within("an approval request", self.approvals.recv())
            .await
            .expect("an approval")
    }

    /// The next event matching `pick`.
    pub async fn event<T>(&mut self, mut pick: impl FnMut(&HostEvent) -> Option<T>) -> T {
        within("a host event", async {
            loop {
                let event = self.events.recv().await.expect("host events");
                if let HostEvent::Violation(what) = &event {
                    panic!("the device broke the protocol: {what}");
                }
                if let Some(found) = pick(&event) {
                    return found;
                }
            }
        })
        .await
    }

    /// Every event so far; panics on a violation.
    pub fn drain_events(&mut self) -> Vec<HostEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let HostEvent::Violation(what) = &event {
                panic!("the device broke the protocol: {what}");
            }
            out.push(event);
        }
        out
    }

    pub fn tunnel_cmd(&self, cmd: TunnelCmd) {
        let mut tunnels = self.shared.tunnels.lock().unwrap();
        tunnels.retain(|tunnel| tunnel.send(cmd.clone()).is_ok());
    }

    pub fn live_tunnels(&self) -> usize {
        let mut tunnels = self.shared.tunnels.lock().unwrap();
        tunnels.retain(|tunnel| !tunnel.is_closed());
        tunnels.len()
    }

    pub fn max_open(&self) -> usize {
        self.shared.max_open.load(Ordering::SeqCst)
    }

    pub fn streams_seen(&self) -> usize {
        self.shared.streams_seen.load(Ordering::SeqCst)
    }

    pub fn set_advertised(&self, relays: Vec<LinkRelay>) {
        *self.shared.advertised.lock().unwrap() = relays;
    }

    /// Forgets the devices here but leaves the relays' lists alone: the
    /// relays let a resume through and the Host answers `auth.fail`.
    pub fn forget_devices_locally(&self) {
        self.shared.devices.lock().unwrap().clear();
    }

    /// Removes every device and tells the relays.
    pub async fn remove_devices(&self) {
        self.shared.devices.lock().unwrap().clear();
        self.sync_devices().await;
    }

    async fn sync_devices(&self) {
        sync_devices(&self.shared).await;
    }
}

async fn sync_devices(shared: &Arc<Shared>) {
    let rev = shared.rev.fetch_add(1, Ordering::SeqCst) + 1;
    let devices: Vec<DeviceEntry> = shared
        .devices
        .lock()
        .unwrap()
        .iter()
        .map(|d| DeviceEntry {
            tag: d.tag.clone(),
            token_hash: d.token_hash.clone(),
        })
        .collect();
    let controls = shared.controls.lock().unwrap().clone();
    for control in controls {
        let (tx, rx) = oneshot::channel();
        let _ = control.send(ControlCmd::Sync(rev, devices.clone(), tx));
        within("devices.synced", rx).await.expect("synced");
    }
}

// ─── A relay that admits account pairings ───────────────────────────────

/// How [`FakeHost::account_relay`] answers an `account` hello.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountRelayMode {
    /// `accepted`, then the Host's handshake (it checks the ticket).
    Admit,
    /// Closes with this code before `accepted`, as a relay does without the
    /// Host (4404), for a Host without the `account` cap (4426), on a bad
    /// ticket (4401), or a relay that predates account pairings (4400).
    Refuse(u16),
}

pub struct FakeAccountRelay {
    /// The relay's origin, to dial.
    pub url: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakeAccountRelay {
    /// The tickets `account` hellos showed, in order.
    pub fn tickets(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, t)| t.clone())
            .collect()
    }

    /// The paths they were sent to.
    pub fn paths(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }
}

async fn account_conn(
    tcp: TcpStream,
    shared: Arc<Shared>,
    mode: AccountRelayMode,
    conn_id: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
) {
    let path = Arc::new(Mutex::new(String::new()));
    let seen_path = path.clone();
    let callback = move |request: &Request, response: Response| {
        *seen_path.lock().unwrap() = request.uri().path().to_string();
        Ok::<Response, ErrorResponse>(response)
    };
    let Ok(mut ws) = accept_hdr_async(MaybeTlsStream::Plain(tcp), callback).await else {
        return;
    };
    let hello = match ws.next().await {
        Some(Ok(Message::Text(text))) => serde_json::from_str::<DeviceHello>(text.as_str()).ok(),
        _ => None,
    };
    let Some(DeviceHello::Account { ticket, .. }) = hello else {
        return close_ws(&mut ws, close::PROTOCOL).await;
    };
    let path = path.lock().unwrap().clone();
    seen.lock().unwrap().push((path.clone(), ticket.clone()));
    if let AccountRelayMode::Refuse(code) = mode {
        return close_ws(&mut ws, code).await;
    }
    // Spliced to this Host whatever hostId the path names, as a relay that
    // helps whoever forged a listing would: the Device's own checks decide.
    send_json(
        &mut ws,
        &DeviceAccepted {
            conn_id: conn_id.clone(),
        },
    )
    .await;
    let msg1 = loop {
        match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => break bytes.to_vec(),
            Some(Ok(_)) => continue,
            _ => return,
        }
    };
    // The prologue binds the hostId the Device dialed: a Host answering in
    // another's name gets as far as msg2, where its identity gives it away.
    let dialed = path.strip_prefix("/v1/connect/").unwrap_or_default();
    let prologue = prologue(dialed, &conn_id);
    let mut responder =
        NoiseResponder::resume(shared.identity.noise_private_key(), &prologue).expect("responder");
    let Ok((payload, device_pk)) = responder.read_msg1(&msg1) else {
        return close_ws(&mut ws, close::PROTOCOL).await;
    };
    let Ok(hello) = serde_json::from_slice::<Msg1Account>(&payload) else {
        return close_ws(&mut ws, close::PROTOCOL).await;
    };
    // The Host checks the ticket again before msg2 (§8.5) and spends it:
    // the one the relay saw, issued for this device's key, once.
    let expected = shared.account_ticket.lock().unwrap().take();
    let good = expected.is_some_and(|(want, dpk)| {
        hello.ticket == want && ticket == want && dpk == b64u_encode(device_pk)
    });
    if !good {
        return close_ws(&mut ws, close::BAD_CREDENTIAL).await;
    }
    let reply = responder.write_msg2(&msg2_payload(&shared)).expect("msg2");
    let sas = sas_code(&responder.handshake_hash().expect("hash"));
    ws.send(Message::binary(reply)).await.expect("send msg2");
    let noise = responder.into_transport().expect("transport");
    let tunnel = HostTunnel::new(ws, noise, shared.clone());
    approve_and_serve(tunnel, shared, sas, hello.name, hello.token_hash, device_pk).await;
}

// ─── Relay control connection ───────────────────────────────────────────

async fn send_json<T: serde::Serialize>(ws: &mut Ws, value: &T) {
    let text = serde_json::to_string(value).expect("json");
    ws.send(Message::text(text)).await.expect("send");
}

async fn recv_relay(ws: &mut Ws) -> RelayToHost {
    loop {
        match within("a relay frame", ws.next()).await {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str(text.as_str()).expect("relay frame")
            }
            Some(Ok(_)) => continue,
            other => panic!("the relay control connection ended: {other:?}"),
        }
    }
}

async fn login(relay: &LocalRelay, identity: &HostIdentity) -> Ws {
    let (mut ws, _) = connect_async(relay.ws_url("/v1/host"))
        .await
        .expect("control connection");
    send_json(
        &mut ws,
        &HostToRelay::Hello {
            v: 1,
            host_pk: b64u_encode(identity.ed25519_pk()),
            caps: vec![],
        },
    )
    .await;
    let nonce = match recv_relay(&mut ws).await {
        RelayToHost::Challenge { nonce } => b64u_decode(&nonce).expect("nonce"),
        other => panic!("expected challenge, got {other:?}"),
    };
    let origin = normalize_origin(relay.origin()).expect("origin");
    send_json(
        &mut ws,
        &HostToRelay::Auth {
            sig: b64u_encode(identity.sign_pop(&origin, &nonce)),
            cred: Credential::AccessKey {
                key: relay.access_key().expect("access key").to_string(),
            },
            cont: None,
        },
    )
    .await;
    match recv_relay(&mut ws).await {
        RelayToHost::Ready { .. } => {}
        other => panic!("expected ready, got {other:?}"),
    }
    ws
}

async fn control_loop(
    mut ws: Ws,
    mut cmds: mpsc::UnboundedReceiver<ControlCmd>,
    shared: Arc<Shared>,
    ws_base: String,
) {
    let mut ping_n = 0u64;
    let mut armed: HashMap<u64, oneshot::Sender<()>> = HashMap::new();
    let mut syncing: HashMap<u64, oneshot::Sender<()>> = HashMap::new();
    loop {
        tokio::select! {
            message = ws.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(_)) => continue,
                    _ => return,
                };
                let Ok(frame) = serde_json::from_str::<RelayToHost>(text.as_str()) else {
                    continue;
                };
                match frame {
                    RelayToHost::Ping { n } => send_json(&mut ws, &HostToRelay::Pong { n }).await,
                    RelayToHost::Pong { n } => {
                        if let Some(done) = armed.remove(&n) {
                            let _ = done.send(());
                        }
                    }
                    RelayToHost::DevicesSynced { rev } => {
                        if let Some(done) = syncing.remove(&rev) {
                            let _ = done.send(());
                        }
                    }
                    RelayToHost::ConnOpen { conn_id, ticket, kind, tag } => {
                        let url = format!("{ws_base}/v1/host/data/{conn_id}");
                        tokio::spawn(serve_conn(url, shared.clone(), conn_id, ticket, kind, tag));
                    }
                    _ => {}
                }
            }
            cmd = cmds.recv() => match cmd {
                Some(ControlCmd::Arm(gate_hash, done)) => {
                    send_json(&mut ws, &HostToRelay::PairArm { gate_hash, exp: unix_now() + 300 }).await;
                    ping_n += 1;
                    armed.insert(ping_n, done);
                    send_json(&mut ws, &HostToRelay::Ping { n: ping_n }).await;
                }
                Some(ControlCmd::Sync(rev, devices, done)) => {
                    syncing.insert(rev, done);
                    send_json(&mut ws, &HostToRelay::DevicesSync { rev, devices }).await;
                }
                None => return,
            },
        }
    }
}

// ─── Data connections ───────────────────────────────────────────────────

async fn close_ws(ws: &mut Ws, code: u16) {
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: "".into(),
    };
    let _ = ws.close(Some(frame)).await;
    // The closing handshake: read on until the peer's close. A socket
    // dropped with data still unread is reset (Windows), and the relay then
    // loses what it had not read yet, the frames sent just before the close
    // among them.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;
}

async fn serve_conn(
    url: String,
    shared: Arc<Shared>,
    conn_id: String,
    ticket: String,
    kind: ConnKind,
    tag: Option<String>,
) {
    let Ok((mut ws, _)) = connect_async(url).await else {
        return;
    };
    send_json(&mut ws, &DataTicket { ticket }).await;
    let msg1 = loop {
        match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => break bytes.to_vec(),
            Some(Ok(_)) => continue,
            _ => return,
        }
    };
    let prologue = prologue(&shared.host_id, &conn_id);
    let identity = &shared.identity;
    let msg2 = msg2_payload(&shared);
    match kind {
        ConnKind::Pair => {
            let Some(secret) = shared.secret.lock().unwrap().clone() else {
                return close_ws(&mut ws, 4400).await;
            };
            let mut responder =
                NoiseResponder::pairing(identity.noise_private_key(), &secret.psk(), &prologue)
                    .expect("responder");
            let Ok((payload, device_pk)) = responder.read_msg1(&msg1) else {
                return close_ws(&mut ws, 4400).await;
            };
            // §9.3 step 4: the first msg1 under the PSK spends S.
            let spent = std::mem::replace(&mut *shared.secret_used.lock().unwrap(), true);
            if spent {
                return close_ws(&mut ws, 4410).await;
            }
            let hello: Msg1Pair = serde_json::from_slice(&payload).expect("msg1 payload");
            let reply = responder.write_msg2(&msg2).expect("msg2");
            let sas = sas_code(&responder.handshake_hash().expect("hash"));
            ws.send(Message::binary(reply)).await.expect("send msg2");
            let noise = responder.into_transport().expect("transport");
            let tunnel = HostTunnel::new(ws, noise, shared.clone());
            approve_and_serve(tunnel, shared, sas, hello.name, hello.token_hash, device_pk).await;
        }
        // The relay in process admits no account pairing.
        ConnKind::Account => close_ws(&mut ws, close::PROTOCOL).await,
        ConnKind::Resume => {
            let mut responder =
                NoiseResponder::resume(identity.noise_private_key(), &prologue).expect("responder");
            let Ok((payload, device_pk)) = responder.read_msg1(&msg1) else {
                return close_ws(&mut ws, 4400).await;
            };
            let hello: Msg1Resume = serde_json::from_slice(&payload).expect("msg1 payload");
            let reply = responder.write_msg2(&msg2).expect("msg2");
            ws.send(Message::binary(reply)).await.expect("send msg2");
            let noise = responder.into_transport().expect("transport");
            let mut tunnel = HostTunnel::new(ws, noise, shared.clone());
            let known = shared.devices.lock().unwrap().iter().any(|d| {
                d.noise_pk == device_pk && d.tag == hello.tag && Some(&d.tag) == tag.as_ref()
            });
            if !known {
                tunnel
                    .send(
                        Frame::ctrl(&Ctrl::AuthFail {
                            reason: reason::UNKNOWN_DEVICE.to_string(),
                        })
                        .unwrap(),
                    )
                    .await;
                close_ws(&mut tunnel.ws, 4403).await;
                return;
            }
            tunnel.send(Frame::ctrl(&ready()).unwrap()).await;
            let relays = shared.advertised.lock().unwrap().clone();
            tunnel
                .send(Frame::ctrl(&Ctrl::RelaysUpdate { relays }).unwrap())
                .await;
            tunnel.serve().await;
        }
    }
}

/// msg2 (§9.2): the Host's identity and its signature over its Noise key.
fn msg2_payload(shared: &Shared) -> Vec<u8> {
    let identity = &shared.identity;
    serde_json::to_vec(&Msg2 {
        proto: PROTOCOL_VERSION,
        host_version: HOST_VERSION.to_string(),
        build_id: BUILD_ID.to_string(),
        host_name: HOST_NAME.to_string(),
        caps: vec![],
        host_pk: b64u_encode(identity.ed25519_pk()),
        noise_sig: b64u_encode(identity.sign_noise_binding(&identity.noise_pk())),
    })
    .expect("msg2")
}

/// §9.3 step 5, after msg2: `pair.pending`, the person at the Host decides,
/// then `pair.ok` (the device stored and synced) and `ready`, or
/// `pair.denied`.
async fn approve_and_serve(
    mut tunnel: HostTunnel,
    shared: Arc<Shared>,
    sas: String,
    device_name: String,
    token_hash: String,
    device_pk: [u8; 32],
) {
    tunnel.send(Frame::ctrl(&Ctrl::PairPending).unwrap()).await;
    let (decide, decision) = oneshot::channel();
    let _ = shared.approvals.send(Approval {
        sas,
        device_name,
        decide,
    });
    if !decision.await.unwrap_or(false) {
        tunnel
            .send(
                Frame::ctrl(&Ctrl::PairDenied {
                    reason: reason::DENIED.to_string(),
                })
                .unwrap(),
            )
            .await;
        close_ws(&mut tunnel.ws, 1000).await;
        return;
    }
    let tag = b64u_encode(rand::random::<[u8; 16]>());
    shared.devices.lock().unwrap().push(DeviceRecord {
        tag: tag.clone(),
        token_hash,
        noise_pk: device_pk,
    });
    sync_devices(&shared).await;
    let relays = shared.advertised.lock().unwrap().clone();
    tunnel
        .send(Frame::ctrl(&Ctrl::PairOk { tag, relays }).unwrap())
        .await;
    if shared.drop_before_ready.load(Ordering::SeqCst) {
        close_ws(&mut tunnel.ws, 1001).await;
        return;
    }
    tunnel.send(Frame::ctrl(&ready()).unwrap()).await;
    tunnel.serve().await;
}

fn ready() -> Ctrl {
    Ctrl::Ready {
        host_version: HOST_VERSION.to_string(),
        build_id: BUILD_ID.to_string(),
        host_name: HOST_NAME.to_string(),
    }
}

// ─── The Host's end of a tunnel ─────────────────────────────────────────

enum Out {
    Frame(Frame),
    Data(Vec<u8>, Flags),
}

enum HKind {
    Http {
        open: HttpOpen,
        body: Vec<u8>,
        req_done: bool,
        resp_done: bool,
    },
    Ws {
        partial: Vec<u8>,
        sent_close: bool,
        got_close: bool,
    },
}

struct HStream {
    kind: HKind,
    send_window: u32,
    recv_outstanding: u32,
    out: VecDeque<Out>,
    released: bool,
}

struct HostTunnel {
    ws: Ws,
    noise: NoiseTransport,
    shared: Arc<Shared>,
    streams: HashMap<u32, HStream>,
    last_id: u32,
    conn_send: u32,
    conn_recv: u32,
    /// Request-body credit the Host holds back until its next tick.
    held_credit: HashMap<u32, u32>,
    silent: bool,
    held: Vec<u32>,
    hold_released: bool,
    streaming: Option<u32>,
}

impl HostTunnel {
    fn new(ws: Ws, noise: NoiseTransport, shared: Arc<Shared>) -> HostTunnel {
        HostTunnel {
            ws,
            noise,
            shared,
            streams: HashMap::new(),
            last_id: 0,
            conn_send: CONN_WINDOW,
            conn_recv: 0,
            held_credit: HashMap::new(),
            silent: false,
            held: Vec::new(),
            hold_released: false,
            streaming: None,
        }
    }

    fn event(&self, event: HostEvent) {
        let _ = self.shared.events.send(event);
    }

    fn violation(&self, what: impl Into<String>) {
        self.event(HostEvent::Violation(what.into()));
    }

    async fn send(&mut self, frame: Frame) {
        let message = self.noise.encrypt_frame(&frame).expect("encrypt");
        let _ = self.ws.send(Message::binary(message)).await;
    }

    async fn serve(mut self) {
        let (tx, mut cmds) = mpsc::unbounded_channel();
        self.shared.tunnels.lock().unwrap().push(tx);
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        loop {
            if !self.silent {
                self.flush().await;
            }
            tokio::select! {
                message = self.ws.next() => match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        if self.silent {
                            continue;
                        }
                        let frame = match self.noise.decrypt_frame(&bytes) {
                            Ok(frame) => frame,
                            Err(error) => {
                                self.violation(format!("undecryptable frame: {error}"));
                                return;
                            }
                        };
                        if !self.on_frame(frame).await {
                            return;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => return,
                },
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => if !self.on_cmd(cmd).await { return },
                    None => return,
                },
                _ = tick.tick() => {
                    if !self.silent {
                        let held: Vec<(u32, u32)> = self.held_credit.drain().collect();
                        for (id, n) in held {
                            self.give_credit(id, n).await;
                        }
                    }
                }
            }
        }
    }

    async fn on_cmd(&mut self, cmd: TunnelCmd) -> bool {
        match cmd {
            TunnelCmd::Ctrl(ctrl) => self.send(Frame::ctrl(&ctrl).unwrap()).await,
            TunnelCmd::Rekey => {
                self.send(Frame::rekey()).await;
                self.noise.rekey_outgoing();
            }
            TunnelCmd::Ping => self.send(Frame::ping([7; 8])).await,
            TunnelCmd::Silence => self.silent = true,
            TunnelCmd::Continue => {
                if let Some(id) = self.streaming.take() {
                    self.queue_data(id, b"chunk-1".to_vec(), true);
                }
            }
            TunnelCmd::Close(code) => {
                close_ws(&mut self.ws, code).await;
                return false;
            }
        }
        true
    }

    async fn give_credit(&mut self, id: u32, n: u32) {
        if let Some(st) = self.streams.get_mut(&id) {
            st.recv_outstanding -= n;
        }
        self.conn_recv -= n;
        self.send(Frame::credit(id, n)).await;
    }

    fn open_count(&self) -> usize {
        self.streams.values().filter(|st| !st.released).count()
    }

    /// Returns false when the tunnel ends.
    async fn on_frame(&mut self, f: Frame) -> bool {
        match f.op {
            Op::Ping => {
                let data = f.ping_data().expect("ping");
                self.send(Frame::pong(data)).await;
                return true;
            }
            Op::Pong => {
                self.event(HostEvent::Pong);
                return true;
            }
            Op::Rekey => {
                self.noise.rekey_incoming();
                self.event(HostEvent::Rekey);
                return true;
            }
            Op::Ctrl => {
                match f.parse_ctrl().expect("ctrl") {
                    Ctrl::Presence { visible } => self.event(HostEvent::Presence(visible)),
                    Ctrl::Bye { reason } => {
                        self.event(HostEvent::Bye(reason));
                        return false;
                    }
                    other => self.violation(format!("unexpected CTRL from the device: {other:?}")),
                }
                return true;
            }
            Op::HttpOpen | Op::WsOpen => {
                if f.stream % 2 != 1 || f.stream <= self.last_id {
                    self.violation(format!("stream id {} after {}", f.stream, self.last_id));
                }
                self.last_id = f.stream;
                if self.open_count() >= HOLD_TARGET {
                    self.violation("more than 128 streams open");
                }
                self.shared.streams_seen.fetch_add(1, Ordering::SeqCst);
                let id = f.stream;
                if f.op == Op::HttpOpen {
                    let open: HttpOpen = f.parse_json().expect("HTTP_OPEN");
                    self.event(HostEvent::StreamOpened {
                        id,
                        path: open.path.clone(),
                    });
                    self.streams.insert(
                        id,
                        HStream {
                            kind: HKind::Http {
                                open,
                                body: Vec::new(),
                                req_done: f.flags.is_fin(),
                                resp_done: false,
                            },
                            send_window: STREAM_WINDOW,
                            recv_outstanding: 0,
                            out: VecDeque::new(),
                            released: false,
                        },
                    );
                    let open_now = self.open_count();
                    self.shared.max_open.fetch_max(open_now, Ordering::SeqCst);
                    if f.flags.is_fin() {
                        self.dispatch(id);
                    }
                } else {
                    let open: WsOpen = f.parse_json().expect("WS_OPEN");
                    self.event(HostEvent::StreamOpened {
                        id,
                        path: open.path.clone(),
                    });
                    let reject = open.path != "/ws/events";
                    self.streams.insert(
                        id,
                        HStream {
                            kind: HKind::Ws {
                                partial: Vec::new(),
                                sent_close: false,
                                got_close: false,
                            },
                            send_window: STREAM_WINDOW,
                            recv_outstanding: 0,
                            out: VecDeque::new(),
                            released: reject,
                        },
                    );
                    let open_now = self.open_count();
                    self.shared.max_open.fetch_max(open_now, Ordering::SeqCst);
                    if reject {
                        let frame =
                            Frame::json(Op::WsReject, Flags::NONE, id, &WsReject { status: 403 })
                                .unwrap();
                        self.send(frame).await;
                    } else {
                        let accept = WsAccept {
                            protocol: open.protocols.first().cloned(),
                        };
                        let frame = Frame::json(Op::WsAccept, Flags::NONE, id, &accept).unwrap();
                        self.send(frame).await;
                    }
                }
                return true;
            }
            _ => {}
        }
        let id = f.stream;
        let events = self.shared.events.clone();
        let Some(st) = self.streams.get_mut(&id) else {
            self.violation(format!("{:?} on unknown stream {id}", f.op));
            return true;
        };
        match f.op {
            Op::Credit => {
                let n = f.credit_amount().expect("credit");
                st.send_window += n;
                self.conn_send += n;
                if st.send_window > STREAM_WINDOW || self.conn_send > CONN_WINDOW {
                    let _ = events.send(HostEvent::Violation("CREDIT beyond the window".into()));
                }
            }
            Op::Reset => {
                st.released = true;
                st.out.clear();
                let _ = events.send(HostEvent::Reset(id));
            }
            Op::Data => {
                if st.released {
                    return true;
                }
                let n = f.payload.len() as u32;
                st.recv_outstanding += n;
                self.conn_recv += n;
                if st.recv_outstanding > STREAM_WINDOW || self.conn_recv > CONN_WINDOW {
                    let _ = events.send(HostEvent::Violation("DATA beyond the window".into()));
                }
                let fin = f.flags.is_fin();
                let binary = f.flags.is_binary();
                match &mut st.kind {
                    HKind::Http { body, req_done, .. } => {
                        body.extend_from_slice(&f.payload);
                        if fin {
                            *req_done = true;
                        }
                        if n > 0 {
                            *self.held_credit.entry(id).or_default() += n;
                        }
                        if fin {
                            self.dispatch(id);
                        }
                    }
                    HKind::Ws { partial, .. } => {
                        partial.extend_from_slice(&f.payload);
                        let message = if fin {
                            Some(std::mem::take(partial))
                        } else {
                            None
                        };
                        if n > 0 {
                            self.give_credit(id, n).await;
                        }
                        if let Some(message) = message {
                            self.on_ws_message(id, message, binary);
                        }
                    }
                }
            }
            Op::WsClose => {
                let close: WsClose = f.parse_json().expect("WS_CLOSE");
                let _ = events.send(HostEvent::WsCloseReceived(close.code));
                if let HKind::Ws {
                    sent_close,
                    got_close,
                    ..
                } = &mut st.kind
                {
                    *got_close = true;
                    if *sent_close {
                        st.released = true;
                    } else {
                        *sent_close = true;
                        st.released = true;
                        let frame = Frame::json(Op::WsClose, Flags::NONE, id, &close).unwrap();
                        st.out.push_back(Out::Frame(frame));
                    }
                }
            }
            other => {
                let _ = events.send(HostEvent::Violation(format!("{other:?} from the device")));
            }
        }
        true
    }

    fn on_ws_message(&mut self, id: u32, message: Vec<u8>, binary: bool) {
        if !binary && message == b"close-me" {
            let close = WsClose {
                code: 4000,
                reason: "done".into(),
            };
            if let Some(st) = self.streams.get_mut(&id) {
                if let HKind::Ws { sent_close, .. } = &mut st.kind {
                    *sent_close = true;
                }
                let frame = Frame::json(Op::WsClose, Flags::NONE, id, &close).unwrap();
                st.out.push_back(Out::Frame(frame));
            }
            return;
        }
        let flags = if binary { Flags::BINARY } else { Flags::NONE };
        self.queue_message(id, message, flags);
    }

    fn queue_message(&mut self, id: u32, bytes: Vec<u8>, flags: Flags) {
        let Some(st) = self.streams.get_mut(&id) else {
            return;
        };
        if bytes.is_empty() {
            st.out.push_back(Out::Data(Vec::new(), flags | Flags::FIN));
            return;
        }
        let chunks: Vec<&[u8]> = bytes.chunks(HOST_CHUNK).collect();
        let last = chunks.len() - 1;
        for (index, chunk) in chunks.into_iter().enumerate() {
            let flags = if index == last {
                flags | Flags::FIN
            } else {
                flags
            };
            st.out.push_back(Out::Data(chunk.to_vec(), flags));
        }
    }

    fn queue_data(&mut self, id: u32, bytes: Vec<u8>, fin: bool) {
        if let Some(st) = self.streams.get_mut(&id) {
            let flags = if fin { Flags::FIN } else { Flags::NONE };
            st.out.push_back(Out::Data(bytes, flags));
        }
    }

    fn respond(
        &mut self,
        id: u32,
        status: u16,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) {
        let Some(st) = self.streams.get_mut(&id) else {
            return;
        };
        let fin = body.as_ref().is_none_or(|b| b.is_empty());
        let flags = if fin { Flags::FIN } else { Flags::NONE };
        let head = Frame::json(Op::RespOpen, flags, id, &RespOpen { status, headers }).unwrap();
        st.out.push_back(Out::Frame(head));
        if let Some(body) = body.filter(|b| !b.is_empty()) {
            self.queue_message(id, body, Flags::NONE);
        }
    }

    fn dispatch(&mut self, id: u32) {
        let Some(HStream {
            kind: HKind::Http { open, body, .. },
            ..
        }) = self.streams.get(&id)
        else {
            return;
        };
        let open = open.clone();
        let body = body.clone();
        match open.path.as_str() {
            "/echo" => {
                let len = body.len().to_string();
                self.respond(
                    id,
                    200,
                    vec![
                        ("content-type".into(), "application/octet-stream".into()),
                        ("x-len".into(), len),
                    ],
                    Some(body),
                );
            }
            "/big" => {
                let n: usize = open
                    .query
                    .strip_prefix("n=")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let body: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
                self.respond(id, 200, vec![], Some(body));
            }
            "/headers" => {
                let doc = serde_json::json!({
                    "method": open.method,
                    "query": open.query,
                    "headers": open.headers,
                });
                self.respond(
                    id,
                    200,
                    vec![
                        ("content-type".into(), "application/json".into()),
                        ("content-encoding".into(), "gzip".into()),
                    ],
                    Some(serde_json::to_vec(&doc).unwrap()),
                );
            }
            "/stream" => {
                if let Some(st) = self.streams.get_mut(&id) {
                    let head = Frame::json(
                        Op::RespOpen,
                        Flags::NONE,
                        id,
                        &RespOpen {
                            status: 200,
                            headers: vec![],
                        },
                    )
                    .unwrap();
                    st.out.push_back(Out::Frame(head));
                    st.out
                        .push_back(Out::Data(b"chunk-0".to_vec(), Flags::NONE));
                }
                self.streaming = Some(id);
            }
            "/hang" => {}
            "/hold" => {
                if self.hold_released {
                    self.respond(id, 200, vec![], Some(b"held".to_vec()));
                } else {
                    self.held.push(id);
                    if self.held.len() >= HOLD_TARGET {
                        self.hold_released = true;
                        for held in std::mem::take(&mut self.held) {
                            self.respond(held, 200, vec![], Some(b"held".to_vec()));
                        }
                    }
                }
            }
            _ => self.respond(id, 404, vec![], None),
        }
    }

    /// Sends what the windows allow.
    async fn flush(&mut self) {
        let ids: Vec<u32> = self.streams.keys().copied().collect();
        let mut frames = Vec::new();
        for id in ids {
            let st = self.streams.get_mut(&id).expect("stream");
            while let Some(item) = st.out.front() {
                match item {
                    Out::Frame(_) => {
                        let Some(Out::Frame(frame)) = st.out.pop_front() else {
                            unreachable!()
                        };
                        if frame.flags.is_fin() && frame.op == Op::RespOpen {
                            mark_resp_done(st);
                        }
                        frames.push(frame);
                    }
                    Out::Data(bytes, _) => {
                        let n = bytes.len() as u32;
                        if st.send_window < n || self.conn_send < n {
                            break;
                        }
                        let Some(Out::Data(bytes, flags)) = st.out.pop_front() else {
                            unreachable!()
                        };
                        st.send_window -= n;
                        self.conn_send -= n;
                        if flags.is_fin() {
                            mark_resp_done(st);
                        }
                        frames.push(Frame::data(id, flags, bytes));
                    }
                }
            }
        }
        for frame in frames {
            self.send(frame).await;
        }
    }
}

fn mark_resp_done(st: &mut HStream) {
    if let HKind::Http {
        req_done,
        resp_done,
        ..
    } = &mut st.kind
    {
        *resp_done = true;
        if *req_done {
            st.released = true;
        }
    }
}
