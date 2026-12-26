//! The runtime over doubles: links that report what they were told and
//! come online on command, a SpaceRing account switched by hand, a region
//! config set by hand, a relay check with a set answer, secrets in memory
//! and a real (in-memory) database.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codeg_relay_proto::{
    close, feature, reason, AccessKey, Ctrl, DeviceEntry, HostIdentity, Jwks, Limits, Region,
    DEVICE_RELAYS_MAX,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use tokio::sync::broadcast;
use tokio::sync::mpsc::UnboundedSender;

use super::ports::{
    AppPort, FixedRegions, LinkFactory, LinkHandle, OwnRelayProbe, RelayRouter, SrnConnection,
    SrnPort, TunnelControl,
};
use super::*;
use crate::db::test_helpers::fresh_in_memory_db;
use crate::relay::dto::RelaySrnAccount;
use crate::relay::identity::SecretBackend;
use crate::relay::link::{error_code, DataSocket};
use crate::relay::srn_regions::RegionLatency;
use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};

// ─── Doubles ────────────────────────────────────────────────────────────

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

/// A keychain that can be locked: reading and writing fail meanwhile.
#[derive(Default)]
struct LockableSecrets {
    inner: MemorySecrets,
    locked: AtomicBool,
}

impl LockableSecrets {
    fn check(&self) -> Result<(), String> {
        if self.locked.load(Ordering::SeqCst) {
            return Err("the keychain is locked".into());
        }
        Ok(())
    }
}

impl SecretBackend for LockableSecrets {
    fn get(&self, name: &str) -> Result<Option<String>, String> {
        self.check()?;
        self.inner.get(name)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        self.check()?;
        self.inner.set(name, value)
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.check()?;
        self.inner.delete(name)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Arm {
        gate_hash: String,
        exp: i64,
    },
    Disarm,
    /// The tags synced.
    Sync(Vec<String>),
}

struct FakeLink {
    id: String,
    origin: String,
    /// The access key, for a self-hosted relay.
    key: Option<String>,
    use_proxy: bool,
    events: UnboundedSender<LinkEvent>,
    calls: Mutex<Vec<Call>>,
    stopped: AtomicBool,
    /// Its task "ends" only on [`FakeLink::finish`], not when stopped.
    hold: bool,
    finished: watch::Sender<bool>,
}

impl FakeLink {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn arms(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Arm { gate_hash, .. } => Some(gate_hash),
                _ => None,
            })
            .collect()
    }

    fn last_sync(&self) -> Option<Vec<String>> {
        self.calls().into_iter().rev().find_map(|call| match call {
            Call::Sync(tags) => Some(tags),
            _ => None,
        })
    }

    fn sync_count(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| matches!(call, Call::Sync(_)))
            .count()
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// The link's task ends (a held link's, after it was stopped).
    fn finish(&self) {
        self.finished.send_replace(true);
    }

    fn send(&self, state: LinkState) {
        let _ = self.events.send(LinkEvent::State {
            link_id: self.id.clone(),
            state,
        });
    }

    /// Logged in, admitting `devices` devices; `shell`: serves the Shell.
    fn online(&self, devices: u32, shell: bool) {
        self.send(LinkState::Online {
            limits: Limits {
                hosts: 1,
                devices,
                conns: 16,
                bps: 0,
            },
            expires_at: None,
            features: if shell {
                vec![feature::SHELL.to_string()]
            } else {
                Vec::new()
            },
        });
    }

    /// Dropped, retrying; `status`: what the relay closed with.
    fn dropped(&self, status: Option<u16>) {
        let error = LinkError::new(error_code::UNREACHABLE, "connection lost");
        self.send(LinkState::Connecting {
            last_error: Some(match status {
                Some(status) => error.with_status(status),
                None => error,
            }),
        });
    }

    fn rejected(&self, max: u32) {
        let _ = self.events.send(LinkEvent::DevicesRejected {
            link_id: self.id.clone(),
            rev: 0,
            max,
        });
    }
}

#[async_trait]
impl LinkHandle for FakeLink {
    fn arm_pairing(&self, gate_hash: String, exp: i64) {
        self.calls
            .lock()
            .unwrap()
            .push(Call::Arm { gate_hash, exp });
    }

    fn disarm_pairing(&self) {
        self.calls.lock().unwrap().push(Call::Disarm);
    }

    fn sync_devices(&self, _rev: u64, devices: Vec<DeviceEntry>) {
        let tags = devices.into_iter().map(|device| device.tag).collect();
        self.calls.lock().unwrap().push(Call::Sync(tags));
    }

    async fn open_data(&self, _conn_id: &str, _ticket: &str) -> Result<DataSocket, LinkError> {
        Err(LinkError::new(
            error_code::OTHER,
            "no data connections here",
        ))
    }

    fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if !self.hold {
            self.finish();
        }
    }

    fn finished(&self) -> watch::Receiver<bool> {
        self.finished.subscribe()
    }
}

#[derive(Default)]
struct FakeLinks {
    spawned: Mutex<Vec<Arc<FakeLink>>>,
    /// Links started from now on are held (see [`FakeLink::hold`]).
    hold: AtomicBool,
}

impl FakeLinks {
    fn all(&self, id: &str) -> Vec<Arc<FakeLink>> {
        self.spawned
            .lock()
            .unwrap()
            .iter()
            .filter(|link| link.id == id)
            .cloned()
            .collect()
    }

    fn count(&self, id: &str) -> usize {
        self.all(id).len()
    }

    fn latest(&self, id: &str) -> Arc<FakeLink> {
        self.all(id)
            .pop()
            .unwrap_or_else(|| panic!("no link {id} was started"))
    }
}

impl LinkFactory for FakeLinks {
    fn spawn(
        &self,
        config: LinkConfig,
        _identity: Arc<HostIdentity>,
        events: UnboundedSender<LinkEvent>,
    ) -> Arc<dyn LinkHandle> {
        let key = match &config.credential {
            LinkCredential::AccessKey(key) => Some(key.clone()),
            LinkCredential::Srn(_) => None,
        };
        let link = Arc::new(FakeLink {
            id: config.id,
            origin: config.origin,
            key,
            use_proxy: config.use_proxy,
            events,
            calls: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
            hold: self.hold.load(Ordering::SeqCst),
            finished: watch::Sender::new(false),
        });
        self.spawned.lock().unwrap().push(link.clone());
        link
    }
}

struct FakeSrn {
    signed_in: AtomicBool,
    scope: AtomicBool,
    /// What registering answers, when it fails.
    register_error: Mutex<Option<&'static str>>,
    registered: AtomicUsize,
    /// `false`: getting a token waits until it turns `true` again.
    open: watch::Sender<bool>,
    /// The `api` origin of every `set_region`, in order.
    apis: Mutex<Vec<Option<String>>>,
}

impl FakeSrn {
    fn new() -> Self {
        FakeSrn {
            signed_in: AtomicBool::new(false),
            scope: AtomicBool::new(false),
            register_error: Mutex::new(None),
            registered: AtomicUsize::new(0),
            open: watch::Sender::new(true),
            apis: Mutex::new(Vec::new()),
        }
    }

    fn sign_in(&self, scope: bool) {
        self.signed_in.store(true, Ordering::SeqCst);
        self.scope.store(scope, Ordering::SeqCst);
    }

    fn sign_out(&self) {
        self.signed_in.store(false, Ordering::SeqCst);
    }

    fn last_api(&self) -> Option<String> {
        self.apis.lock().unwrap().last().cloned().flatten()
    }
}

#[async_trait]
impl SrnPort for FakeSrn {
    fn account(&self) -> RelaySrnAccount {
        let signed_in = self.signed_in.load(Ordering::SeqCst);
        RelaySrnAccount {
            signed_in,
            needs_scope: signed_in && !self.scope.load(Ordering::SeqCst),
            display_name: signed_in.then(|| "Ada".to_string()),
        }
    }

    async fn check(&self) -> Result<(), LinkError> {
        if !self.signed_in.load(Ordering::SeqCst) {
            return Err(LinkError::new(error_code::SRN_SIGNED_OUT, "signed out"));
        }
        if !self.scope.load(Ordering::SeqCst) {
            return Err(LinkError::new(error_code::SRN_NEEDS_SCOPE, "no relay:host"));
        }
        Ok(())
    }

    async fn register(&self, _identity: Arc<HostIdentity>, _name: &str) -> Result<(), LinkError> {
        if let Some(code) = *self.register_error.lock().unwrap() {
            return Err(LinkError::new(code, "refused"));
        }
        self.registered.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn connect(
        &self,
        _identity: Arc<HostIdentity>,
        _name: &str,
        _may_register: bool,
    ) -> Result<SrnConnection, LinkError> {
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|open| *open).await;
        self.check().await?;
        Ok(SrnConnection {
            // The link double does not log in; any credential will do.
            credential: LinkCredential::AccessKey("srn".into()),
            tier: Some("free".into()),
            limits: Some(RelayLimits {
                hosts: 1,
                devices: 3,
                conns: 8,
                bps: 0,
            }),
            regions_rev: Some(1),
        })
    }

    fn set_region(&self, region: Option<SelectedRegion>) {
        self.apis
            .lock()
            .unwrap()
            .push(region.map(|region| region.api));
    }

    async fn relay_jwks(&self) -> Result<Jwks, String> {
        Err("no keys in this double".into())
    }
}

struct FakeProbe {
    answer: Mutex<Result<(), OwnRelayProblem>>,
    probed: AtomicUsize,
    /// Whether the last check went through the proxy.
    use_proxy: AtomicBool,
}

#[async_trait]
impl OwnRelayProbe for FakeProbe {
    async fn probe(
        &self,
        _origin: &str,
        _key: &str,
        use_proxy: bool,
    ) -> Result<(), OwnRelayProblem> {
        self.use_proxy.store(use_proxy, Ordering::SeqCst);
        self.probed.fetch_add(1, Ordering::SeqCst);
        *self.answer.lock().unwrap()
    }
}

#[derive(Default)]
struct FakeApp {
    notes: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl AppPort for FakeApp {
    async fn relay_router(
        &self,
        internal_token: String,
        _shutdown: Arc<ShutdownSignal>,
    ) -> Result<RelayRouter, String> {
        Ok(RelayRouter {
            router: axum::Router::new(),
            internal_token,
            build_id: "test".into(),
        })
    }

    fn notify(&self, title: String, body: String) {
        self.notes.lock().unwrap().push((title, body));
    }
}

#[derive(Default)]
struct FakeTunnel {
    sent: Mutex<Vec<Ctrl>>,
    closed: Mutex<Option<(u16, String)>>,
    /// The device its streams were let through for.
    ready: Mutex<Option<i32>>,
    visible: AtomicBool,
    /// Its Device has not proved itself yet (S3.10).
    unproven: AtomicBool,
}

impl FakeTunnel {
    fn closed(&self) -> Option<(u16, String)> {
        self.closed.lock().unwrap().clone()
    }

    fn sent(&self) -> Vec<Ctrl> {
        self.sent.lock().unwrap().clone()
    }

    fn ready(&self) -> Option<i32> {
        *self.ready.lock().unwrap()
    }

    /// Whether a `relays.update` led by `relay_id` reached it.
    fn heard_list_led_by(&self, relay_id: &str) -> bool {
        self.sent().iter().any(|msg| {
            matches!(msg, Ctrl::RelaysUpdate { relays }
                if relays.first().is_some_and(|relay| relay.id == relay_id))
        })
    }
}

impl TunnelControl for FakeTunnel {
    fn send_ctrl(&self, msg: Ctrl) {
        self.sent.lock().unwrap().push(msg);
    }

    fn close(&self, code: u16, reason: &str) {
        *self.closed.lock().unwrap() = Some((code, reason.to_string()));
    }

    fn set_ready(&self, _router: &RelayRouter, device_id: i32) {
        *self.ready.lock().unwrap() = Some(device_id);
    }

    fn visible(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    fn proven(&self) -> bool {
        !self.unproven.load(Ordering::SeqCst)
    }
}

fn router() -> RelayRouter {
    RelayRouter {
        router: axum::Router::new(),
        internal_token: "token".into(),
        build_id: "test".into(),
    }
}

fn ready_ctrl() -> Ctrl {
    Ctrl::Ready {
        host_version: "0.0.0-test".into(),
        build_id: "test".into(),
        host_name: "Test Mac".into(),
    }
}

// ─── Regions ────────────────────────────────────────────────────────────

fn region(id: &str, nodes: &[&str]) -> Region {
    Region {
        id: id.to_string(),
        name: id.to_uppercase(),
        names: BTreeMap::new(),
        api: format!("https://api-{id}.spacering.net"),
        shell_domain: format!("{id}.relay.codeg.app"),
        nodes: nodes
            .iter()
            .map(|node| RegionNode {
                id: node.to_string(),
                url: format!("https://{node}.relay.codeg.app"),
                weight: 1,
            })
            .collect(),
        retired: false,
    }
}

fn regions_config(rev: u64, regions: Vec<Region>) -> RegionsConfig {
    RegionsConfig { v: 1, rev, regions }
}

/// `cn` with three nodes, `jp` with two, `kr` with one.
fn test_regions() -> RegionsConfig {
    regions_config(
        1,
        vec![
            region("cn", &["cn-a", "cn-b", "cn-c"]),
            region("jp", &["jp-a", "jp-b"]),
            region("kr", &["kr-a"]),
        ],
    )
}

/// `config` as a new revision, changed by `change`.
fn revised(config: &RegionsConfig, change: impl FnOnce(&mut Vec<Region>)) -> RegionsConfig {
    let mut regions = config.regions.clone();
    change(&mut regions);
    regions_config(config.rev + 1, regions)
}

fn srn_id(node: &RegionNode) -> String {
    format!("srn-{}", node.id)
}

/// Long enough that no test sees a node or a switch time out by accident.
const PATIENT: Timing = Timing {
    node_ready: Duration::from_secs(5),
    region_switch: Duration::from_secs(5),
    reconcile_retry: Duration::from_millis(50),
};

/// Short enough for the tests about timing out.
const QUICK: Timing = Timing {
    node_ready: Duration::from_millis(150),
    region_switch: Duration::from_millis(200),
    reconcile_retry: Duration::from_millis(50),
};

// ─── Harness ────────────────────────────────────────────────────────────

struct Harness {
    runtime: Arc<RelayRuntime>,
    db: DatabaseConnection,
    identity: &'static IdentityStore,
    links: Arc<FakeLinks>,
    srn: Arc<FakeSrn>,
    probe: Arc<FakeProbe>,
    app: Arc<FakeApp>,
    regions: Arc<FixedRegions>,
    events: broadcast::Receiver<WebEvent>,
}

async fn harness() -> Harness {
    harness_with(PATIENT, test_regions()).await
}

async fn harness_with(timing: Timing, config: RegionsConfig) -> Harness {
    harness_with_secrets(timing, config, Arc::new(MemorySecrets::default())).await
}

async fn harness_with_secrets(
    timing: Timing,
    config: RegionsConfig,
    secrets: Arc<dyn SecretBackend>,
) -> Harness {
    let db = fresh_in_memory_db().await.conn;
    // Each runtime gets a store of its own; leaking one per test is fine.
    let identity: &'static IdentityStore = Box::leak(Box::new(IdentityStore::new(secrets)));
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let events = broadcaster.subscribe();
    let links = Arc::new(FakeLinks::default());
    let srn = Arc::new(FakeSrn::new());
    let probe = Arc::new(FakeProbe {
        answer: Mutex::new(Ok(())),
        probed: AtomicUsize::new(0),
        use_proxy: AtomicBool::new(false),
    });
    let app = Arc::new(FakeApp::default());
    let regions = Arc::new(FixedRegions::new(config));
    let runtime = RelayRuntime::new(RuntimeDeps {
        db: db.clone(),
        emitter: EventEmitter::test_web_only(broadcaster),
        links: links.clone(),
        identity,
        srn: srn.clone(),
        probe: probe.clone(),
        app: app.clone(),
        regions: regions.clone(),
        host_name: "Test Mac".into(),
        host_version: "0.0.0-test".into(),
        timing,
    });
    runtime.start().await;
    Harness {
        runtime,
        db,
        identity,
        links,
        srn,
        probe,
        app,
        regions,
        events,
    }
}

impl Harness {
    /// A self-hosted relay stored with its key, as `add_own` leaves it.
    async fn add_endpoint(&self, origin: &str) -> (i32, String) {
        let row = relay_service::insert_relay_endpoint(&self.db, "Mine", origin)
            .await
            .unwrap();
        let key = AccessKey::generate().as_str().to_string();
        self.identity.set_relay_key(row.id, &key).await.unwrap();
        (row.id, own_link_id(row.id))
    }

    async fn add_device(&self, name: &str) -> relay_device::Model {
        relay_service::insert_relay_device(
            &self.db,
            NewRelayDevice {
                name: name.to_string(),
                user_agent: "Test Browser".into(),
                noise_pk: random_b64u(32),
                tag: random_b64u(16),
                token_hash: random_b64u(32),
                device_group: None,
            },
        )
        .await
        .unwrap()
    }

    fn link(&self, id: &str) -> RelayLinkStatus {
        self.runtime
            .status()
            .links
            .into_iter()
            .find(|link| link.id == id)
            .unwrap_or_else(|| panic!("no link {id} in the status"))
    }

    fn link_state(&self, id: &str) -> RelayLinkState {
        self.link(id).state
    }

    fn region_status(&self) -> RelaySrnRegionStatus {
        self.runtime.status().srn_region
    }

    /// The event channels emitted since the last call.
    fn emitted(&mut self) -> Vec<String> {
        let mut channels = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            channels.push(event.channel);
        }
        channels
    }

    /// One self-hosted relay switched on and online.
    async fn online_relay(&self, devices: u32, shell: bool) -> (i32, String) {
        let (endpoint, id) = self.add_endpoint("https://relay.one").await;
        self.switch_on(&id).await;
        self.links.latest(&id).online(devices, shell);
        wait_until("the relay online", || {
            self.link_state(&id) == RelayLinkState::Online
        })
        .await;
        (endpoint, id)
    }

    /// Switches the self-hosted relay `id` on, as the person does. The
    /// runtime reads every relay again then, so this also starts the others
    /// `add_endpoint` stored switched on.
    async fn switch_on(&self, id: &str) {
        self.runtime.update_own(id, None, Some(true)).await.unwrap();
    }

    fn host_id(&self) -> String {
        self.runtime.status().host_id.expect("an identity")
    }

    /// `region`'s nodes in this Host's order.
    fn node_order(&self, region: &str) -> Vec<RegionNode> {
        let config = self.regions.current();
        let nodes = &config.region(region).expect("a region of the config").nodes;
        srn_nodes::node_order(&self.host_id(), nodes)
            .into_iter()
            .cloned()
            .collect()
    }

    /// SpaceRing's relay on in `region`, signed in; its first link
    /// started, not online yet.
    async fn srn_on(&self, region: &str) -> Arc<FakeLink> {
        self.srn.sign_in(true);
        self.runtime.set_srn_region(region).await.unwrap();
        self.runtime.set_srn_enabled(true).await.unwrap();
        wait_until("the SpaceRing link", || self.links.count(SRN_LINK_ID) >= 1).await;
        self.links.latest(SRN_LINK_ID)
    }

    /// The same, its link online with the Shell.
    async fn srn_online(&self, region: &str) -> Arc<FakeLink> {
        let link = self.srn_on(region).await;
        link.online(3, true);
        wait_until("SpaceRing online", || {
            self.link_state(SRN_LINK_ID) == RelayLinkState::Online
        })
        .await;
        link
    }

    /// The generation of the link `slot_id` runs now.
    fn generation(&self, slot_id: &str) -> u64 {
        self.runtime.state().slots[slot_id].generation
    }

    /// A resumed tunnel through `slot_id`'s current link, ready for
    /// `device`.
    fn ready_tunnel(&self, slot_id: &str, device: i32) -> (u64, Arc<FakeTunnel>) {
        let tunnel = Arc::new(FakeTunnel::default());
        let id = self
            .runtime
            .register_tunnel(slot_id, self.generation(slot_id), tunnel.clone())
            .expect("a tunnel of a live link");
        assert!(self.runtime.tunnel_ready(
            id,
            device,
            &router(),
            FirstCtrls::Resume {
                ready: ready_ctrl()
            }
        ));
        (id, tunnel)
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn detail(error: &AppCommandError) -> Option<&str> {
    error.detail.as_deref()
}

// ─── Switches and links ─────────────────────────────────────────────────

#[tokio::test]
async fn relay_access_is_on_while_some_relay_is() {
    let h = harness().await;
    let (endpoint, id) = h.add_endpoint("https://relay.one").await;
    let status = h.runtime.status();
    assert!(!status.enabled);
    assert_eq!(
        status.host_id, None,
        "no identity before relay access is on"
    );
    // The endpoint went straight into the database: the runtime reads the
    // list on the next change made through it, so no link exists yet.
    assert_eq!(h.links.count(&id), 0);

    h.switch_on(&id).await;
    let status = h.runtime.status();
    assert!(status.enabled);
    assert!(status.host_id.is_some());
    assert_eq!(h.link_state(&id), RelayLinkState::Connecting);
    let link = h.links.latest(&id);
    assert_eq!(link.origin, "https://relay.one");
    assert_eq!(
        link.key,
        h.identity.relay_key(endpoint).await.unwrap(),
        "the link logs in with the stored key"
    );

    link.online(10, true);
    wait_until("online", || h.link_state(&id) == RelayLinkState::Online).await;
    let status = h.link(&id);
    assert!(status.shell);
    assert_eq!(status.limits.map(|limits| limits.devices), Some(10));

    // The last relay switched off: everything stops, the identity stays.
    let host_id = h.runtime.status().host_id;
    h.runtime.update_own(&id, None, Some(false)).await.unwrap();
    let status = h.runtime.status();
    assert!(!status.enabled);
    assert!(!h.runtime.relay_enabled());
    assert_eq!(status.host_id, host_id);
    assert!(link.stopped());
    assert_eq!(h.link_state(&id), RelayLinkState::Off);

    // One switched on again: relay access is back.
    h.switch_on(&id).await;
    assert!(h.runtime.status().enabled);
    assert_eq!(h.runtime.status().host_id, host_id);
    assert_eq!(h.links.count(&id), 2);
    assert_eq!(h.link_state(&id), RelayLinkState::Connecting);
}

#[tokio::test]
async fn events_of_a_replaced_link_are_ignored() {
    let h = harness().await;
    let (_, id) = h.add_endpoint("https://relay.one").await;
    h.switch_on(&id).await;
    let first = h.links.latest(&id);

    // Switched off and on again: a new link, the old one stopped.
    h.runtime.update_own(&id, None, Some(false)).await.unwrap();
    assert!(first.stopped());
    assert_eq!(h.link_state(&id), RelayLinkState::Off);
    h.runtime.update_own(&id, None, Some(true)).await.unwrap();
    assert_eq!(h.links.count(&id), 2);
    let second = h.links.latest(&id);

    first.online(10, true);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(h.link_state(&id), RelayLinkState::Connecting);
    second.online(10, true);
    wait_until("online", || h.link_state(&id) == RelayLinkState::Online).await;
}

#[tokio::test]
async fn a_terminal_link_error_shows_until_the_relay_is_switched_on_again() {
    let h = harness().await;
    let (_, id) = h.add_endpoint("https://relay.one").await;
    h.switch_on(&id).await;
    h.links.latest(&id).send(LinkState::Error(LinkError::new(
        error_code::KEY_REJECTED,
        "bad key",
    )));
    wait_until("error", || h.link_state(&id) == RelayLinkState::Error).await;
    assert_eq!(
        h.link(&id).error.map(|error| error.code),
        Some("key_rejected".to_string())
    );

    // Turning it on again (it is on) is the person's "try again".
    h.runtime.update_own(&id, None, Some(true)).await.unwrap();
    assert_eq!(h.links.count(&id), 2);
    assert_eq!(h.link_state(&id), RelayLinkState::Connecting);
}

// ─── Self-hosted relays ─────────────────────────────────────────────────

#[tokio::test]
async fn adding_a_self_hosted_relay_checks_the_link() {
    let h = harness().await;
    let key = AccessKey::generate();

    let error = h.runtime.add_own("not a link", None).await.unwrap_err();
    assert_eq!(detail(&error), Some("invalid_link"));

    let error = h
        .runtime
        .add_own(&key.relay_link("http://relay.example"), None)
        .await
        .unwrap_err();
    assert_eq!(detail(&error), Some("not_https"));
    assert_eq!(h.probe.probed.load(Ordering::SeqCst), 0);

    *h.probe.answer.lock().unwrap() = Err(OwnRelayProblem::KeyRejected);
    let error = h
        .runtime
        .add_own(&key.relay_link("https://relay.example"), None)
        .await
        .unwrap_err();
    assert_eq!(detail(&error), Some("key_rejected"));
    assert!(relay_service::list_relay_endpoints(&h.db)
        .await
        .unwrap()
        .is_empty());

    *h.probe.answer.lock().unwrap() = Ok(());
    // Plain http is fine on this computer itself.
    let added = h
        .runtime
        .add_own(&key.relay_link("http://127.0.0.1:9000"), Some("  ".into()))
        .await
        .unwrap();
    assert_eq!(added.kind, RelayKind::Own);
    assert_eq!(added.name, "127.0.0.1:9000", "no name given: its host");
    assert_eq!(added.url.as_deref(), Some("http://127.0.0.1:9000"));
    assert!(added.enabled);
    assert_eq!(
        added.state,
        RelayLinkState::Connecting,
        "added switched on: relay access is on"
    );
    assert!(h.runtime.status().enabled);
    let endpoint = parse_own_link_id(&added.id).unwrap();
    assert_eq!(
        h.identity.relay_key(endpoint).await.unwrap().as_deref(),
        Some(key.as_str())
    );

    let error = h
        .runtime
        .add_own(&key.relay_link("http://127.0.0.1:9000"), None)
        .await
        .unwrap_err();
    assert_eq!(detail(&error), Some("duplicate"));
}

#[tokio::test]
async fn at_most_five_self_hosted_relays() {
    let h = harness().await;
    for n in 0..MAX_OWN_RELAYS {
        h.runtime
            .add_own(
                &AccessKey::generate().relay_link(&format!("https://relay{n}.example")),
                Some(format!("Relay {n}")),
            )
            .await
            .unwrap();
    }
    let error = h
        .runtime
        .add_own(
            &AccessKey::generate().relay_link("https://one-more.example"),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(detail(&error), Some("too_many"));
    assert_eq!(h.runtime.status().links.len(), 1 + MAX_OWN_RELAYS);
}

#[tokio::test]
async fn relay_links_from_the_environment_are_added_and_switched_on() {
    let h = harness().await;
    let key = AccessKey::generate();
    h.runtime
        .provision(&[
            "not a link".to_string(),
            AccessKey::generate().relay_link("http://relay.example"),
            key.relay_link("https://relay.one"),
        ])
        .await;
    let endpoints = relay_service::list_relay_endpoints(&h.db).await.unwrap();
    assert_eq!(endpoints.len(), 1, "the unusable entries are skipped");
    assert_eq!(endpoints[0].url, "https://relay.one");
    assert!(endpoints[0].enabled);
    assert_eq!(
        h.identity
            .relay_key(endpoints[0].id)
            .await
            .unwrap()
            .as_deref(),
        Some(key.as_str())
    );
    assert_eq!(
        h.probe.probed.load(Ordering::SeqCst),
        0,
        "not checked online"
    );

    h.runtime.start().await;
    let id = own_link_id(endpoints[0].id);
    assert!(h.runtime.status().enabled);
    assert_eq!(h.links.latest(&id).key.as_deref(), Some(key.as_str()));

    // The next start: the same relay, switched off meanwhile, with a new key.
    h.runtime.update_own(&id, None, Some(false)).await.unwrap();
    let new_key = AccessKey::generate();
    h.runtime
        .provision(&[new_key.relay_link("https://relay.one/")])
        .await;
    let endpoints = relay_service::list_relay_endpoints(&h.db).await.unwrap();
    assert_eq!(endpoints.len(), 1);
    assert!(endpoints[0].enabled);
    assert_eq!(
        h.identity
            .relay_key(endpoints[0].id)
            .await
            .unwrap()
            .as_deref(),
        Some(new_key.as_str())
    );
}

#[tokio::test]
async fn removing_a_self_hosted_relay_stops_it_closes_its_tunnels_and_forgets_its_key() {
    let h = harness().await;
    let (endpoint, id) = h.online_relay(10, true).await;
    let link = h.links.latest(&id);
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(&id, device.id);

    h.runtime.remove_own(&id).await.unwrap();
    assert!(link.stopped());
    // The relay may keep its tunnels for a while; the Host does not.
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    assert!(h.runtime.status().links.iter().all(|link| link.id != id));
    assert_eq!(h.identity.relay_key(endpoint).await.unwrap(), None);

    let error = h.runtime.update_own("srn", None, None).await.unwrap_err();
    assert!(matches!(error.code, AppErrorCode::NotFound));
}

// ─── Devices per relay ──────────────────────────────────────────────────

#[tokio::test]
async fn each_relay_gets_the_most_recent_devices_it_admits() {
    let h = harness().await;
    let first = h.add_device("Phone").await;
    let second = h.add_device("Tablet").await;
    let never = h.add_device("Old laptop").await;
    relay_service::touch_relay_device(&h.db, first.id, "own-1")
        .await
        .unwrap();
    relay_service::touch_relay_device(&h.db, second.id, "own-1")
        .await
        .unwrap();

    let (_, id) = h.online_relay(2, true).await;
    let link = h.links.latest(&id);
    wait_until("a sync of two", || {
        link.last_sync().is_some_and(|tags| tags.len() == 2)
    })
    .await;
    let synced = link.last_sync().unwrap();
    assert!(synced.contains(&first.tag) && synced.contains(&second.tag));
    assert!(!synced.contains(&never.tag), "never seen: left out first");

    let devices = h.runtime.list_devices().await.unwrap();
    let excluded: Vec<i32> = devices
        .iter()
        .filter(|device| !device.excluded_from.is_empty())
        .map(|device| device.id)
        .collect();
    assert_eq!(excluded, vec![never.id]);
    let last_relays: Vec<Option<&str>> = devices
        .iter()
        .map(|device| device.last_relay_id.as_deref())
        .collect();
    assert_eq!(last_relays, vec![Some("own-1"), Some("own-1"), None]);
    assert!(
        devices.iter().all(|device| !device.push),
        "no Web Push subscription"
    );
    let exclusion = &devices
        .iter()
        .find(|device| device.id == never.id)
        .unwrap()
        .excluded_from[0];
    assert_eq!(exclusion.relay_id, id);
    assert_eq!(exclusion.reason, RelayExclusionReason::OverLimit);

    // The relay keeps its old list and says it takes only one.
    link.rejected(1);
    wait_until("a sync of one", || {
        link.last_sync().is_some_and(|tags| tags.len() == 1)
    })
    .await;
    let devices = h.runtime.list_devices().await.unwrap();
    assert_eq!(
        devices
            .iter()
            .filter(|device| !device.excluded_from.is_empty())
            .count(),
        2
    );

    // A new login judges the list afresh.
    link.online(2, true);
    wait_until("a sync of two again", || {
        link.last_sync().is_some_and(|tags| tags.len() == 2)
    })
    .await;
}

#[tokio::test]
async fn a_device_seen_again_moves_up_on_the_relays_it_now_fits() {
    let h = harness().await;
    let phone = h.add_device("Phone").await;
    let tablet = h.add_device("Tablet").await;
    relay_service::touch_relay_device(&h.db, phone.id, "own-1")
        .await
        .unwrap();
    let (_, small) = h.add_endpoint("https://relay.one").await;
    let (_, big) = h.add_endpoint("https://relay.two").await;
    // Starts both: they went into the database switched on.
    h.switch_on(&small).await;
    let small_link = h.links.latest(&small);
    let big_link = h.links.latest(&big);
    small_link.online(1, true);
    big_link.online(2, true);
    wait_until("both relays online", || {
        h.link_state(&small) == RelayLinkState::Online
            && h.link_state(&big) == RelayLinkState::Online
    })
    .await;
    assert_eq!(small_link.last_sync(), Some(vec![phone.tag.clone()]));
    let big_syncs = big_link.sync_count();

    // The tablet connects through the larger relay: now the most recent
    // device, it takes the smaller relay's only place.
    assert!(h.runtime.touch_device(tablet.id, &big).await.unwrap());
    assert_eq!(small_link.last_sync(), Some(vec![tablet.tag.clone()]));
    assert_eq!(
        big_link.sync_count(),
        big_syncs,
        "the larger relay keeps both either way"
    );
    let devices = h.runtime.list_devices().await.unwrap();
    let excluded = |id: i32| -> Vec<String> {
        devices
            .iter()
            .find(|device| device.id == id)
            .unwrap()
            .excluded_from
            .iter()
            .map(|exclusion| exclusion.relay_id.clone())
            .collect()
    };
    assert_eq!(excluded(phone.id), vec![small.clone()]);
    assert!(excluded(tablet.id).is_empty());

    // Seen again, still first: no relay has anything new to hear.
    let small_syncs = small_link.sync_count();
    assert!(h.runtime.touch_device(tablet.id, &big).await.unwrap());
    assert_eq!(small_link.sync_count(), small_syncs);
    assert_eq!(big_link.sync_count(), big_syncs);
}

#[tokio::test]
async fn a_device_list_read_first_still_tells_the_relays_what_changed() {
    let h = harness().await;
    let phone = h.add_device("Phone").await;
    let tablet = h.add_device("Tablet").await;
    relay_service::touch_relay_device(&h.db, phone.id, "own-1")
        .await
        .unwrap();
    let (_, small) = h.add_endpoint("https://relay.one").await;
    h.switch_on(&small).await;
    let small_link = h.links.latest(&small);
    small_link.online(1, true);
    wait_until("relay online", || {
        h.link_state(&small) == RelayLinkState::Online
    })
    .await;
    assert_eq!(small_link.last_sync(), Some(vec![phone.tag.clone()]));

    // The tablet's connection is stored, and the settings view reads the
    // list before the connection's own reload gets to it.
    relay_service::touch_relay_device(&h.db, tablet.id, &small)
        .await
        .unwrap();
    h.runtime.list_devices().await.unwrap();
    assert_eq!(small_link.last_sync(), Some(vec![tablet.tag.clone()]));

    let syncs = small_link.sync_count();
    assert!(h.runtime.touch_device(tablet.id, &small).await.unwrap());
    assert_eq!(small_link.sync_count(), syncs, "nothing new to hear");
}

#[tokio::test]
async fn a_connection_that_cannot_be_recorded_is_an_error_not_a_removal() {
    let h = harness().await;
    let phone = h.add_device("Phone").await;
    h.db.execute_raw(Statement::from_string(
        DbBackend::Sqlite,
        "DROP TABLE relay_device".to_owned(),
    ))
    .await
    .unwrap();
    assert!(h.runtime.touch_device(phone.id, "own-1").await.is_err());
}

#[tokio::test]
async fn removing_a_device_ends_its_tunnels() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let phone = h.add_device("Phone").await;
    let tablet = h.add_device("Tablet").await;
    let (_, phone_tunnel) = h.ready_tunnel(&id, phone.id);
    let (t2, tablet_tunnel) = h.ready_tunnel(&id, tablet.id);
    assert_eq!(phone_tunnel.ready(), Some(phone.id));
    assert_eq!(h.runtime.status().online_devices, 2);
    assert_eq!(h.runtime.live_device_ids().len(), 2);
    let listed = h.runtime.list_devices().await.unwrap();
    let phone_view = listed.iter().find(|device| device.id == phone.id).unwrap();
    assert!(phone_view.online);
    assert_eq!(phone_view.via_relay_id.as_deref(), Some(id.as_str()));

    h.runtime.remove_device(phone.id).await.unwrap();
    assert_eq!(
        phone_tunnel.closed(),
        Some((1000, reason::REVOKED.to_string()))
    );
    assert_eq!(tablet_tunnel.closed(), None);
    assert_eq!(h.runtime.status().online_devices, 1);
    assert_eq!(h.runtime.live_device_ids(), vec![tablet.id]);
    let listed = h.runtime.list_devices().await.unwrap();
    assert_eq!(
        listed.iter().map(|device| device.id).collect::<Vec<_>>(),
        vec![tablet.id]
    );
    // The relay hears of it too.
    let link = h.links.latest(&id);
    assert_eq!(link.last_sync(), Some(vec![tablet.tag.clone()]));
    // A resume that looked the device up before it went is refused.
    assert!(!h.runtime.touch_device(phone.id, &id).await.unwrap());

    // A tunnel closed meanwhile never becomes ready.
    h.runtime.unregister_tunnel(t2);
    assert!(!h.runtime.tunnel_ready(
        t2,
        tablet.id,
        &router(),
        FirstCtrls::Resume {
            ready: ready_ctrl()
        }
    ));
}

#[tokio::test]
async fn a_device_removed_by_the_cleanup_ends_its_tunnels() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(&id, device.id);
    assert!(!h.runtime.device_visible(device.id));
    tunnel.visible.store(true, Ordering::SeqCst);
    assert!(h.runtime.device_visible(device.id));

    relay_service::delete_relay_device(&h.db, device.id)
        .await
        .unwrap();
    h.runtime.device_removed(device.id).await;
    assert_eq!(tunnel.closed(), Some((1000, reason::REVOKED.to_string())));
    assert!(h.runtime.live_device_ids().is_empty());
    assert!(!h.runtime.device_visible(device.id));
    assert!(h.runtime.list_devices().await.unwrap().is_empty());
}

#[tokio::test]
async fn ready_tunnels_hear_of_a_new_relay() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(&id, device.id);

    h.runtime
        .add_own(
            &AccessKey::generate().relay_link("https://relay.two"),
            Some("Two".into()),
        )
        .await
        .unwrap();
    let relays = device_relays(&h.runtime.state());
    assert_eq!(relays.len(), 2);
    assert!(tunnel
        .sent()
        .iter()
        .any(|msg| matches!(msg, Ctrl::RelaysUpdate { relays: listed } if listed.len() == 2)));
}

// ─── Making a tunnel ready (§5.6) ───────────────────────────────────────

#[tokio::test]
async fn a_device_removed_during_its_resume_never_becomes_ready() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let tunnel = Arc::new(FakeTunnel::default());
    let t = h
        .runtime
        .register_tunnel(&id, h.generation(&id), tunnel.clone())
        .unwrap();

    // Removed between the resume's lookup and its `ready`.
    h.runtime.remove_device(device.id).await.unwrap();
    assert!(!h.runtime.tunnel_ready(
        t,
        device.id,
        &router(),
        FirstCtrls::Resume {
            ready: ready_ctrl()
        }
    ));
    assert_eq!(tunnel.ready(), None, "no stream got through");
    assert!(tunnel.sent().is_empty(), "no `ready`");
    assert_eq!(tunnel.closed(), Some((1000, reason::REVOKED.to_string())));
    assert_eq!(h.runtime.status().online_devices, 0);
}

#[tokio::test]
async fn a_ready_tunnel_hears_its_first_messages_in_order() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;

    // Pairing: `pair.ok` with the relay list, then `ready`.
    let paired = Arc::new(FakeTunnel::default());
    let t = h
        .runtime
        .register_tunnel(&id, h.generation(&id), paired.clone())
        .unwrap();
    assert!(h.runtime.tunnel_ready(
        t,
        device.id,
        &router(),
        FirstCtrls::Pair {
            tag: device.tag.clone(),
            ready: ready_ctrl()
        }
    ));
    let sent = paired.sent();
    assert_eq!(sent.len(), 2);
    assert!(matches!(
        &sent[0],
        Ctrl::PairOk { tag, relays } if *tag == device.tag && relays[0].id == id
    ));
    assert_eq!(sent[1], ready_ctrl());
    assert_eq!(paired.ready(), Some(device.id));

    // Resume: `ready`, then the relay list.
    let (_, resumed) = h.ready_tunnel(&id, device.id);
    let sent = resumed.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], ready_ctrl());
    assert!(matches!(&sent[1], Ctrl::RelaysUpdate { relays } if relays[0].id == id));
}

#[tokio::test]
async fn a_handshake_through_a_stopped_link_is_refused() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let old = h.generation(&id);
    let tunnel = Arc::new(FakeTunnel::default());
    let t = h.runtime.register_tunnel(&id, old, tunnel.clone()).unwrap();

    // The link stops while the handshake runs: the tunnel goes with it.
    h.runtime.update_own(&id, None, Some(false)).await.unwrap();
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    assert!(!h.runtime.tunnel_ready(
        t,
        device.id,
        &router(),
        FirstCtrls::Resume {
            ready: ready_ctrl()
        }
    ));

    // Back on: a new link, and the old one's connections stay refused.
    h.runtime.update_own(&id, None, Some(true)).await.unwrap();
    assert_ne!(h.generation(&id), old);
    assert!(h
        .runtime
        .register_tunnel(&id, old, Arc::new(FakeTunnel::default()))
        .is_none());
    assert!(h
        .runtime
        .register_tunnel(&id, h.generation(&id), Arc::new(FakeTunnel::default()))
        .is_some());
}

// ─── Pairing ────────────────────────────────────────────────────────────

#[tokio::test]
async fn pairing_needs_relay_access_and_an_online_shell_relay() {
    let h = harness().await;
    let error = h.runtime.start_pairing("dialog").unwrap_err();
    assert_eq!(detail(&error), Some("relay_off"));

    let (_, id) = h.add_endpoint("https://relay.one").await;
    h.switch_on(&id).await;
    let error = h.runtime.start_pairing("dialog").unwrap_err();
    assert_eq!(detail(&error), Some("no_online_relay"));
    assert!(h.runtime.status().pairing.is_none());

    // Online, but without the Shell: no link to open either.
    h.links.latest(&id).online(10, false);
    wait_until("online", || h.link_state(&id) == RelayLinkState::Online).await;
    let error = h.runtime.start_pairing("dialog").unwrap_err();
    assert_eq!(detail(&error), Some("no_online_relay"));
}

#[tokio::test]
async fn pairing_arms_a_secret_and_re_arms_after_each_use() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let link = h.links.latest(&id);

    let pairing = h.runtime.start_pairing("dialog").unwrap();
    assert!(pairing.link.starts_with("https://relay.one/#"));
    assert!(pairing.alternatives.is_empty());
    assert!(pairing.expires_at > chrono::Utc::now().timestamp_millis());
    assert_eq!(h.runtime.status().pairing, Some(pairing.clone()));
    let first_gate = link.arms().pop().expect("armed on the online relay");
    assert!(matches!(
        link.calls().last(),
        Some(Call::Arm { exp, .. }) if *exp * 1000 == pairing.expires_at
    ));

    let candidates = h.runtime.pairing_candidates();
    assert_eq!(candidates.len(), 1);
    let generation = candidates[0].generation;
    assert_eq!(h.runtime.claim_pairing(generation), Claim::Won);
    // The next device gets a new secret; a second claimant of the old one
    // lost the race.
    let second_gate = link.arms().pop().unwrap();
    assert_ne!(first_gate, second_gate);
    assert_ne!(h.runtime.status().pairing, Some(pairing));
    assert_eq!(h.runtime.claim_pairing(generation), Claim::Superseded);
    assert_eq!(h.runtime.claim_pairing(generation + 100), Claim::Unknown);

    h.runtime.cancel_pairing("dialog");
    assert!(h.runtime.status().pairing.is_none());
    assert_eq!(link.calls().last(), Some(&Call::Disarm));
    assert_eq!(
        h.runtime.claim_pairing(generation + 1),
        Claim::Unknown,
        "a cancelled secret no longer pairs"
    );
}

#[tokio::test]
async fn a_relay_coming_online_while_pairing_gets_the_current_secret() {
    let h = harness().await;
    let (_, first) = h.online_relay(10, true).await;
    let (_, second) = h.add_endpoint("https://relay.two").await;
    h.runtime
        .update_own(&second, None, Some(true))
        .await
        .unwrap();
    let pairing = h.runtime.start_pairing("dialog").unwrap();
    let gate = h.links.latest(&first).arms().pop().unwrap();
    assert!(h.links.latest(&second).arms().is_empty(), "not online yet");

    h.links.latest(&second).online(10, true);
    wait_until("armed on the second relay", || {
        h.links.latest(&second).arms().last() == Some(&gate)
    })
    .await;
    // Its Shell is offered as an alternative to the QR's.
    wait_until("an alternative link", || {
        h.runtime
            .status()
            .pairing
            .is_some_and(|now| now.alternatives.len() == 1)
    })
    .await;
    let now = h.runtime.status().pairing.unwrap();
    // Same secret and Shell; the link now also lists the second relay.
    assert!(now.link.starts_with("https://relay.one/#"));
    assert_eq!(now.expires_at, pairing.expires_at);
    assert_eq!(now.alternatives[0].relay_id, second);
    assert!(now.alternatives[0].url.starts_with("https://relay.two/#"));
}

#[tokio::test]
async fn a_pairing_holder_must_be_a_short_url_safe_id() {
    let h = harness().await;
    h.online_relay(10, true).await;
    for holder in ["", "a b", "x/y", "a".repeat(65).as_str()] {
        let error = h.runtime.start_pairing(holder).unwrap_err();
        assert!(
            matches!(error.code, AppErrorCode::InvalidInput),
            "{holder:?}"
        );
    }
    assert!(h.runtime.status().pairing.is_none());
    h.runtime.start_pairing(&"a".repeat(64)).unwrap();
}

#[tokio::test]
async fn pairing_holders_share_one_code_until_the_last_one_cancels() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let link = h.links.latest(&id);

    let first = h.runtime.start_pairing("window-a").unwrap();
    let arms = link.arms().len();
    // A second dialog, and a renewal, show the same code without re-arming.
    assert_eq!(h.runtime.start_pairing("window-b").unwrap(), first);
    assert_eq!(h.runtime.start_pairing("window-a").unwrap(), first);
    assert_eq!(link.arms().len(), arms);

    h.runtime.cancel_pairing("window-a");
    assert_eq!(h.runtime.status().pairing, Some(first.clone()));
    assert_ne!(link.calls().last(), Some(&Call::Disarm));
    // Cancelling an unknown or already-gone holder changes nothing.
    h.runtime.cancel_pairing("window-a");
    h.runtime.cancel_pairing("stranger");
    assert_eq!(h.runtime.status().pairing, Some(first));

    h.runtime.cancel_pairing("window-b");
    assert!(h.runtime.status().pairing.is_none());
    assert_eq!(link.calls().last(), Some(&Call::Disarm));
}

#[tokio::test]
async fn a_lapsed_holder_does_not_keep_pairing_open_after_the_last_cancel() {
    let h = harness().await;
    h.online_relay(10, true).await;
    h.runtime.start_pairing("window-a").unwrap();
    h.runtime.start_pairing("window-b").unwrap();
    // Window B went away without cancelling, and its lease ran out.
    h.runtime
        .state()
        .pairing_holders
        .insert("window-b".to_string(), now_secs() - 1);

    h.runtime.cancel_pairing("window-a");
    assert!(h.runtime.status().pairing.is_none());
}

#[test]
fn pruning_drops_only_lapsed_pairing_leases() {
    let mut holders = HashMap::from([("old".to_string(), 100), ("new".to_string(), 200)]);
    prune_pairing_holders(&mut holders, 100);
    assert!(holders.len() == 1 && holders.contains_key("new"));
    prune_pairing_holders(&mut holders, 200);
    assert!(holders.is_empty());
}

#[tokio::test]
async fn an_expiring_secret_re_arms_only_while_a_lease_runs() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let link = h.links.latest(&id);

    let pairing = h.runtime.start_pairing("dialog").unwrap();
    let generation = h.runtime.pairing_candidates()[0].generation;
    // The lease still runs: a new secret replaces the expired one.
    h.runtime.pairing_expired(generation, now_secs());
    let renewed = h.runtime.status().pairing.expect("still open");
    assert_ne!(renewed.link, pairing.link);

    // The dialog went away without cancelling: its lease lapses and the
    // next expiry closes pairing instead of re-arming.
    let generation = h.runtime.pairing_candidates()[0].generation;
    h.runtime
        .pairing_expired(generation, now_secs() + PAIR_GATE_MAX_TTL_SECS + 1);
    assert!(h.runtime.status().pairing.is_none());
    assert_eq!(link.calls().last(), Some(&Call::Disarm));
}

// ─── Approvals ──────────────────────────────────────────────────────────

#[tokio::test]
async fn an_approval_waits_for_room_before_it_can_be_allowed() {
    let mut h = harness().await;
    let existing = h.add_device("Phone").await;
    let (_, id) = h.online_relay(1, true).await;
    h.emitted();

    let (approval, decision) = h.runtime.raise_approval(
        "Tablet",
        "Safari",
        &id,
        ApprovalSource::Pair,
        Some("123456"),
    );
    let events = h.emitted();
    assert!(events.contains(&RELAY_APPROVAL_REQUESTED_EVENT.to_string()));
    let notes = h.app.notes.lock().unwrap().clone();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].1.contains("Tablet") && notes[0].1.contains("123456"));

    let listed = h.runtime.list_approvals();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, approval);
    assert_eq!(listed[0].relay_name, "Mine");
    assert!(listed[0].no_capacity, "the only relay is full");

    let error = h.runtime.decide_approval(&approval, true).unwrap_err();
    assert_eq!(detail(&error), Some("no_capacity"));
    assert_eq!(h.runtime.list_approvals().len(), 1, "still waiting");

    // Room made: now it can be allowed.
    h.runtime.remove_device(existing.id).await.unwrap();
    assert!(!h.runtime.list_approvals()[0].no_capacity);
    h.runtime.decide_approval(&approval, true).unwrap();
    assert_eq!(decision.await, Ok(true));
    assert!(h.runtime.list_approvals().is_empty());
    assert!(h
        .emitted()
        .contains(&RELAY_APPROVAL_RESOLVED_EVENT.to_string()));

    let error = h.runtime.decide_approval(&approval, false).unwrap_err();
    assert!(matches!(error.code, AppErrorCode::NotFound));
}

#[tokio::test]
async fn a_denied_or_dropped_approval_resolves() {
    let mut h = harness().await;
    let (_, id) = h.online_relay(10, true).await;

    let (denied, decision) =
        h.runtime
            .raise_approval("A", "ua", &id, ApprovalSource::Pair, Some("111111"));
    h.runtime.decide_approval(&denied, false).unwrap();
    assert_eq!(decision.await, Ok(false));

    let (timed_out, decision) =
        h.runtime
            .raise_approval("B", "ua", &id, ApprovalSource::Pair, Some("222222"));
    h.emitted();
    h.runtime.drop_approval(&timed_out);
    assert!(decision.await.is_err());
    assert!(h
        .emitted()
        .contains(&RELAY_APPROVAL_RESOLVED_EVENT.to_string()));
    assert!(h.runtime.list_approvals().is_empty());
}

#[tokio::test]
async fn an_account_device_is_asked_for_without_a_code() {
    let mut h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    h.emitted();

    let (approval, decision) =
        h.runtime
            .raise_approval("Pixel", "Chrome", &id, ApprovalSource::Account, None);
    let listed = h.runtime.list_approvals();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].source, ApprovalSource::Account);
    assert_eq!(listed[0].sas, None);
    let notes = h.app.notes.lock().unwrap().clone();
    assert!(notes[0].1.contains("Pixel") && notes[0].1.contains("SpaceRing account"));
    assert!(!notes[0].1.contains("Verification code"));

    h.runtime.decide_approval(&approval, true).unwrap();
    assert_eq!(decision.await, Ok(true));
    assert!(h.runtime.has_room());
    h.runtime.note_auto_approved("Pixel", &id);
    let notes = h.app.notes.lock().unwrap().clone();
    assert!(notes[1].1.starts_with("Allowed") && notes[1].1.contains("Pixel"));
}

#[tokio::test]
async fn relays_are_reached_through_the_proxy_unless_the_person_says_directly() {
    let h = harness().await;
    assert!(h.runtime.status().use_proxy);
    let (endpoint, own) = h.online_relay(10, true).await;
    let srn = h.srn_online("cn").await;
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(&own, device.id);
    let first = h.links.latest(&own);
    assert!(first.use_proxy && srn.use_proxy);

    // The same choice again changes nothing.
    assert!(h.runtime.set_use_proxy(true).await.unwrap().use_proxy);
    assert_eq!(h.links.count(&own), 1);
    assert!(!first.stopped() && tunnel.closed().is_none());

    // Directly: every relay reconnects that way at once.
    let status = h.runtime.set_use_proxy(false).await.unwrap();
    assert!(!status.use_proxy);
    assert!(first.stopped() && srn.stopped());
    assert!(tunnel.closed().is_some());
    assert_eq!(h.links.count(&own), 2);
    assert!(!h.links.latest(&own).use_proxy);
    wait_until("the SpaceRing link", || h.links.count(SRN_LINK_ID) == 2).await;
    assert!(!h.links.latest(SRN_LINK_ID).use_proxy);

    // So do the check of a new relay and the latency probes.
    let link = AccessKey::generate().relay_link("https://relay.two");
    h.probe.use_proxy.store(true, Ordering::SeqCst);
    let added = h.runtime.add_own(&link, None).await.unwrap();
    assert!(!h.probe.use_proxy.load(Ordering::SeqCst));
    assert!(!h.links.latest(&added.id).use_proxy);
    h.runtime.measure_srn_regions().await.unwrap();
    assert_eq!(*h.regions.measured_proxy.lock().unwrap(), vec![false]);

    // Kept: a relay switched off and on again is still reached directly.
    h.runtime.update_own(&own, None, Some(false)).await.unwrap();
    h.switch_on(&own_link_id(endpoint)).await;
    assert!(!h.links.latest(&own).use_proxy);
}

#[tokio::test]
async fn a_secret_handed_to_a_phone_survives_its_relay_reconnecting() {
    let h = harness().await;
    let (_, own) = h.online_relay(10, true).await;
    // No dialog open: armed for this phone alone.
    h.runtime.bind_pairing("phone-key", "group").unwrap();
    let gate = h.links.latest(&own).arms().pop().expect("armed");

    h.runtime.set_use_proxy(false).await.unwrap();
    let link = h.links.latest(&own);
    assert!(link.arms().is_empty(), "a new link, not online yet");
    link.online(10, true);
    wait_until("armed again", || link.arms().last() == Some(&gate)).await;
    assert!(h.runtime.status().pairing.is_none(), "shown to nobody");
}

#[tokio::test]
async fn a_latency_measurement_goes_the_way_chosen_when_its_turn_comes() {
    let h = harness().await;
    let running = h.runtime.measuring.lock().await;
    h.runtime.set_use_proxy(false).await.unwrap();
    let queued = tokio::spawn({
        let runtime = h.runtime.clone();
        async move { runtime.measure_srn_regions().await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.runtime.set_use_proxy(true).await.unwrap();
    drop(running);
    queued.await.unwrap().unwrap();
    assert_eq!(*h.regions.measured_proxy.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn a_region_switch_cut_short_by_the_proxy_choice_counts_as_failed() {
    let h = harness().await;
    h.srn_online("cn").await;
    h.runtime.set_srn_region("jp").await.unwrap();
    let region = h.runtime.set_use_proxy(false).await.unwrap().srn_region;
    assert_eq!(region.selected.as_deref(), Some("cn"));
    assert!(region.switching.is_none());
    let last = region.last_switch.expect("a switch result");
    assert!(!last.ok && last.to == "jp");
}

#[tokio::test]
async fn account_devices_are_asked_for_until_the_person_says_otherwise() {
    let h = harness().await;
    assert!(!h.runtime.srn_account_auto_approve().await.unwrap());
    assert!(h.runtime.set_srn_account_auto_approve(true).await.unwrap());
    assert!(h.runtime.srn_account_auto_approve().await.unwrap());
    assert!(!h.runtime.set_srn_account_auto_approve(false).await.unwrap());
    assert!(!h.runtime.srn_account_auto_approve().await.unwrap());
}

#[tokio::test]
async fn turning_relay_access_off_ends_tunnels_and_approvals() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let generation = h.generation(&id);
    let (_, tunnel) = h.ready_tunnel(&id, device.id);
    h.runtime.start_pairing("dialog").unwrap();
    let (_, decision) =
        h.runtime
            .raise_approval("Tablet", "ua", &id, ApprovalSource::Pair, Some("123456"));

    // Its only relay switched off.
    h.runtime.update_own(&id, None, Some(false)).await.unwrap();
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    assert!(decision.await.is_err());
    let status = h.runtime.status();
    assert!(status.pairing.is_none());
    assert_eq!(status.online_devices, 0);
    assert!(h.runtime.register_tunnel(&id, generation, tunnel).is_none());
    assert!(h.runtime.host_context().is_none());
    assert!(!h.runtime.relay_enabled());
    // The paired devices stay for the next time.
    assert_eq!(h.runtime.list_devices().await.unwrap().len(), 1);
}

// ─── Identity ───────────────────────────────────────────────────────────

#[tokio::test]
async fn resetting_the_identity_forgets_every_device() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let before = h.runtime.status().host_id.unwrap();
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(&id, device.id);
    let old_link = h.links.latest(&id);

    let status = h.runtime.reset_identity().await.unwrap();
    let after = status.host_id.unwrap();
    assert_ne!(before, after);
    assert_eq!(h.runtime.host_context().unwrap().host_id, after);
    assert_eq!(h.runtime.host_id(), Some(after));
    assert_eq!(tunnel.closed(), Some((1000, reason::REVOKED.to_string())));
    assert!(h.runtime.list_devices().await.unwrap().is_empty());
    // The relay sees a new host: a new login.
    assert!(old_link.stopped());
    assert_eq!(h.links.count(&id), 2);
}

// ─── SpaceRing ──────────────────────────────────────────────────────────

#[tokio::test]
async fn the_spacering_relay_needs_a_region_first() {
    let h = harness().await;
    h.srn.sign_in(true);

    let error = h.runtime.set_srn_enabled(true).await.unwrap_err();
    assert_eq!(detail(&error), Some("srn_region_unset"));
    assert!(!relay_service::get_relay_srn_enabled(&h.db).await.unwrap());
    assert_eq!(h.srn.registered.load(Ordering::SeqCst), 0);
    assert_eq!(h.links.count(SRN_LINK_ID), 0);

    let error = h.runtime.set_srn_region("nowhere").await.unwrap_err();
    assert_eq!(detail(&error), Some("srn_region_unknown"));
}

#[tokio::test]
async fn the_spacering_relay_needs_a_sign_in_with_relay_access() {
    let h = harness().await;
    h.runtime.set_srn_region("cn").await.unwrap();

    let error = h.runtime.set_srn_enabled(true).await.unwrap_err();
    assert_eq!(detail(&error), Some("srn_signed_out"));
    h.srn.sign_in(false);
    let error = h.runtime.set_srn_enabled(true).await.unwrap_err();
    assert_eq!(detail(&error), Some("srn_needs_scope"));
    h.srn.sign_in(true);
    *h.srn.register_error.lock().unwrap() = Some(error_code::SRN_HOST_TAKEN);
    let error = h.runtime.set_srn_enabled(true).await.unwrap_err();
    assert_eq!(detail(&error), Some("srn_host_taken"));
    assert!(!relay_service::get_relay_srn_enabled(&h.db).await.unwrap());
    assert_eq!(h.links.count(SRN_LINK_ID), 0);

    *h.srn.register_error.lock().unwrap() = None;
    let status = h.runtime.set_srn_enabled(true).await.unwrap();
    assert!(status.srn.signed_in);
    assert_eq!(h.srn.registered.load(Ordering::SeqCst), 1);
    assert!(relay_service::get_relay_srn_enabled(&h.db).await.unwrap());
    wait_until("the SpaceRing link", || h.links.count(SRN_LINK_ID) == 1).await;
    // The first node of this Host's order in the region.
    let first = h.node_order("cn")[0].clone();
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, first.url);
    let srn = h.link(SRN_LINK_ID);
    assert_eq!(srn.kind, RelayKind::Srn);
    assert_eq!(srn.name, "SpaceRing");
    assert_eq!(srn.url.as_deref(), Some(first.url.as_str()));
    assert_eq!(srn.tier.as_deref(), Some("free"));
    assert_eq!(srn.region.as_deref(), Some("cn"));
    assert_eq!(h.region_status().node, Some(first.id));
    // SpaceRing's relay requests go to the region's API first.
    assert_eq!(
        h.srn.last_api().as_deref(),
        Some("https://api-cn.spacering.net")
    );
    // Turning it on fetches the region config.
    wait_until("a refresh", || h.regions.refreshes().contains(&"manual")).await;
}

#[tokio::test]
async fn the_spacering_relay_follows_the_account() {
    let h = harness().await;
    let first = h.srn_online("cn").await;
    // Online once: the region config is fetched.
    wait_until("a refresh on the first ready", || {
        h.regions.refreshes().contains(&"first_ready")
    })
    .await;

    h.srn.sign_out();
    h.runtime.account_changed();
    wait_until("signed out", || {
        h.link(SRN_LINK_ID)
            .error
            .is_some_and(|error| error.code == "srn_signed_out")
    })
    .await;
    assert_eq!(h.link_state(SRN_LINK_ID), RelayLinkState::Error);
    assert!(first.stopped());
    assert_eq!(
        h.region_status().selected.as_deref(),
        Some("cn"),
        "the region stays across a sign-out"
    );

    h.srn.sign_in(true);
    h.runtime.account_changed();
    wait_until("a new SpaceRing link", || h.links.count(SRN_LINK_ID) == 2).await;
    assert_eq!(h.link_state(SRN_LINK_ID), RelayLinkState::Connecting);

    // Another account event with nothing to change leaves the link alone.
    h.runtime.account_changed();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 2);
}

#[tokio::test]
async fn the_spacering_switch_alone_turns_relay_access_on_and_off() {
    let h = harness().await;
    h.srn.sign_in(true);
    h.runtime.set_srn_region("cn").await.unwrap();
    assert!(!h.runtime.status().enabled);
    assert_eq!(h.runtime.status().host_id, None);

    let status = h.runtime.set_srn_enabled(true).await.unwrap();
    assert!(status.enabled);
    assert!(status.host_id.is_some());
    wait_until("the SpaceRing link", || h.links.count(SRN_LINK_ID) == 1).await;
    let link = h.links.latest(SRN_LINK_ID);

    let status = h.runtime.set_srn_enabled(false).await.unwrap();
    assert!(!status.enabled);
    assert!(status.host_id.is_some(), "the identity stays");
    assert!(link.stopped());
    assert_eq!(h.link(SRN_LINK_ID).state, RelayLinkState::Off);
}

// ─── Choosing the node and failing over (§5.3) ──────────────────────────

#[tokio::test]
async fn a_node_not_online_in_time_gives_way_to_the_next_and_the_link_stays_there() {
    let h = harness_with(QUICK, test_regions()).await;
    let first = h.srn_on("cn").await;
    let order = h.node_order("cn");
    assert_eq!(first.origin, order[0].url);

    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert!(first.stopped());
    let second = h.links.latest(SRN_LINK_ID);
    assert_eq!(second.origin, order[1].url);
    second.online(3, true);
    wait_until("online", || {
        h.link_state(SRN_LINK_ID) == RelayLinkState::Online
    })
    .await;
    assert_eq!(h.region_status().node, Some(order[1].id.clone()));

    // Online: no clock runs, and no move back to the node ranked higher.
    tokio::time::sleep(QUICK.node_ready * 3).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 2);
    assert!(!second.stopped());
}

#[tokio::test]
async fn a_round_where_every_node_failed_backs_off_before_the_next() {
    let h = harness_with(QUICK, test_regions()).await;
    h.srn_on("jp").await;
    let order = h.node_order("jp");
    wait_until("the second node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, order[1].url);

    // The second node fails too; the next round waits (at least half a
    // second) and starts from the top again.
    tokio::time::sleep(QUICK.node_ready * 2).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 2, "backing off");
    wait_until("the next round", || h.links.count(SRN_LINK_ID) == 3).await;
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, order[0].url);
}

#[tokio::test]
async fn the_ready_time_runs_only_once_a_token_is_in_hand() {
    let h = harness_with(QUICK, test_regions()).await;
    let first = h.srn_online("cn").await;

    // The link drops while no token can be had: not the node's fault.
    h.srn.open.send_replace(false);
    first.dropped(None);
    tokio::time::sleep(QUICK.node_ready * 3).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 1);
    assert!(!first.stopped());

    // A token at last: now the node has its time, and loses it.
    h.srn.open.send_replace(true);
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert!(first.stopped());
    assert_eq!(
        h.links.latest(SRN_LINK_ID).origin,
        h.node_order("cn")[1].url
    );
}

#[tokio::test]
async fn a_node_whose_front_answers_5xx_is_left_at_once() {
    // PATIENT: the ready time alone would keep the link there for long.
    let h = harness().await;
    let first = h.srn_online("cn").await;
    let order = h.node_order("cn");
    assert_eq!(first.origin, order[0].url);

    // The relay behind the node's proxy is gone (502) or full (503).
    first.dropped(Some(502));
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert!(first.stopped());
    let second = h.links.latest(SRN_LINK_ID);
    assert_eq!(second.origin, order[1].url);

    // A network error alone is not enough: the node keeps its time.
    second.online(3, true);
    wait_until("online", || {
        h.link_state(SRN_LINK_ID) == RelayLinkState::Online
    })
    .await;
    second.dropped(None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 2);
    assert!(!second.stopped());
}

#[tokio::test]
async fn a_full_nodes_retry_after_holds_the_next_round_back() {
    // PATIENT: only the refusals end a node's turn.
    let h = harness().await;
    let first = h.srn_on("jp").await;
    let full = || LinkState::Connecting {
        last_error: Some(
            LinkError::new(error_code::UNREACHABLE, "HTTP 503")
                .with_status(503)
                .with_retry_after(Duration::from_secs(2)),
        ),
    };

    // Both nodes at their socket cap: each is left at once…
    first.send(full());
    wait_until("the second node", || h.links.count(SRN_LINK_ID) == 2).await;
    h.links.latest(SRN_LINK_ID).send(full());

    // …but the next round waits out their two seconds, not just its own
    // backoff (at most one second here).
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 2, "held back");
    wait_until("the next round", || h.links.count(SRN_LINK_ID) == 3).await;
    assert_eq!(
        h.links.latest(SRN_LINK_ID).origin,
        h.node_order("jp")[0].url
    );
}

#[tokio::test]
async fn a_node_added_while_the_round_waits_is_tried_at_once() {
    let h = harness().await;
    let first = h.srn_on("jp").await;
    let full = || LinkState::Connecting {
        last_error: Some(
            LinkError::new(error_code::UNREACHABLE, "HTTP 503")
                .with_status(503)
                .with_retry_after(Duration::from_secs(10)),
        ),
    };
    first.send(full());
    wait_until("the second node", || h.links.count(SRN_LINK_ID) == 2).await;
    h.links.latest(SRN_LINK_ID).send(full());
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Both full for ten seconds; a node added meanwhile does not wait.
    let added = "https://jp-c.relay.codeg.app";
    h.regions.set(revised(&h.regions.current(), |regions| {
        regions[1].nodes.push(RegionNode {
            id: "jp-c".to_string(),
            url: added.to_string(),
            weight: 1,
        });
    }));
    wait_until("the added node", || h.links.count(SRN_LINK_ID) == 3).await;
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, added);
}

#[tokio::test]
async fn refusals_about_the_token_or_the_plan_keep_the_link_on_its_node() {
    let h = harness_with(QUICK, test_regions()).await;
    let first = h.srn_online("cn").await;

    // An expired token, a limit, rate limiting: the link copes on its node.
    for status in [4401, 4409, 4413, 4429] {
        first.dropped(Some(status));
    }
    tokio::time::sleep(QUICK.node_ready * 3).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 1);

    // The plan does not allow it: the link stops, and no other node helps.
    first.send(LinkState::Error(
        LinkError::new(error_code::OTHER, "plan").with_status(4403),
    ));
    wait_until("the error", || {
        h.link_state(SRN_LINK_ID) == RelayLinkState::Error
    })
    .await;
    tokio::time::sleep(QUICK.node_ready * 3).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 1);
}

#[tokio::test]
async fn a_draining_node_is_left_at_once_and_keeps_its_tunnels_until_spacering_is_off() {
    let h = harness().await;
    let first = h.srn_online("cn").await;
    let order = h.node_order("cn");
    let device = h.add_device("Phone").await;
    let old = h.generation(SRN_LINK_ID);
    let (_, tunnel) = h.ready_tunnel(SRN_LINK_ID, device.id);

    first.send(LinkState::Draining { grace_ms: 30_000 });
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert!(first.stopped());
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, order[1].url);
    // The draining node keeps them for its grace period.
    assert_eq!(tunnel.closed(), None);
    assert_eq!(h.runtime.status().online_devices, 1);
    // A handshake that finishes through the old node is refused.
    assert!(h
        .runtime
        .register_tunnel(SRN_LINK_ID, old, Arc::new(FakeTunnel::default()))
        .is_none());

    h.runtime.set_srn_enabled(false).await.unwrap();
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    assert_eq!(h.runtime.status().online_devices, 0);
}

#[tokio::test]
async fn signing_out_closes_the_tunnels_a_draining_node_kept() {
    let h = harness().await;
    let first = h.srn_online("cn").await;
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(SRN_LINK_ID, device.id);
    first.send(LinkState::Draining { grace_ms: 30_000 });
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert_eq!(tunnel.closed(), None);

    h.srn.sign_out();
    h.runtime.account_changed();
    wait_until("the tunnel closed", || tunnel.closed().is_some()).await;
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    assert!(h.links.latest(SRN_LINK_ID).stopped());
}

#[tokio::test]
async fn a_node_gone_from_the_config_is_left_and_its_tunnels_close() {
    let h = harness().await;
    let first = h.srn_online("cn").await;
    let order = h.node_order("cn");
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(SRN_LINK_ID, device.id);

    let gone = order[0].id.clone();
    h.regions.set(revised(&h.regions.current(), |regions| {
        regions[0].nodes.retain(|node| node.id != gone);
    }));
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    assert!(first.stopped());
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, order[1].url);
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
}

#[tokio::test]
async fn a_node_at_a_new_address_is_left_for_it_and_a_new_weight_changes_nothing() {
    let h = harness().await;
    let first = h.srn_online("cn").await;
    let order = h.node_order("cn");
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(SRN_LINK_ID, device.id);
    let current = order[0].id.clone();

    h.regions.set(revised(&h.regions.current(), |regions| {
        for node in &mut regions[0].nodes {
            if node.id == current {
                node.weight = 5;
            }
        }
    }));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!first.stopped());
    assert_eq!(h.links.count(SRN_LINK_ID), 1);

    let moved = "https://moved.relay.codeg.app";
    h.regions.set(revised(&h.regions.current(), |regions| {
        for node in &mut regions[0].nodes {
            if node.id == current {
                node.url = moved.to_string();
            }
        }
    }));
    wait_until("the node at its new address", || {
        h.links.count(SRN_LINK_ID) == 2
    })
    .await;
    assert!(first.stopped());
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, moved);
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
}

#[tokio::test]
async fn a_node_that_failed_is_back_in_the_running_once_another_was_online() {
    let h = harness_with(QUICK, test_regions()).await;
    h.srn_on("jp").await;
    let order = h.node_order("jp");
    // The first node never comes online; the second does.
    wait_until("the second node", || h.links.count(SRN_LINK_ID) == 2).await;
    let second = h.links.latest(SRN_LINK_ID);
    assert_eq!(second.origin, order[1].url);
    second.online(3, true);
    wait_until("online", || {
        h.link_state(SRN_LINK_ID) == RelayLinkState::Online
    })
    .await;

    // The second drains: the first is tried at once, not after the drain.
    second.send(LinkState::Draining { grace_ms: 0 });
    wait_until("the first node again", || h.links.count(SRN_LINK_ID) == 3).await;
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, order[0].url);
}

#[tokio::test]
async fn the_next_node_is_dialed_only_once_the_old_link_has_ended() {
    let h = harness().await;
    h.links.hold.store(true, Ordering::SeqCst);
    let first = h.srn_online("cn").await;

    first.send(LinkState::Draining { grace_ms: 0 });
    wait_until("the old link stopped", || first.stopped()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 1, "the old one still runs");

    first.finish();
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
}

#[tokio::test]
async fn a_relay_switched_off_and_on_logs_in_again_only_once_the_old_link_ended() {
    let h = harness().await;
    h.links.hold.store(true, Ordering::SeqCst);
    let (_, id) = h.add_endpoint("https://relay.one").await;
    h.switch_on(&id).await;
    let first = h.links.latest(&id);
    h.runtime.update_own(&id, None, Some(false)).await.unwrap();
    assert!(first.stopped());

    // A new login before the old link logged out could be replaced by the
    // old one's late login (or replace it): the new one waits.
    let on = {
        let runtime = h.runtime.clone();
        let id = id.clone();
        tokio::spawn(async move { runtime.update_own(&id, None, Some(true)).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.links.count(&id), 1, "the old one still runs");

    first.finish();
    on.await.unwrap().unwrap();
    assert_eq!(h.links.count(&id), 2);
}

#[tokio::test]
async fn spacering_logs_in_again_only_once_its_old_link_ended() {
    let h = harness().await;
    h.links.hold.store(true, Ordering::SeqCst);
    let first = h.srn_online("cn").await;

    // Turning it on again starts afresh: the old link is stopped first.
    h.runtime.set_srn_enabled(true).await.unwrap();
    assert!(first.stopped());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 1, "the old one still runs");

    first.finish();
    wait_until("the new link", || h.links.count(SRN_LINK_ID) == 2).await;
}

// ─── Switching regions (§5.4) ───────────────────────────────────────────

#[tokio::test]
async fn switching_regions_connects_the_new_one_before_leaving_the_old() {
    let h = harness().await;
    let (_, own) = h.online_relay(10, true).await;
    let own_link = h.links.latest(&own);
    let cn = h.srn_online("cn").await;
    let jp_order = h.node_order("jp");
    let device = h.add_device("Phone").await;
    let (_, srn_tunnel) = h.ready_tunnel(SRN_LINK_ID, device.id);
    let (_, own_tunnel) = h.ready_tunnel(&own, device.id);

    let status = h.runtime.set_srn_region("jp").await.unwrap();
    assert_eq!(
        status.srn_region.switching,
        Some(RegionSwitching { to: "jp".into() })
    );
    assert_eq!(status.srn_region.selected.as_deref(), Some("cn"));
    wait_until("the new region's link", || h.links.count(SRN_LINK_ID) == 2).await;
    let jp = h.links.latest(SRN_LINK_ID);
    assert_eq!(jp.origin, jp_order[0].url);
    assert!(!cn.stopped(), "the old region keeps working meanwhile");
    assert_eq!(
        h.link_state(SRN_LINK_ID),
        RelayLinkState::Online,
        "the status shows the working link"
    );

    jp.online(3, true);
    wait_until("switched", || {
        h.region_status().selected.as_deref() == Some("jp")
    })
    .await;
    // The old region's link stays a moment: logging it out first would let
    // the relay drop its tunnels before they pass the new list on.
    assert!(!cn.stopped());
    wait_until("the old region's link stopped", || cn.stopped()).await;
    let region = h.region_status();
    assert_eq!(region.switching, None);
    let last = region.last_switch.expect("a switch result");
    assert_eq!(
        (last.from.as_deref(), last.to.as_str(), last.ok),
        (Some("cn"), "jp", true)
    );
    assert_eq!(region.node, Some(jp_order[0].id.clone()));
    assert_eq!(
        relay_service::get_relay_srn_region(&h.db)
            .await
            .unwrap()
            .as_deref(),
        Some("jp")
    );
    assert_eq!(
        h.srn.last_api().as_deref(),
        Some("https://api-jp.spacering.net")
    );
    // The Devices hear of the new region; the old region's tunnels close.
    let lead = srn_id(&jp_order[0]);
    assert!(srn_tunnel.heard_list_led_by(&lead));
    assert!(own_tunnel.heard_list_led_by(&lead));
    assert_eq!(
        srn_tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    // Self-hosted relays are not touched.
    assert_eq!(own_tunnel.closed(), None);
    assert!(!own_link.stopped());
    assert_eq!(h.link(SRN_LINK_ID).region.as_deref(), Some("jp"));
}

#[tokio::test]
async fn switching_straight_back_waits_for_the_old_regions_link_to_end() {
    let h = harness().await;
    h.links.hold.store(true, Ordering::SeqCst);
    let cn = h.srn_online("cn").await;
    h.runtime.set_srn_region("jp").await.unwrap();
    wait_until("the jp link", || h.links.count(SRN_LINK_ID) == 2).await;
    let jp = h.links.latest(SRN_LINK_ID);
    jp.online(3, true);
    wait_until("switched", || {
        h.region_status().selected.as_deref() == Some("jp")
    })
    .await;

    // Back to cn while its old link still has its moment to pass the list
    // on: the new cn link must not log in next to it (the old one could
    // replace it).
    h.runtime.set_srn_region("cn").await.unwrap();
    wait_until("the old cn link stopped", || cn.stopped()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 2, "the old cn link still runs");

    cn.finish();
    wait_until("the new cn link", || h.links.count(SRN_LINK_ID) == 3).await;
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, h.node_order("cn")[0].url);
    assert!(!jp.stopped(), "jp keeps working meanwhile");
}

#[tokio::test]
async fn a_switch_not_online_in_time_keeps_the_old_region() {
    let timing = Timing {
        region_switch: Duration::from_millis(200),
        ..PATIENT
    };
    let h = harness_with(timing, test_regions()).await;
    let cn = h.srn_online("cn").await;

    h.runtime.set_srn_region("jp").await.unwrap();
    wait_until("the new region's link", || h.links.count(SRN_LINK_ID) == 2).await;
    let jp = h.links.latest(SRN_LINK_ID);
    wait_until("given up", || h.region_status().switching.is_none()).await;

    assert!(jp.stopped());
    assert!(!cn.stopped());
    let region = h.region_status();
    assert_eq!(region.selected.as_deref(), Some("cn"));
    let last = region.last_switch.expect("a switch result");
    assert_eq!(
        (last.from.as_deref(), last.to.as_str(), last.ok),
        (Some("cn"), "jp", false)
    );
    assert_eq!(
        relay_service::get_relay_srn_region(&h.db)
            .await
            .unwrap()
            .as_deref(),
        Some("cn")
    );
    // Its late success changes nothing.
    jp.online(3, true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.region_status().selected.as_deref(), Some("cn"));
    assert_eq!(h.link_state(SRN_LINK_ID), RelayLinkState::Online);

    // Offline, another region and back again: the failure is history.
    cn.send(LinkState::Connecting { last_error: None });
    wait_until("offline", || {
        h.link_state(SRN_LINK_ID) != RelayLinkState::Online
    })
    .await;
    h.runtime.set_srn_region("jp").await.unwrap();
    h.runtime.set_srn_region("cn").await.unwrap();
    let region = h.region_status();
    assert_eq!(region.selected.as_deref(), Some("cn"));
    assert_eq!(region.last_switch, None);
}

#[tokio::test]
async fn the_last_region_chosen_wins() {
    let h = harness().await;
    let cn = h.srn_online("cn").await;

    h.runtime.set_srn_region("jp").await.unwrap();
    wait_until("the jp link", || h.links.count(SRN_LINK_ID) == 2).await;
    let jp = h.links.latest(SRN_LINK_ID);

    let status = h.runtime.set_srn_region("kr").await.unwrap();
    assert!(jp.stopped(), "the earlier choice gives way");
    assert_eq!(
        status.srn_region.switching,
        Some(RegionSwitching { to: "kr".into() })
    );
    wait_until("the kr link", || h.links.count(SRN_LINK_ID) == 3).await;
    let kr = h.links.latest(SRN_LINK_ID);
    assert_eq!(kr.origin, "https://kr-a.relay.codeg.app");
    assert!(!cn.stopped());

    kr.online(3, true);
    wait_until("switched", || {
        h.region_status().selected.as_deref() == Some("kr")
    })
    .await;
    wait_until("the old region's link stopped", || cn.stopped()).await;
    let last = h.region_status().last_switch.unwrap();
    assert_eq!((last.from.as_deref(), last.ok), (Some("cn"), true));
}

#[tokio::test]
async fn without_an_online_link_the_region_changes_at_once() {
    let h = harness().await;
    let cn = h.srn_on("cn").await;

    let status = h.runtime.set_srn_region("jp").await.unwrap();
    assert_eq!(status.srn_region.selected.as_deref(), Some("jp"));
    assert_eq!(status.srn_region.switching, None);
    assert!(cn.stopped());
    wait_until("the jp link", || h.links.count(SRN_LINK_ID) == 2).await;
    assert_eq!(
        h.links.latest(SRN_LINK_ID).origin,
        h.node_order("jp")[0].url
    );
    assert_eq!(
        relay_service::get_relay_srn_region(&h.db)
            .await
            .unwrap()
            .as_deref(),
        Some("jp")
    );
}

#[tokio::test]
async fn a_retired_region_cannot_be_chosen_but_keeps_working_while_selected() {
    let h = harness().await;
    let link = h.srn_online("cn").await;
    h.regions.set(revised(&h.regions.current(), |regions| {
        regions[1].retired = true;
    }));
    let error = h.runtime.set_srn_region("jp").await.unwrap_err();
    assert_eq!(detail(&error), Some("srn_region_retired"));

    h.regions.set(revised(&h.regions.current(), |regions| {
        regions[0].retired = true;
    }));
    wait_until("retired", || {
        h.region_status().selected_state == SrnRegionState::Retired
    })
    .await;
    assert!(!link.stopped());
    assert_eq!(h.links.count(SRN_LINK_ID), 1);
    // Choosing it again is no change.
    h.runtime.set_srn_region("cn").await.unwrap();
    assert!(!link.stopped());
}

#[tokio::test]
async fn a_region_gone_from_the_config_stops_spacering() {
    let h = harness().await;
    let link = h.srn_online("cn").await;
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(SRN_LINK_ID, device.id);

    h.regions.set(revised(&h.regions.current(), |regions| {
        regions.retain(|region| region.id != "cn");
    }));
    wait_until("stopped", || {
        h.link_state(SRN_LINK_ID) == RelayLinkState::Off
    })
    .await;
    assert!(link.stopped());
    assert!(tunnel.closed().is_some());
    let region = h.region_status();
    assert_eq!(region.selected.as_deref(), Some("cn"));
    assert_eq!(region.selected_state, SrnRegionState::Missing);
}

// ─── Status (§5.1) ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_status_shows_the_regions_while_spacering_is_off() {
    let h = harness().await;
    h.regions.set_latency(
        "cn",
        RegionLatency {
            rtt_ms: Some(40),
            reachable: Some(true),
        },
    );

    let region = h.region_status();
    assert_eq!(region.selected, None);
    assert_eq!(region.selected_state, SrnRegionState::Unset);
    assert_eq!(region.switching, None);
    assert_eq!(region.node, None);
    assert_eq!(region.rev, 1);
    let ids: Vec<&str> = region.regions.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["cn", "jp", "kr"]);
    assert_eq!(region.regions[0].rtt_ms, Some(40));
    assert_eq!(region.regions[0].reachable, Some(true));
    assert_eq!(region.regions[1].rtt_ms, None);

    // Chosen with SpaceRing off: shown, nothing connects.
    let status = h.runtime.set_srn_region("cn").await.unwrap();
    assert_eq!(status.srn_region.selected.as_deref(), Some("cn"));
    assert_eq!(status.srn_region.selected_state, SrnRegionState::Ok);
    assert_eq!(status.srn_region.node, None);
    assert_eq!(h.links.count(SRN_LINK_ID), 0);

    h.runtime.refresh_srn_regions().await.unwrap();
    assert!(h.regions.refreshes().contains(&"manual"));
    assert_eq!(h.regions.measured.load(Ordering::SeqCst), 1);

    // Measuring alone (the page opening) fetches nothing and may reuse the
    // last numbers; the refresh button measures again.
    h.runtime.measure_srn_regions().await.unwrap();
    assert_eq!(h.regions.refreshes().iter().filter(|r| **r == "manual").count(), 1);
    assert_eq!(h.regions.measured.load(Ordering::SeqCst), 2);
    assert_eq!(
        *h.regions.measured_reuse.lock().unwrap(),
        vec![MANUAL_REFRESH_MIN_GAP, LATENCY_REUSE]
    );
}

// ─── The Devices' relay list and the QR (§4, §6) ────────────────────────

#[tokio::test]
async fn devices_hear_of_spacering_nodes_then_the_self_hosted_relays() {
    let h = harness().await;
    let (_, own) = h.online_relay(10, true).await;
    h.srn_online("cn").await;

    let relays = device_relays(&h.runtime.state());
    let ids: Vec<String> = relays.iter().map(|relay| relay.id.clone()).collect();
    let expected: Vec<String> = h
        .node_order("cn")
        .iter()
        .chain(h.node_order("jp").iter().take(2))
        .chain(h.node_order("kr").iter().take(2))
        .map(srn_id)
        .chain([own.clone()])
        .collect();
    assert_eq!(ids, expected);
    assert_eq!(relays.last().unwrap().url, "https://relay.one");
}

#[tokio::test]
async fn the_devices_list_is_cut_from_the_other_regions_first() {
    let mut regions = vec![region("cn", &["cn-a", "cn-b", "cn-c"])];
    for name in ["ra", "rb", "rc", "rd", "re", "rf", "rg"] {
        let nodes = [format!("{name}-a"), format!("{name}-b")];
        let nodes: Vec<&str> = nodes.iter().map(String::as_str).collect();
        regions.push(region(name, &nodes));
    }
    let h = harness_with(PATIENT, regions_config(1, regions)).await;
    let mut own = Vec::new();
    for n in 0..MAX_OWN_RELAYS {
        own.push(h.add_endpoint(&format!("https://relay{n}.example")).await.1);
    }
    h.srn_on("cn").await;

    let relays = device_relays(&h.runtime.state());
    assert_eq!(relays.len(), DEVICE_RELAYS_MAX);
    let ids: Vec<String> = relays.iter().map(|relay| relay.id.clone()).collect();
    let cn: Vec<String> = h.node_order("cn").iter().map(srn_id).collect();
    assert_eq!(ids[..3], cn[..], "the selected region's nodes stay");
    assert_eq!(ids[DEVICE_RELAYS_MAX - own.len()..], own[..]);
}

#[tokio::test]
async fn moving_to_another_node_reorders_the_devices_list() {
    let h = harness().await;
    let (_, own) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let (_, tunnel) = h.ready_tunnel(&own, device.id);
    let first = h.srn_online("cn").await;
    let order = h.node_order("cn");
    wait_until("the list with SpaceRing", || {
        tunnel.heard_list_led_by(&srn_id(&order[0]))
    })
    .await;

    // The same relays, another node first: the Devices hear of it.
    first.send(LinkState::Draining { grace_ms: 0 });
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    h.links.latest(SRN_LINK_ID).online(3, true);
    wait_until("the reordered list", || {
        tunnel.heard_list_led_by(&srn_id(&order[1]))
    })
    .await;
}

#[tokio::test]
async fn the_qr_opens_this_computers_page_and_lists_the_node_and_the_own_relays() {
    let h = harness().await;
    let (_, own) = h.online_relay(10, true).await;
    let first = h.srn_online("cn").await;
    let order = h.node_order("cn");
    let page = format!("https://{}.cn.relay.codeg.app", h.host_id());
    assert_eq!(h.runtime.page_origin().as_deref(), Some(page.as_str()));

    let pairing = h.runtime.start_pairing("dialog").unwrap();
    assert!(pairing.link.starts_with(&format!("{page}/#")));
    let relays = PairingLink::decode(&pairing.link).unwrap().relays;
    assert_eq!(
        relays,
        vec![
            LinkRelay {
                id: srn_id(&order[0]),
                url: order[0].url.clone(),
            },
            LinkRelay {
                id: own.clone(),
                url: "https://relay.one".into(),
            },
        ]
    );
    // Only self-hosted relays as alternatives: SpaceRing's page is the QR's.
    assert_eq!(pairing.alternatives.len(), 1);
    assert_eq!(pairing.alternatives[0].relay_id, own);

    // On another node, the QR names that one.
    first.send(LinkState::Draining { grace_ms: 0 });
    wait_until("the next node", || h.links.count(SRN_LINK_ID) == 2).await;
    h.links.latest(SRN_LINK_ID).online(3, true);
    wait_until("the QR on the new node", || {
        h.runtime.status().pairing.is_some_and(|pairing| {
            pairing.link.starts_with(&format!("{page}/#"))
                && PairingLink::decode(&pairing.link)
                    .is_ok_and(|link| link.relays[0].id == srn_id(&order[1]))
        })
    })
    .await;
}

// ─── Problems that pass by themselves (S3.11) ───────────────────────────

#[tokio::test]
async fn an_unreadable_identity_shows_on_the_relays_and_is_tried_again() {
    let secrets = Arc::new(LockableSecrets::default());
    let h = harness_with_secrets(PATIENT, test_regions(), secrets.clone()).await;
    let (_, id) = h.add_endpoint("https://relay.one").await;
    secrets.locked.store(true, Ordering::SeqCst);

    let error = h
        .runtime
        .update_own(&id, None, Some(true))
        .await
        .unwrap_err();
    assert!(error.message.contains("identity"), "{error:?}");
    // The relay is on and says why it does not connect.
    assert!(h.runtime.status().enabled);
    let link = h.link(&id);
    assert_eq!(link.state, RelayLinkState::Error);
    assert_eq!(
        link.error.map(|error| error.code).as_deref(),
        Some(error_code::IDENTITY_UNAVAILABLE)
    );
    assert_eq!(h.links.count(&id), 0);

    // Still locked: the retries change nothing.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(h.links.count(&id), 0);
    assert_eq!(h.link_state(&id), RelayLinkState::Error);

    // Unlocked: a retry starts the link without anyone asking.
    secrets.locked.store(false, Ordering::SeqCst);
    wait_until("the link started by a retry", || h.links.count(&id) == 1).await;
    assert_eq!(h.link_state(&id), RelayLinkState::Connecting);
    assert!(!h.runtime.state().reconcile_failed);
    assert!(h.runtime.status().host_id.is_some());
}

// ─── Devices proving themselves (S3.10) ─────────────────────────────────

#[tokio::test]
async fn a_tunnel_counts_as_online_only_once_its_device_proved_itself() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let tunnel = Arc::new(FakeTunnel::default());
    tunnel.unproven.store(true, Ordering::SeqCst);
    tunnel.visible.store(true, Ordering::SeqCst);
    let t = h
        .runtime
        .register_tunnel(&id, h.generation(&id), tunnel.clone())
        .expect("a tunnel of a live link");
    assert!(h.runtime.tunnel_ready(
        t,
        device.id,
        &router(),
        FirstCtrls::Resume {
            ready: ready_ctrl()
        }
    ));

    // Ready, but maybe a replayed handshake: not online yet.
    assert_eq!(h.runtime.status().online_devices, 0);
    assert!(h.runtime.live_device_ids().is_empty());
    assert!(!h.runtime.device_visible(device.id));
    let listed = h.runtime.list_devices().await.unwrap();
    let row = listed.iter().find(|row| row.id == device.id).unwrap();
    assert!(!row.online);
    assert_eq!(row.via_relay_id, None);

    tunnel.unproven.store(false, Ordering::SeqCst);
    assert_eq!(h.runtime.status().online_devices, 1);
    assert_eq!(h.runtime.live_device_ids(), vec![device.id]);
    assert!(h.runtime.device_visible(device.id));
    let listed = h.runtime.list_devices().await.unwrap();
    let row = listed.iter().find(|row| row.id == device.id).unwrap();
    assert!(row.online);
    assert_eq!(row.via_relay_id.as_deref(), Some(id.as_str()));
}
