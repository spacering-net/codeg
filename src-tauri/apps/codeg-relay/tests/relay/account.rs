//! Account pairing: a Device shows a SpaceRing pairing ticket instead of a
//! pairing gate (protocol §5, §8.5), checked against the JWKS of the local
//! stand-in for spacering.net.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use codeg_relay::LocalRelay;
use codeg_relay_proto::{
    b64u_encode, close, generate_x25519_private_key, host_cap, sign_pair_ticket, x25519_public_key,
    Audience, ConnKind, HostToRelay, PairTicketClaims, PairingSecret, RelayToHost,
    PAIR_TICKET_AUDIENCE,
};

use crate::common::*;
use crate::srn::{
    claims, identity, jwk, jwks_server, signing_key, srn, srn_config, token, JwksServer, ISSUER,
};

/// A ticket id no other ticket of this test run has.
fn fresh_jti() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("jti-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

fn ticket_claims(host_id: &str, sub: &str) -> PairTicketClaims {
    let now = unix_now();
    let device_key = x25519_public_key(&generate_x25519_private_key()).expect("x25519");
    PairTicketClaims {
        iss: ISSUER.into(),
        aud: Audience::One(PAIR_TICKET_AUDIENCE.into()),
        sub: sub.into(),
        hid: host_id.into(),
        dpk: b64u_encode(device_key),
        iat: now,
        exp: now + 300,
        jti: fresh_jti(),
    }
}

/// Signed with `k1`, as SpaceRing does.
fn ticket(claims: &PairTicketClaims) -> String {
    sign_pair_ticket(claims, "k1", &signing_key(1))
}

/// What a current Host sends on a SpaceRing link.
fn account_caps() -> Vec<String> {
    host_cap::ALL
        .iter()
        .chain([&host_cap::ACCOUNT])
        .map(|cap| cap.to_string())
        .collect()
}

/// A Host of account `sub` that announced the `account` cap, before its
/// first `devices.sync`.
async fn account_host_unsynced(relay: &LocalRelay, sub: &str) -> Host {
    let id = identity();
    let host_id = id.host_id();
    let login = LoginFrames {
        cred: srn(token(&claims(&host_id, sub))),
        cont: None,
        caps: account_caps(),
    };
    login_frames_unsynced(relay, id, login).await
}

async fn account_host(relay: &LocalRelay, sub: &str) -> Host {
    let mut host = account_host_unsynced(relay, sub).await;
    host.first_sync().await;
    host
}

async fn srn_relay(server: &JwksServer) -> LocalRelay {
    start(srn_config(server.url())).await
}

async fn features(relay: &LocalRelay) -> Vec<String> {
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
    serde_json::from_value(info["features"].clone()).expect("features")
}

#[tokio::test]
async fn account_pairing_splices_without_a_tag() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = srn_relay(&server).await;
    assert!(features(&relay).await.iter().any(|f| f == "account"));
    let mut host = account_host(&relay, "77").await;
    let issued = ticket(&ticket_claims(&host.host_id, "77"));
    let mut device = device_account(&relay, &host.host_id, &issued).await;
    let open = host.expect_conn_open().await;
    assert_eq!(open.kind, ConnKind::Account);
    assert_eq!(open.tag, None);
    let mut data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_accepted(&mut device, &open.conn_id).await;
    send_binary(&mut device, b"msg1".to_vec()).await;
    assert_eq!(recv_binary(&mut data).await, b"msg1");
    send_binary(&mut data, b"msg2".to_vec()).await;
    assert_eq!(recv_binary(&mut device).await, b"msg2");
    wait_metric(
        &relay,
        "codeg_relay_device_connects_total{kind=\"account\",result=\"accepted\"} 1",
    )
    .await;
    wait_metric(&relay, "codeg_relay_account_tickets 1").await;
    // The relay never writes the ticket anywhere it shows.
    assert!(!relay.relay().render_metrics().contains(&issued));
}

#[tokio::test]
async fn account_pairing_needs_the_host_online_with_its_device_list() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = srn_relay(&server).await;
    let absent = identity().host_id();
    let mut device = device_account(&relay, &absent, &ticket(&ticket_claims(&absent, "5"))).await;
    expect_close(&mut device, close::HOST_OFFLINE).await;

    let mut host = account_host_unsynced(&relay, "5").await;
    let issued = ticket(&ticket_claims(&host.host_id, "5"));
    let mut device = device_account(&relay, &host.host_id, &issued).await;
    expect_close(&mut device, close::HOST_OFFLINE).await;
    // The refusal did not spend the ticket.
    host.first_sync().await;
    let _device = device_account(&relay, &host.host_id, &issued).await;
    assert_eq!(host.expect_conn_open().await.kind, ConnKind::Account);
}

#[tokio::test]
async fn an_access_key_host_refuses_account_pairings() {
    let relay = start(config()).await;
    assert!(!features(&relay).await.iter().any(|f| f == "account"));
    let id = identity();
    let host_id = id.host_id();
    let login = LoginFrames {
        cred: access_key_cred(&relay),
        cont: None,
        caps: account_caps(),
    };
    let mut host = login_frames_unsynced(&relay, id, login).await;
    host.first_sync().await;
    let mut device = device_account(&relay, &host_id, &ticket(&ticket_claims(&host_id, "1"))).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;
    // Nothing reached the Host.
    host.sync().await;
}

#[tokio::test]
async fn a_host_without_the_account_cap_gets_4426() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = srn_relay(&server).await;
    let id = identity();
    let host_id = id.host_id();
    let mut host = login_as(&relay, id, srn(token(&claims(&host_id, "9")))).await;
    let mut device = device_account(&relay, &host_id, &ticket(&ticket_claims(&host_id, "9"))).await;
    expect_close(&mut device, close::HOST_OUTDATED).await;
    host.sync().await;
    wait_metric(
        &relay,
        "codeg_relay_device_connects_total{kind=\"account\",result=\"host_outdated\"} 1",
    )
    .await;
}

#[tokio::test]
async fn bad_tickets_close_4401() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    // More refusals than the per-IP pairing limit allows.
    config.tuning.gate_failures_per_minute_per_ip = 0;
    let relay = start(config).await;
    let mut host = account_host(&relay, "77").await;
    let host_id = host.host_id.clone();
    let good = || ticket_claims(&host_id, "77");

    let forged = sign_pair_ticket(&good(), "k1", &signing_key(2));
    let unknown_kid = sign_pair_ticket(&good(), "k9", &signing_key(9));
    let mut expired = good();
    expired.iat = unix_now() - 400;
    expired.exp = unix_now() - 100;
    let mut other_host = good();
    other_host.hid = identity().host_id();
    let mut other_account = good();
    other_account.sub = "78".into();
    let mut wrong_issuer = good();
    wrong_issuer.iss = "https://evil.example.com".into();
    let mut too_long = good();
    too_long.exp = too_long.iat + 301;
    // A relay token is not a pairing ticket.
    let relay_token = token(&claims(&host_id, "77"));
    let bad = [
        forged,
        unknown_kid,
        ticket(&expired),
        ticket(&other_host),
        ticket(&other_account),
        ticket(&wrong_issuer),
        ticket(&too_long),
        relay_token,
        "not a ticket".to_owned(),
    ];
    for issued in &bad {
        let mut device = device_account(&relay, &host_id, issued).await;
        expect_close(&mut device, close::BAD_CREDENTIAL).await;
    }
    // None of them reached the Host.
    host.sync().await;
    wait_metric(
        &relay,
        &format!(
            "codeg_relay_device_connects_total{{kind=\"account\",result=\"bad_ticket\"}} {}",
            bad.len()
        ),
    )
    .await;
    // The unknown key id did not refetch the JWKS: the start-up fetch was
    // less than a minute ago.
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn an_unknown_kid_refetches_the_jwks() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.jwks_min_refetch = Duration::ZERO;
    let relay = start(config).await;
    let mut host = account_host(&relay, "5").await;
    // SpaceRing starts signing with a new key.
    server.set_keys(vec![jwk("k1", 1), jwk("k2", 2)]);
    let rotated = sign_pair_ticket(&ticket_claims(&host.host_id, "5"), "k2", &signing_key(2));
    let _device = device_account(&relay, &host.host_id, &rotated).await;
    assert_eq!(host.expect_conn_open().await.kind, ConnKind::Account);
    assert!(server.hits() >= 2);
}

#[tokio::test]
async fn a_ticket_is_used_once() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = srn_relay(&server).await;
    let mut host = account_host(&relay, "77").await;
    let issued = ticket(&ticket_claims(&host.host_id, "77"));
    let _first = device_account(&relay, &host.host_id, &issued).await;
    host.expect_conn_open().await;
    let mut replay = device_account(&relay, &host.host_id, &issued).await;
    expect_close(&mut replay, close::BAD_CREDENTIAL).await;
    host.sync().await;
}

#[tokio::test]
async fn the_account_is_the_one_of_the_current_token() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let relay = srn_relay(&server).await;
    let mut host = account_host(&relay, "77").await;
    let host_id = host.host_id.clone();
    let mut next = claims(&host_id, "77");
    next.exp += 60;
    next.jti = "refreshed".into();
    send(
        &mut host.ws,
        &HostToRelay::AuthRefresh {
            token: token(&next),
        },
    )
    .await;
    match recv_relay(&mut host.ws).await {
        RelayToHost::AuthOk { .. } => {}
        other => panic!("expected auth.ok, got {other:?}"),
    }
    let mut device =
        device_account(&relay, &host_id, &ticket(&ticket_claims(&host_id, "78"))).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;
    let _device = device_account(&relay, &host_id, &ticket(&ticket_claims(&host_id, "77"))).await;
    assert_eq!(host.expect_conn_open().await.kind, ConnKind::Account);
}

#[tokio::test]
async fn ticket_failures_count_toward_the_pairing_limit() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.gate_failures_per_minute_per_ip = 3;
    let relay = start(config).await;
    let mut host = account_host(&relay, "77").await;
    let host_id = host.host_id.clone();
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;

    // Two refused tickets and one wrong gate use up the minute's attempts.
    for sub in ["78", "79"] {
        let mut device =
            device_account(&relay, &host_id, &ticket(&ticket_claims(&host_id, sub))).await;
        expect_close(&mut device, close::BAD_CREDENTIAL).await;
    }
    let mut device = device_pair(&relay, &host_id, &PairingSecret::generate()).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;

    // Now even a good ticket and the right gate are refused.
    let good = ticket(&ticket_claims(&host_id, "77"));
    let mut device = device_account(&relay, &host_id, &good).await;
    expect_close(&mut device, close::RATE_LIMITED).await;
    let mut device = device_pair(&relay, &host_id, &secret).await;
    expect_close(&mut device, close::RATE_LIMITED).await;
    host.sync().await;
    wait_metric(
        &relay,
        "codeg_relay_device_connects_total{kind=\"account\",result=\"rate_limited\"} 1",
    )
    .await;
}

#[tokio::test]
async fn a_full_ticket_ledger_refuses_with_4429() {
    let server = jwks_server(vec![jwk("k1", 1)]).await;
    let mut config = srn_config(server.url());
    config.tuning.account_tickets_max = 2;
    let relay = start(config).await;
    let mut host = account_host(&relay, "77").await;
    let host_id = host.host_id.clone();
    let mut devices = Vec::new();
    for _ in 0..2 {
        let issued = ticket(&ticket_claims(&host_id, "77"));
        devices.push(device_account(&relay, &host_id, &issued).await);
        host.expect_conn_open().await;
    }
    wait_metric(&relay, "codeg_relay_account_tickets 2").await;
    // No used ticket is forgotten early: new account pairings wait.
    let issued = ticket(&ticket_claims(&host_id, "77"));
    let mut device = device_account(&relay, &host_id, &issued).await;
    expect_close(&mut device, close::RATE_LIMITED).await;
    host.sync().await;
    wait_metric(
        &relay,
        "codeg_relay_rate_limited_total{scope=\"account_tickets\"} 1",
    )
    .await;
    // Plain pairing is not affected.
    let (_device, _data, _conn_id) = splice_pairing(&relay, &mut host).await;
}
