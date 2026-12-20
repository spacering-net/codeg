//! Relay access end to end: a real relay (`codeg_relay`, in-process on
//! 127.0.0.1 in access-key mode), the real host runtime (`RelayRuntime` with
//! its real relay links, sessions and tunnels, serving the real relay router
//! from `web::runtime::build_relay_router` over a test `AppState`), and a
//! Device written here that speaks the protocol from the other end
//! (`docs/relay-protocol.md` §5, §9, §10).
//!
//! What is not real: SpaceRing (a stand-in that is always signed out; these
//! tests only use self-hosted relays), the secret store (memory) and the
//! database (SQLite in memory). The link factory and the relay check are thin
//! wrappers over `RelayLink::spawn` and `probe_own_relay`, the same calls the
//! app's own adapters make.
//!
//! The relay learns of an armed pairing gate and of the device list
//! asynchronously, and says nothing to the Device until it has; so a Device
//! here knocks again on 4401 (gate not there yet) or 4403 (device not synced
//! yet) for a few seconds, like the Shell retrying a link that is seconds
//! old.

#![cfg(feature = "test-utils")]

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum_test::TestServer;
use codeg_lib::app_state::AppState;
use codeg_lib::db::test_helpers::fresh_in_memory_db;
use codeg_lib::relay::dto::{RelayApprovalRequest, RelayLinkState, RelaySrnAccount};
use codeg_lib::relay::identity::{IdentityStore, SecretBackend};
use codeg_lib::relay::link::{
    error_code, probe_own_relay, DataSocket, LinkConfig, LinkError, LinkEvent, OwnRelayProblem,
    RelayLink,
};
use codeg_lib::relay::runtime::ports::{
    AppPort, FixedRegions, LinkFactory, LinkHandle, OwnRelayProbe, RelayRouter, SrnConnection,
    SrnPort,
};
use codeg_lib::relay::runtime::{RelayRuntime, RuntimeDeps, Timing};
use codeg_lib::relay::srn::SelectedRegion;
use codeg_lib::web::event_bridge::{EventEmitter, WebEvent, WebEventBroadcaster};
use codeg_lib::web::router::build_router;
use codeg_lib::web::runtime::{build_relay_router, SharedWebRuntime};
use codeg_lib::web::shutdown::ShutdownSignal;
use codeg_relay::{start_local, Config, LocalRelay};
use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, close, generate_x25519_private_key, host_id_from_pk, prologue,
    reason, sas_code, token_hash, verify_noise_binding, Ctrl, DeviceAccepted, DeviceEntry,
    DeviceHello, Flags, Frame, HostIdentity, HttpOpen, Jwks, LinkRelay, Msg1Pair, Msg1Resume, Msg2,
    NoiseInitiator, NoiseTransport, Op, PairingLink, RespOpen, WsAccept, WsClose, WsOpen,
    PROTOCOL_VERSION, WS_PATH_EVENTS,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

/// The longest any one step may take.
const STEP: Duration = Duration::from_secs(20);
/// How often a condition nothing announces is looked at again, and the
/// pause between two knocks on a relay.
const POLL: Duration = Duration::from_millis(50);

const HOST_NAME: &str = "E2E Host";
const HOST_VERSION: &str = "0.0.0-e2e";
const BUILD_ID: &str = "e2e-build";
const USER_AGENT: &str = "codeg-relay-e2e";
/// The event WebSocket's subprotocol (`web::auth::WS_EVENT_PROTOCOL`).
const EVENTS_PROTOCOL: &str = "codeg-events";
/// A static page the test app serves.
const HELLO: &str = "hello through the relay\n";
const EMPTY_JSON: &[u8] = b"{}";
const DIRECT_TOKEN: &str = "direct-access-token";
/// WebSocket close codes without a constant in the protocol crate.
const NO_STATUS: u16 = 1005;
const ABNORMAL: u16 = 1006;

/// The data socket's type, which is also what a Device dials.
type DeviceSocket = DataSocket;

// ─── The host's parts ───────────────────────────────────────────────────

#[derive(Default)]
struct MemorySecrets {
    values: Mutex<HashMap<String, String>>,
}

impl SecretBackend for MemorySecrets {
    fn get(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.values.lock().unwrap().get(name).cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        self.values
            .lock()
            .unwrap()
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.values.lock().unwrap().remove(name);
        Ok(())
    }
}

/// Real relay links, shared by the runtime and the sessions opening data
/// connections on them (as the app's own link factory does).
struct RealLinks;

impl LinkFactory for RealLinks {
    fn spawn(
        &self,
        config: LinkConfig,
        identity: Arc<HostIdentity>,
        events: UnboundedSender<LinkEvent>,
    ) -> Arc<dyn LinkHandle> {
        let link = RelayLink::spawn(config, identity, events);
        let finished = link.finished();
        Arc::new(RealLink(Mutex::new(Some(Arc::new(link))), finished))
    }
}

/// Stopping takes the link out; it stops when its last holder lets go.
struct RealLink(
    Mutex<Option<Arc<RelayLink>>>,
    tokio::sync::watch::Receiver<bool>,
);

impl RealLink {
    fn current(&self) -> Option<Arc<RelayLink>> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl LinkHandle for RealLink {
    fn arm_pairing(&self, gate_hash: String, exp: i64) {
        if let Some(link) = self.current() {
            link.arm_pairing(gate_hash, exp);
        }
    }

    fn disarm_pairing(&self) {
        if let Some(link) = self.current() {
            link.disarm_pairing();
        }
    }

    fn sync_devices(&self, rev: u64, devices: Vec<DeviceEntry>) {
        if let Some(link) = self.current() {
            link.sync_devices(rev, devices);
        }
    }

    async fn open_data(&self, conn_id: &str, ticket: &str) -> Result<DataSocket, LinkError> {
        let link = self
            .current()
            .ok_or_else(|| LinkError::new(error_code::OTHER, "the relay link stopped"))?;
        link.open_data(conn_id, ticket).await
    }

    fn shutdown(&self) {
        let stopped = self.0.lock().unwrap().take();
        drop(stopped);
    }

    fn finished(&self) -> tokio::sync::watch::Receiver<bool> {
        self.1.clone()
    }
}

/// The real check of a self-hosted relay.
struct RealProbe;

#[async_trait]
impl OwnRelayProbe for RealProbe {
    async fn probe(&self, origin: &str, key: &str) -> Result<(), OwnRelayProblem> {
        probe_own_relay(origin, key).await.map(|_| ())
    }
}

/// SpaceRing, never signed in: only self-hosted relays here.
struct NoSpaceRing;

fn signed_out() -> LinkError {
    LinkError::new(error_code::SRN_SIGNED_OUT, "not signed in to SpaceRing")
}

#[async_trait]
impl SrnPort for NoSpaceRing {
    fn account(&self) -> RelaySrnAccount {
        RelaySrnAccount {
            signed_in: false,
            needs_scope: false,
            display_name: None,
        }
    }

    async fn check(&self) -> Result<(), LinkError> {
        Err(signed_out())
    }

    async fn register(&self, _identity: Arc<HostIdentity>, _name: &str) -> Result<(), LinkError> {
        Err(signed_out())
    }

    async fn connect(
        &self,
        _identity: Arc<HostIdentity>,
        _name: &str,
        _may_register: bool,
    ) -> Result<SrnConnection, LinkError> {
        Err(signed_out())
    }

    fn set_region(&self, _region: Option<SelectedRegion>) {}

    async fn relay_jwks(&self) -> Result<Jwks, String> {
        Err("signed out".into())
    }
}

/// The app: the real relay router over the test `AppState`; system
/// notifications are recorded.
struct TestApp {
    web: SharedWebRuntime,
    notes: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl AppPort for TestApp {
    async fn relay_router(
        &self,
        internal_token: String,
        shutdown: Arc<ShutdownSignal>,
    ) -> Result<RelayRouter, String> {
        Ok(RelayRouter {
            router: build_relay_router(&self.web, internal_token.clone(), shutdown),
            internal_token,
            build_id: BUILD_ID.to_string(),
        })
    }

    fn notify(&self, _title: String, body: String) {
        self.notes.lock().unwrap().push(body);
    }
}

// ─── Harness ────────────────────────────────────────────────────────────

/// A relay on 127.0.0.1 with a fresh access key. Every socket of these
/// tests comes from the same address: no per-address limits.
async fn start_relay() -> LocalRelay {
    let mut config = Config::new("http://127.0.0.1");
    config.tuning.preauth_concurrent_per_ip = 0;
    config.tuning.preauth_new_per_minute_per_ip = 0;
    config.tuning.gate_failures_per_minute_per_ip = 0;
    start_local(config).await.expect("the relay starts")
}

/// A Host with relay access switched on and no relay yet.
struct Host {
    runtime: Arc<RelayRuntime>,
    state: Arc<AppState>,
    events: broadcast::Receiver<WebEvent>,
    notes: Arc<Mutex<Vec<String>>>,
    static_dir: tempfile::TempDir,
    _data_dir: tempfile::TempDir,
}

impl Host {
    async fn start() -> Host {
        let data_dir = tempfile::tempdir().expect("data dir");
        let static_dir = tempfile::tempdir().expect("static dir");
        std::fs::write(static_dir.path().join("hello.txt"), HELLO).expect("static page");

        let db = fresh_in_memory_db().await;
        let conn = db.conn.clone();
        let state = Arc::new(AppState::new_for_test(db, data_dir.path().to_path_buf()));
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let events = broadcaster.subscribe();
        let notes = Arc::new(Mutex::new(Vec::new()));
        let app = Arc::new(TestApp {
            web: SharedWebRuntime {
                state: state.clone(),
                static_dir: static_dir.path().to_path_buf(),
            },
            notes: notes.clone(),
        });
        // A store of its own per Host; leaking one per test is fine.
        let identity: &'static IdentityStore = Box::leak(Box::new(IdentityStore::new(Arc::new(
            MemorySecrets::default(),
        ))));
        let runtime = RelayRuntime::new(RuntimeDeps {
            db: conn,
            emitter: EventEmitter::test_web_only(broadcaster),
            links: Arc::new(RealLinks),
            identity,
            srn: Arc::new(NoSpaceRing),
            probe: Arc::new(RealProbe),
            app,
            host_name: HOST_NAME.to_string(),
            host_version: HOST_VERSION.to_string(),
            regions: Arc::new(FixedRegions::new(
                codeg_lib::relay::srn_regions::builtin_config(),
            )),
            timing: Timing::default(),
        });
        runtime.start().await;
        // The web routes reach this Host's runtime, not the process's.
        let _ = state.relay_runtime.set(Arc::downgrade(&runtime));
        // Relay access comes on with the first relay switched on (added).
        Host {
            runtime,
            state,
            events,
            notes,
            static_dir,
            _data_dir: data_dir,
        }
    }

    /// Adds `relay` by its access link, as the settings page does, and
    /// waits for the link to log in. Returns the link id.
    async fn add_relay(&mut self, relay: &LocalRelay, name: &str) -> String {
        let link = relay.access_link().expect("an access-key relay");
        let status = self
            .runtime
            .add_own(&link, Some(name.to_string()))
            .await
            .expect("the relay is checked and added");
        assert_eq!(status.url.as_deref(), Some(relay.origin()));
        assert_eq!(status.name, name);
        let id = status.id;
        self.wait_until("the relay link to come online", |runtime| {
            runtime
                .status()
                .links
                .iter()
                .any(|link| link.id == id && link.state == RelayLinkState::Online)
                .then_some(())
        })
        .await;
        id
    }

    /// Waits until `check` finds something. Woken by the runtime's events,
    /// with a short tick for changes it does not announce.
    async fn wait_until<T>(
        &mut self,
        what: &str,
        mut check: impl FnMut(&RelayRuntime) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + STEP;
        loop {
            if let Some(found) = check(self.runtime.as_ref()) {
                return found;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}");
            let _ = tokio::time::timeout(left.min(POLL), self.events.recv()).await;
        }
    }

    /// The next approval request the person at this computer is shown.
    async fn approval(&mut self) -> RelayApprovalRequest {
        self.wait_until("an approval request", |runtime| {
            runtime.list_approvals().into_iter().next()
        })
        .await
    }

    /// Opens "Connect a device" and reads the QR link as a Device would.
    fn pairing_link(&self) -> PairingLink {
        let pairing = self.runtime.start_pairing("e2e").expect("pairing starts");
        PairingLink::decode(&pairing.link).expect("the Device reads the pairing link")
    }
}

// ─── The Device ─────────────────────────────────────────────────────────

/// A browser about to pair: its Noise key and device token `T`.
struct Device {
    name: &'static str,
    static_private: [u8; 32],
    token: [u8; 32],
}

/// What a paired Device keeps (§9.3 step 5).
struct Paired {
    host_id: String,
    host_noise_pk: [u8; 32],
    static_private: [u8; 32],
    token: [u8; 32],
    tag: String,
}

/// A finished handshake.
struct Opened {
    tunnel: DeviceTunnel,
    sas: String,
    msg2: Msg2,
}

impl Device {
    fn new(name: &'static str) -> Device {
        Device {
            name,
            static_private: generate_x25519_private_key(),
            token: rand::random(),
        }
    }

    /// The pairing msg1 for the data connection `conn_id`.
    fn pair_msg1(&self, link: &PairingLink, conn_id: &str) -> (NoiseInitiator, Vec<u8>) {
        let secret = link.secret().expect("pairing secret");
        let mut initiator = NoiseInitiator::pairing(
            &self.static_private,
            &link.host_noise_pk_bytes().expect("host Noise key"),
            &secret.psk(),
            &prologue(&link.host_id, conn_id),
        )
        .expect("Noise initiator");
        let payload = serde_json::to_vec(&Msg1Pair {
            proto: vec![PROTOCOL_VERSION],
            name: self.name.to_string(),
            ua: USER_AGENT.to_string(),
            token_hash: token_hash(&self.token),
        })
        .expect("msg1 payload");
        let msg1 = initiator.write_msg1(&payload).expect("msg1");
        (initiator, msg1)
    }

    /// Passes the relay's gate and runs the pairing handshake; `Err` is the
    /// close code the connection ended with instead of msg2.
    async fn begin_pairing(&self, link: &PairingLink, relay_url: &str) -> Result<Opened, u16> {
        let (socket, conn_id) = knock_until_accepted(
            relay_url,
            &link.host_id,
            &pair_hello(link),
            close::BAD_CREDENTIAL,
        )
        .await;
        let (initiator, msg1) = self.pair_msg1(link, &conn_id);
        handshake(socket, initiator, msg1).await
    }

    /// After the approval: `pair.ok`, then `ready`.
    async fn finish_pairing(&self, link: &PairingLink, tunnel: &mut DeviceTunnel) -> Paired {
        let (tag, relays) = match tunnel.ctrl().await {
            Ctrl::PairOk { tag, relays } => (tag, relays),
            other => panic!("expected pair.ok, got {other:?}"),
        };
        assert_eq!(relays, link.relays, "pair.ok lists the Host's relays");
        tunnel.expect_ready().await;
        Paired {
            host_id: link.host_id.clone(),
            host_noise_pk: link.host_noise_pk_bytes().expect("host Noise key"),
            static_private: self.static_private,
            token: self.token,
            tag,
        }
    }
}

impl Paired {
    fn resume_hello(&self) -> DeviceHello {
        DeviceHello::Resume {
            v: PROTOCOL_VERSION,
            tag: self.tag.clone(),
            token: b64u_encode(self.token),
        }
    }

    fn resume_msg1(&self, conn_id: &str) -> (NoiseInitiator, Vec<u8>) {
        let mut initiator = NoiseInitiator::resume(
            &self.static_private,
            &self.host_noise_pk,
            &prologue(&self.host_id, conn_id),
        )
        .expect("Noise initiator");
        let payload = serde_json::to_vec(&Msg1Resume {
            proto: vec![PROTOCOL_VERSION],
            tag: self.tag.clone(),
        })
        .expect("msg1 payload");
        let msg1 = initiator.write_msg1(&payload).expect("msg1");
        (initiator, msg1)
    }

    /// Reconnects through `relay_url` (§9.4) up to `ready`.
    async fn resume(&self, relay_url: &str) -> DeviceTunnel {
        let (socket, conn_id) = knock_until_accepted(
            relay_url,
            &self.host_id,
            &self.resume_hello(),
            close::REFUSED,
        )
        .await;
        let (initiator, msg1) = self.resume_msg1(&conn_id);
        let Opened {
            mut tunnel, msg2, ..
        } = handshake(socket, initiator, msg1)
            .await
            .unwrap_or_else(|code| panic!("the Host refused the resume with {code}"));
        assert_eq!(msg2.host_name, HOST_NAME);
        tunnel.expect_ready().await;
        tunnel
    }

    /// Knocks with `resume` until the relay itself refuses it (it does once
    /// its device list no longer has this device); returns the close code.
    async fn resume_refused_at_relay(&self, relay_url: &str) -> u16 {
        let deadline = Instant::now() + STEP;
        loop {
            match knock(relay_url, &self.host_id, &self.resume_hello()).await {
                Err(code) => return code,
                // The relay has not heard of the removal yet; the Host
                // refuses this one itself.
                Ok((socket, _)) => {
                    drop(socket);
                    assert!(
                        Instant::now() < deadline,
                        "the relay kept letting a removed device through"
                    );
                    tokio::time::sleep(POLL).await;
                }
            }
        }
    }
}

fn pair_hello(link: &PairingLink) -> DeviceHello {
    let secret = link.secret().expect("pairing secret");
    DeviceHello::Pair {
        v: PROTOCOL_VERSION,
        gate: b64u_encode(secret.gate()),
    }
}

/// `ws://…` for a loopback relay origin.
fn ws_origin(relay_url: &str) -> String {
    let rest = relay_url
        .strip_prefix("http://")
        .unwrap_or_else(|| panic!("a loopback relay origin, got {relay_url}"));
    format!("ws://{rest}")
}

/// Opens `/v1/connect/{hostId}`, sends the first frame and waits for
/// `accepted` (§5): the socket spliced with the Host's data connection and
/// the connection id, or the close code the relay answered instead.
async fn knock(
    relay_url: &str,
    host_id: &str,
    hello: &DeviceHello,
) -> Result<(DeviceSocket, String), u16> {
    let url = format!("{}/v1/connect/{host_id}", ws_origin(relay_url));
    let (mut socket, _) = within("connecting to the relay", connect_async(url))
        .await
        .expect("the relay takes the device connection");
    let hello = serde_json::to_string(hello).expect("hello");
    socket.send(Message::text(hello)).await.expect("send hello");
    loop {
        match next_message(&mut socket).await {
            Some(Message::Text(text)) => {
                let accepted: DeviceAccepted =
                    serde_json::from_str(text.as_str()).expect("accepted");
                return Ok((socket, accepted.conn_id));
            }
            Some(Message::Close(frame)) => return Err(close_code(frame)),
            Some(_) => continue,
            None => return Err(ABNORMAL),
        }
    }
}

/// [`knock`] again while the relay answers `retry_on` (it has not got the
/// gate or the device list yet), for at most one step.
async fn knock_until_accepted(
    relay_url: &str,
    host_id: &str,
    hello: &DeviceHello,
    retry_on: u16,
) -> (DeviceSocket, String) {
    let deadline = Instant::now() + STEP;
    loop {
        match knock(relay_url, host_id, hello).await {
            Ok(accepted) => return accepted,
            // Before the Host's first device list a relay answers 4404.
            Err(code)
                if (code == retry_on || code == close::HOST_OFFLINE)
                    && Instant::now() < deadline =>
            {
                tokio::time::sleep(POLL).await;
            }
            Err(code) => panic!("the relay closed the device connection with {code}"),
        }
    }
}

/// Sends msg1 and reads msg2; `Err` is the close code instead.
async fn handshake(
    mut socket: DeviceSocket,
    mut initiator: NoiseInitiator,
    msg1: Vec<u8>,
) -> Result<Opened, u16> {
    socket.send(Message::binary(msg1)).await.expect("send msg1");
    let message = loop {
        match next_message(&mut socket).await {
            Some(Message::Binary(bytes)) => break bytes,
            Some(Message::Close(frame)) => return Err(close_code(frame)),
            Some(_) => continue,
            None => return Err(ABNORMAL),
        }
    };
    let payload = initiator.read_msg2(&message).expect("msg2");
    let sas = sas_code(&initiator.handshake_hash().expect("handshake hash"));
    let msg2: Msg2 = serde_json::from_slice(&payload).expect("msg2 payload");
    let noise = initiator.into_transport().expect("Noise transport");
    Ok(Opened {
        tunnel: DeviceTunnel::new(socket, noise),
        sas,
        msg2,
    })
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(STEP, future).await {
        Ok(value) => value,
        Err(_) => panic!("timed out: {what}"),
    }
}

/// The next message, `None` once the socket ended.
async fn next_message(socket: &mut DeviceSocket) -> Option<Message> {
    match within("the next WebSocket message", socket.next()).await {
        Some(Ok(message)) => Some(message),
        Some(Err(_)) | None => None,
    }
}

fn close_code(frame: Option<CloseFrame>) -> u16 {
    frame.map_or(NO_STATUS, |frame| u16::from(frame.code))
}

/// An HTTP response read off the tunnel.
struct Fetched {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// `RESP_OPEN` carried `FIN`: no body follows.
    bodiless: bool,
}

impl Fetched {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "not JSON ({error}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

enum Event {
    Frame(Frame),
    Closed(u16),
}

/// The Device's side of a tunnel (§10).
struct DeviceTunnel {
    socket: DeviceSocket,
    noise: NoiseTransport,
    next_stream: u32,
    /// CTRL that arrived while a stream was being read.
    controls: VecDeque<Ctrl>,
}

impl DeviceTunnel {
    fn new(socket: DeviceSocket, noise: NoiseTransport) -> DeviceTunnel {
        DeviceTunnel {
            socket,
            noise,
            next_stream: 1,
            controls: VecDeque::new(),
        }
    }

    async fn send(&mut self, frame: Frame) {
        let message = self.noise.encrypt_frame(&frame).expect("encrypt");
        self.socket
            .send(Message::binary(message))
            .await
            .expect("send a tunnel frame");
    }

    /// For frames that may meet a closing tunnel (PONG, CREDIT).
    async fn send_if_open(&mut self, frame: Frame) {
        if let Ok(message) = self.noise.encrypt_frame(&frame) {
            let _ = self.socket.send(Message::binary(message)).await;
        }
    }

    /// The next frame worth looking at: REKEY applied, PING answered,
    /// PONG and CREDIT passed over.
    async fn event(&mut self) -> Event {
        loop {
            let bytes = match next_message(&mut self.socket).await {
                Some(Message::Binary(bytes)) => bytes,
                Some(Message::Close(frame)) => return Event::Closed(close_code(frame)),
                Some(_) => continue,
                None => return Event::Closed(ABNORMAL),
            };
            let frame = self.noise.decrypt_frame(&bytes).expect("decrypt a frame");
            match frame.op {
                Op::Rekey => self.noise.rekey_incoming(),
                Op::Ping => {
                    let data = frame.ping_data().expect("ping");
                    self.send_if_open(Frame::pong(data)).await;
                }
                Op::Pong | Op::Credit => {}
                _ => return Event::Frame(frame),
            }
        }
    }

    async fn frame(&mut self) -> Frame {
        match self.event().await {
            Event::Frame(frame) => frame,
            Event::Closed(code) => panic!("the tunnel closed with {code}"),
        }
    }

    /// The next CTRL message.
    async fn ctrl(&mut self) -> Ctrl {
        if let Some(control) = self.controls.pop_front() {
            return control;
        }
        let frame = self.frame().await;
        assert_eq!(
            frame.op,
            Op::Ctrl,
            "expected CTRL on stream {}",
            frame.stream
        );
        frame.parse_ctrl().expect("CTRL")
    }

    /// `ready`, after any `relays.update`.
    async fn expect_ready(&mut self) {
        loop {
            match self.ctrl().await {
                Ctrl::Ready {
                    host_version,
                    build_id,
                    host_name,
                } => {
                    assert_eq!(host_version, HOST_VERSION);
                    assert_eq!(build_id, BUILD_ID);
                    assert_eq!(host_name, HOST_NAME);
                    return;
                }
                Ctrl::RelaysUpdate { .. } => {}
                other => panic!("expected ready, got {other:?}"),
            }
        }
    }

    /// The next frame of stream `id`; CTRL arriving meanwhile is kept.
    async fn frame_on(&mut self, id: u32) -> Frame {
        loop {
            let frame = self.frame().await;
            if frame.op == Op::Ctrl {
                self.controls.push_back(frame.parse_ctrl().expect("CTRL"));
                continue;
            }
            assert_eq!(frame.stream, id, "a {:?} frame of another stream", frame.op);
            return frame;
        }
    }

    fn open_stream(&mut self) -> u32 {
        let id = self.next_stream;
        self.next_stream += 2;
        id
    }

    /// Credits a consumed `DATA` frame (§10.2).
    async fn consume(&mut self, frame: &Frame) {
        if frame.op == Op::Data && !frame.payload.is_empty() {
            let bytes = u32::try_from(frame.payload.len()).expect("frame size");
            self.send_if_open(Frame::credit(frame.stream, bytes)).await;
        }
    }

    /// One HTTP exchange on a new stream. Bodies stay within one window.
    async fn fetch(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Fetched {
        let id = self.open_stream();
        let mut header_list: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        if let Some(body) = body {
            header_list.push(("content-length".to_string(), body.len().to_string()));
        }
        let open = HttpOpen {
            method: method.to_string(),
            path: path.to_string(),
            query: String::new(),
            headers: header_list,
        };
        let flags = if body.is_some() {
            Flags::NONE
        } else {
            Flags::FIN
        };
        self.send(Frame::json(Op::HttpOpen, flags, id, &open).expect("HTTP_OPEN"))
            .await;
        if let Some(body) = body {
            let chunks: Vec<&[u8]> = body.chunks(16 * 1024).collect();
            if chunks.is_empty() {
                self.send(Frame::data(id, Flags::FIN, Vec::new())).await;
            }
            for (index, chunk) in chunks.iter().enumerate() {
                let flags = if index + 1 == chunks.len() {
                    Flags::FIN
                } else {
                    Flags::NONE
                };
                self.send(Frame::data(id, flags, chunk.to_vec())).await;
            }
        }

        let head = self.frame_on(id).await;
        assert_eq!(head.op, Op::RespOpen, "{method} {path}: expected RESP_OPEN");
        let open: RespOpen = head.parse_json().expect("RESP_OPEN");
        let mut response = Fetched {
            status: open.status,
            headers: open.headers,
            body: Vec::new(),
            bodiless: head.flags.is_fin(),
        };
        if response.bodiless {
            return response;
        }
        loop {
            let frame = self.frame_on(id).await;
            assert_eq!(frame.op, Op::Data, "{method} {path}: expected DATA");
            self.consume(&frame).await;
            response.body.extend_from_slice(&frame.payload);
            if frame.flags.is_fin() {
                return response;
            }
        }
    }

    /// Sends `WS_OPEN` on a new stream; returns the stream and the answer.
    async fn open_ws(&mut self, path: &str, protocols: &[&str]) -> (u32, Frame) {
        let id = self.open_stream();
        let open = WsOpen {
            path: path.to_string(),
            query: String::new(),
            protocols: protocols.iter().map(|p| (*p).to_string()).collect(),
        };
        self.send(Frame::json(Op::WsOpen, Flags::NONE, id, &open).expect("WS_OPEN"))
            .await;
        let answer = self.frame_on(id).await;
        (id, answer)
    }

    /// The next WebSocket message of stream `id`: whether it is binary, and
    /// its bytes.
    async fn ws_message(&mut self, id: u32) -> (bool, Vec<u8>) {
        let mut message = Vec::new();
        loop {
            let frame = self.frame_on(id).await;
            assert_eq!(frame.op, Op::Data, "expected a WebSocket message");
            self.consume(&frame).await;
            message.extend_from_slice(&frame.payload);
            if frame.flags.is_fin() {
                return (frame.flags.is_binary(), message);
            }
        }
    }

    /// Reads stream `id` until the Host ends it (`WS_CLOSE` or `RESET`).
    async fn ws_ended(&mut self, id: u32) -> Op {
        loop {
            let frame = self.frame_on(id).await;
            match frame.op {
                Op::Data => self.consume(&frame).await,
                Op::WsClose | Op::Reset => return frame.op,
                other => panic!("unexpected {other:?} on WebSocket stream {id}"),
            }
        }
    }

    /// Reads until the tunnel ends: the CTRL messages on the way, and the
    /// close code.
    async fn until_closed(&mut self) -> (Vec<Ctrl>, u16) {
        let mut controls: Vec<Ctrl> = self.controls.drain(..).collect();
        loop {
            match self.event().await {
                Event::Frame(frame) if frame.op == Op::Ctrl => {
                    controls.push(frame.parse_ctrl().expect("CTRL"));
                }
                Event::Frame(frame) => self.consume(&frame).await,
                Event::Closed(code) => return (controls, code),
            }
        }
    }

    /// The Device leaves: a close frame, then whatever the relay answers.
    async fn close(mut self) {
        let _ = self.socket.close(None).await;
        let drained = async { while let Some(Ok(_)) = self.socket.next().await {} };
        let _ = tokio::time::timeout(STEP, drained).await;
    }
}

/// Pairs `device` through the first relay of a fresh pairing link, with
/// the person at the Host comparing the code and allowing it.
async fn pair_device(host: &mut Host, device: &Device) -> (Paired, DeviceTunnel) {
    let link = host.pairing_link();
    let Opened {
        mut tunnel, sas, ..
    } = device
        .begin_pairing(&link, &link.relays[0].url)
        .await
        .unwrap_or_else(|code| panic!("the pairing handshake ended with {code}"));
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    let approval = host.approval().await;
    assert_eq!(
        approval.sas.as_deref(),
        Some(sas.as_str()),
        "both sides show the same code"
    );
    host.runtime
        .decide_approval(&approval.id, true)
        .expect("the person allows the device");
    let paired = device.finish_pairing(&link, &mut tunnel).await;
    (paired, tunnel)
}

// ─── Scenarios ──────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_pairs_and_reaches_the_app_through_the_tunnel() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    let link_id = host.add_relay(&relay, "Relay A").await;

    // The QR link points at the relay's Shell and names this Host.
    let pairing = host.runtime.start_pairing("e2e").expect("pairing starts");
    assert!(
        pairing
            .link
            .starts_with(&format!("{}/#pair=", relay.origin())),
        "{}",
        pairing.link
    );
    let link = PairingLink::decode(&pairing.link).expect("the Device reads the pairing link");
    assert_eq!(Some(link.host_id.clone()), host.runtime.status().host_id);
    assert_eq!(link.name, HOST_NAME);
    assert_eq!(
        link.relays,
        vec![LinkRelay {
            id: link_id.clone(),
            url: relay.origin().to_string(),
        }]
    );

    // Handshake, then the approval with the same code on both sides.
    let device = Device::new("E2E Phone");
    let Opened {
        mut tunnel,
        sas,
        msg2,
    } = device
        .begin_pairing(&link, &link.relays[0].url)
        .await
        .unwrap_or_else(|code| panic!("the pairing handshake ended with {code}"));
    // msg2 names the Host's identity key and binds its Noise key to it.
    let host_pk: [u8; 32] = b64u_decode_array(&msg2.host_pk).expect("hostPk is 32 bytes");
    let noise_sig: [u8; 64] = b64u_decode_array(&msg2.noise_sig).expect("noiseSig is 64 bytes");
    assert_eq!(host_id_from_pk(&host_pk), link.host_id);
    let host_noise_pk = link
        .host_noise_pk_bytes()
        .expect("the link names the Noise key");
    assert!(verify_noise_binding(&host_pk, &host_noise_pk, &noise_sig));
    assert_eq!(
        msg2,
        Msg2 {
            proto: PROTOCOL_VERSION,
            host_version: HOST_VERSION.to_string(),
            build_id: BUILD_ID.to_string(),
            host_name: HOST_NAME.to_string(),
            caps: Vec::new(),
            host_pk: msg2.host_pk.clone(),
            noise_sig: msg2.noise_sig.clone(),
        }
    );
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    let approval = host.approval().await;
    assert_eq!(
        approval.sas.as_deref(),
        Some(sas.as_str()),
        "both sides show the same code"
    );
    assert_eq!(approval.device_name, "E2E Phone");
    assert_eq!(approval.user_agent, USER_AGENT);
    assert_eq!(approval.relay_id, link_id);
    assert_eq!(approval.relay_name, "Relay A");
    let notes = host.notes.clone();
    host.wait_until("the system notification", |_| {
        notes
            .lock()
            .unwrap()
            .iter()
            .any(|note| note.contains(&sas))
            .then_some(())
    })
    .await;
    host.runtime
        .decide_approval(&approval.id, true)
        .expect("the person allows the device");
    device.finish_pairing(&link, &mut tunnel).await;

    let devices = host.runtime.list_devices().await.expect("devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "E2E Phone");
    assert_eq!(devices[0].user_agent, USER_AGENT);
    // Online, and through which relay, only once the Device has sent a frame
    // that decrypts (S3.10): checked after the first request below.
    assert!(host.runtime.list_approvals().is_empty());

    // An API call.
    let health = tunnel
        .fetch(
            "POST",
            "/api/health",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(health.status, 200);
    assert_eq!(
        health.json(),
        json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "nativeContract": 1,
            "relayHostId": host.runtime.status().host_id.expect("an identity"),
        })
    );
    let devices = host.runtime.list_devices().await.expect("devices");
    assert!(devices[0].online, "the request proved the Device");
    assert_eq!(devices[0].via_relay_id.as_deref(), Some(link_id.as_str()));

    // A static page, and the same with HEAD.
    let page = tunnel.fetch("GET", "/hello.txt", &[], None).await;
    assert_eq!(page.status, 200);
    assert_eq!(page.body, HELLO.as_bytes());
    assert!(
        page.header("content-type")
            .is_some_and(|value| value.starts_with("text/plain")),
        "{:?}",
        page.headers
    );
    let head = tunnel.fetch("HEAD", "/hello.txt", &[], None).await;
    assert_eq!(head.status, 200);
    assert!(head.bodiless, "a HEAD response carries no body");
    assert!(head.body.is_empty());

    // A request body that the app acts on: the folder it opens is listed.
    let folder = tempfile::tempdir().expect("folder");
    let request = serde_json::to_vec(&json!({"path": folder.path().to_string_lossy()}))
        .expect("request body");
    let opened = tunnel
        .fetch(
            "POST",
            "/api/open_folder",
            &[("content-type", "application/json")],
            Some(request.as_slice()),
        )
        .await;
    assert_eq!(
        opened.status,
        200,
        "{}",
        String::from_utf8_lossy(&opened.body)
    );
    let opened = opened.json();
    let listed = tunnel
        .fetch(
            "POST",
            "/api/list_open_folders",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(listed.status, 200);
    let listed = listed.json();
    assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
    assert_eq!(listed[0]["path"], opened["path"]);

    // What a relayed device may not reach.
    let forbidden = tunnel
        .fetch(
            "POST",
            "/api/relay_get_status",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(forbidden.status, 403);
    assert!(
        String::from_utf8_lossy(&forbidden.body).contains("relay_forbidden"),
        "{}",
        String::from_utf8_lossy(&forbidden.body)
    );

    // The event WebSocket: accepted with its subprotocol, `__ready__` first.
    let (events, accept) = tunnel.open_ws(WS_PATH_EVENTS, &[EVENTS_PROTOCOL]).await;
    assert_eq!(accept.op, Op::WsAccept);
    assert_eq!(
        accept
            .parse_json::<WsAccept>()
            .expect("WS_ACCEPT")
            .protocol
            .as_deref(),
        Some(EVENTS_PROTOCOL)
    );
    let (binary, first) = tunnel.ws_message(events).await;
    assert!(!binary, "the event stream speaks text");
    let first: Value = serde_json::from_slice(&first).expect("JSON event");
    assert_eq!(first, json!({"channel": "__ready__", "payload": null}));
    let goodbye = WsClose {
        code: 1000,
        reason: String::new(),
    };
    tunnel
        .send(Frame::json(Op::WsClose, Flags::NONE, events, &goodbye).expect("WS_CLOSE"))
        .await;
    tunnel.ws_ended(events).await;

    // The tunnel is still good after the WebSocket.
    let again = tunnel
        .fetch(
            "POST",
            "/api/health",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(again.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_resumes_after_its_tunnel_drops() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    let link_id = host.add_relay(&relay, "Relay A").await;
    let device = Device::new("E2E Laptop");
    let (paired, tunnel) = pair_device(&mut host, &device).await;

    tunnel.close().await;
    host.wait_until("the device to go offline", |runtime| {
        (runtime.status().online_devices == 0).then_some(())
    })
    .await;

    let mut tunnel = paired.resume(relay.origin()).await;
    let health = tunnel
        .fetch(
            "POST",
            "/api/health",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(health.status, 200);
    let page = tunnel.fetch("GET", "/hello.txt", &[], None).await;
    assert_eq!(page.body, HELLO.as_bytes());

    host.wait_until("the device to be online again", |runtime| {
        (runtime.status().online_devices == 1).then_some(())
    })
    .await;
    let devices = host.runtime.list_devices().await.expect("devices");
    assert_eq!(devices.len(), 1, "a resume stores nothing new");
    assert!(devices[0].online);
    assert!(devices[0].last_seen_at.is_some());
    assert_eq!(devices[0].via_relay_id.as_deref(), Some(link_id.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_is_recorded_only_once_the_device_sends_a_frame() {
    use codeg_lib::db::service::relay_service;
    use sea_orm::ConnectionTrait;

    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let device = Device::new("E2E Laptop");
    let (paired, tunnel) = pair_device(&mut host, &device).await;
    tunnel.close().await;
    host.wait_until("the device to go offline", |runtime| {
        (runtime.status().online_devices == 0).then_some(())
    })
    .await;

    // As if it had been away for a while.
    let db = host.state.db.conn.clone();
    db.execute_unprepared("UPDATE relay_device SET inactive_hours = 100")
        .await
        .expect("age the device");
    let inactive = |db: sea_orm::DatabaseConnection| async move {
        relay_service::list_relay_devices(&db)
            .await
            .expect("devices")[0]
            .inactive_hours
    };

    // The handshake alone (all a replayed msg1 gets) records nothing.
    let mut tunnel = paired.resume(relay.origin()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(inactive(db.clone()).await, 100);

    // A frame that decrypts does.
    tunnel.send(Frame::ping(1u64.to_be_bytes())).await;
    let deadline = Instant::now() + STEP;
    while inactive(db.clone()).await != 0 {
        assert!(Instant::now() < deadline, "the resume was never recorded");
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_racing_one_pairing_secret_one_wins_and_the_other_gets_4410() {
    let relay_a = start_relay().await;
    let relay_b = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay_a, "Relay A").await;
    host.add_relay(&relay_b, "Relay B").await;

    let link = host.pairing_link();
    assert_eq!(link.relays.len(), 2, "both relays are in the link");
    let phone = Device::new("E2E Phone");
    let tablet = Device::new("E2E Tablet");

    // Both pass a gate (one relay each) before either proves the secret.
    let hello = pair_hello(&link);
    let ((socket_a, conn_a), (socket_b, conn_b)) = tokio::join!(
        knock_until_accepted(
            &link.relays[0].url,
            &link.host_id,
            &hello,
            close::BAD_CREDENTIAL
        ),
        knock_until_accepted(
            &link.relays[1].url,
            &link.host_id,
            &hello,
            close::BAD_CREDENTIAL
        ),
    );
    let (initiator_a, msg1_a) = phone.pair_msg1(&link, &conn_a);
    let (initiator_b, msg1_b) = tablet.pair_msg1(&link, &conn_b);
    let (a, b) = tokio::join!(
        handshake(socket_a, initiator_a, msg1_a),
        handshake(socket_b, initiator_b, msg1_b),
    );
    let (winner, opened, loser_code) = match (a, b) {
        (Ok(opened), Err(code)) => (&phone, opened, code),
        (Err(code), Ok(opened)) => (&tablet, opened, code),
        (Ok(_), Ok(_)) => panic!("both devices won the same pairing secret"),
        (Err(a), Err(b)) => panic!("neither device won the pairing secret: {a}, {b}"),
    };
    assert_eq!(loser_code, close::PAIR_SUPERSEDED);

    let Opened {
        mut tunnel, sas, ..
    } = opened;
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    let approval = host.approval().await;
    assert_eq!(host.runtime.list_approvals().len(), 1, "one approval only");
    assert_eq!(approval.sas.as_deref(), Some(sas.as_str()));
    assert_eq!(approval.device_name, winner.name);
    host.runtime
        .decide_approval(&approval.id, true)
        .expect("the person allows the device");
    winner.finish_pairing(&link, &mut tunnel).await;

    let devices = host.runtime.list_devices().await.expect("devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, winner.name);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_denied_device_is_told_and_not_stored() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;

    let link = host.pairing_link();
    let device = Device::new("E2E Stranger");
    let Opened { mut tunnel, .. } = device
        .begin_pairing(&link, &link.relays[0].url)
        .await
        .unwrap_or_else(|code| panic!("the pairing handshake ended with {code}"));
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    let approval = host.approval().await;
    host.runtime
        .decide_approval(&approval.id, false)
        .expect("the person denies the device");

    let (controls, code) = tunnel.until_closed().await;
    assert_eq!(
        controls,
        vec![Ctrl::PairDenied {
            reason: reason::DENIED.to_string(),
        }]
    );
    // The Host closes with 1000; the relay passes on only 4xxx codes.
    assert_eq!(code, close::GOING_AWAY);
    assert!(host.runtime.list_approvals().is_empty());
    assert!(host
        .runtime
        .list_devices()
        .await
        .expect("devices")
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_device_closes_its_tunnel_and_the_relay_refuses_its_resume() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let device = Device::new("E2E Phone");
    let (paired, mut tunnel) = pair_device(&mut host, &device).await;
    let health = tunnel
        .fetch(
            "POST",
            "/api/health",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(health.status, 200);

    let devices = host.runtime.list_devices().await.expect("devices");
    host.runtime
        .remove_device(devices[0].id)
        .await
        .expect("the device is removed");

    let (controls, code) = tunnel.until_closed().await;
    assert!(
        controls.contains(&Ctrl::Bye {
            reason: reason::REVOKED.to_string(),
        }),
        "{controls:?}"
    );
    assert_eq!(code, close::GOING_AWAY);
    assert_eq!(host.runtime.status().online_devices, 0);

    // The relay itself no longer lets the device in.
    assert_eq!(
        paired.resume_refused_at_relay(relay.origin()).await,
        close::REFUSED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switching_relay_access_off_closes_tunnels_but_not_direct_access() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    let link_id = host.add_relay(&relay, "Relay A").await;
    assert!(
        host.runtime.status().host_id.is_some(),
        "switching a relay on makes the identity"
    );
    let device = Device::new("E2E Phone");
    let (_paired, mut tunnel) = pair_device(&mut host, &device).await;
    // A live socket of the relay router, which turning off ends too.
    let (_, accept) = tunnel.open_ws(WS_PATH_EVENTS, &[EVENTS_PROTOCOL]).await;
    assert_eq!(accept.op, Op::WsAccept);

    // Switching the only relay off switches relay access off.
    host.runtime
        .update_own(&link_id, None, Some(false))
        .await
        .expect("the relay switches off");
    let status = host.runtime.status();
    assert!(!status.enabled);
    assert!(status
        .links
        .iter()
        .all(|link| link.state == RelayLinkState::Off));

    // The tunnel just ends with 1001: no `bye`, nothing else.
    let (controls, code) = tunnel.until_closed().await;
    assert_eq!(code, close::GOING_AWAY);
    assert!(
        controls
            .iter()
            .all(|control| matches!(control, Ctrl::RelaysUpdate { .. })),
        "{controls:?}"
    );
    assert_eq!(host.runtime.status().online_devices, 0);

    // Direct access runs on the same app state, untouched.
    let direct = TestServer::new(build_router(
        host.state.clone(),
        DIRECT_TOKEN.to_string(),
        host.static_dir.path().to_path_buf(),
        Arc::new(ShutdownSignal::new()),
    ))
    .expect("direct router");
    let health = direct
        .post("/api/health")
        .add_header("authorization", format!("Bearer {DIRECT_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(health.status_code(), 200);
    let page = direct.get("/hello.txt").await;
    assert_eq!(page.status_code(), 200);
    assert_eq!(page.text(), HELLO);
}

/// The Host's direct access, listening on a LAN address, over the same app
/// state as its relay router.
fn direct_access(host: &Host) -> TestServer {
    host.state.web_server_state.mark_externally_running(
        "192.168.1.5".into(),
        3080,
        DIRECT_TOKEN.into(),
    );
    TestServer::new(build_router(
        host.state.clone(),
        DIRECT_TOKEN.to_string(),
        host.static_dir.path().to_path_buf(),
        Arc::new(ShutdownSignal::new()),
    ))
    .expect("direct router")
}

/// The groups of the Host's relay devices and direct-access devices.
/// Waits until the host has no devices of either kind: a removal closes the
/// tunnels first, then the rows go.
async fn until_no_devices(host: &Host) {
    within("the devices go", async {
        loop {
            let (relay_groups, direct_groups) = device_groups(host).await;
            if relay_groups.is_empty() && direct_groups.is_empty() {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
}

async fn device_groups(host: &Host) -> (Vec<Option<String>>, Vec<Option<String>>) {
    let relay = host
        .runtime
        .list_devices()
        .await
        .expect("relay devices")
        .into_iter()
        .map(|device| device.group)
        .collect();
    let direct =
        codeg_lib::db::service::direct_device_service::list_direct_devices(&host.state.db.conn)
            .await
            .expect("direct devices")
            .into_iter()
            .map(|device| device.device_group)
            .collect();
    (relay, direct)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_paired_through_a_relay_adds_direct_access_and_goes_as_one() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let direct = direct_access(&host);
    let device = Device::new("E2E Phone");
    let (_paired, mut tunnel) = pair_device(&mut host, &device).await;

    // Through its tunnel, moments after the person let it in: not asked.
    let route = tunnel
        .fetch(
            "POST",
            "/api/native/direct-route",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(
        route.status,
        200,
        "{}",
        String::from_utf8_lossy(&route.body)
    );
    let route = route.json();
    assert_eq!(route["urls"], json!(["http://192.168.1.5:3080"]));
    let host_id = host.runtime.status().host_id.expect("an identity");
    assert_eq!(route["relayHostId"], json!(host_id));
    let token = route["token"].as_str().expect("a device token").to_string();
    assert!(token.starts_with("cdt_"));

    // The token works over direct access, where health names the identity.
    let health = direct
        .post("/api/health")
        .authorization_bearer(&token)
        .json(&json!({}))
        .await;
    assert_eq!(health.status_code(), 200);
    assert_eq!(health.json::<Value>()["relayHostId"], json!(host_id));

    // One group, both ways in.
    let (relay_groups, direct_groups) = device_groups(&host).await;
    assert_eq!(relay_groups.len(), 1);
    assert!(relay_groups[0].is_some());
    assert_eq!(direct_groups, relay_groups);

    // Asking again is the person's call: it waits for them.
    let again = tunnel.fetch(
        "POST",
        "/api/native/direct-route",
        &[("content-type", "application/json")],
        Some(EMPTY_JSON),
    );
    let deny = async {
        let request = loop {
            if let Some(request) = host.state.direct_pairing.list_approvals().pop() {
                break request;
            }
            tokio::time::sleep(POLL).await;
        };
        let wire = serde_json::to_value(&request).expect("approval request");
        assert_eq!(wire["adds"], "lan");
        host.state
            .direct_pairing
            .decide(&request.id, false)
            .await
            .expect("the person denies it");
    };
    let (again, ()) = within("the second direct route", async {
        tokio::join!(again, deny)
    })
    .await;
    assert_eq!(again.status, 403);

    // Removing the phone's direct-access device takes its relay device too.
    let id = route["id"].as_i64().expect("device id");
    direct
        .post("/api/direct_devices_remove")
        .authorization_bearer(DIRECT_TOKEN)
        .json(&json!({ "id": id }))
        .await
        .assert_status_ok();
    let (_, code) = tunnel.until_closed().await;
    assert_eq!(code, close::GOING_AWAY);
    until_no_devices(&host).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_direct_access_phone_gets_a_relay_pairing_of_its_own() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let direct = direct_access(&host);

    // The phone came in directly, with the shared token.
    let registered = direct
        .post("/api/direct_devices_register")
        .authorization_bearer(DIRECT_TOKEN)
        .json(&json!({ "name": "E2E Phone" }))
        .await;
    registered.assert_status_ok();
    let registered: Value = registered.json();
    let host_id = host.runtime.status().host_id.expect("an identity");
    assert_eq!(registered["relayHostId"], json!(host_id));
    let token = registered["token"]
        .as_str()
        .expect("device token")
        .to_string();

    // It asks for a relay route for the key it will pair with.
    let phone = Device::new("E2E Phone");
    let phone_pk = codeg_relay_proto::x25519_public_key(&phone.static_private).expect("key");
    let route = direct
        .post("/api/native/relay-route")
        .authorization_bearer(&token)
        .json(&json!({ "noisePk": b64u_encode(phone_pk) }))
        .await;
    route.assert_status_ok();
    let route: Value = route.json();
    assert_eq!(route["relayHostId"], json!(host_id));
    let link = PairingLink::decode(route["link"].as_str().expect("a link")).expect("link");

    // Nobody else gets in with it: no dialog ever showed this code.
    let stranger = Device::new("E2E Stranger");
    assert!(stranger
        .begin_pairing(&link, &link.relays[0].url)
        .await
        .is_err());

    // The phone pairs without the person being asked, into its group.
    let Opened { mut tunnel, .. } = phone
        .begin_pairing(&link, &link.relays[0].url)
        .await
        .unwrap_or_else(|code| panic!("the pairing handshake ended with {code}"));
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    phone.finish_pairing(&link, &mut tunnel).await;
    assert!(host.runtime.list_approvals().is_empty());
    let (relay_groups, direct_groups) = device_groups(&host).await;
    assert_eq!(relay_groups.len(), 1);
    assert!(relay_groups[0].is_some());
    assert_eq!(direct_groups, relay_groups);

    // The phone forgets the computer through its tunnel: both ways go.
    let forgotten = tunnel
        .fetch(
            "POST",
            "/api/native/forget",
            &[("content-type", "application/json")],
            Some(EMPTY_JSON),
        )
        .await;
    assert_eq!(forgotten.status, 200);
    let (_, code) = tunnel.until_closed().await;
    assert_eq!(code, close::GOING_AWAY);
    until_no_devices(&host).await;
    direct
        .post("/api/health")
        .authorization_bearer(&token)
        .json(&json!({}))
        .await
        .assert_status_unauthorized();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_pairing_handed_to_a_phone_keeps_the_open_dialog_s_code() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let direct = direct_access(&host);
    let shown = host.pairing_link();

    let registered: Value = direct
        .post("/api/direct_devices_register")
        .authorization_bearer(DIRECT_TOKEN)
        .json(&json!({ "name": "E2E Phone" }))
        .await
        .json();
    let token = registered["token"]
        .as_str()
        .expect("device token")
        .to_string();
    let phone = Device::new("E2E Phone");
    let phone_pk = codeg_relay_proto::x25519_public_key(&phone.static_private).expect("key");
    let route: Value = direct
        .post("/api/native/relay-route")
        .authorization_bearer(&token)
        .json(&json!({ "noisePk": b64u_encode(phone_pk) }))
        .await
        .json();
    let handed = PairingLink::decode(route["link"].as_str().expect("a link")).expect("link");
    assert_eq!(
        handed.secret().expect("secret").gate(),
        shown.secret().expect("secret").gate(),
        "the relays carry one gate: the dialog's"
    );

    // Someone scanning the dialog is still asked about, as ever.
    let (_paired, _tunnel) = pair_device_with(&mut host, &Device::new("E2E Tablet"), &shown).await;
}

/// [`pair_device`] with a link already read.
async fn pair_device_with(
    host: &mut Host,
    device: &Device,
    link: &PairingLink,
) -> (Paired, DeviceTunnel) {
    let Opened {
        mut tunnel, sas, ..
    } = device
        .begin_pairing(link, &link.relays[0].url)
        .await
        .unwrap_or_else(|code| panic!("the pairing handshake ended with {code}"));
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    let approval = host.approval().await;
    assert_eq!(
        approval.sas.as_deref(),
        Some(sas.as_str()),
        "both sides show the same code"
    );
    host.runtime
        .decide_approval(&approval.id, true)
        .expect("the person allows the device");
    let paired = device.finish_pairing(link, &mut tunnel).await;
    (paired, tunnel)
}

/// One HTTP request through a `codeg-relay-client` tunnel; the whole body.
async fn client_fetch(
    tunnel: &codeg_relay_client::Tunnel,
    method: &str,
    path: &str,
    body: Option<&'static [u8]>,
) -> (u16, Vec<u8>) {
    let mut headers = Vec::new();
    let stream: Option<codeg_relay_client::BodyStream> = body.map(|body| {
        headers.push(("content-type".to_string(), "application/json".to_string()));
        headers.push(("content-length".to_string(), body.len().to_string()));
        let chunk: Result<codeg_relay_client::Bytes, std::io::Error> =
            Ok(codeg_relay_client::Bytes::from_static(body));
        Box::pin(futures_util::stream::iter(vec![chunk])) as codeg_relay_client::BodyStream
    });
    let request = codeg_relay_client::HttpRequest {
        method: method.to_string(),
        path: path.to_string(),
        query: String::new(),
        headers,
    };
    let response = within("the response head", tunnel.http(request, stream))
        .await
        .unwrap_or_else(|error| panic!("{method} {path}: {error}"));
    let mut body = response.body;
    let mut bytes = Vec::new();
    while let Some(chunk) = within("the response body", body.next()).await {
        bytes.extend_from_slice(&chunk.expect("a body chunk"));
    }
    (response.status, bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_relay_client_crate_pairs_fetches_opens_events_and_resumes() {
    use codeg_relay_client::{begin_pairing, resume, CloseReason, PairOptions, WsMessage};

    let relay = start_relay().await;
    let mut host = Host::start().await;
    let link_id = host.add_relay(&relay, "Relay A").await;

    // The QR link, read by the client crate as the phone app does.
    let pairing = host.runtime.start_pairing("e2e").expect("pairing starts");
    let options = PairOptions {
        device_name: "E2E Mobile".to_string(),
        user_agent: USER_AGENT.to_string(),
        ..PairOptions::default()
    };
    let begun = within(
        "the pairing handshake",
        begin_pairing(&pairing.link, options),
    )
    .await
    .expect("the handshake completes");
    assert_eq!(begun.host_name, HOST_NAME);
    let approval = host.approval().await;
    assert_eq!(
        approval.sas.as_deref(),
        Some(begun.sas.as_str()),
        "both sides show the same code"
    );
    assert_eq!(approval.device_name, "E2E Mobile");
    assert_eq!(approval.user_agent, USER_AGENT);
    host.runtime
        .decide_approval(&approval.id, true)
        .expect("the person allows the device");
    let (credentials, tunnel) = within("the approval", begun.wait_approval())
        .await
        .expect("approved");
    assert_eq!(credentials.host_id, host.runtime.status().host_id.unwrap());
    assert_eq!(credentials.host_name, HOST_NAME);
    assert_eq!(credentials.relays.len(), 1);
    assert_eq!(credentials.relays[0].id, link_id);
    assert_eq!(credentials.relays[0].url, relay.origin());
    let info = tunnel.host_info();
    assert_eq!(info.host_version, HOST_VERSION);
    assert_eq!(info.build_id, BUILD_ID);
    assert_eq!(info.host_name, HOST_NAME);

    // HTTP: an API call with a body, and a static page.
    let (status, body) = client_fetch(&tunnel, "POST", "/api/health", Some(EMPTY_JSON)).await;
    assert_eq!(status, 200);
    let health: Value = serde_json::from_slice(&body).expect("JSON");
    assert_eq!(
        health,
        json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "nativeContract": 1,
            "relayHostId": credentials.host_id,
        })
    );
    let (status, page) = client_fetch(&tunnel, "GET", "/hello.txt", None).await;
    assert_eq!(status, 200);
    assert_eq!(page, HELLO.as_bytes());

    // The event WebSocket: its subprotocol, then `__ready__` first.
    let mut events = within(
        "the event socket",
        tunnel.websocket(WS_PATH_EVENTS, "", vec![EVENTS_PROTOCOL.to_string()]),
    )
    .await
    .expect("the event socket is accepted");
    assert_eq!(events.protocol.as_deref(), Some(EVENTS_PROTOCOL));
    let first = match within("the first event", events.receiver.recv()).await {
        Some(WsMessage::Text(text)) => text,
        other => panic!("expected a text event, got {other:?}"),
    };
    let first: Value = serde_json::from_str(&first).expect("JSON event");
    assert_eq!(first, json!({"channel": "__ready__", "payload": null}));
    events
        .sender
        .send(WsMessage::Close {
            code: 1000,
            reason: String::new(),
        })
        .await
        .expect("closing the event socket");
    loop {
        match within("the event socket's close", events.receiver.recv()).await {
            Some(WsMessage::Close { .. }) | None => break,
            Some(_) => {}
        }
    }

    // The tunnel drops; the stored credentials bring it back.
    tunnel.close();
    assert_eq!(tunnel.closed().await, CloseReason::Local);
    host.wait_until("the device to go offline", |runtime| {
        (runtime.status().online_devices == 0).then_some(())
    })
    .await;
    let tunnel = within("the resume", resume(&credentials))
        .await
        .expect("the device resumes");
    let (status, _) = client_fetch(&tunnel, "POST", "/api/health", Some(EMPTY_JSON)).await;
    assert_eq!(status, 200);
    host.wait_until("the device to be online again", |runtime| {
        (runtime.status().online_devices == 1).then_some(())
    })
    .await;
    assert_eq!(
        *tunnel.relays().borrow(),
        credentials.relays,
        "the Host's relays.update on resume carries the same list"
    );
}

/// Registers a direct-access device with the shared token: its id and token.
async fn register_direct(direct: &TestServer, name: &str) -> (i64, String) {
    let registered: Value = direct
        .post("/api/direct_devices_register")
        .authorization_bearer(DIRECT_TOKEN)
        .json(&json!({ "name": name }))
        .await
        .json();
    (
        registered["id"].as_i64().expect("device id"),
        registered["token"]
            .as_str()
            .expect("device token")
            .to_string(),
    )
}

/// A relay pairing for `phone`, asked for with direct device `token`.
async fn relay_route_for(direct: &TestServer, token: &str, phone: &Device) -> PairingLink {
    let phone_pk = codeg_relay_proto::x25519_public_key(&phone.static_private).expect("key");
    let route = direct
        .post("/api/native/relay-route")
        .authorization_bearer(token)
        .json(&json!({ "noisePk": b64u_encode(phone_pk) }))
        .await;
    route.assert_status_ok();
    let route: Value = route.json();
    PairingLink::decode(route["link"].as_str().expect("a link")).expect("link")
}

/// Tries to pair `phone` with `link` until the relay or the computer
/// refuses it: the close code. Panics if it gets as far as the handshake's
/// answer.
async fn pairing_refusal(phone: &Device, link: &PairingLink) -> u16 {
    within("the pairing is refused", async {
        match knock(&link.relays[0].url, &link.host_id, &pair_hello(link)).await {
            Err(code) => code,
            Ok((socket, conn_id)) => {
                let (initiator, msg1) = phone.pair_msg1(link, &conn_id);
                match handshake(socket, initiator, msg1).await {
                    Err(code) => code,
                    Ok(_) => panic!("the pairing went through"),
                }
            }
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_pairing_handed_to_a_phone_dies_with_the_phone() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let direct = direct_access(&host);

    // Its direct device removed as unused before it paired: the group has
    // nobody left, and the pairing lets nobody in.
    let (id, token) = register_direct(&direct, "E2E Phone").await;
    let phone = Device::new("E2E Phone");
    let link = relay_route_for(&direct, &token, &phone).await;
    assert!(
        codeg_lib::db::service::direct_device_service::delete_direct_device(
            &host.state.db.conn,
            id as i32
        )
        .await
        .expect("delete")
    );
    assert_eq!(pairing_refusal(&phone, &link).await, close::BAD_CREDENTIAL);

    // Revoked before it paired: the pairing goes with it.
    let (id, token) = register_direct(&direct, "E2E Phone 2").await;
    let phone = Device::new("E2E Phone 2");
    let link = relay_route_for(&direct, &token, &phone).await;
    direct
        .post("/api/direct_devices_remove")
        .authorization_bearer(DIRECT_TOKEN)
        .json(&json!({ "id": id }))
        .await
        .assert_status_ok();
    assert_eq!(pairing_refusal(&phone, &link).await, close::BAD_CREDENTIAL);

    assert!(host.runtime.list_approvals().is_empty());
    assert!(host
        .runtime
        .list_devices()
        .await
        .expect("devices")
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_that_paired_both_codes_groups_its_two_devices() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let direct = direct_access(&host);
    let device = Device::new("E2E Phone");
    let (_paired, mut tunnel) = pair_device(&mut host, &device).await;
    let (_, token) = register_direct(&direct, "E2E Phone").await;
    assert_eq!(device_groups(&host).await, (vec![None], vec![None]));
    let headers = [("content-type", "application/json")];

    // A token of no device proves nothing.
    let wrong = serde_json::to_vec(&json!({ "directToken": "cdt_not-a-device" })).unwrap();
    let refused = tunnel
        .fetch("POST", "/api/native/group", &headers, Some(&wrong))
        .await;
    assert_eq!(refused.status, 403);
    assert_eq!(device_groups(&host).await, (vec![None], vec![None]));

    // Its own: one phone. Asking again changes nothing.
    let body = serde_json::to_vec(&json!({ "directToken": token })).unwrap();
    for _ in 0..2 {
        let grouped = tunnel
            .fetch("POST", "/api/native/group", &headers, Some(&body))
            .await;
        assert_eq!(
            grouped.status,
            200,
            "{}",
            String::from_utf8_lossy(&grouped.body)
        );
        let (relay_groups, direct_groups) = device_groups(&host).await;
        assert!(relay_groups[0].is_some());
        assert_eq!(direct_groups, relay_groups);
    }

    // Over direct access the call is not for it.
    direct
        .post("/api/native/group")
        .authorization_bearer(&token)
        .json(&json!({ "directToken": token }))
        .await
        .assert_status_forbidden();

    // Removing the relay device takes the direct device too.
    let devices = host.runtime.list_devices().await.expect("devices");
    host.runtime
        .remove_device(devices[0].id)
        .await
        .expect("removed");
    let (_, code) = tunnel.until_closed().await;
    assert_eq!(code, close::GOING_AWAY);
    until_no_devices(&host).await;
    direct
        .post("/api/health")
        .authorization_bearer(&token)
        .json(&json!({}))
        .await
        .assert_status_unauthorized();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_revoked_while_its_handed_pairing_runs_is_not_let_in() {
    let relay = start_relay().await;
    let mut host = Host::start().await;
    host.add_relay(&relay, "Relay A").await;
    let direct = direct_access(&host);
    let (id, token) = register_direct(&direct, "E2E Phone").await;
    let phone = Device::new("E2E Phone");
    let link = relay_route_for(&direct, &token, &phone).await;

    // The pairing passes the first look, then waits before it is stored.
    let (reached, resume) = host.runtime.pause_next_bound_admission();
    let Opened { mut tunnel, .. } = phone
        .begin_pairing(&link, &link.relays[0].url)
        .await
        .unwrap_or_else(|code| panic!("the pairing handshake ended with {code}"));
    assert_eq!(tunnel.ctrl().await, Ctrl::PairPending);
    within("the pairing reaches its final write", reached)
        .await
        .expect("paused");

    // Meanwhile the person removes the phone.
    direct
        .post("/api/direct_devices_remove")
        .authorization_bearer(DIRECT_TOKEN)
        .json(&json!({ "id": id }))
        .await
        .assert_status_ok();
    resume.send(()).expect("resumed");

    // Told it is denied as revoked, and never `pair.ok`.
    let (controls, _) = tunnel.until_closed().await;
    assert_eq!(
        controls,
        vec![
            Ctrl::PairDenied {
                reason: reason::REVOKED.to_string(),
            },
            Ctrl::Bye {
                reason: reason::REVOKED.to_string(),
            },
        ]
    );
    assert!(host.runtime.list_approvals().is_empty());
    until_no_devices(&host).await;
}
