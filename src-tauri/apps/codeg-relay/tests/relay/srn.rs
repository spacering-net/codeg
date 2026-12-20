//! SpaceRing mode: relay tokens verified against a JWKS served by a local
//! stand-in for spacering.net.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use codeg_relay::{AuthMode, Config, LocalRelay};
use codeg_relay_proto::{
    close, sign_relay_token, Audience, Credential, DeviceEntry, HostIdentity, HostToRelay, Jwk,
    Jwks, Limits, RelayClaims, RelayToHost,
};
use ed25519_dalek::SigningKey;

use crate::common::*;

pub(crate) const ISSUER: &str = "https://spacering.net";

#[derive(Clone)]
struct JwksState {
    jwks: Arc<Mutex<Jwks>>,
    hits: Arc<AtomicUsize>,
}

pub(crate) struct JwksServer {
    addr: SocketAddr,
    state: JwksState,
}

impl JwksServer {
    pub(crate) fn url(&self) -> String {
        format!("http://{}/jwks.json", self.addr)
    }

    pub(crate) fn set_keys(&self, keys: Vec<Jwk>) {
        self.state.jwks.lock().expect("jwks").keys = keys;
    }

    pub(crate) fn hits(&self) -> usize {
        self.state.hits.load(Ordering::SeqCst)
    }

    /// Waits until a fetch that started after this call has finished
    /// (fetches run one after another).
    async fn wait_fetch(&self) {
        let start = self.hits();
        let deadline = tokio::time::Instant::now() + STEP;
        while self.hits() < start + 2 {
            assert!(tokio::time::Instant::now() < deadline, "no fetch");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn serve_jwks(State(state): State<JwksState>) -> Json<Jwks> {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let jwks = state.jwks.lock().expect("jwks").clone();
    Json(jwks)
}

pub(crate) async fn jwks_server(keys: Vec<Jwk>) -> JwksServer {
    let state = JwksState {
        jwks: Arc::new(Mutex::new(Jwks { keys })),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/jwks.json", get(serve_jwks))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind jwks");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    JwksServer { addr, state }
}

pub(crate) fn signing_key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

pub(crate) fn jwk(kid: &str, n: u8) -> Jwk {
    Jwk::ed25519(kid, &signing_key(n).verifying_key())
}

pub(crate) fn srn_config(jwks_url: String) -> Config {
    let mut config = config();
    config.auth = AuthMode::Srn;
    config.jwks_url = Some(jwks_url);
    config.issuer = ISSUER.to_owned();
    config
}

const LIM: Limits = Limits {
    hosts: 2,
    devices: 4,
    conns: 4,
    bps: 2_097_152,
};

pub(crate) fn claims(host_id: &str, sub: &str) -> RelayClaims {
    let now = unix_now();
    RelayClaims {
        iss: ISSUER.into(),
        aud: Audience::One("codeg-relay".into()),
        sub: sub.into(),
        hid: host_id.into(),
        tier: "free".into(),
        lim: LIM,
        iat: now,
        exp: now + 900,
        jti: format!("jti-{now}-{sub}"),
    }
}

pub(crate) fn token(claims: &RelayClaims) -> String {
    sign_relay_token(claims, "k1", &signing_key(1))
}

pub(crate) fn srn(token: String) -> Credential {
    Credential::Srn { token }
}

pub(crate) fn identity() -> HostIdentity {
    HostIdentity::generate().expect("identity")
}

async fn refused(relay: &LocalRelay, identity: &HostIdentity, cred: Credential) -> Ws {
    let origin = relay.origin().to_owned();
    start_login(relay, identity, identity, &origin, cred).await
}

#[tokio::test]
async fn valid_token_logs_in_with_its_limits() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let claims = claims(&id.host_id(), "1234");
    let host = login_as(&relay, id, srn(token(&claims))).await;
    match host.ready {
        RelayToHost::Ready {
            limits,
            expires_at,
            features,
            ..
        } => {
            assert_eq!(limits, LIM);
            assert_eq!(expires_at, Some(claims.exp));
            assert!(features.iter().any(|f| f == "srn-token"));
            assert!(!features.iter().any(|f| f == "access-key"));
            assert!(features.iter().any(|f| f == "account"));
        }
        other => panic!("expected ready, got {other:?}"),
    }

    let info: serde_json::Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client")
        .get(relay.http_url("/v1"))
        .send()
        .await
        .expect("/v1")
        .json()
        .await
        .expect("json");
    assert_eq!(info["auth"], "srn");
}

#[tokio::test]
async fn operator_caps_lower_token_limits() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.max_conns = 2;
    config.max_bps = 1000;
    let relay = start(config).await;
    let id = identity();
    let claims = claims(&id.host_id(), "1234");
    let host = login_as(&relay, id, srn(token(&claims))).await;
    match host.ready {
        RelayToHost::Ready { limits, .. } => assert_eq!(
            limits,
            Limits {
                hosts: 2,
                devices: 4,
                conns: 2,
                bps: 1000
            }
        ),
        other => panic!("expected ready, got {other:?}"),
    }
}

#[tokio::test]
async fn bad_tokens_are_rejected() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let host_id = id.host_id();

    let mut wrong_aud = claims(&host_id, "1");
    wrong_aud.aud = Audience::One("something-else".into());
    let mut ws = refused(&relay, &id, srn(token(&wrong_aud))).await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;

    let mut wrong_iss = claims(&host_id, "1");
    wrong_iss.iss = "https://evil.example.com".into();
    let mut ws = refused(&relay, &id, srn(token(&wrong_iss))).await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;

    let mut expired = claims(&host_id, "1");
    expired.iat = unix_now() - 1000;
    expired.exp = unix_now() - 120;
    let mut ws = refused(&relay, &id, srn(token(&expired))).await;
    expect_error(&mut ws, "token_expired", close::BAD_CREDENTIAL).await;

    let other_host = claims(&identity().host_id(), "1");
    let mut ws = refused(&relay, &id, srn(token(&other_host))).await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;

    let forged = sign_relay_token(&claims(&host_id, "1"), "k1", &signing_key(2));
    let mut ws = refused(&relay, &id, srn(forged)).await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;

    let unknown_kid = sign_relay_token(&claims(&host_id, "1"), "k9", &signing_key(9));
    let mut ws = refused(&relay, &id, srn(unknown_kid)).await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;

    let mut ws = refused(
        &relay,
        &id,
        Credential::AccessKey {
            key: codeg_relay_proto::AccessKey::generate().as_str().to_owned(),
        },
    )
    .await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;

    // The unknown kid did not cause a refetch: the start-up fetch was less
    // than a minute ago.
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn unknown_kid_refetches_the_jwks() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.jwks_min_refetch = Duration::ZERO;
    let relay = start(config).await;
    // A first login caches the JWKS.
    let first = identity();
    let first_id = first.host_id();
    login_as(&relay, first, srn(token(&claims(&first_id, "5")))).await;

    // SpaceRing starts signing with a new key.
    server.set_keys(vec![jwk("k1", 1), jwk("k2", 2)]);
    let id = identity();
    let rotated = sign_relay_token(&claims(&id.host_id(), "5"), "k2", &signing_key(2));
    login_as(&relay, id, srn(rotated)).await;
    assert!(server.hits() >= 2);
}

#[tokio::test]
async fn refresh_keeps_host_and_account() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let host_id = id.host_id();
    let mut host = login_as(&relay, id, srn(token(&claims(&host_id, "77")))).await;

    let mut next = claims(&host_id, "77");
    next.exp += 60;
    next.jti = "second".into();
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&next),
        },
    )
    .await;
    match recv_relay(&mut host.ws).await {
        RelayToHost::AuthOk { expires_at } => assert_eq!(expires_at, next.exp),
        other => panic!("expected auth.ok, got {other:?}"),
    }

    let mut other_account = claims(&host_id, "78");
    other_account.jti = "third".into();
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&other_account),
        },
    )
    .await;
    expect_error(&mut host.ws, "bad_token", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn refresh_for_another_host_closes_4401() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let host_id = id.host_id();
    let mut host = login_as(&relay, id, srn(token(&claims(&host_id, "77")))).await;
    let foreign = claims(&identity().host_id(), "77");
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&foreign),
        },
    )
    .await;
    expect_error(&mut host.ws, "bad_token", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn refresh_below_online_hosts_closes_4413() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let first = identity();
    let first_id = first.host_id();
    let mut first = login_as(&relay, first, srn(token(&claims(&first_id, "42")))).await;
    let second = identity();
    let second_id = second.host_id();
    let mut second = login_as(&relay, second, srn(token(&claims(&second_id, "42")))).await;

    // The plan drops to one Host: the first to refresh is over the limit.
    let one = |host_id: &str, jti: &str| {
        let mut c = claims(host_id, "42");
        c.lim.hosts = 1;
        c.jti = jti.into();
        token(&c)
    };
    send(
        &mut first.ws,
        &HostToRelay::AuthRefresh {
            token: one(first_id.as_str(), "first-1"),
        },
    )
    .await;
    expect_error(&mut first.ws, "host_limit", close::OVER_LIMIT).await;
    expect_end(&mut first.ws).await;
    wait_hosts_online(&relay, 1).await;

    // The remaining Host fits the new plan.
    send(
        &mut second.ws,
        &HostToRelay::AuthRefresh {
            token: one(second_id.as_str(), "second-1"),
        },
    )
    .await;
    match recv_relay(&mut second.ws).await {
        RelayToHost::AuthOk { .. } => {}
        other => panic!("expected auth.ok, got {other:?}"),
    }
}

#[tokio::test]
async fn refresh_below_synced_devices_closes_4413() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let host_id = id.host_id();
    let mut host = login_as(&relay, id, srn(token(&claims(&host_id, "9")))).await;
    let entry = |n: u8| DeviceEntry {
        tag: format!("tag{n}"),
        token_hash: codeg_relay_proto::token_hash(&[n; 32]),
    };
    match host
        .sync_devices(1, vec![entry(1), entry(2), entry(3)])
        .await
    {
        RelayToHost::DevicesSynced { rev } => assert_eq!(rev, 1),
        other => panic!("expected devices.synced, got {other:?}"),
    }

    let mut fewer = claims(&host_id, "9");
    fewer.lim.devices = 2;
    fewer.jti = "fewer".into();
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&fewer),
        },
    )
    .await;
    expect_error(&mut host.ws, "device_limit", close::OVER_LIMIT).await;
}

#[tokio::test]
async fn unrefreshed_token_expiry_closes_4401() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.token_expiry_grace_secs = 0;
    let relay = start(config).await;
    let id = identity();
    let mut short = claims(&id.host_id(), "3");
    short.exp = unix_now() + 1;
    let mut host = login_as(&relay, id, srn(token(&short))).await;
    expect_error(&mut host.ws, "token_expired", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn hosts_per_account_are_limited() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let one = |id: &HostIdentity, sub: &str| {
        let mut c = claims(&id.host_id(), sub);
        c.lim.hosts = 1;
        srn(token(&c))
    };
    let first = identity();
    let cred = one(&first, "42");
    let _first = login_as(&relay, first, cred).await;
    let second = identity();
    let mut ws = refused(&relay, &second, one(&second, "42")).await;
    expect_error(&mut ws, "host_limit", close::OVER_LIMIT).await;
    // Another account is not affected.
    let third = identity();
    let cred = one(&third, "43");
    login_as(&relay, third, cred).await;
}

#[tokio::test]
async fn no_jwks_means_no_new_logins() {
    // Nothing listens here.
    let unused = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}/jwks.json", unused.local_addr().expect("addr"));
    drop(unused);
    let relay = start(srn_config(url)).await;
    let id = identity();
    let mut ws = refused(&relay, &id, srn(token(&claims(&id.host_id(), "1")))).await;
    expect_error(&mut ws, "unavailable", 1013).await;
}

#[tokio::test]
async fn six_hour_tokens_are_the_longest_accepted() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let mut six_hours = claims(&id.host_id(), "6");
    six_hours.exp = six_hours.iat + codeg_relay_proto::TOKEN_MAX_LIFETIME_SECS;
    let host = login_as(&relay, id, srn(token(&six_hours))).await;
    match host.ready {
        RelayToHost::Ready { expires_at, .. } => assert_eq!(expires_at, Some(six_hours.exp)),
        other => panic!("expected ready, got {other:?}"),
    }

    let id = identity();
    let mut longer = claims(&id.host_id(), "6");
    longer.exp = longer.iat + codeg_relay_proto::TOKEN_MAX_LIFETIME_SECS + 1;
    let mut ws = refused(&relay, &id, srn(token(&longer))).await;
    expect_error(&mut ws, "bad_token", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn kept_connections_never_outlast_the_token() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    // Far longer than the test may take: only the token can end the grace.
    config.tuning.host_grace = Duration::from_secs(120);
    let relay = start(config).await;
    let id = identity();
    let mut short = claims(&id.host_id(), "8");
    short.exp = unix_now() + 3;
    let mut host = login_cont(&relay, id, srn(token(&short)), Some(cont_key(1))).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    let started = std::time::Instant::now();
    drop(host.ws);
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn token_expiry_closes_connections_at_once() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.token_expiry_grace_secs = 0;
    config.tuning.host_grace = Duration::from_secs(120);
    let relay = start(config).await;
    let id = identity();
    let mut short = claims(&id.host_id(), "8");
    short.exp = unix_now() + 2;
    let mut host = login_cont(&relay, id, srn(token(&short)), Some(cont_key(1))).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    expect_error(&mut host.ws, "token_expired", close::BAD_CREDENTIAL).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
}

#[tokio::test]
async fn lowered_limits_close_connections_at_once() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.host_grace = Duration::from_secs(120);
    let relay = start(config).await;
    let id = identity();
    let host_id = id.host_id();
    let mut host = login_cont(
        &relay,
        id,
        srn(token(&claims(&host_id, "9"))),
        Some(cont_key(1)),
    )
    .await;
    let entry = |n: u8| DeviceEntry {
        tag: format!("tag{n}"),
        token_hash: codeg_relay_proto::token_hash(&[n; 32]),
    };
    host.sync_devices(1, vec![entry(1), entry(2), entry(3)])
        .await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    let mut fewer = claims(&host_id, "9");
    fewer.lim.devices = 2;
    fewer.jti = "fewer".into();
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&fewer),
        },
    )
    .await;
    expect_error(&mut host.ws, "device_limit", close::OVER_LIMIT).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
}

/// An address nothing listens on.
async fn dead_jwks_url() -> String {
    let unused = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}/jwks.json", unused.local_addr().expect("addr"));
    drop(unused);
    url
}

/// Writes `<dir>/jwks.json` as the relay keeps it.
fn store_jwks(dir: &std::path::Path, fetched_at: i64, keys: Vec<Jwk>) {
    let stored = serde_json::json!({
        "version": 1,
        "fetchedAt": fetched_at,
        "jwks": Jwks { keys },
    });
    std::fs::write(dir.join("jwks.json"), stored.to_string()).expect("write jwks.json");
}

#[tokio::test]
async fn the_jwks_survives_a_restart_while_spacering_is_down() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    let id = identity();
    let host_id = id.host_id();
    login_as(&relay, id, srn(token(&claims(&host_id, "1")))).await;
    // Kept owner-only, with the keys just fetched.
    let path = dir.path().join("jwks.json");
    let deadline = tokio::time::Instant::now() + STEP;
    let stored = loop {
        if let Ok(text) = std::fs::read_to_string(&path) {
            break text;
        }
        assert!(tokio::time::Instant::now() < deadline, "never stored");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let stored: serde_json::Value = serde_json::from_str(&stored).expect("json");
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["jwks"]["keys"][0]["kid"], "k1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).expect("stored").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    relay.shutdown().await.expect("shutdown");

    // SpaceRing is down: the stored keys still admit Hosts.
    let mut config = srn_config(dead_jwks_url().await);
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    let id = identity();
    let host_id = id.host_id();
    login_as(&relay, id, srn(token(&claims(&host_id, "2")))).await;
}

#[tokio::test]
async fn keys_older_than_a_week_admit_no_new_logins() {
    let dir = tempfile::tempdir().expect("tempdir");
    store_jwks(dir.path(), unix_now() - 8 * 24 * 3600, vec![jwk("k1", 1)]);
    let mut config = srn_config(dead_jwks_url().await);
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    let id = identity();
    let mut ws = refused(&relay, &id, srn(token(&claims(&id.host_id(), "1")))).await;
    expect_error(&mut ws, "unavailable", 1013).await;
}

#[tokio::test]
async fn an_empty_jwks_admits_nobody() {
    let server = jwks_server(Vec::new()).await;
    let relay = start(srn_config(server.url())).await;
    let id = identity();
    let mut ws = refused(&relay, &id, srn(token(&claims(&id.host_id(), "1")))).await;
    expect_error(&mut ws, "unavailable", 1013).await;
}

#[tokio::test]
async fn withdrawn_signing_keys_disconnect_their_hosts() {
    let server = jwks_server(vec![jwk("k1", 1), jwk("k2", 2)]).await;
    let mut config = srn_config(server.url());
    config.tuning.jwks_ttl = Duration::from_millis(200);
    config.tuning.jwks_min_refetch = Duration::ZERO;
    // Far longer than the test may take: only the withdrawal can end it.
    config.tuning.host_grace = Duration::from_secs(120);
    let relay = start(config).await;
    let signed_k2 = |claims: &RelayClaims| sign_relay_token(claims, "k2", &signing_key(2));

    // One Host online and one in its grace period, both signed with k1 …
    let live = identity();
    let live_id = live.host_id();
    let mut live = login_cont(
        &relay,
        live,
        srn(token(&claims(&live_id, "1"))),
        Some(cont_key(1)),
    )
    .await;
    let (mut live_device, mut live_data, _) = splice_pairing(&relay, &mut live).await;
    let kept = identity();
    let kept_id = kept.host_id();
    let mut kept = login_cont(
        &relay,
        kept,
        srn(token(&claims(&kept_id, "2"))),
        Some(cont_key(2)),
    )
    .await;
    let (mut kept_device, mut kept_data, _) = splice_pairing(&relay, &mut kept).await;
    drop(kept.ws);
    // … and one signed with k2.
    let other = identity();
    let other_id = other.host_id();
    let mut other = login_as(&relay, other, srn(signed_k2(&claims(&other_id, "3")))).await;
    wait_hosts_online(&relay, 2).await;

    // SpaceRing withdraws k1 (a leaked key, say).
    server.set_keys(vec![jwk("k2", 2)]);
    expect_error(&mut live.ws, "bad_token", close::BAD_CREDENTIAL).await;
    for ws in [
        &mut live_device,
        &mut live_data,
        &mut kept_device,
        &mut kept_data,
    ] {
        expect_close(ws, close::GOING_AWAY).await;
    }
    // The Host whose key is still listed stays online.
    other.sync().await;
    wait_hosts_online(&relay, 1).await;
}

#[tokio::test]
async fn an_empty_jwks_disconnects_nobody_and_admits_nobody_new() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.jwks_ttl = Duration::from_millis(100);
    config.tuning.jwks_min_refetch = Duration::ZERO;
    let relay = start(config).await;
    let id = identity();
    let host_id = id.host_id();
    let mut host = login_as(&relay, id, srn(token(&claims(&host_id, "1")))).await;

    // A broken publish: SpaceRing serves no keys at all.
    server.set_keys(Vec::new());
    server.wait_fetch().await;
    // The Host stays online and its token refresh still verifies.
    host.sync().await;
    let mut next = claims(&host_id, "1");
    next.exp += 60;
    next.jti = "after-empty".into();
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&next),
        },
    )
    .await;
    match recv_relay(&mut host.ws).await {
        RelayToHost::AuthOk { expires_at } => assert_eq!(expires_at, next.exp),
        other => panic!("expected auth.ok, got {other:?}"),
    }
    // New logins wait for keys.
    let other = identity();
    let mut ws = refused(&relay, &other, srn(token(&claims(&other.host_id(), "2")))).await;
    expect_error(&mut ws, "unavailable", 1013).await;
    host.sync().await;
}
