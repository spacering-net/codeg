//! `GET /__relay/regions`: the SpaceRing region catalog, fetched from
//! `RELAY_REGIONS_URL` by a local stand-in and served verbatim.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use codeg_relay::{start_local, Config, LocalRelay, RelayError};
use reqwest::header::{CACHE_CONTROL, CONTENT_TYPE};

use crate::common::*;

#[derive(Clone)]
struct CatalogState {
    reply: Arc<Mutex<(StatusCode, String)>>,
    hits: Arc<AtomicUsize>,
}

struct CatalogServer {
    addr: SocketAddr,
    state: CatalogState,
}

impl CatalogServer {
    fn url(&self) -> String {
        format!("http://{}/api/client/v1/relay/regions", self.addr)
    }

    fn reply(&self, status: StatusCode, body: String) {
        *self.state.reply.lock().expect("reply") = (status, body);
    }

    fn hits(&self) -> usize {
        self.state.hits.load(Ordering::SeqCst)
    }

    /// Waits until a fetch that started after this call has finished
    /// (fetches run one after another).
    async fn wait_fetch(&self) {
        let start = self.hits();
        let deadline = tokio::time::Instant::now() + STEP;
        while self.hits() < start + 2 {
            assert!(tokio::time::Instant::now() < deadline, "no fetch");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn serve_catalog(State(state): State<CatalogState>) -> Response {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let (status, body) = state.reply.lock().expect("reply").clone();
    (status, [("content-type", "application/json")], body).into_response()
}

async fn catalog_server(status: StatusCode, body: String) -> CatalogServer {
    let state = CatalogState {
        reply: Arc::new(Mutex::new((status, body))),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/api/client/v1/relay/regions", get(serve_catalog))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind catalog");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    CatalogServer { addr, state }
}

/// A catalog valid under the production rules, as SpaceRing serves it.
fn catalog(rev: u64) -> String {
    serde_json::json!({
        "v": 1,
        "rev": rev,
        "regions": [
            {
                "id": "cn",
                "name": "Mainland China",
                "names": {"zh-CN": "中国大陆"},
                "api": "https://cn.spacering.net",
                "shellDomain": "cn.relay.codeg.app",
                "nodes": [
                    {"id": "cn-1", "url": "https://cn-1.relay.codeg.app"},
                    {"id": "cn-2", "url": "https://cn-2.relay.codeg.app", "weight": 2}
                ]
            },
            {
                "id": "jp",
                "name": "Japan",
                "names": {"zh-CN": "日本"},
                "api": "https://spacering.net",
                "shellDomain": "jp.relay.codeg.app",
                "nodes": [{"id": "jp-1", "url": "https://jp-1.relay.codeg.app"}]
            }
        ]
    })
    .to_string()
}

/// Valid JSON that breaks the rules (unknown format version).
fn invalid_catalog() -> String {
    catalog(9).replacen("\"v\":1", "\"v\":2", 1)
}

fn regions_config(url: String) -> Config {
    let mut config = config();
    config.regions_url = Some(url);
    config.tuning.regions_refresh = Duration::from_millis(100);
    config
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// `(status, cache-control, content-type, body)` of `/__relay/regions`.
async fn get_regions(relay: &LocalRelay) -> (StatusCode, Option<String>, Option<String>, String) {
    let response = client()
        .get(relay.http_url("/__relay/regions"))
        .send()
        .await
        .expect("regions");
    let header = |name: reqwest::header::HeaderName| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let cache = header(CACHE_CONTROL);
    let content_type = header(CONTENT_TYPE);
    let status = StatusCode::from_u16(response.status().as_u16()).expect("status");
    let body = response.text().await.expect("body");
    (status, cache, content_type, body)
}

/// Waits for the first successful fetch and returns the served body.
async fn wait_served(relay: &LocalRelay) -> String {
    let deadline = tokio::time::Instant::now() + STEP;
    loop {
        let (status, cache, content_type, body) = get_regions(relay).await;
        if status == StatusCode::OK {
            assert_eq!(cache.as_deref(), Some("no-store"));
            assert_eq!(content_type.as_deref(), Some("application/json"));
            return body;
        }
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(tokio::time::Instant::now() < deadline, "never served");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_catalog_is_served_verbatim() {
    let served = catalog(7);
    let server = catalog_server(StatusCode::OK, served.clone()).await;
    let relay = start(regions_config(server.url())).await;
    assert_eq!(wait_served(&relay).await, served);

    // A newer catalog replaces it.
    let newer = catalog(8);
    server.reply(StatusCode::OK, newer.clone());
    server.wait_fetch().await;
    assert_eq!(get_regions(&relay).await.3, newer);
}

#[tokio::test]
async fn pages_are_served_under_every_shell_domain_of_the_catalog() {
    const HOST_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";
    let served = catalog(7).replace("jp.relay.codeg.app", "example.com");
    let server = catalog_server(StatusCode::OK, served).await;
    let mut config = regions_config(server.url());
    // Where the pages were before: still served, listed or not.
    config.page_domain = Some("old.example".into());
    let relay = start(config).await;
    wait_served(&relay).await;
    for (host, status) in [
        (format!("{HOST_ID}.example.com"), StatusCode::OK),
        (format!("{HOST_ID}.cn.relay.codeg.app"), StatusCode::OK),
        (format!("{HOST_ID}.kr.old.example"), StatusCode::OK),
        // The region entry, a node, another label, no host id.
        ("example.com".into(), StatusCode::NOT_FOUND),
        ("jp-1.relay.codeg.app".into(), StatusCode::NOT_FOUND),
        (format!("{HOST_ID}.x.example.com"), StatusCode::NOT_FOUND),
        ("www.example.com".into(), StatusCode::NOT_FOUND),
        (format!("{HOST_ID}.example.org"), StatusCode::NOT_FOUND),
    ] {
        for path in ["/", "/__relay/sw.js"] {
            let response = client()
                .get(relay.http_url(path))
                .header(reqwest::header::HOST, &host)
                .header(reqwest::header::ACCEPT, "text/html")
                .send()
                .await
                .expect("page");
            assert_eq!(
                response.status().as_u16(),
                status.as_u16(),
                "{path} on {host}"
            );
        }
    }
}

#[tokio::test]
async fn failed_invalid_or_older_fetches_keep_the_last_good_catalog() {
    let served = catalog(7);
    let server = catalog_server(StatusCode::OK, served.clone()).await;
    let relay = start(regions_config(server.url())).await;
    assert_eq!(wait_served(&relay).await, served);

    for (status, body) in [
        (StatusCode::INTERNAL_SERVER_ERROR, "oops".to_owned()),
        (StatusCode::OK, "not json".to_owned()),
        (StatusCode::OK, invalid_catalog()),
        (StatusCode::OK, catalog(6)),
        (StatusCode::OK, "x".repeat(70_000)),
    ] {
        server.reply(status, body);
        server.wait_fetch().await;
        let (status, cache, _, body) = get_regions(&relay).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache.as_deref(), Some("no-store"));
        assert_eq!(body, served);
    }
}

#[tokio::test]
async fn nothing_valid_ever_fetched_is_not_found() {
    let server = catalog_server(StatusCode::OK, invalid_catalog()).await;
    let relay = start(regions_config(server.url())).await;
    server.wait_fetch().await;
    let (status, cache, _, _) = get_regions(&relay).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(cache.as_deref(), Some("no-store"));

    // Nothing listens here.
    let relay = start(regions_config(dead_url().await)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(get_regions(&relay).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_catalog_url_must_be_https_or_loopback() {
    let result = start_local(regions_config(
        "http://spacering.net/api/client/v1/relay/regions".into(),
    ))
    .await;
    assert!(matches!(result, Err(RelayError::RegionsUrl(_))));
}

/// An address nothing listens on.
async fn dead_url() -> String {
    let unused = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}/regions", unused.local_addr().expect("addr"));
    drop(unused);
    url
}

/// Waits until `<dir>/regions.json` holds `body`.
async fn wait_stored(dir: &std::path::Path, body: &str) {
    let path = dir.join("regions.json");
    let deadline = tokio::time::Instant::now() + STEP;
    while std::fs::read_to_string(&path).ok().as_deref() != Some(body) {
        assert!(tokio::time::Instant::now() < deadline, "never stored");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_last_good_catalog_survives_a_restart_while_the_source_is_down() {
    let dir = tempfile::tempdir().expect("tempdir");
    let served = catalog(7);
    let server = catalog_server(StatusCode::OK, served.clone()).await;
    let mut config = regions_config(server.url());
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    assert_eq!(wait_served(&relay).await, served);
    wait_stored(dir.path(), &served).await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.path().join("regions.json"))
            .expect("stored")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    relay.shutdown().await.expect("shutdown");

    // Restarted with SpaceRing unreachable: served from the stored copy at
    // once, before any fetch could have succeeded.
    let mut config = regions_config(dead_url().await);
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    let (status, cache, _, body) = get_regions(&relay).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("no-store"));
    assert_eq!(body, served);
}

#[tokio::test]
async fn a_stored_catalog_that_breaks_the_rules_is_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("regions.json"), invalid_catalog()).expect("write");
    let mut config = regions_config(dead_url().await);
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    assert_eq!(get_regions(&relay).await.0, StatusCode::NOT_FOUND);
}
