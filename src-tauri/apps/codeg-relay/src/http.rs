//! The relay's HTTP surface (protocol §2): discovery, health, metrics, the
//! embedded Shell and the three WebSocket endpoints.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::header::{
    HeaderValue, ACCEPT, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HOST,
    IF_NONE_MATCH, REFERRER_POLICY, RETRY_AFTER, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use codeg_relay_proto::{is_valid_host_id, V1Info, MAX_NOISE_MESSAGE, PROTOCOL_VERSION};
use include_dir::{include_dir, Dir};
use serde::{Deserialize, Serialize};

use crate::config::is_dns_label;
use crate::metrics::{DATA_TICKETS, RATE_LIMITED};
use crate::ws::refuse_ws;
use crate::{control, device, Admission, Relay};

/// The Shell bundle (`scripts/build-relay-shell.mjs` writes it).
static SHELL: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/shell");

pub(crate) const SHELL_CSP: &str = "default-src 'self'; connect-src 'self' wss: https:; frame-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; worker-src 'self'; frame-ancestors 'self'; base-uri 'none'; object-src 'none'";
const SERVICE_WORKER_ALLOWED: &str = "service-worker-allowed";
const X_FORWARDED_FOR: &str = "x-forwarded-for";

/// The app name on home screens; with a computer name it becomes
/// `Codeg · <name>`.
const APP_NAME: &str = "Codeg";
/// Longest computer name (in characters) the manifest takes.
const MANIFEST_NAME_MAX: usize = 40;
/// `short_name` (the label under a home screen icon) gets this many
/// characters of the computer name.
const MANIFEST_SHORT_NAME_MAX: usize = 12;
/// The Shell's background in light mode (`--background` in `shell.css`,
/// `theme-color` in `index.html`). A manifest has no dark variant.
const MANIFEST_COLOR: &str = "#ffffff";

struct Asset {
    body: &'static [u8],
    content_type: &'static str,
    etag: String,
}

fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn collect(dir: &'static Dir<'static>, out: &mut HashMap<String, Asset>) {
    for file in dir.files() {
        let path = file.path().to_string_lossy().replace('\\', "/");
        let digest = codeg_relay_proto::sha256(file.contents());
        let etag = format!("\"{}\"", codeg_relay_proto::b64u_encode(&digest[..12]));
        out.insert(
            path.clone(),
            Asset {
                body: file.contents(),
                content_type: content_type(&path),
                etag,
            },
        );
    }
    for sub in dir.dirs() {
        collect(sub, out);
    }
}

fn assets() -> &'static HashMap<String, Asset> {
    static ASSETS: OnceLock<HashMap<String, Asset>> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let mut map = HashMap::new();
        collect(&SHELL, &mut map);
        map
    })
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// A Shell file with validators: everything is `no-cache` (names are not
/// content-hashed, and a new relay version must reach browsers at once),
/// so browsers revalidate with the ETag.
fn asset_response(path: &str, request: &HeaderMap) -> Option<Response> {
    let asset = assets().get(path)?;
    let etag = HeaderValue::from_str(&asset.etag).ok()?;
    let not_modified = request
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|tag| {
            let tag = tag.trim();
            tag == "*" || tag.trim_start_matches("W/") == asset.etag
        });
    let mut response = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut response = Response::new(Body::from(asset.body));
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(asset.content_type));
        response
    };
    let headers = response.headers_mut();
    headers.insert(ETAG, etag);
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if asset.content_type.starts_with("text/html") {
        headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(SHELL_CSP));
    }
    Some(response)
}

/// The request's host name: the `Host` header (as a reverse proxy passes it
/// on), else the URI's authority; without a port, lowercase, without a
/// trailing dot.
fn request_host(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    let raw = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| uri.authority().map(|authority| authority.as_str()))?;
    // Bracketed IPv6 literals never name a page; a host name has no `:`.
    if raw.starts_with('[') {
        return None;
    }
    let name = raw.split(':').next().unwrap_or_default();
    Some(name.trim_end_matches('.').to_ascii_lowercase())
}

/// Whether `host` is a page address `<hostId>.<label>.<page_domain>`: a
/// well-formed host id, then one DNS label (the region), then the domain.
pub(crate) fn is_page_host(host: &str, page_domain: &str) -> bool {
    let Some(rest) = host
        .strip_suffix(page_domain)
        .and_then(|rest| rest.strip_suffix('.'))
    else {
        return false;
    };
    match rest.split_once('.') {
        Some((host_id, label)) => is_valid_host_id(host_id) && is_dns_label(label),
        None => false,
    }
}

/// Whether this request may get a Shell document (the page, its service
/// worker, its manifest): always on relays without `--page-domain`, else
/// only on page addresses — under that domain ([`is_page_host`]) or under a
/// `shellDomain` of the region catalog, whatever its domain — so the node's
/// own name and bare addresses never run a Host's Codeg.
fn serves_shell(relay: &Relay, headers: &HeaderMap, uri: &Uri) -> bool {
    match relay.page_domain.as_deref() {
        None => true,
        Some(domain) => request_host(headers, uri)
            .is_some_and(|host| is_page_host(&host, domain) || is_catalog_page(relay, &host)),
    }
}

/// Whether `host` is `<hostId>.<shellDomain>` of a region in the catalog.
fn is_catalog_page(relay: &Relay, host: &str) -> bool {
    let (Some(regions), Some((host_id, domain))) = (&relay.regions, host.split_once('.')) else {
        return false;
    };
    is_valid_host_id(host_id) && regions.is_shell_domain(domain)
}

async fn shell_asset(
    State(relay): State<Arc<Relay>>,
    Path(path): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if path.contains("..") || path.contains('\\') {
        return not_found();
    }
    if path == "sw.js" && !serves_shell(&relay, &headers, &uri) {
        return not_found();
    }
    let Some(mut response) = asset_response(&format!("__relay/{path}"), &headers) else {
        return not_found();
    };
    if path == "sw.js" {
        response
            .headers_mut()
            .insert(SERVICE_WORKER_ALLOWED, HeaderValue::from_static("/"));
    }
    response
}

/// Any other `GET`: the Shell page for browsers navigating to any path,
/// 404 for everything else.
async fn fallback(
    State(relay): State<Arc<Relay>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found();
    }
    let wants_html = headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.to_ascii_lowercase().contains("text/html"));
    if !wants_html || !serves_shell(&relay, &headers, &uri) {
        return not_found();
    }
    asset_response("index.html", &headers).unwrap_or_else(not_found)
}

async fn v1_info(State(relay): State<Arc<Relay>>) -> Response {
    let info = V1Info {
        protocol: PROTOCOL_VERSION,
        features: relay.features(),
        auth: relay.auth_mode().as_str().to_owned(),
        version: crate::VERSION.to_owned(),
    };
    ([(CACHE_CONTROL, "no-store")], Json(info)).into_response()
}

#[derive(Deserialize)]
struct ManifestQuery {
    name: Option<String>,
}

#[derive(Serialize)]
struct ManifestIcon {
    src: &'static str,
    sizes: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    purpose: &'static str,
}

#[derive(Serialize)]
struct Manifest {
    id: &'static str,
    name: String,
    short_name: String,
    start_url: &'static str,
    scope: &'static str,
    display: &'static str,
    theme_color: &'static str,
    background_color: &'static str,
    icons: [ManifestIcon; 4],
}

const fn icon(src: &'static str, sizes: &'static str, purpose: &'static str) -> ManifestIcon {
    ManifestIcon {
        src,
        sizes,
        kind: "image/png",
        purpose,
    }
}

/// A computer name as the manifest shows it: control characters removed,
/// surrounding whitespace trimmed, at most [`MANIFEST_NAME_MAX`]
/// characters. `None` when nothing is left.
fn manifest_host_name(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let name: String = cleaned.trim().chars().take(MANIFEST_NAME_MAX).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

fn manifest(host_name: Option<&str>) -> Manifest {
    let (name, short_name) = match host_name.and_then(manifest_host_name) {
        Some(host) => {
            let short: String = host.chars().take(MANIFEST_SHORT_NAME_MAX).collect();
            (format!("{APP_NAME} · {host}"), short.trim_end().to_owned())
        }
        None => (APP_NAME.to_owned(), APP_NAME.to_owned()),
    };
    Manifest {
        id: "/",
        name,
        short_name,
        start_url: "/",
        scope: "/",
        display: "standalone",
        theme_color: MANIFEST_COLOR,
        background_color: MANIFEST_COLOR,
        icons: [
            icon("/__relay/icon-192.png", "192x192", "any"),
            icon("/__relay/icon-512.png", "512x512", "any"),
            icon("/__relay/icon-maskable-192.png", "192x192", "maskable"),
            icon("/__relay/icon-maskable-512.png", "512x512", "maskable"),
        ],
    }
}

/// `GET /__relay/manifest.webmanifest[?name=<computer name>]`: the Shell
/// links it with the paired computer's name so home screen icons of
/// several computers can be told apart. The name only ever reaches the
/// JSON through serde, so it cannot break out of its string.
async fn web_manifest(
    State(relay): State<Arc<Relay>>,
    uri: Uri,
    headers: HeaderMap,
    query: Result<Query<ManifestQuery>, QueryRejection>,
) -> Response {
    if !serves_shell(&relay, &headers, &uri) {
        return not_found();
    }
    let name = query.ok().and_then(|Query(query)| query.name);
    let body = match serde_json::to_vec(&manifest(name.as_deref())) {
        Ok(body) => body,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    (
        [
            (CONTENT_TYPE, "application/manifest+json"),
            (CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

/// `GET /__relay/regions`: the region catalog as last fetched, verbatim;
/// 404 on relays without one (self-hosted) and before the first fetch.
async fn regions(State(relay): State<Arc<Relay>>) -> Response {
    match relay.regions.as_ref().and_then(|regions| regions.current()) {
        Some(body) => (
            [
                (CONTENT_TYPE, "application/json"),
                (CACHE_CONTROL, "no-store"),
            ],
            body,
        )
            .into_response(),
        None => ([(CACHE_CONTROL, "no-store")], not_found()).into_response(),
    }
}

async fn ping() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn healthz() -> Response {
    ([(CACHE_CONTROL, "no-store")], "ok").into_response()
}

async fn metrics(State(relay): State<Arc<Relay>>) -> Response {
    (
        [
            (CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
        ],
        relay.render_metrics(),
    )
        .into_response()
}

/// The client address used for per-IP limits: the socket peer, or with
/// `--trust-proxy` the rightmost `X-Forwarded-For` entry (the one the
/// proxy in front of the relay appended).
pub(crate) struct ClientIp(pub IpAddr);

pub(crate) fn rightmost_forwarded_for(headers: &HeaderMap) -> Option<IpAddr> {
    let last = headers.get_all(X_FORWARDED_FOR).iter().next_back()?;
    let entry = last.to_str().ok()?.rsplit(',').next()?.trim();
    entry
        .parse::<IpAddr>()
        .ok()
        .or_else(|| entry.parse::<SocketAddr>().ok().map(|addr| addr.ip()))
}

impl FromRequestParts<Arc<Relay>> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        relay: &Arc<Relay>,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let forwarded = if relay.trust_proxy {
            rightmost_forwarded_for(&parts.headers)
        } else {
            None
        };
        Ok(ClientIp(
            forwarded
                .or(peer)
                .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        ))
    }
}

/// Read buffer of each WebSocket. tungstenite's default (128 KiB) is
/// allocated per socket and zeroed on every read; frames here are at most
/// one Noise message (64 KiB) and usually far smaller.
const WS_READ_BUFFER: usize = 16 * 1024;

/// Frames are capped at one Noise message; control frames are checked
/// against their smaller limit after reading.
fn limit(ws: WebSocketUpgrade) -> WebSocketUpgrade {
    ws.max_message_size(MAX_NOISE_MESSAGE)
        .max_frame_size(MAX_NOISE_MESSAGE)
        .read_buffer_size(WS_READ_BUFFER)
}

/// The HTTP answer to a socket refused before its upgrade: 503 when the
/// relay is full, 429 when the client's address is over its limits.
fn refused(relay: &Relay, refusal: crate::Refusal) -> Response {
    relay.metrics.inc(RATE_LIMITED, &[("scope", refusal.scope)]);
    (
        refusal.status,
        [(CACHE_CONTROL, "no-store"), (RETRY_AFTER, "5")],
        refusal.status.canonical_reason().unwrap_or("refused"),
    )
        .into_response()
}

/// Admits a socket before upgrading it (`preauth`: the client address whose
/// pre-auth limits it counts under, `None` for an exempt one). A refused
/// socket is answered in HTTP and never upgraded, so it costs no task.
/// `run` owns the admission: its socket slot must live exactly as long as
/// the WebSocket (a Host data socket hands both over to its Device).
fn upgrade<F, Fut>(
    relay: Arc<Relay>,
    preauth: Option<IpAddr>,
    ws: WebSocketUpgrade,
    run: F,
) -> Response
where
    F: FnOnce(Arc<Relay>, axum::extract::ws::WebSocket, Admission) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let admission = match relay.admit_socket(preauth) {
        Ok(admission) => admission,
        Err(refusal) => return refused(&relay, refusal),
    };
    limit(ws).on_upgrade(move |ws| run(relay, ws, admission))
}

async fn ws_host(
    State(relay): State<Arc<Relay>>,
    ClientIp(ip): ClientIp,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade(relay, Some(ip), ws, |relay, ws, admission| async move {
        // The socket counts for as long as the control connection runs.
        let Admission {
            socket: _socket,
            preauth,
        } = admission;
        control::control_socket(relay, ws, preauth).await;
    })
}

/// A Host data connection is worth upgrading only for a Device that waits
/// for it: such a connection skips the pre-auth limits (its Host is already
/// logged in, and connection ids are unguessable), and one for anything
/// else is refused (4401) at once without counting against the address.
async fn ws_data(
    State(relay): State<Arc<Relay>>,
    Path(conn_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if !relay.hub.has_pending(&conn_id) {
        relay.metrics.inc(DATA_TICKETS, &[("result", "rejected")]);
        return upgrade(relay, None, ws, |relay, mut socket, _admission| async move {
            let _live = relay.live_guard();
            refuse_ws(
                &mut socket,
                codeg_relay_proto::close::BAD_CREDENTIAL,
                "invalid ticket",
            )
            .await;
        });
    }
    upgrade(relay, None, ws, move |relay, socket, admission| {
        device::data_socket(relay, socket, conn_id, admission.socket)
    })
}

async fn ws_device(
    State(relay): State<Arc<Relay>>,
    ClientIp(ip): ClientIp,
    Path(host_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let key = crate::limits::ip_key(ip);
    upgrade(relay, Some(ip), ws, move |relay, socket, admission| async move {
        // Held through the splice: `device_socket` returns when it ends.
        let Admission {
            socket: _socket,
            preauth,
        } = admission;
        device::device_socket(relay, socket, host_id, key, preauth).await;
    })
}

async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// The public router. `/metrics` is never on it (only on
/// `--metrics-listen`): it answers 404 here whatever the request accepts.
pub fn app(relay: Arc<Relay>) -> Router {
    Router::new()
        .route("/v1", get(v1_info))
        .route("/v1/ping", get(ping))
        .route("/healthz", get(healthz))
        .route("/v1/host", get(ws_host))
        .route("/v1/host/data/{conn_id}", get(ws_data))
        .route("/v1/connect/{host_id}", get(ws_device))
        .route("/sw.js", get(|| async { not_found() }))
        .route("/metrics", get(|| async { not_found() }))
        // Static routes win over the catch-all below.
        .route("/__relay/manifest.webmanifest", get(web_manifest))
        .route("/__relay/regions", get(regions))
        .route("/__relay/{*path}", get(shell_asset))
        .fallback(fallback)
        .layer(axum::middleware::map_response(security_headers))
        .with_state(relay)
}

/// The router of `--metrics-listen`.
pub fn metrics_app(relay: Arc<Relay>) -> Router {
    Router::new()
        .route("/metrics", get(metrics))
        .fallback(|| async { not_found() })
        .layer(axum::middleware::map_response(security_headers))
        .with_state(relay)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("__relay/shell.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("__relay/shell.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("__relay/icon.svg"), "image/svg+xml");
        assert_eq!(content_type("__relay/blob"), "application/octet-stream");
    }

    #[test]
    fn forwarded_for_takes_the_rightmost_entry() {
        let mut headers = HeaderMap::new();
        headers.append(
            X_FORWARDED_FOR,
            HeaderValue::from_static("1.1.1.1, 2.2.2.2"),
        );
        headers.append(
            X_FORWARDED_FOR,
            HeaderValue::from_static("3.3.3.3,  4.4.4.4 "),
        );
        assert_eq!(
            rightmost_forwarded_for(&headers),
            Some("4.4.4.4".parse().unwrap())
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            X_FORWARDED_FOR,
            HeaderValue::from_static("[2001:db8::1]:443"),
        );
        assert_eq!(
            rightmost_forwarded_for(&headers),
            Some("2001:db8::1".parse().unwrap())
        );
        let mut headers = HeaderMap::new();
        headers.insert(X_FORWARDED_FOR, HeaderValue::from_static("garbage"));
        assert_eq!(rightmost_forwarded_for(&headers), None);
    }

    #[test]
    fn manifest_names() {
        let plain = manifest(None);
        assert_eq!(
            (plain.name.as_str(), plain.short_name.as_str()),
            ("Codeg", "Codeg")
        );
        let blank = manifest(Some(" \u{0}\t\n "));
        assert_eq!(
            (blank.name.as_str(), blank.short_name.as_str()),
            ("Codeg", "Codeg")
        );

        let named = manifest(Some("  Work\u{7}station\r\n  "));
        assert_eq!(named.name, "Codeg · Workstation");
        assert_eq!(named.short_name, "Workstation");

        // 40 characters at most (not bytes), the short name 12.
        let long = "数".repeat(50);
        let named = manifest(Some(&long));
        assert_eq!(named.name, format!("Codeg · {}", "数".repeat(40)));
        assert_eq!(named.short_name, "数".repeat(12));

        // Quotes, backslashes and markup stay inside the JSON string.
        let tricky = r#"a"b\c</script>"#;
        let json = serde_json::to_string(&manifest(Some(tricky))).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["name"], format!("Codeg · {tricky}"));
        assert_eq!(parsed["short_name"], "a\"b\\c</scrip");
        assert_eq!(parsed["display"], "standalone");
        assert_eq!(parsed["icons"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn csp_forbids_framing_base_and_plugins() {
        for directive in [
            "frame-ancestors 'self'",
            "base-uri 'none'",
            "object-src 'none'",
        ] {
            assert!(SHELL_CSP.contains(directive), "{directive}");
        }
    }

    #[test]
    fn page_hosts() {
        const ID: &str = "abcdefghijklmnopqrstuvwxya";
        let domain = "relay.codeg.app";
        assert!(is_page_host(&format!("{ID}.kr.relay.codeg.app"), domain));
        assert!(is_page_host(&format!("{ID}.us-west.relay.codeg.app"), domain));
        // The node's own name, the region entry and the bare domain.
        assert!(!is_page_host("kr-1.relay.codeg.app", domain));
        assert!(!is_page_host("kr.relay.codeg.app", domain));
        assert!(!is_page_host("relay.codeg.app", domain));
        // Two labels between the host id and the domain, or none.
        assert!(!is_page_host(&format!("{ID}.a.kr.relay.codeg.app"), domain));
        assert!(!is_page_host(&format!("{ID}.relay.codeg.app"), domain));
        // Not a host id: wrong length or alphabet.
        assert!(!is_page_host("abcdefghijklmnopqrstuvwxy.kr.relay.codeg.app", domain));
        assert!(!is_page_host("0bcdefghijklmnopqrstuvwxyz.kr.relay.codeg.app", domain));
        // Another domain that merely ends the same way.
        assert!(!is_page_host(&format!("{ID}.kr.xrelay.codeg.app"), domain));
        assert!(!is_page_host(&format!("{ID}.kr.relay.codeg.app.evil.com"), domain));
        assert!(!is_page_host(&format!("{ID}.-kr.relay.codeg.app"), domain));
    }

    #[test]
    fn request_hosts_lose_port_case_and_trailing_dot() {
        let uri: Uri = "/".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("ABC.Kr.Relay.Codeg.App.:443"));
        assert_eq!(
            request_host(&headers, &uri).as_deref(),
            Some("abc.kr.relay.codeg.app")
        );
        headers.insert(HOST, HeaderValue::from_static("[::1]:8080"));
        assert_eq!(request_host(&headers, &uri), None);
        let uri: Uri = "http://Node.Example.com:8080/x".parse().unwrap();
        assert_eq!(
            request_host(&HeaderMap::new(), &uri).as_deref(),
            Some("node.example.com")
        );
    }

    #[test]
    fn shell_bundle_has_the_entry_points() {
        assert!(assets().contains_key("index.html"));
        assert!(assets().contains_key("__relay/sw.js"));
        assert!(assets().contains_key("__relay/shell.js"));
    }
}
