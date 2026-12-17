//! Pre-auth limits per client IP and relay-wide, `--trust-proxy`, and the
//! per-Host limits' "0 = no limit".

use std::time::Duration;

use codeg_relay_proto::{close, PairingSecret, RelayToHost};

use crate::common::*;

/// A Device socket that stays unauthenticated (it never sends its first
/// frame within the test).
const DEVICE_PATH: &str = "/v1/connect/aaaaaaaaaaaaaaaaaaaaaaaaaa";

#[tokio::test]
async fn new_sockets_per_minute_are_limited() {
    let mut config = config();
    config.tuning.preauth_new_per_minute_per_ip = 3;
    let relay = start(config).await;
    let mut open = Vec::new();
    for _ in 0..3 {
        open.push(connect(&relay, DEVICE_PATH).await);
    }
    // Refused before the upgrade.
    assert_eq!(connect_refused(&relay, "/v1/host", &[]).await, 429);
    wait_metric(
        &relay,
        "codeg_relay_rate_limited_total{scope=\"preauth_rate\"} 1",
    )
    .await;
    // HTTP requests are not counted.
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let status = client
        .get(relay.http_url("/healthz"))
        .send()
        .await
        .expect("healthz")
        .status();
    assert_eq!(status, 200);
}

#[tokio::test]
async fn unauthenticated_sockets_per_ip_are_limited() {
    let mut config = config();
    config.tuning.preauth_concurrent_per_ip = 2;
    let relay = start(config).await;
    let mut first = connect(&relay, DEVICE_PATH).await;
    let _second = connect(&relay, DEVICE_PATH).await;
    assert_eq!(connect_refused(&relay, DEVICE_PATH, &[]).await, 429);

    // Closing one frees its slot.
    close_client(&mut first, 1000).await;
    expect_end(&mut first).await;
    wait_metric(&relay, "codeg_relay_preauth_sockets 1").await;
    let mut next = connect(&relay, DEVICE_PATH).await;
    // An admitted socket is closed only by the first-frame timeout, which is
    // far away.
    let closed = tokio::time::timeout(Duration::from_millis(200), recv_close(&mut next)).await;
    assert!(closed.is_err(), "the freed slot was not reused");
}

#[tokio::test]
async fn authenticated_hosts_do_not_hold_preauth_slots() {
    let mut config = config();
    config.tuning.preauth_concurrent_per_ip = 1;
    config.max_preauth = 1;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let mut second = login(&relay).await;
    host.sync().await;
    second.sync().await;
}

#[tokio::test]
async fn trust_proxy_counts_the_rightmost_forwarded_address() {
    let mut config = config();
    config.trust_proxy = true;
    config.tuning.preauth_new_per_minute_per_ip = 2;
    let relay = start(config).await;
    let via = |chain: &'static str| [("x-forwarded-for", chain)];
    let _a = connect_with_headers(&relay, DEVICE_PATH, &via("1.2.3.4, 9.9.9.9")).await;
    let _b = connect_with_headers(&relay, DEVICE_PATH, &via("5.6.7.8, 9.9.9.9")).await;
    assert_eq!(
        connect_refused(&relay, DEVICE_PATH, &via("9.9.9.9")).await,
        429
    );
    // Another client behind the same proxy still gets in.
    let mut d = connect_with_headers(&relay, DEVICE_PATH, &via("9.9.9.9, 8.8.8.8")).await;
    let refused = tokio::time::timeout(Duration::from_millis(300), recv_close(&mut d)).await;
    assert!(refused.is_err(), "8.8.8.8 was refused");
}

#[tokio::test]
async fn forwarded_for_is_ignored_without_trust_proxy() {
    let mut config = config();
    config.tuning.preauth_new_per_minute_per_ip = 2;
    let relay = start(config).await;
    let _a = connect_with_headers(&relay, DEVICE_PATH, &[("x-forwarded-for", "1.1.1.1")]).await;
    let _b = connect_with_headers(&relay, DEVICE_PATH, &[("x-forwarded-for", "2.2.2.2")]).await;
    let status = connect_refused(&relay, DEVICE_PATH, &[("x-forwarded-for", "3.3.3.3")]).await;
    assert_eq!(status, 429);
}

#[tokio::test]
async fn open_sockets_are_capped_relay_wide() {
    let mut config = config();
    config.max_sockets = 2;
    let relay = start(config).await;
    let mut first = connect(&relay, DEVICE_PATH).await;
    let _second = connect(&relay, "/v1/host").await;
    assert_eq!(connect_refused(&relay, DEVICE_PATH, &[]).await, 503);
    assert_eq!(connect_refused(&relay, "/v1/host", &[]).await, 503);
    wait_metric(
        &relay,
        "codeg_relay_rate_limited_total{scope=\"max_sockets\"} 2",
    )
    .await;
    // HTTP still answers.
    let status = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client")
        .get(relay.http_url("/v1"))
        .send()
        .await
        .expect("/v1")
        .status();
    assert_eq!(status, 200);

    // A closed socket gives its place back.
    close_client(&mut first, 1000).await;
    expect_end(&mut first).await;
    wait_metric(&relay, "codeg_relay_sockets 1").await;
    let _third = connect(&relay, DEVICE_PATH).await;
}

#[tokio::test]
async fn unauthenticated_sockets_are_capped_relay_wide() {
    let mut config = config();
    config.max_preauth = 1;
    let relay = start(config).await;
    let _waiting = connect(&relay, DEVICE_PATH).await;
    assert_eq!(connect_refused(&relay, "/v1/host", &[]).await, 503);
    wait_metric(
        &relay,
        "codeg_relay_rate_limited_total{scope=\"max_preauth\"} 1",
    )
    .await;
}

/// A Host data connection for a waiting Device does not count against its
/// address, and one for nothing is turned away at once without counting.
#[tokio::test]
async fn data_connections_skip_the_per_address_limits() {
    let mut config = config();
    config.tuning.preauth_new_per_minute_per_ip = 3;
    config.tuning.preauth_concurrent_per_ip = 3;
    let relay = start(config).await;
    // Two of the three new sockets this minute: the Host and the Device.
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;

    // Unknown connection ids, as many as one likes: refused 4401 at once.
    for _ in 0..5 {
        let mut stray = open_data(&relay, "AAAAAAAAAAAAAAAAAAAAAA", &open.ticket).await;
        expect_close(&mut stray, close::BAD_CREDENTIAL).await;
    }
    // The real one gets through, and is not counted either.
    let _data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_accepted(&mut device, &open.conn_id).await;
    // So the address still has its third new socket of the minute …
    let _third = connect(&relay, DEVICE_PATH).await;
    // … and then none.
    assert_eq!(connect_refused(&relay, DEVICE_PATH, &[]).await, 429);
}

#[tokio::test]
async fn zero_per_host_limits_mean_no_limit() {
    let mut config = config();
    config.max_devices = 0;
    config.max_conns = 0;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    match &host.ready {
        RelayToHost::Ready { limits, .. } => {
            assert_eq!(limits.devices, u32::MAX);
            assert_eq!(limits.conns, u32::MAX);
            assert_eq!(limits.bps, 0);
        }
        other => panic!("expected ready, got {other:?}"),
    }
    // Devices can pair and connect: 0 is not "none allowed".
    let (_device, _data, _conn_id) = splice_pairing(&relay, &mut host).await;
    let (_device2, _data2, _conn_id2) = splice_pairing(&relay, &mut host).await;
}

/// A Host data connection is handed to its Device's task for the splice;
/// its place among the open sockets goes with it and comes back only when
/// the splice ends.
#[tokio::test]
async fn spliced_data_connections_keep_their_socket_place() {
    let mut config = config();
    config.max_sockets = 3;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    // The Host's control connection, the Device and the data connection.
    wait_metric(&relay, "codeg_relay_sockets 3").await;
    // Long after the data connection's own task handed it over.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let gauge = relay.relay().render_metrics();
    assert!(gauge.lines().any(|line| line == "codeg_relay_sockets 3"), "{gauge}");
    assert_eq!(connect_refused(&relay, DEVICE_PATH, &[]).await, 503);

    // The splice ends: both of its places come back.
    close_client(&mut device, 1000).await;
    expect_end(&mut data).await;
    wait_metric(&relay, "codeg_relay_sockets 1").await;
    let _next = connect(&relay, DEVICE_PATH).await;
}
