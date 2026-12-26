//! Native push end to end (`push-design.md` §8 item 4): the computer's
//! `PushNotifier` turns an agent event into a push for the phone's
//! subscription, encrypts it for the phone's key and posts it to the real
//! push gateway (`codeg_push`, in-process on 127.0.0.1), which opens the
//! handle and forwards the ciphertext to a fake APNs (HTTP/2) or a fake FCM
//! (with a fake Google OAuth token endpoint). What the fakes get is opened
//! here with the phone's private key and auth secret (RFC 8291), the way the
//! phone's Notification Service Extension and messaging service do.
//!
//! Real: the gateway; the computer's relay runtime and notifier, its web
//! routes (`POST /api/push_*`, direct access over TCP) and database (SQLite
//! in memory); the phone's push code (`codeg_mobile_core::push`: the
//! gateway registration, the calls to the computer, the key ring and the
//! sync). Not real: APNs, FCM and Google's OAuth, and the agents (their
//! events are put on the computer's event bus here).
//!
//! The process has one gateway: the computer's gateway address is a process
//! setting (`set_gateway_url_for_tests`, the first call wins), and so is the
//! web service whose listening means direct access is open
//! (`install_shared_web_runtime`). So the tests share one [`world`]: the
//! gateway, the fakes and that web service. They run side by side, each with
//! push addresses of its own (the fakes answer by device token and FID) and
//! a computer of its own. The gateway's keys have been rotated, and the key
//! before the rotation removed, so a handle sealed under it is one a phone
//! kept too long.
//!
//! Every test runs on the world's one runtime ([`run`]), as everything does
//! in the app: the computer posts to the gateway with the process's shared
//! HTTP client (`account_api_client`), whose pooled connections are driven
//! by the runtime that opened them, and are dead once a test's own runtime
//! has stopped.
//!
//! Every computer here has direct access only: relay access off and no relay
//! identity, so its pushes leave out `hostId`.

#![cfg(feature = "test-utils")]

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes128Gcm, Key, KeyInit, Nonce};
use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, Response, StatusCode, Version};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use codeg_lib::acp::types::EventEnvelope;
use codeg_lib::acp::InternalEventBus;
use codeg_lib::app_state::AppState;
use codeg_lib::db::service::{conversation_service, folder_service, push_service};
use codeg_lib::db::test_helpers::fresh_in_memory_db;
use codeg_lib::models::AgentType;
use codeg_lib::relay::dto::RelaySrnAccount;
use codeg_lib::relay::identity::{IdentityStore, SecretBackend};
use codeg_lib::relay::link::{error_code, LinkConfig, LinkError, LinkEvent, OwnRelayProblem};
use codeg_lib::relay::push::gateway::set_gateway_url_for_tests;
use codeg_lib::relay::push::sender::{topic, TTL_SECS, URGENT_TTL_SECS};
use codeg_lib::relay::push::PushKind;
use codeg_lib::relay::runtime::ports::{
    AppPort, FixedRegions, LinkFactory, LinkHandle, OwnRelayProbe, RelayRouter, SrnConnection,
    SrnPort,
};
use codeg_lib::relay::runtime::{RelayRuntime, RuntimeDeps, Timing};
use codeg_lib::relay::srn::SelectedRegion;
use codeg_lib::web::event_bridge::{EventEmitter, WebEventBroadcaster};
use codeg_lib::web::router::build_router;
use codeg_lib::web::runtime::{install_shared_web_runtime, SharedWebRuntime};
use codeg_lib::web::shutdown::ShutdownSignal;
use codeg_mobile_core::hosts::{DirectRoute, HostPush, HostRecord, HostStore, HostStoreError};
use codeg_mobile_core::push::computer::{self, Link, NativeSubscription, Status};
use codeg_mobile_core::push::keys::{HostKey, KeyRing};
use codeg_mobile_core::push::{
    gateway as phone_gateway, ApnsEnv, BoxFuture, DeviceState, Permission, PushError, PushHosts,
    PushSync, PushToken,
};
use codeg_mobile_core::secrets::FileSecretStore;
use codeg_push::{
    generate_p8, start_local, ApnsCredentials, Config, HandleKeys, Rate, ServiceAccount, Target,
    Tuning, APNS_DEFAULT_TOPIC,
};
use codeg_relay_proto::{b64u_decode, HostIdentity, Jwks};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use url::Url;

/// The longest any one step may take.
const STEP: Duration = Duration::from_secs(10);
/// How often a condition nothing announces is looked at again.
const POLL: Duration = Duration::from_millis(20);

const HOST_NAME: &str = "E2E Host";
const DIRECT_TOKEN: &str = "push-e2e-direct-token";
const KEY_ID: &str = "E2EKEY0001";
const TEAM_ID: &str = "9L8S788XMV";
const PROJECT: &str = "codeg-push-e2e";
/// A throwaway RSA key of the gateway's own tests; it authorizes nothing.
const TEST_RSA_PEM: &str = include_str!("../apps/codeg-push/tests/fixtures/test-rsa-key.pem");
const TITLE: &str = "Fix the build";
const ALL_EVENTS: [&str; 4] = [
    "turn_complete",
    "permission_request",
    "question_request",
    "error",
];

// ─── The fake upstreams ─────────────────────────────────────────────────

/// What a fake upstream answers.
#[derive(Debug, Clone, Copy)]
struct Reply {
    status: u16,
    /// APNs `reason`, FCM `errorCode`.
    code: Option<&'static str>,
    retry_after: Option<u64>,
}

impl Reply {
    fn ok() -> Reply {
        Reply {
            status: 200,
            code: None,
            retry_after: None,
        }
    }

    fn with(status: u16, code: &'static str) -> Reply {
        Reply {
            status,
            code: Some(code),
            retry_after: None,
        }
    }

    fn after(self, secs: u64) -> Reply {
        Reply {
            retry_after: Some(secs),
            ..self
        }
    }
}

/// One request a fake got.
#[derive(Debug, Clone)]
struct Seen {
    /// The device token (APNs) or FID (FCM) it was for.
    address: String,
    path: String,
    version: Version,
    headers: HeaderMap,
    body: Value,
    at: Instant,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

#[derive(Default)]
struct Script {
    /// By device token or FID; an address without replies left gets 200.
    replies: HashMap<String, VecDeque<Reply>>,
    seen: Vec<Seen>,
}

/// A fake upstream's script and what it got, shared by every test: each
/// test's addresses are its own.
#[derive(Clone, Default)]
struct Upstream(Arc<Mutex<Script>>);

impl Upstream {
    /// `address` gets `replies`, in order, then 200.
    fn script(&self, address: &str, replies: impl IntoIterator<Item = Reply>) {
        self.0
            .lock()
            .unwrap()
            .replies
            .entry(address.to_string())
            .or_default()
            .extend(replies);
    }

    fn take(&self, seen: Seen) -> Reply {
        let mut script = self.0.lock().unwrap();
        let reply = script
            .replies
            .get_mut(&seen.address)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(Reply::ok);
        script.seen.push(seen);
        reply
    }

    fn seen(&self, address: &str) -> Vec<Seen> {
        self.0
            .lock()
            .unwrap()
            .seen
            .iter()
            .filter(|seen| seen.address == address)
            .cloned()
            .collect()
    }

    /// Waits until `address` got `count` requests: those.
    async fn wait_for(&self, address: &str, count: usize) -> Vec<Seen> {
        eventually(&format!("{count} request(s) upstream"), || async {
            let seen = self.seen(address);
            (seen.len() >= count).then_some(seen)
        })
        .await
    }
}

fn answer(reply: Reply, body: Option<Value>) -> Response<Body> {
    let mut builder = Response::builder()
        .status(reply.status)
        .header("content-type", "application/json");
    if let Some(secs) = reply.retry_after {
        builder = builder.header("retry-after", secs.to_string());
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    builder.body(body).unwrap()
}

async fn take_request(request: Request<Body>) -> (axum::http::request::Parts, Value) {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_default();
    (parts, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// APNs: `POST /3/device/<hex token>` over HTTP/2 without TLS (the gateway
/// speaks HTTP/2 only to APNs, so by prior knowledge on plain TCP).
async fn fake_apns(apns: Upstream) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let apns = apns.clone();
            let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                let apns = apns.clone();
                async move {
                    let (parts, body) = take_request(request.map(Body::new)).await;
                    let path = parts.uri.path().to_string();
                    let reply = apns.take(Seen {
                        address: path.strip_prefix("/3/device/").unwrap_or("").to_string(),
                        path,
                        version: parts.version,
                        headers: parts.headers,
                        body,
                        at: Instant::now(),
                    });
                    let body = reply.code.map(|reason| json!({ "reason": reason }));
                    Ok::<_, Infallible>(answer(reply, body))
                }
            });
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    addr
}

/// FCM's send endpoint (`/v1/projects/<project>/messages:send`) and Google's
/// OAuth token endpoint (`/token`), HTTP/1.1.
async fn fake_google(fcm: Upstream, oauth: Upstream) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issued = Arc::new(AtomicU64::new(0));
    let router = axum::Router::new().fallback(move |request: Request<Body>| {
        let (fcm, oauth, issued) = (fcm.clone(), oauth.clone(), issued.clone());
        async move {
            let (parts, body) = take_request(request).await;
            let path = parts.uri.path().to_string();
            if path == "/token" {
                let reply = oauth.take(Seen {
                    address: "oauth".into(),
                    path,
                    version: parts.version,
                    headers: parts.headers,
                    body,
                    at: Instant::now(),
                });
                let n = issued.fetch_add(1, Ordering::SeqCst) + 1;
                let body = json!({"access_token": format!("tok-{n}"), "expires_in": 3599,
                                  "token_type": "Bearer"});
                return answer(reply, Some(body));
            }
            if path != format!("/v1/projects/{PROJECT}/messages:send") {
                return answer(Reply::with(404, "NOT_FOUND"), None);
            }
            let fid = body["message"]["fid"].as_str().unwrap_or("").to_string();
            let reply = fcm.take(Seen {
                address: fid,
                path,
                version: parts.version,
                headers: parts.headers,
                body,
                at: Instant::now(),
            });
            let body = match reply.status {
                200 => json!({ "name": format!("projects/{PROJECT}/messages/1") }),
                status => json!({"error": {
                    "code": status,
                    "status": "ERROR",
                    "details": [{
                        "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                        "errorCode": reply.code.unwrap_or("UNSPECIFIED_ERROR"),
                    }],
                }}),
            };
            answer(reply, Some(body))
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

// ─── The world: the gateway and the fakes, shared ───────────────────────

struct World {
    /// Every test runs on it ([`run`]).
    runtime: tokio::runtime::Handle,
    /// The gateway's base URL (`http://127.0.0.1:<port>`), what phones
    /// register with.
    gateway: Url,
    apns: Upstream,
    fcm: Upstream,
    oauth: Upstream,
    /// The handle keys before the rotation: the gateway no longer has them.
    retired_keys: HandleKeys,
    /// And while both were there.
    overlap_keys: HandleKeys,
}

/// The gateway's keys at each step of a rotation (design §3.2): one key;
/// a new current key with the old one still opening handles; the old one
/// removed.
fn rotated_keys() -> (HandleKeys, HandleKeys, HandleKeys) {
    let before = HandleKeys::generate();
    let mut overlap = HandleKeys::parse(before.to_json().as_bytes()).unwrap();
    let new = overlap.rotate().unwrap();
    let mut file: Value = serde_json::from_str(&overlap.to_json()).unwrap();
    let old = before.current().to_string();
    file["keys"].as_object_mut().unwrap().remove(&old);
    let after = HandleKeys::parse(file.to_string().as_bytes()).unwrap();
    assert_eq!(after.current(), new);
    assert_eq!(after.kids().collect::<Vec<_>>(), [new]);
    (before, overlap, after)
}

fn service_account_json() -> String {
    json!({
        "type": "service_account",
        "project_id": PROJECT,
        "private_key_id": "e2e-key-id",
        "private_key": TEST_RSA_PEM,
        "client_email": format!("sender@{PROJECT}.iam.gserviceaccount.com"),
        "token_uri": "https://oauth2.googleapis.com/token",
    })
    .to_string()
}

impl World {
    async fn start() -> (World, codeg_push::LocalGateway) {
        let (apns, fcm, oauth) = (
            Upstream::default(),
            Upstream::default(),
            Upstream::default(),
        );
        let apns_addr = fake_apns(apns.clone()).await;
        let google_addr = fake_google(fcm.clone(), oauth.clone()).await;

        let (before, overlap, after) = rotated_keys();
        let mut config = Config::new(after);
        let p8 = generate_p8();
        config.apns = Some(ApnsCredentials::new(&p8, KEY_ID, TEAM_ID, APNS_DEFAULT_TOPIC).unwrap());
        config.fcm = Some(ServiceAccount::parse(service_account_json().as_bytes()).unwrap());
        config.apns_url = Some(format!("http://{apns_addr}"));
        config.fcm_url = Some(format!("http://{google_addr}"));
        config.oauth_url = Some(format!("http://{google_addr}/token"));
        // Every request of every test comes from 127.0.0.1: no limits.
        let off = Rate::new(0, Duration::from_secs(1));
        config.tuning = Tuning {
            register_per_ip: off,
            send_per_handle: off,
            send_per_ip: off,
            fcm_prefetch: false,
            ..Tuning::default()
        };
        let gateway = start_local(config).await.expect("the gateway starts");
        set_gateway_url_for_tests(gateway.url("/v1/send"));

        // Direct access is open while the web service listens: one for the
        // process, as in the app. Each test's computer serves its own router
        // over its own state.
        let db = fresh_in_memory_db().await;
        let data_dir: &'static tempfile::TempDir =
            Box::leak(Box::new(tempfile::tempdir().expect("data dir")));
        let state = Arc::new(AppState::new_for_test(db, data_dir.path().to_path_buf()));
        state.web_server_state.mark_externally_running(
            "192.168.1.5".into(),
            3080,
            DIRECT_TOKEN.into(),
        );
        install_shared_web_runtime(Arc::new(SharedWebRuntime {
            state,
            static_dir: data_dir.path().to_path_buf(),
        }));

        let world = World {
            runtime: tokio::runtime::Handle::current(),
            gateway: Url::parse(&gateway.url("")).unwrap(),
            apns,
            fcm,
            oauth,
            retired_keys: before,
            overlap_keys: overlap,
        };
        (world, gateway)
    }
}

/// The process's gateway and fakes, on a runtime that outlives every test.
fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("push-e2e-world".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .expect("the world's runtime");
                runtime.block_on(async move {
                    let (world, _gateway) = World::start().await;
                    tx.send(world).expect("the test waits");
                    std::future::pending::<()>().await;
                });
            })
            .expect("the world's thread");
        rx.recv().expect("the world starts")
    })
}

/// Runs a test on the world's runtime, from the test's own thread.
fn run(test: impl Future<Output = ()>) {
    world().runtime.block_on(test)
}

// ─── The computer ───────────────────────────────────────────────────────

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

/// No relay is added in these tests.
struct NoRelays;

impl LinkFactory for NoRelays {
    fn spawn(
        &self,
        _config: LinkConfig,
        _identity: Arc<HostIdentity>,
        _events: UnboundedSender<LinkEvent>,
    ) -> Arc<dyn LinkHandle> {
        unreachable!("these tests add no relay")
    }
}

#[async_trait]
impl OwnRelayProbe for NoRelays {
    async fn probe(
        &self,
        _origin: &str,
        _key: &str,
        _use_proxy: bool,
    ) -> Result<(), OwnRelayProblem> {
        unreachable!("these tests add no relay")
    }
}

#[async_trait]
impl AppPort for NoRelays {
    async fn relay_router(
        &self,
        _internal_token: String,
        _shutdown: Arc<ShutdownSignal>,
    ) -> Result<RelayRouter, String> {
        Err("these tests add no relay".into())
    }

    fn notify(&self, _title: String, _body: String) {}
}

/// SpaceRing, never signed in.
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

/// A computer with direct access only (relay access off, no relay
/// identity), listening on 127.0.0.1, its notifier on its own event bus.
struct Computer {
    runtime: Arc<RelayRuntime>,
    state: Arc<AppState>,
    bus: Arc<InternalEventBus>,
    base: Url,
    folder_id: i32,
    seq: AtomicU64,
    server: JoinHandle<()>,
    _static_dir: tempfile::TempDir,
    _data_dir: tempfile::TempDir,
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Computer {
    async fn start() -> Computer {
        let data_dir = tempfile::tempdir().expect("data dir");
        let static_dir = tempfile::tempdir().expect("static dir");
        let db = fresh_in_memory_db().await;
        let conn = db.conn.clone();
        let state = Arc::new(AppState::new_for_test(db, data_dir.path().to_path_buf()));
        let emitter = EventEmitter::test_web_only(Arc::new(WebEventBroadcaster::new()));
        let bus = emitter.acp_event_bus().expect("an event bus");
        // A store of its own per computer; leaking one per test is fine.
        let identity: &'static IdentityStore = Box::leak(Box::new(IdentityStore::new(Arc::new(
            MemorySecrets::default(),
        ))));
        let runtime = RelayRuntime::new(RuntimeDeps {
            db: conn.clone(),
            emitter,
            links: Arc::new(NoRelays),
            identity,
            srn: Arc::new(NoSpaceRing),
            probe: Arc::new(NoRelays),
            app: Arc::new(NoRelays),
            host_name: HOST_NAME.to_string(),
            host_version: "0.0.0-e2e".to_string(),
            regions: Arc::new(FixedRegions::new(
                codeg_lib::relay::srn_regions::builtin_config(),
            )),
            timing: Timing::default(),
        });
        // Starts the notifier, relay access or not.
        runtime.start().await;
        let _ = state.relay_runtime.set(Arc::downgrade(&runtime));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        state.web_server_state.mark_externally_running(
            "127.0.0.1".into(),
            addr.port(),
            DIRECT_TOKEN.into(),
        );
        let router = build_router(
            state.clone(),
            DIRECT_TOKEN.to_string(),
            static_dir.path().to_path_buf(),
            Arc::new(ShutdownSignal::new()),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let folder_id = folder_service::add_folder(&conn, "/tmp/codeg-push-e2e")
            .await
            .expect("a folder")
            .id;
        Computer {
            runtime,
            state,
            bus,
            base: Url::parse(&format!("http://{addr}")).unwrap(),
            folder_id,
            seq: AtomicU64::new(0),
            server,
            _static_dir: static_dir,
            _data_dir: data_dir,
        }
    }

    /// A conversation the person drives, titled [`TITLE`].
    async fn conversation(&self) -> i32 {
        conversation_service::create(
            &self.state.db.conn,
            self.folder_id,
            AgentType::ClaudeCode,
            Some(TITLE.to_string()),
            None,
        )
        .await
        .expect("a conversation")
        .id
    }

    /// An agent event of `connection_id`, on the bus the notifier follows.
    fn emit(&self, connection_id: &str, payload: Value) {
        let mut value = payload;
        value["seq"] = json!(self.seq.fetch_add(1, Ordering::SeqCst));
        value["connection_id"] = json!(connection_id);
        let envelope: EventEnvelope = serde_json::from_value(value).expect("an ACP event");
        self.bus.send(Arc::new(envelope));
    }

    /// An agent of conversation `conversation_id` raises `event`.
    fn agent_event(&self, conversation_id: i32, event: Value) {
        let connection = format!("conn-{conversation_id}");
        self.emit(
            &connection,
            json!({"type": "conversation_linked", "conversation_id": conversation_id,
                   "folder_id": self.folder_id}),
        );
        self.emit(&connection, event);
    }

    /// A phone added by direct access (the shared token, as pairing does).
    async fn phone(&self, name: &str) -> Phone {
        let client = codeg_mobile_core::direct::api_client();
        let registered: Value = client
            .post(self.base.join("/api/direct_devices_register").unwrap())
            .bearer_auth(DIRECT_TOKEN)
            .header("x-requested-with", "XMLHttpRequest")
            .json(&json!({ "name": name }))
            .send()
            .await
            .expect("the computer answers")
            .json()
            .await
            .expect("a registered device");
        let token = registered["token"]
            .as_str()
            .expect("a device token")
            .to_string();
        Phone {
            device_id: registered["id"].as_i64().expect("a device id") as i32,
            link: Link::Direct {
                client: client.clone(),
                base: self.base.clone(),
                token: token.clone(),
            },
            client,
            base: self.base.clone(),
            token,
            key: HostKey::generate(HOST_NAME),
        }
    }

    async fn subscriptions(&self) -> usize {
        push_service::list_subscriptions(&self.state.db.conn)
            .await
            .expect("the subscriptions")
            .len()
    }
}

fn permission_request() -> Value {
    json!({"type": "permission_request", "request_id": "r", "tool_call": {},
           "options": [{"option_id": "allow", "name": "Allow", "kind": "allow_once"}]})
}

fn question_request() -> Value {
    json!({"type": "question_request", "question_id": "q", "questions": [
        {"id": "a", "question": "Which branch?", "header": "Branch", "multi_select": false,
         "options": [], "is_secret": false}]})
}

fn turn_complete() -> Value {
    json!({"type": "turn_complete", "session_id": "s", "stop_reason": "end_turn",
           "agent_type": "claude_code"})
}

// ─── The phone ──────────────────────────────────────────────────────────

/// A phone reached by the computer's direct access, with its key for that
/// computer.
struct Phone {
    device_id: i32,
    link: Link,
    client: reqwest::Client,
    base: Url,
    token: String,
    key: HostKey,
}

impl Phone {
    /// Subscribes with `handle` and this phone's key, as the app does.
    async fn subscribe(&self, handle: &str, platform: &str) -> Status {
        let events: Vec<String> = ALL_EVENTS.iter().map(|e| e.to_string()).collect();
        let status = computer::subscribe(
            &self.link,
            &NativeSubscription {
                handle,
                platform,
                p256dh: &self.key.p,
                auth: &self.key.auth,
                events: &events,
                hide_content: false,
            },
        )
        .await
        .expect("the computer takes the subscription");
        assert!(status.is_live_native(), "{:?}", status.raw);
        status
    }

    async fn status(&self) -> Status {
        computer::status(&self.link)
            .await
            .expect("the computer answers")
    }

    /// Waits until the computer's status of this phone passes `check`.
    async fn status_until(&self, what: &str, check: impl Fn(&Status) -> bool) -> Status {
        eventually(what, || async {
            let status = self.status().await;
            check(&status).then_some(status)
        })
        .await
    }

    /// `POST /api/push_test`: what the computer says the gateway answered.
    async fn push_test(&self) -> Value {
        let response = self
            .client
            .post(self.base.join("/api/push_test").unwrap())
            .bearer_auth(&self.token)
            .header("x-requested-with", "XMLHttpRequest")
            .json(&json!({}))
            .send()
            .await
            .expect("the computer answers");
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.expect("a test result")
    }

    /// The topic the computer gives this phone's pushes of `kind` about
    /// `conversation_id`: keyed by the subscription's auth secret.
    fn topic(&self, kind: PushKind, conversation_id: i32) -> String {
        topic(&self.key.auth, kind, conversation_id)
    }
}

fn random_hex(bytes: usize) -> String {
    (0..bytes)
        .map(|_| format!("{:02x}", rand::random::<u8>()))
        .collect()
}

/// An APNs device token of this test's own.
fn apns_token(env: ApnsEnv) -> PushToken {
    PushToken::Apns {
        env,
        token: random_hex(32),
    }
}

/// An FCM installation ID of this test's own.
fn fcm_token() -> PushToken {
    PushToken::Fcm {
        token: format!("fid-{}", random_hex(11)),
    }
}

/// The token or FID the fakes know the phone by.
fn address(token: &PushToken) -> String {
    match token {
        PushToken::Apns { token, .. } | PushToken::Fcm { token } => token.clone(),
    }
}

/// Registers `token` with the gateway, as the app does: the handle.
async fn register(token: &PushToken) -> String {
    phone_gateway::register(
        &codeg_mobile_core::direct::api_client(),
        &world().gateway,
        token,
    )
    .await
    .expect("the gateway registers the address")
}

// ─── Opening a push (RFC 8291) ──────────────────────────────────────────

struct Len(usize);

impl ring::hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let prk = ring::hkdf::Salt::new(ring::hkdf::HKDF_SHA256, salt).extract(ikm);
    let info = [info];
    let okm = prk.expand(&info, Len(len)).expect("an HKDF length");
    let mut out = vec![0u8; len];
    okm.fill(&mut out).expect("HKDF output");
    out
}

/// Opens an `aes128gcm` body (RFC 8188, keys of RFC 8291) with the phone's
/// key for the computer: the plaintext, or `None` when the key does not
/// open it. The header is checked as the phone's code checks it.
fn try_open(key: &HostKey, body: &[u8]) -> Option<Vec<u8>> {
    let d = b64u_decode(&key.d).expect("the private key");
    let ua_public = b64u_decode(&key.p).expect("the public key");
    let auth = b64u_decode(&key.auth).expect("the auth secret");
    // salt(16) ‖ rs(4) ‖ idlen(1) ‖ keyid(idlen) ‖ one record.
    assert!(body.len() > 21 + 65 + 17, "a body of {} bytes", body.len());
    let (salt, rest) = body.split_at(16);
    let record_size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
    let idlen = usize::from(rest[4]);
    assert_eq!(idlen, 65, "the sender's key is an uncompressed P-256 point");
    let (as_public, sealed) = rest[5..].split_at(idlen);
    assert!(sealed.len() <= record_size, "one record");

    let secret = p256::SecretKey::from_slice(&d).expect("a P-256 scalar");
    let sender = p256::PublicKey::from_sec1_bytes(as_public).expect("the sender's key");
    let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), sender.as_affine());
    let shared: &[u8] = shared.raw_secret_bytes();
    let mut info = b"WebPush: info\0".to_vec();
    info.extend_from_slice(&ua_public);
    info.extend_from_slice(as_public);
    let ikm = hkdf(&auth, shared, &info, 32);
    let cek = hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16);
    let nonce = hkdf(salt, &ikm, b"Content-Encoding: nonce\0", 12);
    let record = Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(&cek))
        .decrypt(Nonce::from_slice(&nonce), sealed)
        .ok()?;
    // The last record: the plaintext, the delimiter 0x02, zeros.
    let end = record
        .iter()
        .rposition(|byte| *byte != 0)
        .expect("a delimiter");
    assert_eq!(record[end], 0x02, "the last record's delimiter");
    Some(record[..end].to_vec())
}

/// [`try_open`]'s payload JSON; panics when the key does not open it.
fn open(key: &HostKey, body: &[u8]) -> Value {
    let plaintext = try_open(key, body).expect("the phone's key opens the push");
    serde_json::from_slice(&plaintext).expect("the payload is JSON")
}

/// The ciphertext a platform message carries in `e` (standard base64).
fn ciphertext(e: &Value) -> Vec<u8> {
    STANDARD
        .decode(e.as_str().expect("an `e`"))
        .expect("standard base64")
}

/// Checks a decrypted payload: version, kind, conversation, title, agent; no
/// `hostId` from a computer without a relay identity.
fn assert_payload(payload: &Value, kind: PushKind, conversation_id: i32) {
    assert_eq!(payload["v"], 1, "{payload}");
    assert_eq!(payload["kind"], kind.as_str(), "{payload}");
    assert_eq!(payload["conversationId"], conversation_id, "{payload}");
    assert_eq!(payload["title"], TITLE, "{payload}");
    assert_eq!(
        payload["agent"],
        AgentType::ClaudeCode.to_string(),
        "{payload}"
    );
    assert!(payload.get("hostId").is_none(), "{payload}");
    let at = payload["at"].as_i64().expect("`at`");
    assert!(
        (chrono::Utc::now().timestamp() - at).abs() < 60,
        "{payload}"
    );
}

/// Waits until `check` finds something.
async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + STEP;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(POLL).await;
    }
}

// ─── 1. To APNs ─────────────────────────────────────────────────────────

/// The checks of one APNs request: the device, HTTP/2, the headers of the
/// design (§3.4), the localization keys only in the clear; the payload as
/// the phone opens it.
fn assert_apns(seen: &Seen, phone: &Phone, token: &PushToken, kind: PushKind, conversation: i32) {
    let device_token = address(token);
    assert_eq!(seen.path, format!("/3/device/{device_token}"));
    assert_eq!(seen.version, Version::HTTP_2);
    assert_eq!(seen.header("apns-push-type"), Some("alert"));
    assert_eq!(seen.header("apns-topic"), Some(APNS_DEFAULT_TOPIC));
    let priority = if kind.immediate() { "10" } else { "5" };
    assert_eq!(seen.header("apns-priority"), Some(priority));
    let topic = phone.topic(kind, conversation);
    assert_eq!(seen.header("apns-collapse-id"), Some(topic.as_str()));
    let ttl = if kind.urgent() {
        URGENT_TTL_SECS
    } else {
        TTL_SECS
    };
    let expiration: i64 = seen
        .header("apns-expiration")
        .and_then(|value| value.parse().ok())
        .expect("apns-expiration");
    let expected = chrono::Utc::now().timestamp() + i64::from(ttl);
    assert!((expected - expiration).abs() < 60, "{expiration}");
    // The provider token (ES256 JWT).
    assert!(seen
        .header("authorization")
        .is_some_and(|value| value.starts_with("Bearer ey")));
    assert_eq!(
        seen.body["aps"],
        json!({"alert": {"title-loc-key": "PUSH_TITLE", "loc-key": "PUSH_FALLBACK"},
               "mutable-content": 1, "sound": "default"})
    );
    let payload = open(&phone.key, &ciphertext(&seen.body["e"]));
    assert_payload(&payload, kind, conversation);
}

#[test]
fn an_agent_event_reaches_apns_and_only_the_phones_key_opens_it() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let conversation = computer.conversation().await;
        let phone = computer.phone("iPhone").await;
        let token = apns_token(ApnsEnv::Production);
        let handle = register(&token).await;
        phone.subscribe(&handle, "apns").await;

        // A permission request: someone is waited on.
        computer.agent_event(conversation, permission_request());
        let seen = world.apns.wait_for(&address(&token), 1).await;
        assert_apns(
            &seen[0],
            &phone,
            &token,
            PushKind::PermissionRequest,
            conversation,
        );
        // Another phone's key for this computer does not open it.
        let other = HostKey::generate(HOST_NAME);
        assert!(try_open(&other, &ciphertext(&seen[0].body["e"])).is_none());

        // The turn's end: routine.
        computer.agent_event(conversation, turn_complete());
        let seen = world.apns.wait_for(&address(&token), 2).await;
        assert_apns(
            &seen[1],
            &phone,
            &token,
            PushKind::TurnComplete,
            conversation,
        );

        let status = phone
            .status_until("the delivery to be recorded", |status| {
                status.raw["lastOkAt"].is_i64()
            })
            .await;
        assert!(status.is_live_native());
        assert_eq!(status.raw["lastError"], Value::Null);
    });
}

// ─── 2. To FCM ──────────────────────────────────────────────────────────

fn assert_fcm(seen: &Seen, phone: &Phone, token: &PushToken, kind: PushKind, conversation: i32) {
    let message = &seen.body["message"];
    assert_eq!(message["fid"], address(token));
    // Data only, no collapse key, never the deprecated `token`.
    assert!(message.get("token").is_none(), "{message}");
    assert!(message.get("notification").is_none(), "{message}");
    assert!(
        message["android"].get("collapse_key").is_none(),
        "{message}"
    );
    let priority = if kind.immediate() { "HIGH" } else { "NORMAL" };
    assert_eq!(message["android"]["priority"], priority);
    let ttl = if kind.urgent() {
        URGENT_TTL_SECS
    } else {
        TTL_SECS
    };
    assert_eq!(message["android"]["ttl"], format!("{ttl}s"));
    assert_eq!(message["data"]["t"], phone.topic(kind, conversation));
    assert_eq!(
        seen.header("authorization")
            .map(|value| value.starts_with("Bearer tok-")),
        Some(true)
    );
    let payload = open(&phone.key, &ciphertext(&message["data"]["e"]));
    assert_payload(&payload, kind, conversation);
}

#[test]
fn an_agent_event_reaches_fcm_as_a_data_message_to_the_fid() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let conversation = computer.conversation().await;
        let phone = computer.phone("Pixel").await;
        let token = fcm_token();
        let handle = register(&token).await;
        phone.subscribe(&handle, "fcm").await;

        computer.agent_event(conversation, question_request());
        let seen = world.fcm.wait_for(&address(&token), 1).await;
        assert_fcm(
            &seen[0],
            &phone,
            &token,
            PushKind::QuestionRequest,
            conversation,
        );

        computer.agent_event(conversation, turn_complete());
        let seen = world.fcm.wait_for(&address(&token), 2).await;
        assert_fcm(
            &seen[1],
            &phone,
            &token,
            PushKind::TurnComplete,
            conversation,
        );
        assert!(!world.oauth.seen("oauth").is_empty());
    });
}

// ─── 3. Gone versus misconfigured ───────────────────────────────────────

#[test]
fn a_token_the_platform_says_is_gone_expires_the_subscription() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let conversation = computer.conversation().await;

        let iphone = computer.phone("iPhone").await;
        let apns = apns_token(ApnsEnv::Production);
        world
            .apns
            .script(&address(&apns), [Reply::with(410, "Unregistered")]);
        iphone.subscribe(&register(&apns).await, "apns").await;

        let pixel = computer.phone("Pixel").await;
        let fcm = fcm_token();
        world
            .fcm
            .script(&address(&fcm), [Reply::with(404, "UNREGISTERED")]);
        pixel.subscribe(&register(&fcm).await, "fcm").await;
        assert_eq!(computer.subscriptions().await, 2);

        computer.agent_event(conversation, permission_request());
        for phone in [&iphone, &pixel] {
            let status = phone
                .status_until("the subscription to expire", |status| status.expired)
                .await;
            assert!(status.subscribed);
            assert_eq!(status.raw["lastError"]["message"], "HTTP 410 Gone");
            assert!(!status.is_live_native());
        }
        // Told once: a gone token is not tried again.
        assert_eq!(world.apns.seen(&address(&apns)).len(), 1);
        assert_eq!(world.fcm.seen(&address(&fcm)).len(), 1);
        // Nothing more goes to them.
        assert_eq!(computer.subscriptions().await, 0);
    });
}

/// One refusal that may be the gateway operator's mistake, not the phone's:
/// the platform, the address the fake knows, what it answers, and what the
/// gateway tells the computer.
struct Misconfigured {
    what: &'static str,
    token: PushToken,
    replies: Vec<Reply>,
    /// Requests the fake gets for the one push (a credential the platform
    /// calls expired is renewed and the push sent once more).
    requests: usize,
    status: u16,
}

/// Through the computer's test push (`POST /api/push_test`), which goes the
/// event's way (the sender, the gateway transport, the recording) but tries
/// once and answers what the gateway said: an event's push would try a 502
/// or 503 three more times, 1 + 2 + 4 s apart (`RetryPolicy::EVENT`), and
/// [`a_throttled_push_is_sent_again_after_retry_after`] shows that retry.
#[test]
fn a_refusal_that_may_be_the_gateways_mistake_keeps_the_subscription() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let apns = || apns_token(ApnsEnv::Production);
        let cases = vec![
            Misconfigured {
                what: "APNs BadDeviceToken (also a token of the other environment)",
                token: apns(),
                replies: vec![Reply::with(400, "BadDeviceToken")],
                requests: 1,
                status: 502,
            },
            Misconfigured {
                what: "APNs DeviceTokenNotForTopic",
                token: apns(),
                replies: vec![Reply::with(400, "DeviceTokenNotForTopic")],
                requests: 1,
                status: 502,
            },
            Misconfigured {
                what: "APNs InvalidProviderToken (our signing key)",
                token: apns(),
                replies: vec![Reply::with(403, "InvalidProviderToken")],
                requests: 1,
                status: 502,
            },
            Misconfigured {
                what: "APNs ExpiredProviderToken, again after a fresh one",
                token: apns(),
                replies: vec![
                    Reply::with(403, "ExpiredProviderToken"),
                    Reply::with(403, "ExpiredProviderToken"),
                ],
                requests: 2,
                status: 502,
            },
            Misconfigured {
                what: "APNs unavailable",
                token: apns(),
                replies: vec![Reply::with(503, "ServiceUnavailable")],
                requests: 1,
                status: 503,
            },
            Misconfigured {
                what: "FCM SENDER_ID_MISMATCH",
                token: fcm_token(),
                replies: vec![Reply::with(403, "SENDER_ID_MISMATCH")],
                requests: 1,
                status: 502,
            },
            Misconfigured {
                what: "FCM refusing our access token, again after a fresh one",
                token: fcm_token(),
                replies: vec![
                    Reply::with(401, "THIRD_PARTY_AUTH_ERROR"),
                    Reply::with(401, "THIRD_PARTY_AUTH_ERROR"),
                ],
                requests: 2,
                status: 502,
            },
            Misconfigured {
                what: "FCM INVALID_ARGUMENT",
                token: fcm_token(),
                replies: vec![Reply::with(400, "INVALID_ARGUMENT")],
                requests: 1,
                status: 502,
            },
        ];

        for (n, case) in cases.into_iter().enumerate() {
            let phone = computer.phone(&format!("Phone {n}")).await;
            let address = address(&case.token);
            let upstream = match case.token {
                PushToken::Apns { .. } => &world.apns,
                PushToken::Fcm { .. } => &world.fcm,
            };
            upstream.script(&address, case.replies);
            phone
                .subscribe(&register(&case.token).await, case.token.platform())
                .await;

            // The test push: one try, the gateway's answer as it came.
            let result = phone.push_test().await;
            assert_eq!(result["ok"], false, "{}: {result}", case.what);
            assert_eq!(result["status"], case.status, "{}: {result}", case.what);
            assert_eq!(
                upstream.seen(&address).len(),
                case.requests,
                "{}",
                case.what
            );

            let status = phone.status().await;
            assert!(status.is_live_native(), "{}: {:?}", case.what, status.raw);
            assert!(
                status.raw["lastError"]["message"]
                    .as_str()
                    .is_some_and(|message| message.starts_with(&format!("HTTP {}", case.status))),
                "{}: {:?}",
                case.what,
                status.raw
            );
            assert_eq!(computer.subscriptions().await, n + 1, "{}", case.what);
        }
    });
}

// ─── 4. Throttled ───────────────────────────────────────────────────────

#[test]
fn a_throttled_push_is_sent_again_after_retry_after() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let conversation = computer.conversation().await;

        let iphone = computer.phone("iPhone").await;
        let apns = apns_token(ApnsEnv::Production);
        world.apns.script(
            &address(&apns),
            [Reply::with(429, "TooManyRequests").after(1)],
        );
        iphone.subscribe(&register(&apns).await, "apns").await;

        let pixel = computer.phone("Pixel").await;
        let fcm = fcm_token();
        world.fcm.script(
            &address(&fcm),
            [Reply::with(429, "QUOTA_EXCEEDED").after(1)],
        );
        pixel.subscribe(&register(&fcm).await, "fcm").await;

        computer.agent_event(conversation, permission_request());
        let (apns_address, fcm_address) = (address(&apns), address(&fcm));
        let (apns_seen, fcm_seen) = tokio::join!(
            world.apns.wait_for(&apns_address, 2),
            world.fcm.wait_for(&fcm_address, 2),
        );
        let apns_e: fn(&Seen) -> &Value = |seen| &seen.body["e"];
        let fcm_e: fn(&Seen) -> &Value = |seen| &seen.body["message"]["data"]["e"];
        for (seen, e) in [(&apns_seen, apns_e), (&fcm_seen, fcm_e)] {
            assert_eq!(seen.len(), 2);
            // The same message, tried again once the wait asked for passed.
            assert_eq!(e(&seen[0]), e(&seen[1]));
            assert!(
                seen[1].at - seen[0].at >= Duration::from_millis(900),
                "{:?}",
                seen[1].at - seen[0].at
            );
        }
        assert_apns(
            &apns_seen[1],
            &iphone,
            &apns,
            PushKind::PermissionRequest,
            conversation,
        );
        assert_fcm(
            &fcm_seen[1],
            &pixel,
            &fcm,
            PushKind::PermissionRequest,
            conversation,
        );
        for phone in [&iphone, &pixel] {
            let status = phone
                .status_until("the delivery to be recorded", |status| {
                    status.raw["lastOkAt"].is_i64()
                })
                .await;
            assert!(status.is_live_native());
            assert_eq!(status.raw["lastError"], Value::Null);
        }
    });
}

// ─── 5. Direct access only ──────────────────────────────────────────────

#[test]
fn a_computer_with_direct_access_only_pushes_through_the_gateway() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        // Relay access off, no relay identity, no process-wide relay runtime.
        let relay = computer.runtime.status();
        assert!(!relay.enabled);
        assert_eq!(relay.host_id, None);
        assert!(codeg_lib::relay::runtime().is_none());

        let conversation = computer.conversation().await;
        let phone = computer.phone("iPhone (debug build)").await;
        // A development build's token: the gateway's sandbox target.
        let token = apns_token(ApnsEnv::Sandbox);
        phone.subscribe(&register(&token).await, "apns").await;
        let status = phone.status().await;
        assert_eq!(status.kind.as_deref(), Some("native"));

        computer.agent_event(conversation, question_request());
        let seen = world.apns.wait_for(&address(&token), 1).await;
        assert_apns(
            &seen[0],
            &phone,
            &token,
            PushKind::QuestionRequest,
            conversation,
        );
    });
}

// ─── 6. A handle of a removed key ───────────────────────────────────────

#[test]
fn a_handle_sealed_under_a_removed_key_expires_the_subscription() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let conversation = computer.conversation().await;
        let phone = computer.phone("iPhone").await;

        // Registered before the rotation, and kept past the old key's removal.
        let token = apns_token(ApnsEnv::Production);
        let hex = address(&token);
        let raw: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let issued_at = (chrono::Utc::now().timestamp() - 61 * 24 * 3600) as u32;
        let old = world
            .retired_keys
            .seal(Target::ApnsProduction, &raw, issued_at);
        // While both keys were there it opened.
        assert!(world.overlap_keys.open(&old).is_ok());
        phone.subscribe(&old, "apns").await;

        computer.agent_event(conversation, permission_request());
        let status = phone
            .status_until("the subscription to expire", |status| status.expired)
            .await;
        assert_eq!(status.raw["lastError"]["message"], "HTTP 410 Gone");
        // The gateway could not open it: nothing reached APNs.
        assert!(world.apns.seen(&address(&token)).is_empty());
        assert_eq!(computer.subscriptions().await, 0);

        // The phone's next sync brings a handle of the current key, which works.
        let fresh = register(&token).await;
        assert_ne!(fresh, old);
        phone.subscribe(&fresh, "apns").await;
        let next = computer.conversation().await;
        computer.agent_event(next, permission_request());
        let seen = world.apns.wait_for(&address(&token), 1).await;
        assert_apns(&seen[0], &phone, &token, PushKind::PermissionRequest, next);
    });
}

// ─── 7. The phone's own sync, against the real gateway and computer ─────

/// The app's computer list (`hosts.json` in a temporary directory), every
/// computer reached by its direct route.
struct PhoneApp {
    store: Mutex<HostStore>,
    client: reqwest::Client,
    device_token: String,
}

impl PushHosts for PhoneApp {
    fn records(&self) -> Vec<HostRecord> {
        self.store.lock().unwrap().hosts().to_vec()
    }

    fn save_push(&self, id: &str, push: HostPush) -> Result<(), HostStoreError> {
        self.store.lock().unwrap().set_push(id, push).map(|_| ())
    }

    fn link<'a>(&'a self, record: &'a HostRecord) -> BoxFuture<'a, Result<Link, PushError>> {
        let base = record
            .direct
            .as_ref()
            .map(|direct| Url::parse(&direct.base_url).expect("a base URL"));
        let link = base.map(|base| Link::Direct {
            client: self.client.clone(),
            base,
            token: self.device_token.clone(),
        });
        Box::pin(async move { link.ok_or_else(|| PushError::Gateway("no direct route".into())) })
    }
}

fn allowed(token: &PushToken) -> DeviceState {
    DeviceState {
        permission: Permission::Granted,
        token: Some(token.clone()),
    }
}

#[test]
fn the_phones_sync_registers_subscribes_follows_a_new_token_and_turns_off() {
    run(async {
        let world = world();
        let computer = Computer::start().await;
        let phone = computer.phone("iPhone").await;
        let dir = tempfile::tempdir().expect("the app's data");
        let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
        let mut store = HostStore::load(dir.path().join("hosts.json"));
        let id = store
            .add(
                HOST_NAME,
                Some(DirectRoute {
                    base_url: computer.base.as_str().trim_end_matches('/').to_string(),
                    device_id: Some(phone.device_id),
                    relay_host_id: None,
                    consent_pending: false,
                }),
                None,
                None,
            )
            .expect("the computer is listed")
            .id;
        let app = PhoneApp {
            store: Mutex::new(store),
            client: codeg_mobile_core::direct::api_client(),
            device_token: phone.token.clone(),
        };
        let sync = PushSync::new(
            secrets.clone(),
            codeg_mobile_core::direct::api_client(),
            world.gateway.clone(),
        );
        let key_of = |id: &str| -> HostKey {
            KeyRing::load(secrets.as_ref())
                .expect("the key ring")
                .hosts
                .get(id)
                .cloned()
                .expect("the computer's key")
        };

        // Turned on: registered with the gateway, subscribed on the computer.
        let first = apns_token(ApnsEnv::Production);
        let status = sync
            .set_enabled(&app, &id, true, &allowed(&first))
            .await
            .expect("push turns on");
        assert!(status.is_live_native(), "{:?}", status.raw);
        let record = app.record(&id).expect("the record");
        assert!(record.push.enabled);
        assert!(!sync.needs_sync(&record, &allowed(&first)));
        let key = key_of(&id);
        assert_eq!(computer.subscriptions().await, 1);

        let conversation = computer.conversation().await;
        computer.agent_event(conversation, permission_request());
        let seen = world.apns.wait_for(&address(&first), 1).await;
        let payload = open(&key, &ciphertext(&seen[0].body["e"]));
        assert_payload(&payload, PushKind::PermissionRequest, conversation);

        // A new device token (iOS gives one at a launch): the computer gets a
        // new handle at the next sync, with the same key.
        let second = apns_token(ApnsEnv::Production);
        let record = app.record(&id).expect("the record");
        assert!(sync.needs_sync(&record, &allowed(&second)));
        sync.sync_all(&app, &allowed(&second), None).await;
        let record = app.record(&id).expect("the record");
        assert!(!sync.needs_sync(&record, &allowed(&second)));
        assert_eq!(key_of(&id), key);
        assert_eq!(computer.subscriptions().await, 1);

        let next = computer.conversation().await;
        computer.agent_event(next, permission_request());
        let seen = world.apns.wait_for(&address(&second), 1).await;
        let payload = open(&key, &ciphertext(&seen[0].body["e"]));
        assert_payload(&payload, PushKind::PermissionRequest, next);
        // Only the current token: the old one got its one push.
        assert_eq!(world.apns.seen(&address(&first)).len(), 1);

        // Turned off: unsubscribed, the key forgotten.
        let status = sync
            .set_enabled(&app, &id, false, &allowed(&second))
            .await
            .expect("push turns off");
        assert!(!status.subscribed, "{:?}", status.raw);
        assert_eq!(computer.subscriptions().await, 0);
        assert!(sync.stored_key(&id).is_none());
        assert_eq!(
            app.record(&id).expect("the record").push,
            HostPush::default()
        );
        let status = phone.status().await;
        assert!(!status.subscribed);
    });
}
