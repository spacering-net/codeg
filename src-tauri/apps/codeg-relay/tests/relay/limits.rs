//! Pre-auth limits per client IP and `--trust-proxy`.

use std::time::Duration;

use codeg_relay_proto::close;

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
    let mut fourth = connect(&relay, "/v1/host").await;
    expect_close(&mut fourth, close::RATE_LIMITED).await;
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
    let mut third = connect(&relay, DEVICE_PATH).await;
    expect_close(&mut third, close::RATE_LIMITED).await;

    // Closing one frees its slot.
    close_client(&mut first, 1000).await;
    expect_end(&mut first).await;
    let mut admitted = false;
    for _ in 0..50 {
        let mut next = connect(&relay, DEVICE_PATH).await;
        // An admitted socket is closed only by the first-frame timeout,
        // which is far away; a refused one is closed at once.
        let refused = tokio::time::timeout(Duration::from_millis(200), recv_close(&mut next)).await;
        if refused.is_err() {
            admitted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(admitted, "a freed slot was never reused");
}

#[tokio::test]
async fn authenticated_hosts_do_not_hold_preauth_slots() {
    let mut config = config();
    config.tuning.preauth_concurrent_per_ip = 1;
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
    let mut c = connect_with_headers(&relay, DEVICE_PATH, &via("9.9.9.9")).await;
    expect_close(&mut c, close::RATE_LIMITED).await;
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
    let mut c = connect_with_headers(&relay, DEVICE_PATH, &[("x-forwarded-for", "3.3.3.3")]).await;
    expect_close(&mut c, close::RATE_LIMITED).await;
}
