//! What the gateway refuses before any upstream sees the request.

use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use codeg_push::{HandleKeys, Rate, Target};
use serde_json::json;

use crate::common::{ciphertext, harness, harness_with, loose_tuning, Harness};

#[tokio::test]
async fn handles_that_do_not_open_are_gone() {
    let h = harness().await;
    let good = h.apns_handle().await;
    let mut tampered = good.clone().into_bytes();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    let foreign = HandleKeys::generate().seal(Target::Fcm, b"fid", 1);
    for handle in [
        "h1.AAAA".to_owned(),
        "not-a-handle".to_owned(),
        tampered,
        foreign,
        format!("h1.{}", "A".repeat(1100)),
    ] {
        let answer = h.send(&handle).await;
        assert_eq!(answer.status, 410, "{handle}");
        assert_eq!(answer.body, json!({"error": "handle_invalid"}));
    }
    assert!(h.apns.script.seen().is_empty());
    assert!(h
        .metrics()
        .await
        .contains("push_send_total{platform=\"unknown\",outcome=\"handle_invalid\"} 5\n"));
}

#[tokio::test]
async fn handles_of_a_removed_key_are_gone_after_rotation() {
    // Node keys before the rotation: kid 1 only.
    let old_keys = HandleKeys::generate();
    let old_handle = old_keys.seal(Target::ApnsProduction, &[7u8; 32], 1);

    // Rotated (kid 2 current, kid 1 kept): old handles still deliver.
    let mut rotated = old_keys.clone();
    rotated.rotate().unwrap();
    let rotated_json = rotated.to_json();
    let h = harness_with(loose_tuning(), |config| {
        config.handle_keys = HandleKeys::parse(rotated_json.as_bytes()).unwrap();
    })
    .await;
    assert_eq!(h.send(&old_handle).await.status, 201);
    let new_handle = h.apns_handle().await;

    // Sixty days later kid 1 is removed: old handles answer 410, new ones
    // still deliver.
    let mut file: serde_json::Value = serde_json::from_str(&rotated_json).unwrap();
    file["keys"].as_object_mut().unwrap().remove("1");
    let retired = HandleKeys::parse(file.to_string().as_bytes()).unwrap();
    let h2 = harness_with(loose_tuning(), |config| config.handle_keys = retired).await;
    let answer = h2.send(&old_handle).await;
    assert_eq!(answer.status, 410);
    assert_eq!(answer.body, json!({"error": "handle_invalid"}));
    assert_eq!(h2.send(&new_handle).await.status, 201);
}

#[tokio::test]
async fn malformed_sends_are_refused() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    let mut bad_header = ciphertext();
    bad_header[20] = 64;
    let mut cases = vec![
        (json!({"handle": handle, "ttl": 60}), 400, "bad_request"),
        (
            json!({"body": URL_SAFE_NO_PAD.encode(ciphertext()), "ttl": 60}),
            400,
            "bad_request",
        ),
        (
            json!({"handle": handle, "body": URL_SAFE_NO_PAD.encode([4u8; 86]), "ttl": 60}),
            400,
            "bad_request",
        ),
        (
            json!({"handle": handle, "body": URL_SAFE_NO_PAD.encode(&bad_header), "ttl": 60}),
            400,
            "bad_request",
        ),
        (
            json!({"handle": handle, "body": "***", "ttl": 60}),
            400,
            "bad_request",
        ),
    ];
    for (field, value) in [
        ("ttl", json!(86_401)),
        ("ttl", json!(-1)),
        ("topic", json!("x".repeat(33))),
        ("topic", json!("a/b")),
        ("urgent", json!("yes")),
    ] {
        let mut body = Harness::send_body(&handle, true, None);
        body[field] = value;
        cases.push((body, 400, "bad_request"));
    }
    let mut big = vec![0u8; 2049];
    big[..ciphertext().len().min(22)].copy_from_slice(&ciphertext()[..22]);
    cases.push((
        json!({"handle": handle, "body": URL_SAFE_NO_PAD.encode(&big), "ttl": 60}),
        413,
        "too_large",
    ));
    for (body, status, error) in cases {
        let answer = h.post("/v1/send", &body).await;
        assert_eq!(answer.status, status, "{body}");
        assert_eq!(answer.body, json!({"error": error}), "{body}");
    }
    // A request body over 4 KiB.
    let answer = h.post_raw("/v1/send", "x".repeat(4097), &[]).await;
    assert_eq!(answer.status, 413);
    assert!(h.apns.script.seen().is_empty());
}

#[tokio::test]
async fn sends_are_limited_per_handle() {
    let tuning = codeg_push::Tuning {
        send_per_handle: Rate::new(2, Duration::from_secs(2)),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let first = h.apns_handle().await;
    let second = h.apns_handle().await;
    assert_eq!(h.send(&first).await.status, 201);
    assert_eq!(h.send(&first).await.status, 201);
    let answer = h.send(&first).await;
    assert_eq!(answer.status, 429);
    assert_eq!(answer.retry_after.as_deref(), Some("2"));
    assert_eq!(answer.body, json!({"error": "rate_limited"}));
    // Another handle (even of the same phone) has its own bucket.
    assert_eq!(h.send(&second).await.status, 201);
    assert_eq!(h.apns.script.seen().len(), 3);
    assert!(h
        .metrics()
        .await
        .contains("push_rate_limited_total{scope=\"send_handle\"} 1\n"));
}

#[tokio::test]
async fn sends_are_limited_per_client_address() {
    let tuning = codeg_push::Tuning {
        send_per_ip: Rate::new(1, Duration::from_secs(1)),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let handle = h.apns_handle().await;
    assert_eq!(h.send(&handle).await.status, 201);
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 429);
    assert_eq!(answer.retry_after.as_deref(), Some("1"));
    assert!(h
        .metrics()
        .await
        .contains("push_rate_limited_total{scope=\"send_ip\"} 1\n"));
}

#[tokio::test]
async fn too_many_upstream_requests_at_once_is_busy() {
    let tuning = codeg_push::Tuning {
        max_inflight: 0,
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let handle = h.apns_handle().await;
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 503);
    assert_eq!(answer.retry_after.as_deref(), Some("1"));
    assert!(h.apns.script.seen().is_empty());
    let metrics = h.metrics().await;
    assert!(metrics.contains("push_rate_limited_total{scope=\"inflight\"} 1\n"));
    assert!(metrics.contains("push_inflight_max 0\n"));
}
