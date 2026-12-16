//! The runtime over doubles: links that report what they were told and
//! come online on command, a SpaceRing account switched by hand, a relay
//! check with a set answer, secrets in memory and a real (in-memory)
//! database.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codeg_relay_proto::{
    close, feature, reason, AccessKey, Ctrl, DeviceEntry, HostIdentity, Limits,
};
use sea_orm::DatabaseConnection;
use tokio::sync::broadcast;
use tokio::sync::mpsc::UnboundedSender;

use super::ports::{
    AppPort, LinkFactory, LinkHandle, OwnRelayProbe, RelayRouter, SrnConnection, SrnPort,
    TunnelControl,
};
use super::*;
use crate::db::test_helpers::fresh_in_memory_db;
use crate::relay::dto::RelaySrnAccount;
use crate::relay::identity::SecretBackend;
use crate::relay::link::{error_code, DataSocket};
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
    events: UnboundedSender<LinkEvent>,
    calls: Mutex<Vec<Call>>,
    stopped: AtomicBool,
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
    }
}

#[derive(Default)]
struct FakeLinks {
    spawned: Mutex<Vec<Arc<FakeLink>>>,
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
            events,
            calls: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
        });
        self.spawned.lock().unwrap().push(link.clone());
        link
    }
}

const SRN_RELAY: &str = "https://srn-relay.example";

struct FakeSrn {
    signed_in: AtomicBool,
    scope: AtomicBool,
    /// What registering answers, when it fails.
    register_error: Mutex<Option<&'static str>>,
    registered: AtomicUsize,
}

impl FakeSrn {
    fn new() -> Self {
        FakeSrn {
            signed_in: AtomicBool::new(false),
            scope: AtomicBool::new(false),
            register_error: Mutex::new(None),
            registered: AtomicUsize::new(0),
        }
    }

    fn sign_in(&self, scope: bool) {
        self.signed_in.store(true, Ordering::SeqCst);
        self.scope.store(scope, Ordering::SeqCst);
    }

    fn sign_out(&self) {
        self.signed_in.store(false, Ordering::SeqCst);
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
        self.check().await?;
        Ok(SrnConnection {
            // The link double does not log in; any credential will do.
            credential: LinkCredential::AccessKey("srn".into()),
            origin: SRN_RELAY.to_string(),
            tier: Some("free".into()),
            region: Some("eu".into()),
            limits: Some(RelayLimits {
                hosts: 1,
                devices: 3,
                conns: 8,
                bps: 0,
            }),
        })
    }
}

struct FakeProbe {
    answer: Mutex<Result<(), OwnRelayProblem>>,
    probed: AtomicUsize,
}

#[async_trait]
impl OwnRelayProbe for FakeProbe {
    async fn probe(&self, _origin: &str, _key: &str) -> Result<(), OwnRelayProblem> {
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
}

impl FakeTunnel {
    fn closed(&self) -> Option<(u16, String)> {
        self.closed.lock().unwrap().clone()
    }
}

impl TunnelControl for FakeTunnel {
    fn send_ctrl(&self, msg: Ctrl) {
        self.sent.lock().unwrap().push(msg);
    }

    fn close(&self, code: u16, reason: &str) {
        *self.closed.lock().unwrap() = Some((code, reason.to_string()));
    }
}

// ─── Harness ────────────────────────────────────────────────────────────

struct Harness {
    runtime: Arc<RelayRuntime>,
    db: DatabaseConnection,
    identity: &'static IdentityStore,
    links: Arc<FakeLinks>,
    srn: Arc<FakeSrn>,
    probe: Arc<FakeProbe>,
    app: Arc<FakeApp>,
    events: broadcast::Receiver<WebEvent>,
}

async fn harness() -> Harness {
    let db = fresh_in_memory_db().await.conn;
    // Each runtime gets a store of its own; leaking one per test is fine.
    let identity: &'static IdentityStore = Box::leak(Box::new(IdentityStore::new(Arc::new(
        MemorySecrets::default(),
    ))));
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let events = broadcaster.subscribe();
    let links = Arc::new(FakeLinks::default());
    let srn = Arc::new(FakeSrn::new());
    let probe = Arc::new(FakeProbe {
        answer: Mutex::new(Ok(())),
        probed: AtomicUsize::new(0),
    });
    let app = Arc::new(FakeApp::default());
    let runtime = RelayRuntime::new(RuntimeDeps {
        db: db.clone(),
        emitter: EventEmitter::test_web_only(broadcaster),
        links: links.clone(),
        identity,
        srn: srn.clone(),
        probe: probe.clone(),
        app: app.clone(),
        host_name: "Test Mac".into(),
        host_version: "0.0.0-test".into(),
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

    /// The event channels emitted since the last call.
    fn emitted(&mut self) -> Vec<String> {
        let mut channels = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            channels.push(event.channel);
        }
        channels
    }

    /// Relay access on with one self-hosted relay online.
    async fn online_relay(&self, devices: u32, shell: bool) -> (i32, String) {
        let (endpoint, id) = self.add_endpoint("https://relay.one").await;
        self.runtime.set_enabled(true).await.unwrap();
        self.links.latest(&id).online(devices, shell);
        wait_until("the relay online", || {
            self.link_state(&id) == RelayLinkState::Online
        })
        .await;
        (endpoint, id)
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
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
async fn the_master_switch_starts_and_stops_the_links() {
    let h = harness().await;
    let (endpoint, id) = h.add_endpoint("https://relay.one").await;
    let status = h.runtime.status();
    assert!(!status.enabled);
    assert_eq!(
        status.host_id, None,
        "no identity before relay access is on"
    );
    // The endpoint went straight into the database: the runtime reads the
    // list when relay access is turned on, so no link exists yet.
    assert_eq!(h.links.count(&id), 0);

    let status = h.runtime.set_enabled(true).await.unwrap();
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
    assert!(relay_service::get_relay_enabled(&h.db).await.unwrap());

    link.online(10, true);
    wait_until("online", || h.link_state(&id) == RelayLinkState::Online).await;
    let status = h.link(&id);
    assert!(status.shell);
    assert_eq!(status.limits.map(|limits| limits.devices), Some(10));

    let status = h.runtime.set_enabled(false).await.unwrap();
    assert!(!status.enabled);
    assert!(link.stopped());
    assert_eq!(h.link_state(&id), RelayLinkState::Off);
    assert!(!relay_service::get_relay_enabled(&h.db).await.unwrap());
}

#[tokio::test]
async fn events_of_a_replaced_link_are_ignored() {
    let h = harness().await;
    let (_, id) = h.add_endpoint("https://relay.one").await;
    h.runtime.set_enabled(true).await.unwrap();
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
    h.runtime.set_enabled(true).await.unwrap();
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
    assert_eq!(added.state, RelayLinkState::Off, "relay access is off");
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
    assert!(relay_service::get_relay_enabled(&h.db).await.unwrap());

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
async fn removing_a_self_hosted_relay_stops_it_and_forgets_its_key() {
    let h = harness().await;
    let (endpoint, id) = h.add_endpoint("https://relay.one").await;
    h.runtime.set_enabled(true).await.unwrap();
    let link = h.links.latest(&id);

    h.runtime.remove_own(&id).await.unwrap();
    assert!(link.stopped());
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
    h.runtime.set_enabled(true).await.unwrap();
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
    h.runtime.touch_device(tablet.id, &big).await;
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
    h.runtime.touch_device(tablet.id, &big).await;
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
    h.runtime.set_enabled(true).await.unwrap();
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
    h.runtime.touch_device(tablet.id, &small).await;
    assert_eq!(small_link.sync_count(), syncs, "nothing new to hear");
}

#[tokio::test]
async fn removing_a_device_ends_its_tunnels() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let phone = h.add_device("Phone").await;
    let tablet = h.add_device("Tablet").await;
    let phone_tunnel = Arc::new(FakeTunnel::default());
    let tablet_tunnel = Arc::new(FakeTunnel::default());
    let t1 = h
        .runtime
        .register_tunnel(&id, phone_tunnel.clone())
        .unwrap();
    let t2 = h
        .runtime
        .register_tunnel(&id, tablet_tunnel.clone())
        .unwrap();
    assert!(h.runtime.tunnel_ready(t1, phone.id));
    assert!(h.runtime.tunnel_ready(t2, tablet.id));
    assert_eq!(h.runtime.status().online_devices, 2);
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
    let listed = h.runtime.list_devices().await.unwrap();
    assert_eq!(
        listed.iter().map(|device| device.id).collect::<Vec<_>>(),
        vec![tablet.id]
    );
    // The relay hears of it too.
    let link = h.links.latest(&id);
    assert_eq!(link.last_sync(), Some(vec![tablet.tag.clone()]));

    // A tunnel closed meanwhile never becomes ready.
    h.runtime.unregister_tunnel(t2);
    assert!(!h.runtime.tunnel_ready(t2, tablet.id));
}

#[tokio::test]
async fn ready_tunnels_hear_of_a_new_relay() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let tunnel = Arc::new(FakeTunnel::default());
    let t = h.runtime.register_tunnel(&id, tunnel.clone()).unwrap();
    assert!(h.runtime.tunnel_ready(t, device.id));

    h.runtime
        .add_own(
            &AccessKey::generate().relay_link("https://relay.two"),
            Some("Two".into()),
        )
        .await
        .unwrap();
    let relays = h.runtime.device_relays();
    assert_eq!(relays.len(), 2);
    let sent = tunnel.sent.lock().unwrap().clone();
    assert!(sent
        .iter()
        .any(|msg| matches!(msg, Ctrl::RelaysUpdate { relays: listed } if listed.len() == 2)));
}

// ─── Pairing ────────────────────────────────────────────────────────────

#[tokio::test]
async fn pairing_needs_relay_access_and_an_online_shell_relay() {
    let h = harness().await;
    let error = h.runtime.start_pairing("dialog").unwrap_err();
    assert_eq!(detail(&error), Some("relay_off"));

    let (_, id) = h.add_endpoint("https://relay.one").await;
    h.runtime.set_enabled(true).await.unwrap();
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

    let (approval, decision) = h.runtime.raise_approval("Tablet", "Safari", &id, "123456");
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

    let (denied, decision) = h.runtime.raise_approval("A", "ua", &id, "111111");
    h.runtime.decide_approval(&denied, false).unwrap();
    assert_eq!(decision.await, Ok(false));

    let (timed_out, decision) = h.runtime.raise_approval("B", "ua", &id, "222222");
    h.emitted();
    h.runtime.drop_approval(&timed_out);
    assert!(decision.await.is_err());
    assert!(h
        .emitted()
        .contains(&RELAY_APPROVAL_RESOLVED_EVENT.to_string()));
    assert!(h.runtime.list_approvals().is_empty());
}

#[tokio::test]
async fn turning_relay_access_off_ends_tunnels_and_approvals() {
    let h = harness().await;
    let (_, id) = h.online_relay(10, true).await;
    let device = h.add_device("Phone").await;
    let tunnel = Arc::new(FakeTunnel::default());
    let t = h.runtime.register_tunnel(&id, tunnel.clone()).unwrap();
    assert!(h.runtime.tunnel_ready(t, device.id));
    h.runtime.start_pairing("dialog").unwrap();
    let (_, decision) = h.runtime.raise_approval("Tablet", "ua", &id, "123456");

    h.runtime.set_enabled(false).await.unwrap();
    assert_eq!(
        tunnel.closed(),
        Some((close::GOING_AWAY, reason::SHUTDOWN.to_string()))
    );
    assert!(decision.await.is_err());
    let status = h.runtime.status();
    assert!(status.pairing.is_none());
    assert_eq!(status.online_devices, 0);
    assert!(h.runtime.register_tunnel(&id, tunnel).is_none());
    assert!(h.runtime.host_context().is_none());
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
    let tunnel = Arc::new(FakeTunnel::default());
    let t = h.runtime.register_tunnel(&id, tunnel.clone()).unwrap();
    assert!(h.runtime.tunnel_ready(t, device.id));
    let old_link = h.links.latest(&id);

    let status = h.runtime.reset_identity().await.unwrap();
    let after = status.host_id.unwrap();
    assert_ne!(before, after);
    assert_eq!(h.runtime.host_context().unwrap().host_id, after);
    assert_eq!(tunnel.closed(), Some((1000, reason::REVOKED.to_string())));
    assert!(h.runtime.list_devices().await.unwrap().is_empty());
    // The relay sees a new host: a new login.
    assert!(old_link.stopped());
    assert_eq!(h.links.count(&id), 2);
}

// ─── SpaceRing ──────────────────────────────────────────────────────────

#[tokio::test]
async fn the_spacering_relay_needs_a_sign_in_with_relay_access() {
    let h = harness().await;
    h.runtime.set_enabled(true).await.unwrap();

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
    let srn = h.link(SRN_LINK_ID);
    assert_eq!(srn.kind, RelayKind::Srn);
    assert_eq!(srn.name, "SpaceRing");
    assert_eq!(srn.url.as_deref(), Some(SRN_RELAY));
    assert_eq!(srn.tier.as_deref(), Some("free"));
    assert_eq!(srn.region.as_deref(), Some("eu"));
    assert_eq!(h.links.latest(SRN_LINK_ID).origin, SRN_RELAY);
}

#[tokio::test]
async fn the_spacering_relay_follows_the_account() {
    let h = harness().await;
    h.srn.sign_in(true);
    h.runtime.set_enabled(true).await.unwrap();
    h.runtime.set_srn_enabled(true).await.unwrap();
    wait_until("the SpaceRing link", || h.links.count(SRN_LINK_ID) == 1).await;
    let first = h.links.latest(SRN_LINK_ID);
    first.online(3, true);
    wait_until("online", || {
        h.link_state(SRN_LINK_ID) == RelayLinkState::Online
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
async fn the_spacering_switch_stays_off_while_relay_access_is_off() {
    let h = harness().await;
    h.srn.sign_in(true);
    let status = h.runtime.set_srn_enabled(true).await.unwrap();
    assert!(!status.enabled);
    assert_eq!(h.link(SRN_LINK_ID).state, RelayLinkState::Off);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(h.links.count(SRN_LINK_ID), 0);

    h.runtime.set_enabled(true).await.unwrap();
    wait_until("the SpaceRing link", || h.links.count(SRN_LINK_ID) == 1).await;
}
