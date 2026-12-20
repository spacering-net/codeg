use std::time::Duration;

use codeg_push::{Rate, Target};
use serde_json::json;

use crate::common::{harness, harness_with, loose_tuning, APNS_TOKEN_HEX, FID};

#[tokio::test]
async fn register_seals_apns_and_fcm_tokens() {
    let h = harness().await;
    let keys = h.gateway.gateway().handle_keys();

    let handle = h
        .register(json!({"platform": "apns", "env": "production", "token": APNS_TOKEN_HEX}))
        .await;
    assert!(handle.starts_with("h1."));
    let opened = keys.open(&handle).unwrap();
    assert_eq!(opened.target, Target::ApnsProduction);
    assert_eq!(opened.token.len(), 32);

    // Upper-case hex is the same token.
    let upper = h
        .register(json!({
            "platform": "apns",
            "env": "sandbox",
            "token": APNS_TOKEN_HEX.to_uppercase(),
        }))
        .await;
    let opened_upper = keys.open(&upper).unwrap();
    assert_eq!(opened_upper.target, Target::ApnsSandbox);
    assert_eq!(opened_upper.token, opened.token);

    let fcm = h.register(json!({"platform": "fcm", "token": FID})).await;
    let opened = keys.open(&fcm).unwrap();
    assert_eq!(opened.target, Target::Fcm);
    assert_eq!(opened.token, FID.as_bytes());
}

#[tokio::test]
async fn register_refuses_bad_tokens_and_requests() {
    let h = harness().await;
    for (body, error) in [
        (
            json!({"platform": "apns", "env": "production", "token": "c0ffee"}),
            "bad_token",
        ),
        (
            json!({"platform": "apns", "env": "production", "token": "not hex!"}),
            "bad_token",
        ),
        (json!({"platform": "fcm", "token": ""}), "bad_token"),
        (
            json!({"platform": "fcm", "token": "x".repeat(513)}),
            "bad_token",
        ),
        (
            json!({"platform": "apns", "token": APNS_TOKEN_HEX}),
            "bad_request",
        ),
        (json!({"platform": "webpush", "token": "x"}), "bad_request"),
        (json!({"token": "x"}), "bad_request"),
    ] {
        let answer = h.post("/v1/register", &body).await;
        assert_eq!(answer.status, 400, "{body}");
        assert_eq!(answer.body, json!({"error": error}), "{body}");
    }
    let answer = h.post_raw("/v1/register", "{".to_owned(), &[]).await;
    assert_eq!(answer.status, 400);
    let answer = h.post_raw("/v1/register", "x".repeat(5000), &[]).await;
    assert_eq!(answer.status, 413);
    assert_eq!(answer.body, json!({"error": "too_large"}));
}

#[tokio::test]
async fn register_is_limited_per_client_address() {
    let tuning = codeg_push::Tuning {
        register_per_ip: Rate::new(2, Duration::from_secs(60)),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |config| config.trust_proxy = true).await;
    let body = json!({"platform": "fcm", "token": FID}).to_string();
    let from = |ip: &'static str| [("x-forwarded-for", ip)];
    for _ in 0..2 {
        let answer = h
            .post_raw("/v1/register", body.clone(), &from("198.51.100.1"))
            .await;
        assert_eq!(answer.status, 200);
    }
    let answer = h
        .post_raw("/v1/register", body.clone(), &from("198.51.100.1"))
        .await;
    assert_eq!(answer.status, 429);
    assert_eq!(answer.retry_after.as_deref(), Some("60"));
    assert_eq!(answer.body, json!({"error": "rate_limited"}));
    // Another address (through the proxy) has its own bucket; the same /64
    // of IPv6 shares one.
    let answer = h
        .post_raw("/v1/register", body.clone(), &from("198.51.100.2"))
        .await;
    assert_eq!(answer.status, 200);
    for (ip, status) in [
        ("2001:db8:0:1::1", 200),
        ("2001:db8:0:1::2", 200),
        ("2001:db8:0:1:ffff::3", 429),
    ] {
        let answer = h.post_raw("/v1/register", body.clone(), &from(ip)).await;
        assert_eq!(answer.status, status, "{ip}");
    }
    assert!(h
        .metrics()
        .await
        .contains("push_rate_limited_total{scope=\"register_ip\"} 2\n"));
}

#[tokio::test]
async fn forwarded_for_is_ignored_without_trust_proxy() {
    let tuning = codeg_push::Tuning {
        register_per_ip: Rate::new(1, Duration::from_secs(60)),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let body = json!({"platform": "fcm", "token": FID}).to_string();
    let answer = h
        .post_raw(
            "/v1/register",
            body.clone(),
            &[("x-forwarded-for", "192.0.2.1")],
        )
        .await;
    assert_eq!(answer.status, 200);
    // Same socket peer: limited, whatever the header claims.
    let answer = h
        .post_raw("/v1/register", body, &[("x-forwarded-for", "192.0.2.2")])
        .await;
    assert_eq!(answer.status, 429);
}
