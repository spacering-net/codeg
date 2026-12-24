//! The proxy end to end: a WebView stand-in (reqwest, tokio-tungstenite)
//! talking to a listener that forwards to a fake computer (axum).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap as AxumHeaders;
use axum::response::IntoResponse;
use axum::routing::{any, get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::oneshot;

use super::*;

const TOKEN: &str = "cdt_phone";
const HOST_ID: &str = "0123456789abcdef";
const LAUNCHER: &str = "tauri://localhost/";

/// Everything an app can offer.
const ALL_FEATURES: &[&str] = &[
    "reconnect",
    "open-external",
    "share-file",
    "save-file",
    "haptics",
    "theme",
    "insets",
    "push",
    "microphone",
    "keep-awake",
];

/// A file the app was handed, as it was when the app got it.
#[derive(Debug)]
struct Handed {
    action: FileAction,
    file: SharedFile,
    bytes: Vec<u8>,
}

struct Hooks {
    features: Vec<&'static str>,
    share_dir: tempfile::TempDir,
    switcher: AtomicUsize,
    /// What the last `open_switcher` said of the phone.
    removed: std::sync::atomic::AtomicBool,
    reconnects: AtomicUsize,
    /// `page_ready` calls (all for `HOST_ID`).
    ready: AtomicUsize,
    opened: Mutex<Vec<String>>,
    handed: Mutex<Vec<Handed>>,
    haptics: Mutex<Vec<Haptic>>,
    themes: Mutex<Vec<bool>>,
    awake: Mutex<Vec<bool>>,
    /// The push switch of `HOST_ID`.
    push: Mutex<bool>,
    /// Closes the sheet for a file named `held.txt`, which stays open until.
    release: Arc<tokio::sync::Notify>,
}

impl Hooks {
    fn new(features: &[&'static str]) -> Self {
        Self {
            features: features.to_vec(),
            share_dir: tempfile::tempdir().unwrap(),
            switcher: AtomicUsize::new(0),
            removed: Default::default(),
            reconnects: AtomicUsize::new(0),
            ready: AtomicUsize::new(0),
            opened: Mutex::default(),
            handed: Mutex::default(),
            haptics: Mutex::default(),
            themes: Mutex::default(),
            awake: Mutex::default(),
            push: Mutex::default(),
            release: Arc::default(),
        }
    }
}

impl NativeHooks for Hooks {
    fn open_switcher(&self, host_id: &str, removed: bool) {
        assert_eq!(host_id, HOST_ID);
        self.switcher.fetch_add(1, Ordering::SeqCst);
        self.removed.store(removed, Ordering::SeqCst);
    }

    fn reconnect(&self, host_id: &str) -> HookFuture<()> {
        assert_eq!(host_id, HOST_ID);
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn page_ready(&self, host_id: &str) {
        assert_eq!(host_id, HOST_ID);
        self.ready.fetch_add(1, Ordering::SeqCst);
    }

    fn features(&self) -> Vec<&'static str> {
        self.features.clone()
    }

    fn open_external(&self, url: &Url) {
        lock(&self.opened).push(url.to_string());
    }

    fn share_dir(&self) -> Option<PathBuf> {
        Some(self.share_dir.path().join("share"))
    }

    fn share_file(&self, action: FileAction, file: SharedFile) -> HookFuture<Result<bool, String>> {
        let bytes = std::fs::read(&file.path).unwrap();
        // As if the person dismissed the save dialog for a file named so.
        let done = file.name != "dismissed.txt";
        let held = (file.name == "held.txt").then(|| self.release.clone());
        lock(&self.handed).push(Handed {
            action,
            file,
            bytes,
        });
        Box::pin(async move {
            if let Some(release) = held {
                release.notified().await;
            }
            Ok(done)
        })
    }

    fn haptic(&self, kind: Haptic) {
        lock(&self.haptics).push(kind);
    }

    fn set_theme(&self, dark: bool) {
        lock(&self.themes).push(dark);
    }

    fn keep_awake(&self, on: bool) -> HookFuture<()> {
        lock(&self.awake).push(on);
        Box::pin(async {})
    }

    fn insets(&self) -> HookFuture<Option<Insets>> {
        Box::pin(async {
            Some(Insets {
                top: 24.0,
                right: 0.0,
                bottom: 16.5,
                left: 0.0,
            })
        })
    }

    fn push_state(&self, host_id: &str) -> HookFuture<Option<PushSwitch>> {
        let state = (host_id == HOST_ID).then(|| PushSwitch {
            permission: crate::push::Permission::Prompt,
            enabled: *lock(&self.push),
        });
        Box::pin(async move { state })
    }

    fn set_push(
        &self,
        host_id: &str,
        enabled: bool,
    ) -> HookFuture<Result<serde_json::Value, PushRefusal>> {
        assert_eq!(host_id, HOST_ID);
        // As if the person said no to the system's question the second time.
        let outcome = if enabled && *lock(&self.push) {
            Err(PushRefusal {
                status: 403,
                code: "permission_denied",
            })
        } else {
            *lock(&self.push) = enabled;
            Ok(serde_json::json!({ "subscribed": enabled, "kind": "native" }))
        };
        Box::pin(async move { outcome })
    }
}

/// What the fake computer saw of a request.
async fn echo(headers: AxumHeaders, body: axum::body::Bytes) -> impl IntoResponse {
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    axum::Json(serde_json::json!({
        "authorization": get("authorization"),
        "cookie": get("cookie"),
        "origin": get("origin"),
        "host": get("host"),
        "bodyLen": body.len(),
    }))
}

/// Sends a call's audio and its arguments back as they came.
async fn audio(headers: AxumHeaders, body: axum::body::Bytes) -> impl IntoResponse {
    let args = headers.get("x-codeg-args").cloned().unwrap();
    let kind = headers.get("content-type").cloned().unwrap();
    ([("x-codeg-args", args), ("content-type", kind)], body)
}

async fn set_cookie() -> impl IntoResponse {
    (
        [("set-cookie", "sid=abc; Path=/; Secure; SameSite=None")],
        "ok",
    )
}

async fn ws(upgrade: WebSocketUpgrade) -> impl IntoResponse {
    upgrade
        .protocols(["codeg.v1"])
        .on_upgrade(|mut socket: WebSocket| async move {
            while let Some(Ok(message)) = socket.recv().await {
                if let Message::Text(text) = message {
                    let _ = socket
                        .send(Message::Text(format!("echo:{text}").into()))
                        .await;
                }
            }
        })
}

struct Computer {
    addr: String,
    /// Lets `/stream` send its second half.
    release: Arc<tokio::sync::Mutex<Option<oneshot::Sender<()>>>>,
}

async fn computer() -> Computer {
    let (tx, rx) = oneshot::channel::<()>();
    let rx = Arc::new(tokio::sync::Mutex::new(Some(rx)));
    let stream = {
        let rx = rx.clone();
        move || {
            let rx = rx.clone();
            async move {
                let rx = rx.lock().await.take().unwrap();
                let body = futures_util::stream::unfold((0, Some(rx)), |(step, rx)| async move {
                    match step {
                        0 => Some((Ok::<_, std::io::Error>("first;".to_string()), (1, rx))),
                        1 => {
                            let _ = rx.unwrap().await;
                            Some((Ok("second".to_string()), (2, None)))
                        }
                        _ => None,
                    }
                });
                axum::body::Body::from_stream(body)
            }
        }
    };
    let router = Router::new()
        .route("/api/echo", any(echo))
        .route("/api/voice_append", post(audio))
        .route("/set", get(set_cookie))
        .route("/stream", get(stream))
        .route("/ws", get(ws))
        .route("/mobile", get(|| async { "<html>mobile</html>" }))
        .route("/upload", post(echo));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Computer {
        addr,
        release: Arc::new(tokio::sync::Mutex::new(Some(tx))),
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Setup {
    proxy: Proxy,
    hooks: Arc<Hooks>,
    port: u16,
    computer: Computer,
    client: reqwest::Client,
}

async fn setup() -> Setup {
    setup_with(ALL_FEATURES).await
}

async fn setup_with(features: &[&'static str]) -> Setup {
    let computer = computer().await;
    let hooks = Arc::new(Hooks::new(features));
    let proxy = Proxy::new(
        AppInfo {
            version: "2.0.0".into(),
            platform: "ios".into(),
            launcher_url: LAUNCHER.into(),
        },
        hooks.clone(),
    );
    let port = free_port();
    proxy
        .serve(
            port,
            Target {
                host_id: HOST_ID.into(),
                host_name: "Mac".into(),
                upstream: Upstream::Direct {
                    base: Url::parse(&format!("http://{}", computer.addr)).unwrap(),
                    token: TOKEN.into(),
                },
            },
        )
        .await
        .unwrap();
    // The WebView: it sees what the proxy answers, undecoded (a workspace
    // build unifies reqwest's decompression features in, which would
    // otherwise decode bodies and drop `content-encoding` here).
    let client = reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    Setup {
        proxy,
        hooks,
        port,
        computer,
        client,
    }
}

impl Setup {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// Opens the computer as the app does; returns the session cookie pair.
    async fn enter(&self) -> String {
        let url = self.proxy.enter_url(HOST_ID, "/mobile").unwrap();
        let res = self
            .client
            .get(url)
            .header("sec-fetch-site", "none")
            .header("sec-fetch-mode", "navigate")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let cookie = res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        let body = res.text().await.unwrap();
        assert!(body.contains("location.replace(\"/mobile\")"), "{body}");
        // It shows the page's loading state until the page paints.
        assert!(body.contains("<p>Codeg</p>"), "{body}");
        cookie.split(';').next().unwrap().to_string()
    }

    fn same_origin(
        &self,
        builder: reqwest::RequestBuilder,
        cookie: &str,
    ) -> reqwest::RequestBuilder {
        builder
            .header("cookie", cookie)
            .header("sec-fetch-site", "same-origin")
            .header("origin", guard::own_origin(self.port))
    }
}

#[tokio::test]
async fn forwards_with_the_phones_token_and_the_computers_own_cookies() {
    let s = setup().await;
    let session = s.enter().await;
    let cookie =
        format!("{session}; lang=zh-CN; codeg_h{HOST_ID}_sid=1; codeg_hffffffffffffffff_sid=2");
    let res = s
        .same_origin(s.client.post(s.url("/api/echo")), &cookie)
        .header("authorization", "Bearer from-the-page")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen: serde_json::Value = res.json().await.unwrap();
    assert_eq!(seen["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(seen["cookie"], "lang=zh-CN; sid=1");
    assert_eq!(seen["origin"], format!("http://{}", s.computer.addr));
    assert_eq!(seen["host"], s.computer.addr);
}

#[tokio::test]
async fn renames_the_computers_cookies() {
    let s = setup().await;
    let session = s.enter().await;
    let res = s
        .same_origin(s.client.get(s.url("/set")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.headers().get("set-cookie").unwrap(),
        &format!("codeg_h{HOST_ID}_sid=abc; Path=/; HttpOnly")
    );
}

#[tokio::test]
async fn refuses_requests_without_the_session_or_from_another_page() {
    let s = setup().await;
    let session = s.enter().await;
    // No cookie.
    let res = s
        .client
        .get(s.url("/api/echo"))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    // Another computer's page (another port of the same site).
    let res = s
        .client
        .get(s.url("/api/echo"))
        .header("cookie", &session)
        .header("sec-fetch-site", "same-site")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    // Another name for the loopback address.
    let res = s
        .client
        .get(format!("http://localhost:{}/api/echo", s.port))
        .header("cookie", &session)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}

#[tokio::test]
async fn an_enter_code_works_once() {
    let s = setup().await;
    let url = s.proxy.enter_url(HOST_ID, "/mobile").unwrap();
    let first = s.client.get(&url).send().await.unwrap();
    assert_eq!(first.status(), 200);
    // The page learns how the computer is reached before it starts.
    let body = first.text().await.unwrap();
    assert!(
        body.contains(&format!(
            "sessionStorage.setItem(\"{}\",\"direct\")",
            super::native::ROUTE_STORAGE_KEY
        )),
        "{body}"
    );
    let again = s.client.get(&url).send().await.unwrap();
    assert!(again.headers().get("set-cookie").is_none());
    let body = again.text().await.unwrap();
    assert!(body.contains(LAUNCHER), "{body}");
}

#[tokio::test]
async fn a_restored_page_without_the_session_goes_back_to_the_launcher() {
    let s = setup().await;
    let res = s
        .client
        .get(s.url("/mobile"))
        .header("sec-fetch-site", "none")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-dest", "document")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains(LAUNCHER));
}

#[tokio::test]
async fn a_page_going_to_the_desktop_ui_goes_back_to_the_launcher() {
    let s = setup().await;
    let session = s.enter().await;
    let res = s
        .client
        .get(s.url("/workspace?tab=conversations"))
        .header("cookie", &session)
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-dest", "document")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body = res.text().await.unwrap();
    assert!(
        body.contains(&format!("{LAUNCHER}?from={HOST_ID}&error=host_too_old")),
        "{body}"
    );
}

#[test]
fn the_desktop_ui_is_the_workspace_and_under_it() {
    use super::native::is_desktop_ui;
    assert!(is_desktop_ui("/workspace"));
    assert!(is_desktop_ui("/workspace/"));
    assert!(is_desktop_ui("/workspace/x"));
    assert!(!is_desktop_ui("/workspaces"));
    assert!(!is_desktop_ui("/mobile"));
    assert!(!is_desktop_ui("/"));
}

#[tokio::test]
async fn streams_the_answer_as_it_arrives() {
    let s = setup().await;
    let session = s.enter().await;
    let res = s
        .same_origin(s.client.get(s.url("/stream")), &session)
        .send()
        .await
        .unwrap();
    let mut body = res.bytes_stream();
    // The computer has sent only the first half: it must be here already.
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), body.next())
        .await
        .expect("the first chunk is not held back")
        .unwrap()
        .unwrap();
    assert_eq!(&first[..], b"first;");
    s.computer
        .release
        .lock()
        .await
        .take()
        .unwrap()
        .send(())
        .unwrap();
    let mut rest = Vec::new();
    while let Some(chunk) = body.next().await {
        rest.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(rest, b"second");
}

#[tokio::test]
async fn streams_uploads() {
    let s = setup().await;
    let session = s.enter().await;
    let chunks = futures_util::stream::iter(
        (0..64).map(|_| Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'x'; 16 * 1024]))),
    );
    let res = s
        .same_origin(s.client.post(s.url("/upload")), &session)
        .body(reqwest::Body::wrap_stream(chunks))
        .send()
        .await
        .unwrap();
    let seen: serde_json::Value = res.json().await.unwrap();
    assert_eq!(seen["bodyLen"], 64 * 16 * 1024);
}

#[tokio::test]
async fn a_calls_audio_and_its_arguments_arrive_as_sent() {
    let s = setup().await;
    let session = s.enter().await;
    // Every byte value, across several reads.
    let audio: Vec<u8> = (0..=255u8).cycle().take(192_000).collect();
    let args = "%7B%22sessionId%22%3A%22%E8%AF%AD%22%7D";
    let res = s
        .same_origin(s.client.post(s.url("/api/voice_append")), &session)
        .header("content-type", "application/octet-stream")
        .header("x-codeg-args", args)
        .body(audio.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-codeg-args"], args);
    assert_eq!(res.headers()["content-type"], "application/octet-stream");
    assert_eq!(res.bytes().await.unwrap(), audio);
}

#[tokio::test]
async fn bridges_websockets() {
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as WsMessage};
    let s = setup().await;
    let session = s.enter().await;
    let mut request = format!("ws://127.0.0.1:{}/ws", s.port)
        .into_client_request()
        .unwrap();
    let headers = request.headers_mut();
    headers.insert("cookie", session.parse().unwrap());
    headers.insert("origin", guard::own_origin(s.port).parse().unwrap());
    headers.insert("sec-websocket-protocol", "codeg.v1".parse().unwrap());
    let (mut socket, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(
        response.headers().get("sec-websocket-protocol").unwrap(),
        "codeg.v1"
    );
    socket.send(WsMessage::Text("hi".into())).await.unwrap();
    let reply = socket.next().await.unwrap().unwrap();
    assert_eq!(reply.into_text().unwrap().as_str(), "echo:hi");
}

#[tokio::test]
async fn a_websocket_from_another_origin_is_refused() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let s = setup().await;
    let session = s.enter().await;
    let mut request = format!("ws://127.0.0.1:{}/ws", s.port)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("cookie", session.parse().unwrap());
    request
        .headers_mut()
        .insert("origin", guard::own_origin(s.port + 1).parse().unwrap());
    assert!(tokio_tungstenite::connect_async(request).await.is_err());
}

#[tokio::test]
async fn answers_the_apps_own_paths() {
    let s = setup().await;
    let session = s.enter().await;
    assert_eq!(s.hooks.ready.load(Ordering::SeqCst), 0);
    let info: serde_json::Value = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/info")), &session)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["contract"], crate::NATIVE_CONTRACT);
    assert_eq!(info["host"]["id"], HOST_ID);
    assert_eq!(info["app"]["platform"], "ios");
    // Asking is the page saying it has loaded.
    assert_eq!(s.hooks.ready.load(Ordering::SeqCst), 1);
    let res = s
        .same_origin(
            s.client.post(s.url("/__codeg_native/v1/switcher")),
            &session,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 204);
    assert_eq!(s.hooks.switcher.load(Ordering::SeqCst), 1);
    assert!(!s.hooks.removed.load(Ordering::SeqCst));
    // The computer no longer knows this phone.
    let removed = "/__codeg_native/v1/switcher?reason=revoked";
    let res = s.native_post(&session, removed, serde_json::json!({})).await;
    assert_eq!(res.status(), 204);
    assert!(s.hooks.removed.load(Ordering::SeqCst));
    let res = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/nope")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
}

impl Setup {
    /// A POST of the page to one of the app's own paths.
    async fn native_post(
        &self,
        session: &str,
        path: &str,
        body: serde_json::Value,
    ) -> reqwest::Response {
        self.same_origin(self.client.post(self.url(path)), session)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn lists_what_the_app_offers() {
    let info = |s: Setup| async move {
        let session = s.enter().await;
        let info: serde_json::Value = s
            .same_origin(s.client.get(s.url("/__codeg_native/v1/info")), &session)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        info["features"].clone()
    };
    let mut all = FEATURES.to_vec();
    all.extend(ALL_FEATURES);
    assert_eq!(info(setup().await).await, serde_json::json!(all));
    assert_eq!(info(setup_with(&[]).await).await, serde_json::json!(FEATURES));
}

#[tokio::test]
async fn a_capability_not_offered_is_not_there() {
    let s = setup_with(&[]).await;
    let session = s.enter().await;
    for (path, body) in [
        ("/__codeg_native/v1/open-external", serde_json::json!({ "url": "https://a.b/" })),
        ("/__codeg_native/v1/haptic", serde_json::json!({ "kind": "light" })),
        ("/__codeg_native/v1/theme", serde_json::json!({ "dark": true })),
        ("/__codeg_native/v1/keep-awake", serde_json::json!({ "on": true })),
        ("/__codeg_native/v1/share?name=a.txt", serde_json::json!({})),
        ("/__codeg_native/v1/save?name=a.txt", serde_json::json!({})),
        ("/__codeg_native/v1/push", serde_json::json!({ "enabled": true })),
        ("/__codeg_native/v1/reconnect", serde_json::json!({})),
    ] {
        assert_eq!(s.native_post(&session, path, body).await.status(), 404, "{path}");
    }
    assert_eq!(s.hooks.reconnects.load(Ordering::SeqCst), 0);
    let res = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/insets")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    assert!(lock(&s.hooks.opened).is_empty());
    assert!(lock(&s.hooks.haptics).is_empty());
    assert!(lock(&s.hooks.awake).is_empty());
}

#[tokio::test]
async fn opens_web_and_mail_addresses_outside_the_app() {
    let s = setup().await;
    let session = s.enter().await;
    let open = "/__codeg_native/v1/open-external";
    for url in ["https://github.com/x?y=1", "mailto:a@b.c"] {
        let res = s.native_post(&session, open, serde_json::json!({ "url": url })).await;
        assert_eq!(res.status(), 204, "{url}");
    }
    for url in ["javascript:alert(1)", "file:///etc/hosts", "tauri://localhost/"] {
        let res = s.native_post(&session, open, serde_json::json!({ "url": url })).await;
        assert_eq!(res.status(), 400, "{url}");
    }
    let res = s.native_post(&session, open, serde_json::json!({ "href": "x" })).await;
    assert_eq!(res.status(), 400);
    // Another computer's page.
    let res = s
        .client
        .post(s.url(open))
        .header("cookie", &session)
        .header("sec-fetch-site", "same-origin")
        .header("origin", guard::own_origin(s.port + 1))
        .json(&serde_json::json!({ "url": "https://evil.example/" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    // No session.
    let res = s
        .client
        .post(s.url(open))
        .header("sec-fetch-site", "same-origin")
        .header("origin", guard::own_origin(s.port))
        .json(&serde_json::json!({ "url": "https://evil.example/" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    assert_eq!(
        *lock(&s.hooks.opened),
        ["https://github.com/x?y=1", "mailto:a@b.c"]
    );
}

#[tokio::test]
async fn hands_a_file_to_the_system_sheet() {
    let s = setup().await;
    let session = s.enter().await;
    let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let chunks = futures_util::stream::iter(
        bytes
            .chunks(16 * 1024)
            .map(|c| Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(c)))
            .collect::<Vec<_>>(),
    );
    let res = s
        .same_origin(
            s.client
                .post(s.url("/__codeg_native/v1/share?name=..%2F..%2Fchart%201.png&type=image%2Fpng%3Bx%3Dy")),
            &session,
        )
        .body(reqwest::Body::wrap_stream(chunks))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!({ "done": true })
    );
    let handed = lock(&s.hooks.handed);
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].action, FileAction::Share);
    assert_eq!(handed[0].file.name, "chart 1.png");
    assert_eq!(handed[0].file.mime, "image/png");
    assert!(handed[0].file.path.starts_with(s.hooks.share_dir.path().join("share")));
    assert!(handed[0].file.path.ends_with("chart 1.png"));
    assert_eq!(handed[0].bytes, bytes);
    // Kept for the app it went to.
    assert!(handed[0].file.path.exists());
}

#[tokio::test]
async fn a_saved_or_dismissed_file_is_not_kept() {
    let s = setup().await;
    let session = s.enter().await;
    let res = s
        .same_origin(
            s.client.post(s.url("/__codeg_native/v1/save?name=dismissed.txt&type=text%2Fplain")),
            &session,
        )
        .body("hello")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!({ "done": false })
    );
    let handed = lock(&s.hooks.handed);
    assert_eq!(handed[0].action, FileAction::Save);
    assert_eq!(handed[0].bytes, b"hello");
    assert!(!handed[0].file.path.exists());
}

#[tokio::test]
async fn one_file_is_saved_at_a_time() {
    let s = setup().await;
    let session = s.enter().await;
    let post = |action: &str, name: &str| {
        s.same_origin(
            s.client.post(s.url(&format!(
                "/__codeg_native/v1/{action}?name={name}&type=text%2Fplain"
            ))),
            &session,
        )
        .body(name.to_string())
        .send()
    };
    let first = tokio::spawn(post("save", "held.txt"));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while lock(&s.hooks.handed).is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // Its dialog is open: another save is refused, a share goes ahead.
    let busy = post("save", "second.txt").await.unwrap();
    assert_eq!(busy.status(), 409);
    assert_eq!(
        busy.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!({ "error": "another file is being saved" })
    );
    let shared = post("share", "shared.txt").await.unwrap();
    assert_eq!(shared.status(), 200);
    s.hooks.release.notify_one();
    let first = first.await.unwrap().unwrap();
    assert_eq!(
        first.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!({ "done": true })
    );
    // Closed: the next one is saved.
    let next = post("save", "third.txt").await.unwrap();
    assert_eq!(next.status(), 200);
    let names: Vec<String> = lock(&s.hooks.handed)
        .iter()
        .map(|handed| handed.file.name.clone())
        .collect();
    assert_eq!(names, ["held.txt", "shared.txt", "third.txt"]);
}

#[tokio::test]
async fn a_save_left_open_keeps_its_file() {
    let s = setup().await;
    let session = s.enter().await;
    let post = |action: &str, name: &str| {
        s.same_origin(
            s.client.post(s.url(&format!(
                "/__codeg_native/v1/{action}?name={name}&type=text%2Fplain"
            ))),
            &session,
        )
        .body(name.to_string())
        .send()
    };
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
    let age = |path: &std::path::Path| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    };
    // A file shared earlier, and the one of a save dialog left open.
    assert_eq!(post("share", "earlier.txt").await.unwrap().status(), 200);
    let first = tokio::spawn(post("save", "held.txt"));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while lock(&s.hooks.handed).len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (earlier, held) = {
        let handed = lock(&s.hooks.handed);
        (handed[0].file.path.clone(), handed[1].file.path.clone())
    };
    // Both an hour old when the app comes back: only the open one stays.
    age(&earlier);
    age(&held);
    assert!(s.proxy.revive().await.lost.is_empty());
    assert!(!earlier.exists());
    assert!(held.exists());
    s.hooks.release.notify_one();
    let first = first.await.unwrap().unwrap();
    assert_eq!(first.status(), 200);
    // Closed and saved: gone, and no longer kept.
    assert!(!held.exists());
    assert!(lock(&s.proxy.inner.open_files).is_empty());
}

#[tokio::test]
async fn refuses_a_file_larger_than_the_app_takes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let s = setup().await;
    let session = s.enter().await;
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", s.port)).await.unwrap();
    let request = format!(
        "POST /__codeg_native/v1/share?name=big.bin HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\ncookie: {session}\r\nsec-fetch-site: same-origin\r\norigin: http://127.0.0.1:{port}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        super::share::MAX_SHARE_BYTES + 1,
        port = s.port,
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = [0u8; 12];
    stream.read_exact(&mut head).await.unwrap();
    assert_eq!(&head, b"HTTP/1.1 413");
    assert!(lock(&s.hooks.handed).is_empty());
}

#[tokio::test]
async fn keeps_the_screen_on_while_the_page_asks() {
    let s = setup().await;
    let session = s.enter().await;
    let keep_awake = "/__codeg_native/v1/keep-awake";
    for on in [true, false] {
        let res = s
            .native_post(&session, keep_awake, serde_json::json!({ "on": on }))
            .await;
        assert_eq!(res.status(), 204);
    }
    let res = s.native_post(&session, keep_awake, serde_json::json!({ "on": "yes" })).await;
    assert_eq!(res.status(), 400);
    assert_eq!(*lock(&s.hooks.awake), [true, false]);
}

#[tokio::test]
async fn plays_haptics_and_follows_the_theme() {
    let s = setup().await;
    let session = s.enter().await;
    for kind in ["light", "success", "warning"] {
        let res = s
            .native_post(&session, "/__codeg_native/v1/haptic", serde_json::json!({ "kind": kind }))
            .await;
        assert_eq!(res.status(), 204);
    }
    let res = s
        .native_post(&session, "/__codeg_native/v1/haptic", serde_json::json!({ "kind": "heavy" }))
        .await;
    assert_eq!(res.status(), 400);
    assert_eq!(
        *lock(&s.hooks.haptics),
        [Haptic::Light, Haptic::Success, Haptic::Warning]
    );
    for dark in [true, false] {
        let res = s
            .native_post(&session, "/__codeg_native/v1/theme", serde_json::json!({ "dark": dark }))
            .await;
        assert_eq!(res.status(), 204);
    }
    assert_eq!(*lock(&s.hooks.themes), [true, false]);
    let insets: serde_json::Value = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/insets")), &session)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        insets,
        serde_json::json!({ "top": 24.0, "right": 0.0, "bottom": 16.5, "left": 0.0 })
    );
}

#[tokio::test]
async fn turns_the_computers_push_switch() {
    let s = setup().await;
    let session = s.enter().await;
    let path = "/__codeg_native/v1/push";
    let (page, cookie) = (&s, session.as_str());
    let state = move || async move {
        page.same_origin(page.client.get(page.url(path)), cookie)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    assert_eq!(
        state().await,
        serde_json::json!({ "permission": "prompt", "enabled": false })
    );
    let res = s
        .native_post(&session, path, serde_json::json!({ "enabled": true }))
        .await;
    assert_eq!(res.status(), 200);
    let status: serde_json::Value = res.json().await.unwrap();
    assert_eq!(
        status,
        serde_json::json!({ "subscribed": true, "kind": "native" })
    );
    assert_eq!(state().await["enabled"], true);
    // A refusal is a fixed word.
    let res = s
        .native_post(&session, path, serde_json::json!({ "enabled": true }))
        .await;
    assert_eq!(res.status(), 403);
    let refusal: serde_json::Value = res.json().await.unwrap();
    assert_eq!(refusal, serde_json::json!({ "error": "permission_denied" }));
    let res = s
        .native_post(&session, path, serde_json::json!({ "enabled": "yes" }))
        .await;
    assert_eq!(res.status(), 400);
}

/// Reads the event stream until `wanted` shows up (or fails after a while).
async fn read_until(
    body: &mut (impl futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin),
    seen: &mut String,
    wanted: &str,
) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !seen.contains(wanted) {
            let chunk = body.next().await.unwrap().unwrap();
            seen.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {wanted:?} in {seen:?}"));
}

#[tokio::test]
async fn tells_the_page_what_happens_to_the_app() {
    let s = setup().await;
    let session = s.enter().await;
    let res = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/events")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers().get("content-type").unwrap(), "text/event-stream");
    let mut body = res.bytes_stream();
    let mut seen = String::new();
    // Opens with the latest id, so that it reconnects with one.
    read_until(&mut body, &mut seen, "id: 0

").await;
    s.proxy.notify(NativeEvent::TunnelReady {
        host_id: "another".into(),
    });
    s.proxy.notify(NativeEvent::Resumed);
    s.proxy.notify(NativeEvent::TunnelReady {
        host_id: HOST_ID.into(),
    });
    read_until(&mut body, &mut seen, "event: tunnel-ready
").await;
    assert!(seen.contains("id: 2
event: resumed
data: {}

"), "{seen}");
    assert!(seen.contains("id: 3
event: tunnel-ready
"), "{seen}");
    // Another computer's tunnel is not this page's news.
    assert!(!seen.contains("id: 1
"), "{seen}");
}

#[tokio::test]
async fn a_stream_opened_again_catches_up() {
    let s = setup().await;
    let session = s.enter().await;
    s.proxy.notify(NativeEvent::Resumed);
    s.proxy.notify(NativeEvent::Resumed);
    let res = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/events")), &session)
        .header("last-event-id", "1")
        .send()
        .await
        .unwrap();
    let mut body = res.bytes_stream();
    let mut seen = String::new();
    read_until(&mut body, &mut seen, "id: 2
event: resumed
").await;
    assert!(!seen.contains("id: 1
event"), "{seen}");
}

#[tokio::test]
async fn a_tapped_conversation_reaches_the_page_that_opens_after_it() {
    let s = setup().await;
    let session = s.enter().await;
    // Tapped before the page is there: it waits for the page's stream.
    s.proxy.notify(NativeEvent::OpenConversation {
        host_id: HOST_ID.into(),
        conversation_id: 42,
    });
    let (page, cookie) = (&s, session.as_str());
    let open = move || async move {
        page.same_origin(
            page.client.get(page.url("/__codeg_native/v1/events")),
            cookie,
        )
        .send()
        .await
        .unwrap()
        .bytes_stream()
    };
    let mut body = open().await;
    let mut seen = String::new();
    read_until(
        &mut body,
        &mut seen,
        "event: open-conversation\ndata: {\"conversationId\":42}\n\n",
    )
    .await;
    // Tapped while the page listens: right away, once.
    s.proxy.notify(NativeEvent::OpenConversation {
        host_id: "another".into(),
        conversation_id: 5,
    });
    s.proxy.notify(NativeEvent::OpenConversation {
        host_id: HOST_ID.into(),
        conversation_id: 43,
    });
    read_until(&mut body, &mut seen, "{\"conversationId\":43}").await;
    assert!(!seen.contains("\"conversationId\":5"), "{seen}");
    // Taken: a stream opened again does not open it again.
    let mut again = open().await;
    let mut seen_again = String::new();
    s.proxy.notify(NativeEvent::Resumed);
    read_until(&mut again, &mut seen_again, "event: resumed\n").await;
    assert!(!seen_again.contains("open-conversation"), "{seen_again}");
}

#[tokio::test]
async fn the_event_stream_is_this_pages_only() {
    let s = setup().await;
    let session = s.enter().await;
    let res = s
        .client
        .get(s.url("/__codeg_native/v1/events"))
        .header("cookie", &session)
        .header("sec-fetch-site", "same-site")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}

#[tokio::test]
async fn clears_a_removed_computers_storage_once() {
    let s = setup().await;
    let session = s.enter().await;
    let page = s.proxy.forget_page(HOST_ID).unwrap();
    assert!(page.url.starts_with(&s.url("/__codeg_native/forget?k=")));
    let res = s
        .client
        .get(&page.url)
        .header(
            "cookie",
            format!("{session}; codeg_h{HOST_ID}_sid=1; codeg_hffffffffffffffff_sid=2; lang=en"),
        )
        .header("sec-fetch-site", "none")
        .header("sec-fetch-mode", "navigate")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let expired: Vec<String> = res
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .collect();
    assert_eq!(
        expired,
        [
            format!("codeg_h{HOST_ID}_sid="),
            format!("{}=", guard::session_cookie_name(s.port)),
        ]
    );
    let body = res.text().await.unwrap();
    assert!(body.contains("localStorage.clear()"), "{body}");
    assert!(body.contains(&format!("location.replace(\"{LAUNCHER}?from={HOST_ID}\")")), "{body}");
    // The app hears that the page went out.
    tokio::time::timeout(std::time::Duration::from_secs(5), page.served)
        .await
        .unwrap()
        .unwrap();
    // A code works once: then it is only the way back to the launcher.
    let again = s.client.get(&page.url).send().await.unwrap();
    assert!(again.headers().get("set-cookie").is_none());
    assert!(!again.text().await.unwrap().contains("localStorage"));
    // Without a code, nothing is cleared.
    let none = s.client.get(s.url("/__codeg_native/forget")).send().await.unwrap();
    assert!(!none.text().await.unwrap().contains("localStorage"));
}

#[tokio::test]
async fn a_request_whose_answer_was_lost_is_not_called_unsent() {
    let s = setup().await;
    let session = s.enter().await;
    // Takes the request, then hangs up without a word.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
        }
    });
    s.proxy
        .serve(
            s.port,
            Target {
                host_id: HOST_ID.into(),
                host_name: "Mac".into(),
                upstream: Upstream::Direct {
                    base: Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
                    token: TOKEN.into(),
                },
            },
        )
        .await
        .unwrap();
    let res = s
        .same_origin(s.client.post(s.url("/api/echo")), &session)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    assert!(res.headers().contains_key("x-codeg-native-error"));
    assert!(!res.headers().contains_key("x-codeg-native-unsent"));
}

#[tokio::test]
async fn an_unreachable_computer_is_a_bad_gateway() {
    let s = setup().await;
    let session = s.enter().await;
    let gone = free_port();
    s.proxy
        .serve(
            s.port,
            Target {
                host_id: HOST_ID.into(),
                host_name: "Mac".into(),
                upstream: Upstream::Direct {
                    base: Url::parse(&format!("http://127.0.0.1:{gone}")).unwrap(),
                    token: TOKEN.into(),
                },
            },
        )
        .await
        .unwrap();
    let res = s
        .same_origin(s.client.get(s.url("/api/echo")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    assert_eq!(
        res.headers().get("x-codeg-native-error").unwrap(),
        "unreachable"
    );
    // Nothing took the connection: the page may ask again.
    assert!(res.headers().contains_key("x-codeg-native-unsent"));
    // The page's own document (a reload): back to the launcher, which says
    // why and offers another computer.
    let res = s
        .client
        .get(s.url("/mobile"))
        .header("cookie", &session)
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-dest", "document")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body = res.text().await.unwrap();
    assert!(
        body.contains(&format!("{LAUNCHER}?from={HOST_ID}&error=unreachable")),
        "{body}"
    );
}

#[tokio::test]
async fn revives_a_listener_with_the_same_session() {
    let s = setup().await;
    let session = s.enter().await;
    // As if the system had taken the socket away while in the background.
    lock(&s.proxy.inner.listeners)
        .get(HOST_ID)
        .unwrap()
        .task
        .abort();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(s.proxy.revive().await.lost.is_empty());
    let res = s
        .same_origin(s.client.get(s.url("/mobile")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.text().await.unwrap(), "<html>mobile</html>");
}

#[tokio::test]
async fn a_stopped_computer_takes_no_more_requests() {
    let s = setup().await;
    let url = s.proxy.enter_url(HOST_ID, "/mobile").unwrap();
    s.proxy.stop(HOST_ID);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(s.client.get(url).send().await.is_err());
    assert!(s.proxy.ports().is_empty());
}

#[tokio::test]
async fn a_page_asks_for_another_way_to_its_computer() {
    let s = setup().await;
    let session = s.enter().await;
    let reconnect = "/__codeg_native/v1/reconnect";
    // Not beside the search the opening started.
    let settling = s.proxy.settle(HOST_ID).unwrap();
    let asked = s.native_post(&session, reconnect, serde_json::json!({}));
    tokio::pin!(asked);
    let early = tokio::time::timeout(std::time::Duration::from_millis(200), &mut asked).await;
    assert!(early.is_err());
    assert_eq!(s.hooks.reconnects.load(Ordering::SeqCst), 0);
    drop(settling);
    assert_eq!(asked.await.status(), 204);
    assert_eq!(s.hooks.reconnects.load(Ordering::SeqCst), 1);
}

/// A page's request to the app's own port, as the WebView sends it.
fn to_app(
    s: &Setup,
    method: reqwest::Method,
    app: &str,
    path: &str,
    origin_port: u16,
) -> reqwest::RequestBuilder {
    s.client
        .request(method, format!("{app}{path}"))
        .header("sec-fetch-site", "same-site")
        .header("sec-fetch-mode", "cors")
        .header("origin", guard::own_origin(origin_port))
}

/// Opens the app's own port; its address.
async fn open_app_port(proxy: &Proxy) -> String {
    proxy.open_app_port().await.unwrap();
    guard::own_origin(proxy.app_port().unwrap())
}

#[tokio::test]
async fn the_apps_own_port_answers_the_page_about_its_computer() {
    let s = setup().await;
    let session = s.enter().await;
    let app = open_app_port(&s.proxy).await;
    let own = guard::own_origin(s.port);

    // The WebView asks first, without the cookie.
    let asked = to_app(
        &s,
        reqwest::Method::OPTIONS,
        &app,
        "/__codeg_native/v1/open-external",
        s.port,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(asked.status(), 204);
    assert_eq!(asked.headers()["access-control-allow-origin"], own.as_str());
    assert_eq!(asked.headers()["access-control-allow-credentials"], "true");
    assert_eq!(asked.headers()["access-control-allow-headers"], "content-type");

    let info = to_app(&s, reqwest::Method::GET, &app, "/__codeg_native/v1/info", s.port)
        .header("cookie", &session)
        .send()
        .await
        .unwrap();
    assert_eq!(info.status(), 200);
    assert_eq!(info.headers()["access-control-allow-origin"], own.as_str());
    let info: serde_json::Value = info.json().await.unwrap();
    assert_eq!(info["host"]["id"], HOST_ID);

    let switched = to_app(
        &s,
        reqwest::Method::POST,
        &app,
        "/__codeg_native/v1/switcher",
        s.port,
    )
    .header("cookie", &session)
    .send()
    .await
    .unwrap();
    assert_eq!(switched.status(), 204);
    assert_eq!(s.hooks.switcher.load(Ordering::SeqCst), 1);

    // Nothing of the computer's is there.
    let other = to_app(&s, reqwest::Method::GET, &app, "/api/echo", s.port)
        .header("cookie", &session)
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 404);
}

#[tokio::test]
async fn the_apps_own_port_refuses_strangers() {
    let s = setup().await;
    let session = s.enter().await;
    let app = open_app_port(&s.proxy).await;
    let path = "/__codeg_native/v1/switcher";
    let post = |origin_port| to_app(&s, reqwest::Method::POST, &app, path, origin_port);

    // Without the session, or from an origin that is no computer's page
    // (which gets no leave to read an answer either).
    let refused = post(s.port).send().await.unwrap();
    assert_eq!(refused.status(), 403);
    let stranger = post(1).header("cookie", &session).send().await.unwrap();
    assert_eq!(stranger.status(), 403);
    assert!(!stranger.headers().contains_key("access-control-allow-origin"));
    // No `Origin` at all, another site, another name for the port.
    let bare = s
        .client
        .post(format!("{app}{path}"))
        .header("cookie", &session)
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 403);
    let elsewhere = s
        .client
        .post(format!("{app}{path}"))
        .header("cookie", &session)
        .header("origin", guard::own_origin(s.port))
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(elsewhere.status(), 403);
    let renamed = post(s.port)
        .header("cookie", &session)
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(renamed.status(), 403);
    // The computer was removed.
    s.proxy.stop(HOST_ID);
    let removed = post(s.port).header("cookie", &session).send().await.unwrap();
    assert_eq!(removed.status(), 403);
    assert_eq!(s.hooks.switcher.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_apps_own_port_comes_back_under_its_number() {
    let s = setup().await;
    let session = s.enter().await;
    let app = open_app_port(&s.proxy).await;
    lock(&s.proxy.inner.app_port).as_ref().unwrap().task.abort();
    assert!(!s.proxy.revive().await.renewed);
    assert_eq!(switch(&s, &app, s.port, &session).await, 204);
}

/// Asks the app at `app` for the switcher, as the page on `port`.
async fn switch(s: &Setup, app: &str, port: u16, session: &str) -> u16 {
    to_app(
        s,
        reqwest::Method::POST,
        app,
        "/__codeg_native/v1/switcher",
        port,
    )
    .header("cookie", session)
    .send()
    .await
    .unwrap()
    .status()
    .as_u16()
}

/// Something else on the phone, answering on `port`.
async fn stranger(port: u16) -> tokio::task::JoinHandle<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move {
        loop {
            let _open = listener.accept().await;
        }
    })
}

/// Takes a listener's socket away without its task noticing, as iOS may.
fn deafen(task: &mut tokio::task::JoinHandle<()>) {
    let deaf = tokio::spawn(std::future::pending());
    let old = std::mem::replace(task, deaf);
    old.abort();
}

#[tokio::test]
async fn a_computers_port_taken_by_something_else_is_lost_and_every_session_new() {
    let s = setup().await;
    let session = s.enter().await;
    let app = open_app_port(&s.proxy).await;
    deafen(&mut lock(&s.proxy.inner.listeners).get_mut(HOST_ID).unwrap().task);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _stranger = stranger(s.port).await;

    // It takes connections; it is not the listener for that.
    let target = s.proxy.shared(HOST_ID).unwrap().target();
    let revival = s.proxy.revive().await;
    // Said right after it, as the app does: not taken for a live listener.
    let refused = s.proxy.serve(s.port, target.clone()).await.unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AddrInUse);
    assert!(revival.renewed);
    assert_eq!(revival.lost.len(), 1);
    assert_eq!(revival.lost[0].0, HOST_ID);
    assert_eq!(revival.lost[0].1.kind(), std::io::ErrorKind::AddrInUse);
    // The app stays where it was; what the stranger may have read is no
    // good there any more.
    assert_eq!(guard::own_origin(s.proxy.app_port().unwrap()), app);
    assert_eq!(switch(&s, &app, s.port, &session).await, 403);

    // The computer moves to another port.
    let port = free_port();
    s.proxy.serve(port, target).await.unwrap();
    let s = Setup { port, ..s };
    let renewed = s.enter().await;
    assert_eq!(switch(&s, &app, port, &renewed).await, 204);
    let again = s.proxy.revive().await;
    assert!(again.lost.is_empty() && !again.renewed);
}

#[tokio::test]
async fn the_apps_own_port_moves_when_something_else_took_it() {
    let s = setup().await;
    let session = s.enter().await;
    let app = open_app_port(&s.proxy).await;
    let taken = s.proxy.app_port().unwrap();
    deafen(&mut lock(&s.proxy.inner.app_port).as_mut().unwrap().task);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _stranger = stranger(taken).await;

    let revival = s.proxy.revive().await;
    assert!(revival.renewed && revival.lost.is_empty());
    let moved = guard::own_origin(s.proxy.app_port().unwrap());
    assert_ne!(moved, app);
    // The page on screen has to be entered again, and is told the new port.
    assert_eq!(switch(&s, &moved, s.port, &session).await, 403);
    let url = s.proxy.enter_url(HOST_ID, "/mobile?c=7").unwrap();
    let page = s.client.get(url).send().await.unwrap();
    let cookie = page.headers()["set-cookie"].to_str().unwrap().to_string();
    let session = cookie.split(';').next().unwrap();
    let page = page.text().await.unwrap();
    let noted = format!(
        "sessionStorage.setItem(\"{}\",\"{}\")",
        app_port::STORAGE_KEY,
        s.proxy.app_port().unwrap()
    );
    assert!(page.contains(&noted), "{page}");
    assert!(page.contains("location.replace(\"/mobile?c=7\")"), "{page}");
    assert!(PAGE_SCRIPT.contains(&format!("getItem(\"{}\")", app_port::STORAGE_KEY)));
    assert_eq!(switch(&s, &moved, s.port, session).await, 204);
}
