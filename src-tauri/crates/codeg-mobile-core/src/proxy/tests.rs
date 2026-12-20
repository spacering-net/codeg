//! The proxy end to end: a WebView stand-in (reqwest, tokio-tungstenite)
//! talking to a listener that forwards to a fake computer (axum).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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

#[derive(Default)]
struct Hooks {
    switcher: AtomicUsize,
}

impl NativeHooks for Hooks {
    fn open_switcher(&self, host_id: &str) {
        assert_eq!(host_id, HOST_ID);
        self.switcher.fetch_add(1, Ordering::SeqCst);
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
    let computer = computer().await;
    let hooks = Arc::new(Hooks::default());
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
    let client = reqwest::Client::builder()
        .no_proxy()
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
    let res = s
        .same_origin(s.client.get(s.url("/__codeg_native/v1/nope")), &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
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
    assert!(s.proxy.revive().await.is_empty());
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
