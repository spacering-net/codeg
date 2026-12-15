//! Shutdown drain (protocol §7).

use std::time::{Duration, Instant};

use codeg_relay_proto::{close, PairingSecret, RelayToHost};

use crate::common::*;

#[tokio::test]
async fn drain_keeps_spliced_connections_for_the_grace_period() {
    let mut config = config();
    config.tuning.drain_grace = Duration::from_millis(1500);
    let mut relay = start(config).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;

    let started = Instant::now();
    relay.begin_shutdown();
    match recv_relay(&mut host.ws).await {
        RelayToHost::Drain { grace_ms } => assert_eq!(grace_ms, 1500),
        other => panic!("expected drain, got {other:?}"),
    }

    // New Device connections and Host logins are refused …
    let mut late = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut late, close::DRAINING).await;
    let mut fresh = connect(&relay, "/v1/host").await;
    expect_error(&mut fresh, "draining", close::DRAINING).await;

    // … spliced ones keep working …
    send_binary(&mut device, vec![5; 100]).await;
    assert_eq!(recv_binary(&mut data).await, [5; 100]);

    // … until the grace period is over.
    expect_close(&mut device, close::DRAINING).await;
    expect_close(&mut data, close::DRAINING).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1200),
        "{:?}",
        started.elapsed()
    );
    expect_error(&mut host.ws, "draining", close::DRAINING).await;
    tokio::time::timeout(Duration::from_secs(15), relay.shutdown())
        .await
        .expect("relay stops")
        .expect("clean stop");
}

#[tokio::test]
async fn drain_without_connections_stops_at_once() {
    let mut config = config();
    config.tuning.drain_grace = Duration::from_secs(30);
    let mut relay = start(config).await;
    let mut host = login(&relay).await;
    let started = Instant::now();
    relay.begin_shutdown();
    match recv_relay(&mut host.ws).await {
        RelayToHost::Drain { grace_ms } => assert_eq!(grace_ms, 30_000),
        other => panic!("expected drain, got {other:?}"),
    }
    expect_error(&mut host.ws, "draining", close::DRAINING).await;
    tokio::time::timeout(Duration::from_secs(10), relay.shutdown())
        .await
        .expect("relay stops")
        .expect("clean stop");
    assert!(started.elapsed() < Duration::from_secs(10));
}
