use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::signature::RSA_PKCS1_2048_8192_SHA256;
use serde_json::{json, Value};

use crate::common::{
    ciphertext, harness, harness_with, loose_tuning, rs256_public, verify_jwt, Harness, Reply, FID,
    PROJECT,
};

/// `grant_type` and `assertion` of a token request.
fn form(body: &[u8]) -> (String, String) {
    let text = std::str::from_utf8(body).unwrap();
    let mut grant = String::new();
    let mut assertion = String::new();
    for pair in text.split('&') {
        let (name, value) = pair.split_once('=').unwrap();
        let value = value.replace("%3A", ":").replace("%3a", ":");
        match name {
            "grant_type" => grant = value,
            "assertion" => assertion = value,
            _ => {}
        }
    }
    (grant, assertion)
}

#[tokio::test]
async fn fcm_gets_a_data_message_to_the_fid() {
    let h = harness().await;
    let handle = h.fcm_handle().await;
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 201, "{answer:?}");
    assert_eq!(answer.body, json!({}));

    let sends = h.google.fcm.seen();
    assert_eq!(sends.len(), 1);
    assert_eq!(
        sends[0].path,
        format!("/v1/projects/{PROJECT}/messages:send")
    );
    assert_eq!(sends[0].bearer(), "tok-1");
    let body = sends[0].json();
    assert_eq!(
        body,
        json!({"message": {
            "fid": FID,
            "data": {"e": STANDARD.encode(ciphertext()), "t": "tOpIc_1"},
            "android": {"priority": "HIGH", "ttl": "3600s"},
        }})
    );
    // Data only, no collapse key, never the deprecated `token`.
    let message = &body["message"];
    assert_eq!(message.get("notification"), None);
    assert_eq!(message.get("token"), None);
    assert_eq!(message["android"].get("collapse_key"), None);

    // The access token came from an RS256 assertion of the service account.
    let tokens = h.google.oauth.seen();
    assert_eq!(tokens.len(), 1);
    let (grant, assertion) = form(&tokens[0].body);
    assert_eq!(grant, "urn:ietf:params:oauth:grant-type:jwt-bearer");
    let (header, claims) = verify_jwt(&assertion, &RSA_PKCS1_2048_8192_SHA256, &rs256_public());
    assert_eq!(header["alg"], "RS256");
    assert_eq!(header["kid"], "test-key-id");
    assert_eq!(
        claims["iss"],
        format!("sender@{PROJECT}.iam.gserviceaccount.com")
    );
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/firebase.messaging"
    );
    assert_eq!(claims["aud"], h.google.oauth_url());
    let (iat, exp) = (
        claims["iat"].as_u64().unwrap(),
        claims["exp"].as_u64().unwrap(),
    );
    assert_eq!(exp - iat, 3600);
}

#[tokio::test]
async fn normal_priority_without_a_topic() {
    let h = harness().await;
    let handle = h.fcm_handle().await;
    let answer = h
        .post("/v1/send", &Harness::send_body(&handle, false, None))
        .await;
    assert_eq!(answer.status, 201);
    let body = h.google.fcm.seen()[0].json();
    assert_eq!(body["message"]["android"]["priority"], "NORMAL");
    assert_eq!(body["message"]["data"].get("t"), None);
}

#[tokio::test]
async fn the_fcm_mapping_table() {
    let h = harness().await;
    let handle = h.fcm_handle().await;
    for (reply, status, error, outcome) in [
        (Reply::ok(), 201, None, "delivered"),
        (Reply::with(404, "UNREGISTERED"), 410, Some("gone"), "gone"),
        (
            Reply::with(404, "NOT_FOUND"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(429, "QUOTA_EXCEEDED"),
            429,
            Some("rate_limited"),
            "upstream_throttled",
        ),
        (
            Reply::with(403, "SENDER_ID_MISMATCH"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(403, "THIRD_PARTY_AUTH_ERROR"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(400, "INVALID_ARGUMENT"),
            502,
            Some("upstream_config"),
            "upstream_config",
        ),
        (
            Reply::with(500, "INTERNAL"),
            502,
            Some("upstream"),
            "upstream_error",
        ),
        (
            Reply::with(503, "UNAVAILABLE"),
            503,
            Some("unavailable"),
            "upstream_error",
        ),
    ] {
        h.google.fcm.push(reply);
        let answer = h.send(&handle).await;
        assert_eq!(answer.status, status, "{reply:?}");
        match error {
            Some(error) => assert_eq!(answer.body, json!({"error": error}), "{reply:?}"),
            None => assert_eq!(answer.body, json!({})),
        }
        assert!(
            h.metrics().await.contains(&format!(
                "push_send_total{{platform=\"fcm\",outcome=\"{outcome}\"}}"
            )),
            "{reply:?}"
        );
    }
    assert_eq!(h.google.fcm.seen().len(), 9);
    // One access token served them all.
    assert_eq!(h.google.oauth.seen().len(), 1);
}

#[tokio::test]
async fn quota_exceeded_passes_retry_after_on() {
    let h = harness().await;
    let handle = h.fcm_handle().await;
    h.google.fcm.push(Reply {
        status: 429,
        code: Some("QUOTA_EXCEEDED"),
        retry_after: Some(42),
    });
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 429);
    assert_eq!(answer.retry_after.as_deref(), Some("42"));
}

#[tokio::test]
async fn a_refused_access_token_is_replaced_once() {
    let h = harness().await;
    let handle = h.fcm_handle().await;
    h.google.fcm.push(Reply::with(401, "UNAUTHENTICATED"));
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 201);
    let sends = h.google.fcm.seen();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].bearer(), "tok-1");
    assert_eq!(sends[1].bearer(), "tok-2");

    h.google.fcm.push(Reply::with(401, "UNAUTHENTICATED"));
    h.google.fcm.push(Reply::with(401, "UNAUTHENTICATED"));
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 502);
    assert_eq!(answer.body, json!({"error": "upstream_config"}));
    assert_eq!(h.google.fcm.seen().len(), 4);
    assert_eq!(h.google.oauth.seen().len(), 3);
}

#[tokio::test]
async fn access_tokens_are_reused_until_they_are_due() {
    let tuning = codeg_push::Tuning {
        fcm_token_lifetime: Duration::from_millis(400),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let handle = h.fcm_handle().await;
    h.send(&handle).await;
    h.send(&handle).await;
    assert_eq!(h.google.oauth.seen().len(), 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.send(&handle).await;
    assert_eq!(h.google.oauth.seen().len(), 2);
    let bearers: Vec<String> = h
        .google
        .fcm
        .seen()
        .iter()
        .map(|seen| seen.bearer())
        .collect();
    assert_eq!(bearers, ["tok-1", "tok-1", "tok-2"]);
}

#[tokio::test]
async fn a_refused_service_account_is_unavailable_and_alerts() {
    let tuning = codeg_push::Tuning {
        oauth_failure_backoff: Duration::from_secs(60),
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let handle = h.fcm_handle().await;
    h.google.oauth.push(Reply::status(400));
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 503);
    assert_eq!(answer.body, json!({"error": "unavailable"}));
    // Within the backoff the gateway does not ask Google again.
    let answer = h.send(&handle).await;
    assert_eq!(answer.status, 503);
    assert_eq!(h.google.oauth.seen().len(), 1);
    assert!(h.google.fcm.seen().is_empty());

    let metrics = h.metrics().await;
    assert!(metrics.contains("push_send_total{platform=\"fcm\",outcome=\"upstream_config\"} 2\n"));
    assert!(
        metrics.contains("push_credential_refresh_total{platform=\"fcm\",outcome=\"error\"} 1\n")
    );

    let status = h.client.get(h.gateway.url("/status")).send().await.unwrap();
    assert_eq!(status.status().as_u16(), 503);
    let report: Value = status.json().await.unwrap();
    assert_eq!(report["status"], "failing");
    assert_eq!(report["fcm"]["failing"], true);
    assert_eq!(report["fcm"]["lastError"], "oauth_refused");
}

#[tokio::test]
async fn the_access_token_is_fetched_at_start() {
    let tuning = codeg_push::Tuning {
        fcm_prefetch: true,
        ..loose_tuning()
    };
    let h = harness_with(tuning, |_| {}).await;
    let mut auth = Value::Null;
    for _ in 0..100 {
        let report: Value = h
            .client
            .get(h.gateway.url("/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        auth = report["fcm"]["auth"].clone();
        if auth == "ok" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(auth, "ok");
    assert_eq!(h.google.oauth.seen().len(), 1);
    // The first push uses it.
    let handle = h.fcm_handle().await;
    assert_eq!(h.send(&handle).await.status, 201);
    assert_eq!(h.google.oauth.seen().len(), 1);
}
