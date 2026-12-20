//! `/healthz`, `/status` and `/metrics`.

use serde_json::Value;

use crate::common::{harness, Reply};

#[tokio::test]
async fn healthz_answers_and_metrics_are_not_public() {
    let h = harness().await;
    let health = h
        .client
        .get(h.gateway.url("/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status().as_u16(), 200);
    assert_eq!(health.headers().get("cache-control").unwrap(), "no-store");
    let public = h
        .client
        .get(h.gateway.url("/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(public.status().as_u16(), 404);
    let metrics = h.metrics().await;
    assert!(metrics.contains("# TYPE push_send_total counter"));
    assert!(metrics.contains("push_inflight 0\n"));
    assert!(metrics.contains(&format!(
        "push_build_info{{version=\"{}\"}} 1",
        codeg_push::VERSION
    )));
    // GET on the send endpoint is not a send.
    let get = h
        .client
        .get(h.gateway.url("/v1/send"))
        .send()
        .await
        .unwrap();
    assert_eq!(get.status().as_u16(), 405);
}

async fn status(h: &crate::common::Harness) -> (u16, Value) {
    let response = h.client.get(h.gateway.url("/status")).send().await.unwrap();
    let code = response.status().as_u16();
    (code, response.json().await.unwrap())
}

#[tokio::test]
async fn status_follows_what_apns_says_about_our_token() {
    let h = harness().await;
    let (code, report) = status(&h).await;
    assert_eq!(code, 200);
    assert_eq!(report["status"], "ok");
    assert_eq!(report["version"], codeg_push::VERSION);
    assert_eq!(report["apns"]["configured"], true);
    assert_eq!(report["apns"]["auth"], "unknown");
    assert_eq!(report["fcm"]["auth"], "unknown");

    let handle = h.apns_handle().await;
    assert_eq!(h.send(&handle).await.status, 201);
    let (code, report) = status(&h).await;
    assert_eq!(code, 200);
    assert_eq!(report["apns"]["auth"], "ok");

    // A refused provider token after a success in the window: the last
    // word is a failure, but not every recent attempt failed.
    h.apns.script.push(Reply::with(403, "InvalidProviderToken"));
    assert_eq!(h.send(&handle).await.status, 502);
    let (code, report) = status(&h).await;
    assert_eq!(code, 200);
    assert_eq!(report["apns"]["auth"], "failed");
    assert_eq!(report["apns"]["failing"], false);
    assert_eq!(report["apns"]["lastError"], "InvalidProviderToken");
}

#[tokio::test]
async fn status_is_503_when_every_recent_check_failed() {
    let h = harness().await;
    let handle = h.apns_handle().await;
    h.apns.script.push(Reply::with(403, "InvalidProviderToken"));
    assert_eq!(h.send(&handle).await.status, 502);
    let (code, report) = status(&h).await;
    assert_eq!(code, 503);
    assert_eq!(report["status"], "failing");
    assert_eq!(report["apns"]["failing"], true);
    // A token problem of the phone says nothing against our credentials.
    h.apns.script.push(Reply::with(400, "BadDeviceToken"));
    assert_eq!(h.send(&handle).await.status, 502);
    let (code, _) = status(&h).await;
    assert_eq!(code, 200);
}
