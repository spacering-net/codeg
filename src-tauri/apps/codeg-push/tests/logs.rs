//! Logs never carry a token, a handle, ciphertext or a client address
//! (design §3.6).
//!
//! A test binary of its own, with this one test: tracing caches per call
//! site whether anyone listens, and other tests running at the same moment
//! on other threads could leave a call site cached as unheard before the
//! subscriber here exists.

#[allow(dead_code)]
#[path = "gateway/common.rs"]
mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde_json::json;
use tracing_subscriber::EnvFilter;

use crate::common::{ciphertext, harness_with, loose_tuning, Reply, APNS_TOKEN_HEX, FID};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// A current-thread runtime: the gateway's tasks run on this thread, under
// the subscriber set here.
#[tokio::test(flavor = "current_thread")]
async fn logs_carry_no_tokens_handles_ciphertext_or_addresses() {
    let captured = Captured::default();
    let writer = captured.clone();
    // Production logs at `info`; the gateway's own events are checked at
    // every level.
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info,codeg_lib::push_gateway=trace"))
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let h = harness_with(loose_tuning(), |config| config.trust_proxy = true).await;
    let client_ip = "203.0.113.77";
    let from = [("x-forwarded-for", client_ip)];

    let register = |body: serde_json::Value| {
        let h = &h;
        async move {
            let answer = h.post_raw("/v1/register", body.to_string(), &from).await;
            answer.body["handle"].as_str().unwrap().to_owned()
        }
    };
    let apns =
        register(json!({"platform": "apns", "env": "production", "token": APNS_TOKEN_HEX})).await;
    let fcm = register(json!({"platform": "fcm", "token": FID})).await;

    // Every path: delivered, gone, configuration, credential refresh,
    // throttled, upstream error, a handle that does not open.
    h.apns.script.push(Reply::ok());
    h.apns.script.push(Reply::with(410, "Unregistered"));
    h.apns.script.push(Reply::with(400, "BadDeviceToken"));
    h.apns.script.push(Reply::with(403, "ExpiredProviderToken"));
    h.apns.script.push(Reply::with(429, "TooManyRequests"));
    h.apns.script.push(Reply::with(500, "InternalServerError"));
    h.google.fcm.push(Reply::ok());
    h.google.fcm.push(Reply::with(404, "UNREGISTERED"));
    h.google.fcm.push(Reply::with(401, "UNAUTHENTICATED"));
    h.google.fcm.push(Reply::with(403, "SENDER_ID_MISMATCH"));
    let body = crate::common::Harness::send_body(&apns, true, Some("tOpIc_1")).to_string();
    for _ in 0..5 {
        h.post_raw("/v1/send", body.clone(), &from).await;
    }
    let body = crate::common::Harness::send_body(&fcm, true, Some("tOpIc_1")).to_string();
    for _ in 0..3 {
        h.post_raw("/v1/send", body.clone(), &from).await;
    }
    h.post_raw(
        "/v1/send",
        crate::common::Harness::send_body("h1.AAAAAAAA", true, None).to_string(),
        &from,
    )
    .await;
    // And a register with a bad token.
    h.post_raw(
        "/v1/register",
        json!({"platform": "apns", "env": "production", "token": "c0ffee"}).to_string(),
        &from,
    )
    .await;

    // The provider tokens and access tokens the fakes saw.
    let mut secrets: Vec<String> = vec![
        APNS_TOKEN_HEX.to_owned(),
        APNS_TOKEN_HEX.to_uppercase(),
        FID.to_owned(),
        apns.clone(),
        apns[3..].to_owned(),
        fcm.clone(),
        fcm[3..].to_owned(),
        URL_SAFE_NO_PAD.encode(ciphertext())[..40].to_owned(),
        STANDARD.encode(ciphertext())[..40].to_owned(),
        client_ip.to_owned(),
        "c0ffee".to_owned(),
    ];
    secrets.extend(h.apns.script.seen().iter().map(|seen| seen.bearer()));
    secrets.extend(h.google.fcm.seen().iter().map(|seen| seen.bearer()));

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    // The capture works: every module's events are there.
    for expected in [
        "codeg_lib::push_gateway::http: register",
        "codeg_lib::push_gateway::http: send",
        "outcome=\"delivered\"",
        "outcome=\"handle_invalid\"",
        "codeg_lib::push_gateway::apns: APNs refused the request",
        "reason=\"BadDeviceToken\"",
        "codeg_lib::push_gateway::apns: APNs says the provider token expired",
        "codeg_lib::push_gateway::fcm: FCM refused the access token",
        "reason=\"SENDER_ID_MISMATCH\"",
    ] {
        assert!(text.contains(expected), "{expected} missing from:\n{text}");
    }
    for secret in &secrets {
        assert!(
            !text.contains(secret.as_str()),
            "{secret} leaked into:\n{text}"
        );
    }
}
