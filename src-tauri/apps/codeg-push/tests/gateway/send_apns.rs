use std::time::Duration;

use axum::http::Version;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::signature::ECDSA_P256_SHA256_FIXED;
use serde_json::json;

use crate::common::{
    ciphertext, es256_public, harness, harness_with, loose_tuning, verify_jwt, Harness, Reply,
    APNS_TOKEN_HEX, KEY_ID, TEAM_ID,
};

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::test]
async fn apns_gets_the_documented_request() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 201, "{answer:?}");
    assert_eq!(answer.body, json!({}));

    let seen = h.apns.script.seen();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.version, Version::HTTP_2);
    assert_eq!(request.path, format!("/3/device/{APNS_TOKEN_HEX}"));
    assert_eq!(request.header("apns-push-type").as_deref(), Some("alert"));
    assert_eq!(
        request.header("apns-topic").as_deref(),
        Some("app.codeg.ios")
    );
    assert_eq!(request.header("apns-priority").as_deref(), Some("10"));
    assert_eq!(
        request.header("apns-collapse-id").as_deref(),
        Some("tOpIc_1")
    );
    let expiration: u64 = request.header("apns-expiration").unwrap().parse().unwrap();
    assert!(expiration.abs_diff(unix_now() + 3600) < 60, "{expiration}");
    assert_eq!(
        request.json(),
        json!({
            "aps": {
                "alert": {"title-loc-key": "PUSH_TITLE", "loc-key": "PUSH_FALLBACK"},
                "mutable-content": 1,
                "sound": "default",
            },
            "e": STANDARD.encode(ciphertext()),
        })
    );

    // ES256 provider token, verifiable with the .p8 key's public half.
    let (header, claims) = verify_jwt(
        &request.bearer(),
        &ECDSA_P256_SHA256_FIXED,
        &es256_public(&h.p8),
    );
    assert_eq!(header, json!({"alg": "ES256", "kid": KEY_ID}));
    assert_eq!(claims["iss"], TEAM_ID);
    assert!(claims["iat"].as_u64().unwrap().abs_diff(unix_now()) < 60);
}

#[tokio::test]
async fn normal_priority_and_no_collapse_id_without_a_topic() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    let answer = h
        .post("/v1/send", &Harness::send_body(&handle, false, None))
        .await;
    assert_eq!(answer.status, 201);
    let seen = h.apns.script.seen();
    assert_eq!(seen[0].header("apns-priority").as_deref(), Some("5"));
    assert_eq!(seen[0].header("apns-collapse-id"), None);
}

#[tokio::test]
async fn the_apns_mapping_table() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    for (reply, status, error, outcome) in [
        (Reply::ok(), 201, None, "delivered"),
        (Reply::with(410, "Unregistered"), 410, Some("gone"), "gone"),
        (Reply::with(410, "ExpiredToken"), 410, Some("gone"), "gone"),
        (
            Reply::with(429, "TooManyRequests"),
            429,
            Some("rate_limited"),
            "upstream_throttled",
        ),
        (
            Reply::with(403, "InvalidProviderToken"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(400, "BadDeviceToken"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(400, "DeviceTokenNotForTopic"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(400, "BadTopic"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(400, "TopicDisallowed"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(413, "PayloadTooLarge"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(500, "InternalServerError"),
            502,
            Some("upstream"),
            "upstream_error",
        ),
        (
            Reply::with(503, "ServiceUnavailable"),
            503,
            Some("unavailable"),
            "upstream_error",
        ),
    ] {
        h.apns.script.push(reply);
        let answer = h.send(&handle).await;
        assert_eq!(answer.status, status, "{reply:?}");
        match error {
            Some(error) => assert_eq!(answer.body, json!({"error": error}), "{reply:?}"),
            None => assert_eq!(answer.body, json!({})),
        }
        // Everything but 201 and 410 says when to try again.
        assert_eq!(
            answer.retry_after.is_some(),
            !matches!(status, 201 | 410),
            "{reply:?}"
        );
        let metrics = h.metrics().await;
        assert!(
            metrics.contains(&format!(
                "push_send_total{{platform=\"apns\",outcome=\"{outcome}\"}}"
            )),
            "{reply:?}"
        );
    }
    // One request per send: none of these is retried by the gateway.
    assert_eq!(h.apns.script.seen().len(), 12);
    let metrics = h.metrics().await;
    assert!(metrics.contains("push_send_total{platform=\"apns\",outcome=\"upstream_config\"} 6\n"));
    assert!(metrics.contains("push_upstream_seconds_count{platform=\"apns\"} 12\n"));
}

#[tokio::test]
async fn upstream_retry_after_is_passed_on() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    h.apns.script.push(Reply {
        status: 429,
        code: Some("TooManyRequests"),
        retry_after: Some(17),
    });
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 429);
    assert_eq!(answer.retry_after.as_deref(), Some("17"));
}

#[tokio::test]
async fn an_expired_provider_token_is_replaced_once() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    h.apns.script.push(Reply::with(403, "ExpiredProviderToken"));
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 201);
    let seen = h.apns.script.seen();
    assert_eq!(seen.len(), 2);
    assert_ne!(
        seen[0].bearer(),
        seen[1].bearer(),
        "a new token for the retry"
    );

    // Refused again: our configuration, not the phone's token.
    h.apns.script.push(Reply::with(403, "ExpiredProviderToken"));
    h.apns.script.push(Reply::with(403, "ExpiredProviderToken"));
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 502);
    assert_eq!(answer.body, json!({"error": "upstream_config"}));
    assert_eq!(h.apns.script.seen().len(), 4);
}

#[tokio::test]
async fn provider_tokens_are_reused_until_they_are_due() {
    let tuning = codeg_push::Tuning {
        apns_token_refresh: Duration::from_millis(400),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let handle = h.apns_handle().await;
    h.send(&handle).await;
    h.send(&handle).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.send(&handle).await;
    let tokens: Vec<String> = h
        .apns
        .script
        .seen()
        .iter()
        .map(|seen| seen.bearer())
        .collect();
    assert_eq!(tokens[0], tokens[1]);
    assert_ne!(tokens[1], tokens[2]);
    assert!(h
        .metrics()
        .await
        .contains("push_credential_refresh_total{platform=\"apns\",outcome=\"ok\"} 2\n"));
}

#[tokio::test]
async fn unreachable_apns_is_a_bad_gateway() {
    let tuning = codeg_push::Tuning {
        upstream_timeout: Duration::from_secs(2),
        ..loose_tuning()
    };
    // A port nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let h = harness_with(tuning, |config| config.apns_url = Some(url)).await;
    let handle = h.apns_handle().await;
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 502);
    assert_eq!(answer.body, json!({"error": "upstream"}));
    assert!(answer.retry_after.is_some());
}

#[tokio::test]
async fn apns_not_configured_is_unavailable() {
    let h = harness_with(loose_tuning(), |config| config.apns = None).await;
    let handle = h.apns_handle().await;
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 503);
    assert_eq!(answer.body, json!({"error": "unavailable"}));
    assert!(h
        .metrics()
        .await
        .contains("push_send_total{platform=\"apns\",outcome=\"upstream_config\"} 1\n"));
}
