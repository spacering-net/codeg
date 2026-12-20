//! The push sync against a fake gateway and a fake computer: register →
//! subscribe → a new address → sync again → remove, and what happens to
//! the subscription when notifications are turned off in the system, the
//! handle grows old, the computer drops it, or the computer is out of
//! reach.

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::{routing::post, Json, Router};

use super::*;
use crate::hosts::{HostStore, RelayRoute};
use crate::push::keys::KEYS_SECRET;
use crate::push::registration::MAX_AGE_MS;
use crate::push::ApnsEnv;
use crate::secrets::FileSecretStore;

const DEVICE_TOKEN: &str = "cdt_phone";
const ALL_EVENTS: [&str; 4] = [
    "turn_complete",
    "permission_request",
    "question_request",
    "error",
];

async fn serve(router: Router) -> Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Url::parse(&format!("http://{addr}")).unwrap()
}

/// The gateway: `h1.<token>.<n>` for the n-th registration.
#[derive(Default)]
struct Gateway {
    registered: AtomicUsize,
}

async fn fake_gateway() -> (Arc<Gateway>, Url) {
    let gateway = Arc::new(Gateway::default());
    let router = Router::new()
        .route(
            "/v1/register",
            post(
                |State(gateway): State<Arc<Gateway>>, Json(body): Json<serde_json::Value>| async move {
                    let n = gateway.registered.fetch_add(1, Ordering::SeqCst) + 1;
                    let token = body["token"].as_str().unwrap_or_default();
                    Json(serde_json::json!({ "handle": format!("h1.{token}.{n}") }))
                },
            ),
        )
        .with_state(gateway.clone());
    let url = serve(router).await;
    (gateway, url)
}

/// The phone's subscription on the computer.
#[derive(Clone, Debug, PartialEq)]
struct Held {
    handle: String,
    platform: String,
    p256dh: String,
    auth: String,
    events: Vec<String>,
    hide_content: bool,
    expired: bool,
}

#[derive(Default)]
struct Computer {
    held: Mutex<Option<Held>>,
    subscribes: AtomicUsize,
    unsubscribes: AtomicUsize,
}

impl Computer {
    fn held(&self) -> Option<Held> {
        lock(&self.held).clone()
    }

    fn status(&self) -> serde_json::Value {
        match self.held() {
            Some(held) => serde_json::json!({
                "subscribed": true,
                "events": held.events,
                "hideContent": held.hide_content,
                "lastOkAt": null,
                "lastError": null,
                "expired": held.expired,
                "kind": "native",
            }),
            None => serde_json::json!({
                "subscribed": false,
                "events": ALL_EVENTS,
                "hideContent": false,
                "lastOkAt": null,
                "lastError": null,
                "expired": false,
                "kind": "native",
            }),
        }
    }
}

fn authorized(headers: &HeaderMap) -> Result<(), StatusCode> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if auth == format!("Bearer {DEVICE_TOKEN}") {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn fake_computer() -> (Arc<Computer>, Url) {
    let computer = Arc::new(Computer::default());
    let router = Router::new()
        .route(
            "/api/push_get_status",
            post(
                |State(c): State<Arc<Computer>>, headers: HeaderMap| async move {
                    authorized(&headers)?;
                    Ok::<_, StatusCode>(Json(c.status()))
                },
            ),
        )
        .route(
            "/api/push_native_subscribe",
            post(
                |State(c): State<Arc<Computer>>,
                 headers: HeaderMap,
                 Json(body): Json<serde_json::Value>| async move {
                    authorized(&headers)?;
                    let text = |name: &str| body[name].as_str().unwrap_or_default().to_string();
                    if !text("handle").starts_with("h1.") {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                    *lock(&c.held) = Some(Held {
                        handle: text("handle"),
                        platform: text("platform"),
                        p256dh: text("p256dh"),
                        auth: text("auth"),
                        events: serde_json::from_value(body["events"].clone()).unwrap(),
                        hide_content: body["hideContent"].as_bool().unwrap(),
                        expired: false,
                    });
                    c.subscribes.fetch_add(1, Ordering::SeqCst);
                    Ok(Json(c.status()))
                },
            ),
        )
        .route(
            "/api/push_unsubscribe",
            post(
                |State(c): State<Arc<Computer>>, headers: HeaderMap| async move {
                    authorized(&headers)?;
                    *lock(&c.held) = None;
                    c.unsubscribes.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, StatusCode>(Json(c.status()))
                },
            ),
        )
        .with_state(computer.clone());
    let url = serve(router).await;
    (computer, url)
}

/// The app: its computer list, and each computer reached directly at
/// `base` (or wherever `reach` says).
struct Hosts {
    store: Mutex<HostStore>,
    base: Mutex<Url>,
    client: reqwest::Client,
    released: AtomicUsize,
    /// The save that fails (0: the next one), and whether every later one
    /// fails too.
    failing_save: Mutex<Option<(usize, bool)>>,
}

impl Hosts {
    fn fail_save(&self, nth: usize) {
        *lock(&self.failing_save) = Some((nth, false));
    }

    fn fail_saves_from(&self, nth: usize) {
        *lock(&self.failing_save) = Some((nth, true));
    }

    fn heal(&self) {
        *lock(&self.failing_save) = None;
    }
}

impl PushHosts for Hosts {
    fn records(&self) -> Vec<HostRecord> {
        lock(&self.store).hosts().to_vec()
    }

    fn save_push(&self, id: &str, push: HostPush) -> Result<(), HostStoreError> {
        {
            let mut failing = lock(&self.failing_save);
            match *failing {
                Some((0, sticky)) => {
                    if !sticky {
                        *failing = None;
                    }
                    return Err(HostStoreError::Io(std::io::Error::other("disk full")));
                }
                Some((n, sticky)) => *failing = Some((n - 1, sticky)),
                None => {}
            }
        }
        lock(&self.store).set_push(id, push).map(|_| ())
    }

    fn link<'a>(&'a self, _record: &'a HostRecord) -> BoxFuture<'a, Result<Link, PushError>> {
        let link = Link::Direct {
            client: self.client.clone(),
            base: lock(&self.base).clone(),
            token: DEVICE_TOKEN.into(),
        };
        Box::pin(async move { Ok(link) })
    }

    fn release(&self, _record: &HostRecord) {
        self.released.fetch_add(1, Ordering::SeqCst);
    }
}

struct World {
    _dir: tempfile::TempDir,
    secrets: Arc<FileSecretStore>,
    gateway: Arc<Gateway>,
    computer: Arc<Computer>,
    computer_url: Url,
    hosts: Hosts,
    sync: PushSync,
    id: String,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
    let (gateway, gateway_url) = fake_gateway().await;
    let (computer, computer_url) = fake_computer().await;
    let mut store = HostStore::load(dir.path().join("hosts.json"));
    let record = store
        .add(
            "Mac",
            None,
            Some(RelayRoute {
                host_id: "hid".into(),
            }),
            None,
        )
        .unwrap();
    let client = crate::direct::api_client();
    World {
        sync: PushSync::new(secrets.clone(), client.clone(), gateway_url),
        _dir: dir,
        secrets,
        gateway,
        computer,
        hosts: Hosts {
            store: Mutex::new(store),
            base: Mutex::new(computer_url.clone()),
            client,
            released: AtomicUsize::new(0),
            failing_save: Mutex::new(None),
        },
        computer_url,
        id: record.id,
    }
}

impl World {
    fn record(&self) -> HostRecord {
        self.hosts.record(&self.id).unwrap()
    }

    fn key(&self) -> HostKey {
        self.sync.stored_key(&self.id).unwrap()
    }

    fn registrations(&self) -> usize {
        self.gateway.registered.load(Ordering::SeqCst)
    }

    fn subscribes(&self) -> usize {
        self.computer.subscribes.load(Ordering::SeqCst)
    }

    fn unsubscribes(&self) -> usize {
        self.computer.unsubscribes.load(Ordering::SeqCst)
    }

    async fn sync_all(&self, device: &DeviceState) {
        self.sync.sync_all(&self.hosts, device, None).await;
    }
}

fn allowed(token: &str) -> DeviceState {
    DeviceState {
        permission: Permission::Granted,
        token: Some(PushToken::Apns {
            env: ApnsEnv::Sandbox,
            token: token.into(),
        }),
    }
}

fn denied() -> DeviceState {
    DeviceState {
        permission: Permission::Denied,
        token: None,
    }
}

#[tokio::test]
async fn register_subscribe_change_address_sync_and_remove() {
    let w = world().await;
    let phone = allowed("aa01");

    // Off: nothing to do, nobody is asked.
    w.sync_all(&phone).await;
    assert_eq!((w.registrations(), w.subscribes()), (0, 0));

    // The page's switch: registered, a key made, the computer subscribed
    // with the computer's defaults.
    let status = w
        .sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();
    assert!(status.is_live_native());
    let held = w.computer.held().unwrap();
    let key = w.key();
    assert_eq!(held.handle, "h1.aa01.1");
    assert_eq!(held.platform, "apns");
    assert_eq!(
        (held.p256dh.as_str(), held.auth.as_str()),
        (key.p.as_str(), key.auth.as_str())
    );
    assert_eq!(held.events, ALL_EVENTS);
    assert_eq!(key.name, "Mac");
    let record = w.record();
    assert!(record.push.enabled);
    assert_eq!(record.push.synced.as_ref().unwrap().key, key.fingerprint());
    // Nothing secret in the computer list.
    let listed = std::fs::read_to_string(w.hosts.store.lock().unwrap().path()).unwrap();
    assert!(!listed.contains("h1.aa01") && !listed.contains(&key.d) && !listed.contains(&key.auth));

    // In line: a sync asks no one.
    w.sync_all(&phone).await;
    assert_eq!((w.registrations(), w.subscribes()), (1, 1));

    // The person changed the events on the computer's page meanwhile.
    lock(&w.computer.held).as_mut().unwrap().events = vec!["error".into()];

    // A new address: registered again, and the computer gets the new
    // handle with the same key and the events it had.
    let moved = allowed("bb02");
    assert!(w.sync.needs_sync(&w.record(), &moved));
    w.sync_all(&moved).await;
    assert_eq!((w.registrations(), w.subscribes()), (2, 2));
    let held = w.computer.held().unwrap();
    assert_eq!(held.handle, "h1.bb02.2");
    assert_eq!(held.p256dh, key.p);
    assert_eq!(held.events, ["error"]);
    assert_eq!(w.record().push.synced.unwrap().events, ["error"]);

    // Turned off: unsubscribed, the key forgotten, nothing kept.
    w.sync
        .set_enabled(&w.hosts, &w.id, false, &moved)
        .await
        .unwrap();
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.sync.stored_key(&w.id), None);
    assert_eq!(w.secrets.get(KEYS_SECRET).unwrap(), None);
    assert_eq!(w.record().push, HostPush::default());
    w.sync_all(&moved).await;
    assert_eq!(w.computer.unsubscribes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn follows_the_systems_notification_setting() {
    let w = world().await;
    let phone = allowed("aa01");
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();
    let key = w.key();

    // Turned off in the system's settings: unsubscribed, the switch stays
    // on and the key is kept.
    w.sync_all(&denied()).await;
    assert_eq!(w.computer.held(), None);
    let record = w.record();
    assert!(record.push.enabled);
    assert_eq!(record.push.synced, None);
    assert_eq!(w.key(), key);

    // Allowed again: subscribed again with the same key and handle.
    w.sync_all(&phone).await;
    let held = w.computer.held().unwrap();
    assert_eq!(held.p256dh, key.p);
    assert_eq!(held.handle, "h1.aa01.1");
    assert_eq!(w.registrations(), 1);

    // No address yet (a cold start): left as it is.
    let starting = DeviceState {
        permission: Permission::Granted,
        token: None,
    };
    assert!(!w.sync.needs_sync(&w.record(), &starting));
    w.sync.sync_all(&w.hosts, &starting, Some(&w.id)).await;
    assert!(w.computer.held().is_some());

    // Turning push on needs notifications allowed and an address.
    for (device, code) in [
        (denied(), "permission_denied"),
        (starting, "no_token"),
        (DeviceState::unsupported(), "unsupported"),
    ] {
        let err = w
            .sync
            .set_enabled(&w.hosts, &w.id, true, &device)
            .await
            .unwrap_err();
        assert_eq!(err.code(), code);
    }
}

#[tokio::test]
async fn registers_again_after_thirty_days_and_mends_a_dropped_subscription() {
    let w = world().await;
    let phone = allowed("aa01");
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();

    // The handle grew old: a new one, handed to the computer.
    let mut registration = Registration::load(w.secrets.as_ref()).unwrap().unwrap();
    registration.registered_at -= MAX_AGE_MS;
    registration.save(w.secrets.as_ref()).unwrap();
    w.sync_all(&phone).await;
    assert_eq!(w.registrations(), 2);
    assert_eq!(w.computer.held().unwrap().handle, "h1.aa01.2");

    // The gateway told the computer the handle is dead: the phone does not
    // know, but the computer on screen is asked, and subscribed again.
    lock(&w.computer.held).as_mut().unwrap().expired = true;
    w.sync_all(&phone).await;
    assert_eq!(w.subscribes(), 2);
    w.sync.sync_all(&w.hosts, &phone, Some(&w.id)).await;
    assert_eq!(w.subscribes(), 3);
    assert!(!w.computer.held().unwrap().expired);

    // The computer lost it (a restored database): mended the same way.
    *lock(&w.computer.held) = None;
    w.sync.sync_all(&w.hosts, &phone, Some(&w.id)).await;
    assert!(w.computer.held().is_some());

    // In line: the computer is asked, nothing is changed.
    w.sync.sync_all(&w.hosts, &phone, Some(&w.id)).await;
    assert_eq!(w.subscribes(), 4);
    // Every link taken was given back.
    assert_eq!(w.hosts.released.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn a_computer_out_of_reach_is_told_later() {
    let w = world().await;
    let phone = allowed("aa01");
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();

    // Off while the computer cannot be reached: off here at once, and the
    // computer is unsubscribed once it answers.
    *lock(&w.hosts.base) = Url::parse("http://127.0.0.1:9").unwrap();
    let err = w
        .sync
        .set_enabled(&w.hosts, &w.id, false, &phone)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unreachable");
    let record = w.record();
    assert!(!record.push.enabled);
    assert!(record.push.synced.is_some());
    w.sync_all(&phone).await;
    assert!(w.computer.held().is_some());

    *lock(&w.hosts.base) = w.computer_url.clone();
    w.sync_all(&phone).await;
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.record().push, HostPush::default());
    assert_eq!(w.sync.stored_key(&w.id), None);
}

#[tokio::test]
async fn a_record_merged_away_unsubscribes_first() {
    let w = world().await;
    let phone = allowed("aa01");
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();
    w.sync.retire(&w.hosts, &w.id).await.unwrap();
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.sync.stored_key(&w.id), None);
    // Nothing to ask of a computer never subscribed.
    w.sync.retire(&w.hosts, &w.id).await.unwrap();
    w.sync.retire(&w.hosts, "gone").await.unwrap();
    assert_eq!(w.computer.unsubscribes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn keys_follow_the_computer_list() {
    let w = world().await;
    let a = w.sync.key_for("a", "Mac").unwrap();
    assert_eq!(w.sync.key_for("a", "Mac").unwrap(), a);
    w.sync.rename_key("a", "Studio").unwrap();
    let renamed = w.sync.stored_key("a").unwrap();
    assert_eq!(renamed.name, "Studio");
    assert_eq!(renamed.d, a.d);
    w.sync.key_for("b", "Linux").unwrap();
    w.sync.retain_keys(&["b".to_string()]).unwrap();
    assert_eq!(w.sync.stored_key("a"), None);
    assert!(w.sync.stored_key("b").is_some());
}

#[tokio::test]
async fn turning_on_that_cannot_be_kept_ends_off_everywhere() {
    let w = world().await;
    let phone = allowed("aa01");

    // Not even the intent could be kept: no one is asked.
    w.hosts.fail_save(0);
    let err = w
        .sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage");
    assert_eq!((w.registrations(), w.subscribes()), (0, 0));
    assert_eq!(w.record().push, HostPush::default());

    // The computer subscribed, but its answer could not be kept: push is
    // off here, marked as maybe held there, and the next sync takes it back.
    w.hosts.fail_save(1);
    let err = w
        .sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage");
    assert!(w.computer.held().is_some());
    let record = w.record();
    assert!(!record.push.enabled);
    assert!(record.push.synced.is_some());
    assert!(w.sync.needs_sync(&record, &phone));
    w.sync_all(&phone).await;
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.record().push, HostPush::default());
    assert_eq!(w.sync.stored_key(&w.id), None);
    assert_eq!(w.subscribes(), 1);
}

#[tokio::test]
async fn turning_off_that_cannot_be_kept_ends_off_everywhere() {
    let w = world().await;
    let phone = allowed("aa01");
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();
    let on = w.record().push;

    // Not even the intent could be kept: nothing changes anywhere.
    w.hosts.fail_save(0);
    w.sync
        .set_enabled(&w.hosts, &w.id, false, &phone)
        .await
        .unwrap_err();
    assert!(w.computer.held().is_some());
    assert_eq!(w.record().push, on);
    assert_eq!(w.unsubscribes(), 0);

    // Unsubscribed and the key forgotten, but the end could not be noted:
    // the mark stays, and the next sync asks the computer again instead of
    // making a new key and subscribing.
    w.hosts.fail_save(1);
    w.sync
        .set_enabled(&w.hosts, &w.id, false, &phone)
        .await
        .unwrap_err();
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.sync.stored_key(&w.id), None);
    let record = w.record();
    assert!(!record.push.enabled);
    assert!(record.push.synced.is_some());
    w.sync_all(&phone).await;
    assert_eq!(w.unsubscribes(), 2);
    assert_eq!((w.registrations(), w.subscribes()), (1, 1));
    assert_eq!(w.sync.stored_key(&w.id), None);
    assert_eq!(w.record().push, HostPush::default());
}

#[tokio::test]
async fn a_subscription_whose_answer_was_lost_is_still_taken_back() {
    let w = world().await;
    let phone = allowed("aa01");
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap();
    // Turned off in the system's settings, then allowed again: subscribed
    // by the sync, whose answer could not be kept.
    w.sync_all(&denied()).await;
    assert_eq!(w.record().push.synced, None);
    w.hosts.fail_save(1);
    w.sync_all(&phone).await;
    assert!(w.computer.held().is_some());
    assert_eq!(w.record().push.synced, Some(PushSynced::default()));

    // Turned off in the system's settings again: the computer is told.
    w.sync_all(&denied()).await;
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.record().push.synced, None);
}

#[tokio::test]
async fn turning_on_ends_off_even_when_no_save_after_the_first_goes_through() {
    let w = world().await;
    let phone = allowed("aa01");

    // The computer subscribed; neither its answer nor anything after could
    // be kept.
    w.hosts.fail_saves_from(1);
    w.sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap_err();
    assert!(w.computer.held().is_some());
    let record = w.record();
    assert!(!record.push.enabled);
    assert!(record.push.synced.is_some());
    w.hosts.heal();
    w.sync_all(&phone).await;
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.record().push, HostPush::default());
    assert_eq!(w.sync.stored_key(&w.id), None);
    assert_eq!(w.subscribes(), 1);

    // The computer could not be reached, and nothing after could be kept
    // either: off, and the computer is asked to let go once it answers.
    *lock(&w.hosts.base) = Url::parse("http://127.0.0.1:9").unwrap();
    w.hosts.fail_saves_from(1);
    let err = w
        .sync
        .set_enabled(&w.hosts, &w.id, true, &phone)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unreachable");
    let record = w.record();
    assert!(!record.push.enabled);
    assert!(record.push.synced.is_some());
    w.hosts.heal();
    *lock(&w.hosts.base) = w.computer_url.clone();
    w.sync_all(&phone).await;
    assert_eq!(w.computer.held(), None);
    assert_eq!(w.record().push, HostPush::default());
    assert_eq!(w.sync.stored_key(&w.id), None);
    assert_eq!(w.subscribes(), 1);
}
