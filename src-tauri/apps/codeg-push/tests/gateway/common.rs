//! In-process fakes of APNs (HTTP/2) and of FCM with Google's OAuth token
//! endpoint, and a gateway wired to them.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, Version};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use codeg_push::{
    generate_p8, start_local, ApnsCredentials, Config, HandleKeys, LocalGateway, ServiceAccount,
    Tuning,
};
use http_body_util::BodyExt as _;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, KeyPair as _, RsaKeyPair, UnparsedPublicKey, VerificationAlgorithm,
    ECDSA_P256_SHA256_FIXED_SIGNING,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub const TEAM_ID: &str = "9L8S788XMV";
pub const KEY_ID: &str = "TESTKEY123";
pub const PROJECT: &str = "codeg-push-test";
/// A throwaway key made for these tests; it authorizes nothing.
pub const TEST_RSA_PEM: &str = include_str!("../fixtures/test-rsa-key.pem");

/// What a fake upstream answers next.
#[derive(Debug, Clone, Copy)]
pub struct Reply {
    pub status: u16,
    /// APNs `reason`, FCM `errorCode`.
    pub code: Option<&'static str>,
    pub retry_after: Option<u64>,
}

impl Reply {
    pub fn ok() -> Reply {
        Reply::status(200)
    }

    pub fn status(status: u16) -> Reply {
        Reply {
            status,
            code: None,
            retry_after: None,
        }
    }

    pub fn with(status: u16, code: &'static str) -> Reply {
        Reply {
            status,
            code: Some(code),
            retry_after: None,
        }
    }
}

/// One request a fake received.
#[derive(Debug, Clone)]
pub struct Seen {
    pub path: String,
    pub version: Version,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Seen {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    }

    /// The `Authorization: Bearer` credential.
    pub fn bearer(&self) -> String {
        self.header("authorization")
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap()
            .to_owned()
    }
}

#[derive(Default)]
struct Script {
    replies: VecDeque<Reply>,
    seen: Vec<Seen>,
}

/// Replies are taken in order; when none is left the fake answers 200.
#[derive(Clone, Default)]
pub struct Scripted(Arc<Mutex<Script>>);

impl Scripted {
    pub fn push(&self, reply: Reply) {
        self.0.lock().unwrap().replies.push_back(reply);
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.0.lock().unwrap().seen.clone()
    }

    fn take(&self, seen: Seen) -> Reply {
        let mut script = self.0.lock().unwrap();
        script.seen.push(seen);
        script.replies.pop_front().unwrap_or_else(Reply::ok)
    }
}

fn reply_response(reply: Reply, body: Value) -> Response<Body> {
    let mut builder = Response::builder()
        .status(reply.status)
        .header("content-type", "application/json");
    if let Some(secs) = reply.retry_after {
        builder = builder.header("retry-after", secs.to_string());
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

/// APNs over HTTP/2 without TLS (the gateway speaks HTTP/2 only, so h2c by
/// prior knowledge).
pub struct FakeApns {
    pub addr: SocketAddr,
    pub script: Scripted,
    task: JoinHandle<()>,
}

impl Drop for FakeApns {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeApns {
    pub async fn start() -> FakeApns {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let script = Scripted::default();
        let shared = script.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let script = shared.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                        let script = script.clone();
                        async move {
                            let (parts, body) = request.into_parts();
                            let body = body.collect().await.unwrap().to_bytes();
                            let reply = script.take(Seen {
                                path: parts.uri.path().to_owned(),
                                version: parts.version,
                                headers: parts.headers,
                                body,
                            });
                            let body = match reply.code {
                                Some(reason) => json!({"reason": reason}),
                                None => json!({}),
                            };
                            let mut response = reply_response(reply, body);
                            if reply.status == 200 {
                                *response.body_mut() = Body::empty();
                            }
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        FakeApns { addr, script, task }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// FCM's send endpoint and Google's OAuth token endpoint on one HTTP/1.1
/// server.
pub struct FakeGoogle {
    pub addr: SocketAddr,
    /// `POST /v1/projects/<project>/messages:send`.
    pub fcm: Scripted,
    /// `POST /token`.
    pub oauth: Scripted,
    task: JoinHandle<()>,
}

impl Drop for FakeGoogle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeGoogle {
    pub async fn start() -> FakeGoogle {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fcm = Scripted::default();
        let oauth = Scripted::default();
        let (fcm_shared, oauth_shared) = (fcm.clone(), oauth.clone());
        // Access tokens are numbered by the token request that issued them.
        let issued = Arc::new(Mutex::new(0u32));
        let router = axum::Router::new().fallback(move |request: Request<Body>| {
            let (fcm, oauth, issued) = (fcm_shared.clone(), oauth_shared.clone(), issued.clone());
            async move {
                let (parts, body) = request.into_parts();
                if parts.method != Method::POST {
                    return Response::builder()
                        .status(StatusCode::METHOD_NOT_ALLOWED)
                        .body(Body::empty())
                        .unwrap();
                }
                let body = body.collect().await.unwrap().to_bytes();
                let seen = Seen {
                    path: parts.uri.path().to_owned(),
                    version: parts.version,
                    headers: parts.headers,
                    body,
                };
                if seen.path == "/token" {
                    let reply = oauth.take(seen);
                    if reply.status != 200 {
                        return reply_response(reply, json!({"error": "invalid_grant"}));
                    }
                    let mut issued = issued.lock().unwrap();
                    *issued += 1;
                    return reply_response(
                        reply,
                        json!({
                            "access_token": format!("tok-{issued}"),
                            "expires_in": 3599,
                            "token_type": "Bearer",
                        }),
                    );
                }
                if seen.path == format!("/v1/projects/{PROJECT}/messages:send") {
                    let reply = fcm.take(seen);
                    let body = match (reply.status, reply.code) {
                        (200, _) => json!({"name": format!("projects/{PROJECT}/messages/1")}),
                        (status, code) => json!({"error": {
                            "code": status,
                            "status": "ERROR",
                            "details": [{
                                "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                                "errorCode": code.unwrap_or("UNSPECIFIED_ERROR"),
                            }],
                        }}),
                    };
                    return reply_response(reply, body);
                }
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap()
            }
        });
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        FakeGoogle {
            addr,
            fcm,
            oauth,
            task,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn oauth_url(&self) -> String {
        format!("http://{}/token", self.addr)
    }
}

/// The DER inside a PEM `PRIVATE KEY`.
pub fn pem_der(pem: &str) -> Vec<u8> {
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    STANDARD.decode(body).unwrap()
}

pub fn es256_public(p8: &str) -> Vec<u8> {
    EcdsaKeyPair::from_pkcs8(
        &ECDSA_P256_SHA256_FIXED_SIGNING,
        &pem_der(p8),
        &SystemRandom::new(),
    )
    .unwrap()
    .public_key()
    .as_ref()
    .to_vec()
}

pub fn rs256_public() -> Vec<u8> {
    RsaKeyPair::from_pkcs8(&pem_der(TEST_RSA_PEM))
        .unwrap()
        .public()
        .as_ref()
        .to_vec()
}

/// `(header, claims)` of a JWT whose signature verifies with `public_key`.
pub fn verify_jwt(
    token: &str,
    algorithm: &'static dyn VerificationAlgorithm,
    public_key: &[u8],
) -> (Value, Value) {
    let (input, signature) = token.rsplit_once('.').unwrap();
    UnparsedPublicKey::new(algorithm, public_key)
        .verify(
            input.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature).unwrap(),
        )
        .expect("the signature verifies");
    let (header, claims) = input.split_once('.').unwrap();
    (
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap(),
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap(),
    )
}

pub fn service_account_json() -> String {
    json!({
        "type": "service_account",
        "project_id": PROJECT,
        "private_key_id": "test-key-id",
        "private_key": TEST_RSA_PEM,
        "client_email": format!("sender@{PROJECT}.iam.gserviceaccount.com"),
        "token_uri": "https://oauth2.googleapis.com/token",
    })
    .to_string()
}

/// A gateway with both platforms wired to the fakes.
pub struct Harness {
    pub gateway: LocalGateway,
    pub apns: FakeApns,
    pub google: FakeGoogle,
    pub p8: String,
    pub client: reqwest::Client,
}

/// The gateway's own limits switched off, unless a test sets them.
pub fn loose_tuning() -> Tuning {
    let off = codeg_push::Rate::new(0, Duration::from_secs(1));
    Tuning {
        register_per_ip: off,
        send_per_handle: off,
        send_per_ip: off,
        fcm_prefetch: false,
        ..Tuning::default()
    }
}

pub async fn harness_with(tuning: Tuning, configure: impl FnOnce(&mut Config)) -> Harness {
    let apns = FakeApns::start().await;
    let google = FakeGoogle::start().await;
    let p8 = generate_p8();
    let mut config = Config::new(HandleKeys::generate());
    config.apns = Some(ApnsCredentials::new(&p8, KEY_ID, TEAM_ID, "app.codeg.ios").unwrap());
    config.fcm = Some(ServiceAccount::parse(service_account_json().as_bytes()).unwrap());
    config.apns_url = Some(apns.url());
    config.fcm_url = Some(google.url());
    config.oauth_url = Some(google.oauth_url());
    config.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    config.tuning = tuning;
    configure(&mut config);
    let gateway = start_local(config).await.unwrap();
    Harness {
        gateway,
        apns,
        google,
        p8,
        client: reqwest::Client::builder().no_proxy().build().unwrap(),
    }
}

pub async fn harness() -> Harness {
    harness_with(loose_tuning(), |_| {}).await
}

/// A 1100-byte body with a valid aes128gcm header, as a computer sends.
pub fn ciphertext() -> Vec<u8> {
    let mut body = vec![0x5a; 1100];
    body[..16].copy_from_slice(&[9u8; 16]);
    body[16..20].copy_from_slice(&4096u32.to_be_bytes());
    body[20] = 65;
    body[21] = 0x04;
    body
}

pub const APNS_TOKEN_HEX: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";
pub const FID: &str = "fid-cZk3P9-unique-installation";

/// An HTTP answer: status, `Retry-After`, JSON body.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Value,
}

impl Harness {
    pub async fn post(&self, path: &str, body: &Value) -> Answer {
        self.post_raw(path, body.to_string(), &[]).await
    }

    pub async fn post_raw(&self, path: &str, body: String, headers: &[(&str, &str)]) -> Answer {
        let mut request = self.client.post(self.gateway.url(path)).body(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .map(|value| value.to_str().unwrap().to_owned());
        let text = response.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Answer {
            status,
            retry_after,
            body,
        }
    }

    pub async fn register(&self, body: Value) -> String {
        let answer = self.post("/v1/register", &body).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        answer.body["handle"].as_str().unwrap().to_owned()
    }

    pub async fn apns_handle(&self) -> String {
        self.register(json!({"platform": "apns", "env": "production", "token": APNS_TOKEN_HEX}))
            .await
    }

    pub async fn fcm_handle(&self) -> String {
        self.register(json!({"platform": "fcm", "token": FID}))
            .await
    }

    pub fn send_body(handle: &str, urgent: bool, topic: Option<&str>) -> Value {
        let mut body = json!({
            "handle": handle,
            "body": URL_SAFE_NO_PAD.encode(ciphertext()),
            "ttl": 3600,
            "urgent": urgent,
        });
        if let Some(topic) = topic {
            body["topic"] = json!(topic);
        }
        body
    }

    pub async fn send(&self, handle: &str) -> Answer {
        self.post(
            "/v1/send",
            &Harness::send_body(handle, true, Some("tOpIc_1")),
        )
        .await
    }

    pub async fn metrics(&self) -> String {
        let url = self.gateway.metrics_url("/metrics").unwrap();
        self.client
            .get(url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }
}
