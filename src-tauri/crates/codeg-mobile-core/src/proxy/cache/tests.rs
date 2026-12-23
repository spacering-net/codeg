//! The static file cache end to end: a WebView stand-in (reqwest) asking a
//! listener for a fake computer's (axum) files.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap as AxumHeaders, StatusCode as AxumStatus, Uri as AxumUri};
use axum::response::{IntoResponse, Response as AxumResponse};
use axum::routing::get;
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use super::super::{AppInfo, NativeHooks, Proxy, Target, Upstream};
use super::{StaticCache, DEFAULT_BUDGET, IMMUTABLE};

const A: &str = "0123456789abcdef";
const B: &str = "fedcba9876543210";

struct NoHooks;

impl NativeHooks for NoHooks {
    fn open_switcher(&self, _host_id: &str, _removed: bool) {}
}

/// A computer's static export, and what it was asked for.
#[derive(Default)]
struct Export {
    files: HashMap<String, Vec<u8>>,
    page: String,
    hits: HashMap<String, usize>,
}

#[derive(Clone)]
struct Computer {
    addr: String,
    export: Arc<Mutex<Export>>,
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn content_type(path: &str) -> &'static str {
    if path.ends_with(".css") {
        "text/css"
    } else {
        "application/javascript"
    }
}

fn wants_gzip(headers: &AxumHeaders) -> bool {
    headers
        .get("accept-encoding")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"))
}

/// As the computer's `ServeDir` does: a missing file is its `index.html`.
async fn asset(
    State(export): State<Arc<Mutex<Export>>>,
    uri: AxumUri,
    headers: AxumHeaders,
) -> AxumResponse {
    let path = uri.path().to_string();
    let file = {
        let mut export = export.lock().unwrap();
        *export.hits.entry(path.clone()).or_default() += 1;
        export.files.get(&path).cloned()
    };
    let Some(file) = file else {
        return ([("content-type", "text/html")], "<html>index</html>").into_response();
    };
    if headers.contains_key("range") {
        return (
            AxumStatus::PARTIAL_CONTENT,
            [
                ("content-type", content_type(&path).to_string()),
                ("content-range", format!("bytes 0-0/{}", file.len())),
            ],
            file[..1].to_vec(),
        )
            .into_response();
    }
    if !wants_gzip(&headers) {
        return ([("content-type", content_type(&path))], file).into_response();
    }
    let mut body = gzip(&file);
    if path.contains("tampered") {
        // The checksum in gzip's trailer no longer matches.
        let at = body.len() - 8;
        body[at] ^= 0xff;
    } else if path.contains("truncated") {
        body.truncate(body.len() - 12);
    }
    (
        [
            ("content-type", content_type(&path)),
            ("content-encoding", "gzip"),
        ],
        body,
    )
        .into_response()
}

async fn page(State(export): State<Arc<Mutex<Export>>>, headers: AxumHeaders) -> AxumResponse {
    let page = {
        let mut export = export.lock().unwrap();
        *export.hits.entry("/mobile".into()).or_default() += 1;
        export.page.clone()
    };
    if wants_gzip(&headers) {
        (
            [("content-type", "text/html"), ("content-encoding", "gzip")],
            gzip(page.as_bytes()),
        )
            .into_response()
    } else {
        ([("content-type", "text/html")], page).into_response()
    }
}

impl Computer {
    async fn start() -> Self {
        let export = Arc::new(Mutex::new(Export::default()));
        let router = Router::new()
            .route("/mobile", get(page))
            .route("/_next/static/{*rest}", get(asset))
            .with_state(export.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { addr, export }
    }

    fn put(&self, path: &str, content: &[u8]) {
        self.export
            .lock()
            .unwrap()
            .files
            .insert(path.to_string(), content.to_vec());
    }

    fn take(&self, path: &str) {
        self.export.lock().unwrap().files.remove(path);
    }

    fn set_page(&self, html: &str) {
        self.export.lock().unwrap().page = html.to_string();
    }

    fn hits(&self, path: &str) -> usize {
        self.export
            .lock()
            .unwrap()
            .hits
            .get(path)
            .copied()
            .unwrap_or_default()
    }
}

/// A computer that promises 100 bytes and sends 50.
async fn short_computer(connections: Arc<AtomicUsize>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            connections.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if socket.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: application/javascript\r\n\
                          content-length: 100\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                let _ = socket.write_all(&[b'x'; 50]).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    addr
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Bench {
    proxy: Proxy,
    cache: StaticCache,
    client: reqwest::Client,
}

/// A listener on a port of its own, with its session cookie.
struct Host {
    id: &'static str,
    port: u16,
    session: String,
}

/// `trusted`: the fake computers (plain HTTP) count as HTTPS ones.
fn bench(dir: &Path, budget: u64, trusted: bool) -> Bench {
    let cache = StaticCache::open_with_budget(dir, budget);
    if trusted {
        cache.trust_plain_http();
    }
    let proxy = Proxy::with_cache(
        AppInfo {
            version: "2.0.0".into(),
            platform: "ios".into(),
            launcher_url: "tauri://localhost/".into(),
        },
        Arc::new(NoHooks),
        cache.clone(),
    );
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
    Bench {
        proxy,
        cache,
        client,
    }
}

impl Bench {
    async fn add(&self, id: &'static str, addr: &str) -> Host {
        let port = free_port();
        self.proxy
            .serve(
                port,
                Target {
                    host_id: id.into(),
                    host_name: "Mac".into(),
                    upstream: Upstream::Direct {
                        base: Url::parse(&format!("http://{addr}")).unwrap(),
                        token: "cdt_phone".into(),
                    },
                },
            )
            .await
            .unwrap();
        let res = self
            .client
            .get(self.proxy.enter_url(id, "/mobile").unwrap())
            .header("sec-fetch-site", "none")
            .header("sec-fetch-mode", "navigate")
            .send()
            .await
            .unwrap();
        let cookie = res.headers()["set-cookie"].to_str().unwrap();
        let session = cookie.split(';').next().unwrap().to_string();
        Host { id, port, session }
    }

    fn request(&self, host: &Host, path: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("http://127.0.0.1:{}{path}", host.port))
            .header("cookie", &host.session)
            .header("sec-fetch-site", "same-origin")
    }

    async fn fetch(&self, host: &Host, path: &str) -> reqwest::Response {
        self.request(host, path).send().await.unwrap()
    }

    async fn body(&self, host: &Host, path: &str) -> Vec<u8> {
        let res = self.fetch(host, path).await;
        assert_eq!(res.status(), 200, "{path}");
        res.bytes().await.unwrap().to_vec()
    }

    /// The WebView loading the computer's document.
    async fn open_page(&self, host: &Host) -> String {
        let res = self
            .request(host, "/mobile")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "document")
            .header("accept-encoding", "gzip, deflate, br")
            .header("if-none-match", "\"seen\"")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        // Passed on as the computer sent it.
        assert_eq!(res.headers()["content-encoding"], "gzip");
        let body = res.bytes().await.unwrap();
        let mut html = String::new();
        flate2::read::GzDecoder::new(&body[..])
            .read_to_string(&mut html)
            .unwrap();
        html
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..250 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

const A_JS: &str = "/_next/static/chunks/a.js";

#[tokio::test]
async fn the_first_fetch_is_kept_and_the_next_served_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let content = b"console.log('a');".repeat(200);
    computer.put(A_JS, &content);
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &computer.addr).await;

    let first = bench.fetch(&host, A_JS).await;
    assert_eq!(first.status(), 200);
    assert_eq!(first.headers()["cache-control"], IMMUTABLE);
    assert_eq!(first.headers()["content-type"], "application/javascript");
    // Decoded by the proxy: the page gets the file itself.
    assert!(first.headers().get("content-encoding").is_none());
    assert_eq!(first.bytes().await.unwrap().to_vec(), content);
    until("the file to be kept", || bench.cache.has(A, A_JS)).await;

    let second = bench.fetch(&host, A_JS).await;
    assert_eq!(second.headers()["cache-control"], IMMUTABLE);
    assert_eq!(
        second.headers()["content-length"],
        content.len().to_string().as_str()
    );
    assert_eq!(second.bytes().await.unwrap().to_vec(), content);
    assert_eq!(computer.hits(A_JS), 1);
    assert_eq!(bench.cache.blob_count(), 1);

    // Another run of the app finds it too.
    bench.cache.flush().await;
    let again = self::bench(dir.path(), DEFAULT_BUDGET, true);
    let host = again.add(A, &computer.addr).await;
    assert_eq!(again.body(&host, A_JS).await, content);
    assert_eq!(computer.hits(A_JS), 1);
}

#[tokio::test]
async fn computers_share_content_but_not_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (Computer::start().await, Computer::start().await);
    let shared = "/_next/static/chunks/shared.js";
    one.put(shared, b"same in both builds");
    two.put(shared, b"same in both builds");
    one.put(A_JS, b"the first computer's");
    two.put(A_JS, b"the second computer's");
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let (a, b) = (bench.add(A, &one.addr).await, bench.add(B, &two.addr).await);

    bench.body(&a, shared).await;
    bench.body(&a, A_JS).await;
    until("the first computer's files", || {
        bench.cache.has(A, shared) && bench.cache.has(A, A_JS)
    })
    .await;
    // The second computer's page gets its own files, from its own computer.
    assert_eq!(bench.body(&b, shared).await, b"same in both builds");
    assert_eq!(bench.body(&b, A_JS).await, b"the second computer's");
    assert_eq!(two.hits(shared), 1);
    assert_eq!(two.hits(A_JS), 1);
    until("the second computer's files", || {
        bench.cache.has(B, shared) && bench.cache.has(B, A_JS)
    })
    .await;
    // One copy of the shared file, one of each computer's own.
    assert_eq!(bench.cache.blob_count(), 3);
    assert_eq!(bench.body(&a, A_JS).await, b"the first computer's");
    assert_eq!(bench.body(&b, A_JS).await, b"the second computer's");
    assert_eq!((one.hits(A_JS), two.hits(A_JS)), (1, 1));
}

#[tokio::test]
async fn a_damaged_answer_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let tampered = "/_next/static/chunks/tampered.js";
    let truncated = "/_next/static/chunks/truncated.js";
    computer.put(tampered, &b"tampered ".repeat(100));
    computer.put(truncated, &b"truncated ".repeat(100));
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &computer.addr).await;

    for path in [tampered, truncated] {
        for _ in 0..2 {
            let res = bench.fetch(&host, path).await;
            // The page sees the load fail rather than a damaged file.
            assert!(res.bytes().await.is_err(), "{path}");
        }
        assert_eq!(computer.hits(path), 2, "{path}");
        assert!(!bench.cache.has(A, path));
    }
    // A file the computer does not have (its index.html stands in).
    let missing = "/_next/static/chunks/missing.js";
    for _ in 0..2 {
        let res = bench.fetch(&host, missing).await;
        assert_eq!(res.headers()["content-type"], "text/html");
    }
    assert_eq!(computer.hits(missing), 2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bench.cache.blob_count(), 0);
}

#[tokio::test]
async fn an_answer_shorter_than_its_length_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let addr = short_computer(connections.clone()).await;
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &addr).await;
    for _ in 0..2 {
        let res = bench.fetch(&host, A_JS).await;
        assert!(res.bytes().await.is_err());
    }
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!bench.cache.has(A, A_JS));
    assert_eq!(bench.cache.blob_count(), 0);
}

#[tokio::test]
async fn range_requests_are_forwarded_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    computer.put(A_JS, b"0123456789");
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &computer.addr).await;
    let res = bench
        .request(&host, A_JS)
        .header("range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 206);
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"0");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!bench.cache.has(A, A_JS));
    assert_eq!(bench.cache.blob_count(), 0);
    // The whole file is kept as usual.
    assert_eq!(bench.body(&host, A_JS).await, b"0123456789");
    assert_eq!(computer.hits(A_JS), 2);
}

#[tokio::test]
async fn plain_http_is_kept_in_memory_and_not_by_the_webview() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    computer.put(A_JS, b"over plain http");
    computer.set_page(r#"<script src="/_next/static/chunks/a.js"></script>{"b":"B1"}"#);
    let bench = bench(dir.path(), DEFAULT_BUDGET, false);
    let host = bench.add(A, &computer.addr).await;

    for _ in 0..2 {
        let res = bench.fetch(&host, A_JS).await;
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert_eq!(res.bytes().await.unwrap().as_ref(), b"over plain http");
        until("the file to be kept", || bench.cache.has(A, A_JS)).await;
    }
    assert_eq!(computer.hits(A_JS), 1);
    let res = bench
        .request(&host, A_JS)
        .header("range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(res.headers()["cache-control"], "no-store");
    // No build is tracked, nothing is fetched ahead, nothing is written.
    let res = bench
        .request(&host, "/mobile")
        .header("sec-fetch-mode", "navigate")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    tokio::time::sleep(Duration::from_millis(100)).await;
    bench.cache.flush().await;
    assert_eq!(bench.cache.current_build(A), None);
    assert_eq!(bench.cache.file_count(), 0);
}

#[tokio::test]
async fn eviction_keeps_the_current_builds() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let old = "/_next/static/chunks/old.js";
    let manifest = "/_next/static/B1/_buildManifest.js";
    let current = "/_next/static/chunks/current.js";
    computer.put(old, &[b'o'; 200]);
    computer.put(manifest, &[b'm'; 200]);
    computer.put(current, &[b'c'; 200]);
    computer.set_page(&format!(
        r#"<script src="{manifest}"></script><script src="{current}"></script>"#
    ));
    // Room for one and a half files.
    let bench = bench(dir.path(), 300, true);
    let host = bench.add(A, &computer.addr).await;

    bench.body(&host, old).await;
    until("the old file", || bench.cache.has(A, old)).await;
    // The document names build B1; its files are fetched ahead.
    bench.open_page(&host).await;
    until("the current build's files", || {
        bench.cache.has(A, manifest) && bench.cache.has(A, current)
    })
    .await;
    assert_eq!(bench.cache.current_build(A).as_deref(), Some("B1"));
    // Over the budget: what B1 does not reference went, B1's own stays.
    assert!(!bench.cache.has(A, old));
    assert_eq!(bench.cache.blob_count(), 2);
    assert_eq!(bench.body(&host, current).await, [b'c'; 200]);
    assert_eq!(bench.body(&host, manifest).await, [b'm'; 200]);
    assert_eq!((computer.hits(manifest), computer.hits(current)), (1, 1));
    bench.body(&host, old).await;
    assert_eq!(computer.hits(old), 2);
}

#[tokio::test]
async fn files_the_document_does_not_reference_are_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let current = "/_next/static/chunks/current.js";
    computer.put(current, &[b'c'; 200]);
    let lazy: Vec<String> = (0..6)
        .map(|n| format!("/_next/static/chunks/lazy{n}.js"))
        .collect();
    for (n, path) in lazy.iter().enumerate() {
        computer.put(path, &[b'0' + n as u8; 100]);
    }
    computer.set_page(&format!(r#"<script src="{current}"></script>{{"b":"B1"}}"#));
    let bench = bench(dir.path(), 300, true);
    let host = bench.add(A, &computer.addr).await;
    bench.open_page(&host).await;
    until("the document's file", || bench.cache.has(A, current)).await;

    // The page asks for paths of its own (lazy chunks, or anything else):
    // they are kept only while they fit, oldest out first.
    for path in &lazy {
        bench.body(&host, path).await;
        until("the file", || bench.cache.has(A, path)).await;
    }
    assert!(bench.cache.has(A, current));
    assert!(!bench.cache.has(A, &lazy[0]));
    assert!(bench.cache.has(A, &lazy[5]));
    // The document's file and one 100-byte file: within the budget.
    assert_eq!(bench.cache.blob_count(), 2);
    bench.body(&host, &lazy[0]).await;
    assert_eq!(computer.hits(&lazy[0]), 2);
    assert_eq!(computer.hits(current), 1);
}

#[tokio::test]
async fn a_gzip_bomb_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let bomb = "/_next/static/chunks/bomb.js";
    // 16 MB of zeros, gzipped by the computer to about 16 KB.
    computer.put(bomb, &vec![0u8; 16 * 1024 * 1024]);
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    bench.cache.set_max_file(1024 * 1024);
    let host = bench.add(A, &computer.addr).await;
    let res = bench.fetch(&host, bomb).await;
    assert_eq!(res.status(), 200);
    assert!(res.bytes().await.is_err());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!bench.cache.has(A, bomb));
    assert_eq!(bench.cache.blob_count(), 0);
}

#[tokio::test]
async fn an_old_builds_chunk_is_still_served_after_the_computer_is_updated() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let first = "/_next/static/chunks/first.js";
    let second = "/_next/static/chunks/second.js";
    computer.put(first, b"build one");
    computer.set_page(&format!(r#"<script src="{first}"></script>{{"b":"B1"}}"#));
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &computer.addr).await;
    bench.open_page(&host).await;
    until("build one's file", || bench.cache.has(A, first)).await;

    // The computer is updated: build two no longer has build one's file.
    computer.take(first);
    computer.put(second, b"build two");
    computer.set_page(&format!(r#"<script src="{second}"></script>{{"b":"B2"}}"#));
    bench.open_page(&host).await;
    until("build two's file", || bench.cache.has(A, second)).await;
    assert_eq!(bench.cache.current_build(A).as_deref(), Some("B2"));

    // A page of build one still open asks for one of its lazy chunks.
    assert_eq!(bench.body(&host, first).await, b"build one");
    assert_eq!(bench.body(&host, second).await, b"build two");
    assert_eq!((computer.hits(first), computer.hits(second)), (1, 1));
    assert_eq!(computer.hits("/mobile"), 2);
}

#[tokio::test]
async fn removing_a_computer_collects_the_content_only_it_used() {
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (Computer::start().await, Computer::start().await);
    let shared = "/_next/static/chunks/shared.js";
    let own = "/_next/static/chunks/own.js";
    one.put(shared, b"shared");
    two.put(shared, b"shared");
    one.put(own, b"only the first computer's");
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let (a, b) = (bench.add(A, &one.addr).await, bench.add(B, &two.addr).await);
    bench.body(&a, shared).await;
    bench.body(&a, own).await;
    bench.body(&b, shared).await;
    until("both computers' files", || {
        bench.cache.has(A, shared) && bench.cache.has(A, own) && bench.cache.has(B, shared)
    })
    .await;
    bench.cache.flush().await;
    let index = dir.path().join("hosts").join(format!("{A}.json"));
    assert!(index.exists());
    assert_eq!(bench.cache.blob_count(), 2);

    bench.proxy.stop(A);
    bench.cache.remove_host(A).await;
    assert!(!index.exists());
    assert!(!bench.cache.has(A, shared) && !bench.cache.has(A, own));
    assert_eq!(bench.cache.blob_count(), 1);
    assert_eq!(bench.body(&b, shared).await, b"shared");
    assert_eq!(two.hits(shared), 1);
}

#[tokio::test]
async fn back_in_the_foreground_a_new_build_is_fetched_ahead() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    let css = "/_next/static/chunks/page.css";
    computer.put(css, b"body{}");
    computer.put(A_JS, b"a");
    computer.set_page(&format!(
        r#"<link rel="stylesheet" href="{css}"><script src="{A_JS}"></script>{{"b":"B7"}}"#
    ));
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &computer.addr).await;
    bench.proxy.prewarm(host.id);
    until("the new build's files", || {
        bench.cache.has(A, css) && bench.cache.has(A, A_JS)
    })
    .await;
    assert_eq!(bench.cache.current_build(A).as_deref(), Some("B7"));
    let res = bench.fetch(&host, css).await;
    assert_eq!(res.headers()["content-type"], "text/css");
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"body{}");
    assert_eq!(computer.hits(css), 1);
    // Already known: nothing more is fetched.
    bench.proxy.prewarm(host.id);
    until("the document again", || computer.hits("/mobile") == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!((computer.hits(css), computer.hits(A_JS)), (1, 1));
}

const CSS: &str = "/_next/static/chunks/page.css";

fn two_file_page(build: &str) -> String {
    format!(
        r#"<link rel="stylesheet" href="{CSS}"><script src="{A_JS}"></script>{{"b":"{build}"}}"#
    )
}

/// A computer whose page is on the phone.
async fn kept(dir: &Path, trusted: bool) -> (Computer, Bench, Host) {
    let computer = Computer::start().await;
    computer.put(CSS, b"body{}");
    computer.put(A_JS, b"a");
    computer.set_page(&two_file_page("B1"));
    let bench = bench(dir, DEFAULT_BUDGET, trusted);
    let host = bench.add(A, &computer.addr).await;
    let seen = Mutex::new(Vec::new());
    bench
        .proxy
        .download(A, |done, total| seen.lock().unwrap().push((done, total)))
        .await;
    if trusted {
        assert_eq!(*seen.lock().unwrap(), [(0, 2), (1, 2), (2, 2)]);
        assert!(bench.cache.has_page(A));
    } else {
        assert!(seen.lock().unwrap().is_empty());
        assert!(!bench.cache.has_page(A));
    }
    (computer, bench, host)
}

impl Bench {
    /// The app opens the computer again.
    async fn enter(&self, host: &Host) {
        let url = self.proxy.enter_url(host.id, "/mobile").unwrap();
        assert_eq!(self.client.get(url).send().await.unwrap().status(), 200);
    }

    async fn document(&self, host: &Host) -> reqwest::Response {
        self.request(host, "/mobile")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "document")
            .send()
            .await
            .unwrap()
    }

    /// Sends the listener's requests to an address nothing answers at.
    async fn cut_off(&self, host: &Host) {
        self.serve(host, &format!("127.0.0.1:{}", free_port())).await;
    }

    async fn serve(&self, host: &Host, addr: &str) {
        let target = Target {
            host_id: host.id.into(),
            host_name: "Mac".into(),
            upstream: Upstream::Direct {
                base: Url::parse(&format!("http://{addr}")).unwrap(),
                token: "cdt_phone".into(),
            },
        };
        self.proxy.serve(host.port, target).await.unwrap();
    }
}

#[tokio::test]
async fn a_computer_opens_from_the_phone_and_reloads_from_itself() {
    let dir = tempfile::tempdir().unwrap();
    let (computer, bench, host) = kept(dir.path(), true).await;
    let asked = computer.hits("/mobile");

    // Opened (`Bench::add` entered it): the phone's copy, not the computer's.
    let res = bench.document(&host).await;
    assert_eq!(res.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(res.text().await.unwrap(), two_file_page("B1"));
    assert_eq!(computer.hits("/mobile"), asked);

    // A reload is for what the computer has now.
    computer.set_page(&two_file_page("B2"));
    let again = bench.open_page(&host).await;
    assert_eq!(again, two_file_page("B2"));
    until("the new document to be kept", || {
        bench.cache.current_build(A).as_deref() == Some("B2")
    })
    .await;
    bench.enter(&host).await;
    let res = bench.document(&host).await;
    assert_eq!(res.text().await.unwrap(), two_file_page("B2"));

    // Out of reach: the phone's copy again, rather than the launcher.
    bench.cut_off(&host).await;
    let res = bench.document(&host).await;
    assert_eq!(res.text().await.unwrap(), two_file_page("B2"));

    // And after the app was started again.
    bench.cache.flush().await;
    let cache = StaticCache::open(dir.path());
    assert!(cache.has_page(A));
    cache.remove_host(A).await;
    assert!(!cache.has_page(A));
    assert_eq!(cache.file_count(), 0);
}

#[tokio::test]
async fn a_page_with_a_file_missing_is_the_computers_to_send() {
    let dir = tempfile::tempdir().unwrap();
    let computer = Computer::start().await;
    computer.put(CSS, b"body{}");
    computer.set_page(&two_file_page("B1"));
    let bench = bench(dir.path(), DEFAULT_BUDGET, true);
    let host = bench.add(A, &computer.addr).await;
    bench.proxy.download(A, |_, _| {}).await;
    assert!(!bench.cache.has_page(A));
    let asked = computer.hits("/mobile");
    assert_eq!(bench.open_page(&host).await, two_file_page("B1"));
    assert_eq!(computer.hits("/mobile"), asked + 1);
    // The next look at the document gets what was missing.
    computer.put(A_JS, b"a");
    bench.proxy.download(A, |_, _| {}).await;
    assert!(bench.cache.has_page(A));
}

#[tokio::test]
async fn a_damaged_or_forgotten_page_is_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    let (_computer, bench, _host) = kept(dir.path(), true).await;
    let file = dir.path().join("pages").join(format!("{A}.html"));
    std::fs::write(&file, b"<html>something else</html>").unwrap();
    assert!(bench.cache.kept_page(A).await.is_none());
    assert!(!bench.cache.has_page(A));
    bench.proxy.download(A, |_, _| {}).await;
    assert!(bench.cache.kept_page(A).await.is_some());
    bench.cache.forget_page(A);
    assert!(!bench.cache.has_page(A));
    assert!(!file.exists());
}

#[tokio::test]
async fn plain_http_keeps_no_page_and_only_drops_an_outdated_one() {
    let dir = tempfile::tempdir().unwrap();
    let (_computer, plain, _host) = kept(dir.path(), false).await;
    assert_eq!(plain.cache.file_count(), 0);

    // Kept from a route that can be trusted, then opened over plain HTTP.
    let (computer, trusted, host) = kept(dir.path(), true).await;
    trusted.cache.inner.trust_plain_http.store(false, Ordering::SeqCst);
    let hits = computer.hits(A_JS);
    let res = trusted.document(&host).await;
    assert_eq!(res.text().await.unwrap(), two_file_page("B1"));
    let res = trusted.fetch(&host, A_JS).await;
    assert_eq!(res.headers()["cache-control"], IMMUTABLE);
    assert_eq!(computer.hits(A_JS), hits);
    // The same document leaves it; another build's drops it, keeping
    // nothing of what came over plain HTTP.
    trusted.proxy.download(A, |_, _| {}).await;
    assert!(trusted.cache.has_page(A));
    computer.set_page(&two_file_page("B2"));
    trusted.proxy.download(A, |_, _| {}).await;
    assert!(!trusted.cache.has_page(A));
    assert_eq!(trusted.cache.current_build(A).as_deref(), Some("B1"));
}

#[tokio::test]
async fn what_the_phone_lacks_waits_until_the_way_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let (computer, bench, host) = kept(dir.path(), true).await;
    computer.put("/_next/static/chunks/lazy.js", b"lazy");
    bench.cut_off(&host).await;
    let settling = bench.proxy.settle(A).unwrap();
    // The page and its files need no way.
    let res = bench.document(&host).await;
    assert_eq!(res.text().await.unwrap(), two_file_page("B1"));
    assert_eq!(bench.body(&host, A_JS).await, b"a");
    // Another file waits, and goes by the way found.
    let lazy = bench.fetch(&host, "/_next/static/chunks/lazy.js");
    tokio::pin!(lazy);
    let early = tokio::time::timeout(Duration::from_millis(200), &mut lazy).await;
    assert!(early.is_err());
    bench.serve(&host, &computer.addr).await;
    drop(settling);
    let res = lazy.await;
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"lazy");
}
