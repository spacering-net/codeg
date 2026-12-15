//! The relay's HTTP surface (protocol §2): discovery, health, metrics, the
//! embedded Shell and the three WebSocket endpoints.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, FromRequestParts, Path, State};
use axum::http::header::{
    HeaderValue, ACCEPT, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use codeg_relay_proto::{V1Info, MAX_NOISE_MESSAGE, PROTOCOL_VERSION};
use include_dir::{include_dir, Dir};

use crate::limits::PreAuthPermit;
use crate::metrics::RATE_LIMITED;
use crate::ws::close_ws;
use crate::{control, device, Relay};

/// The Shell bundle (`scripts/build-relay-shell.mjs` writes it).
static SHELL: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/shell");

pub(crate) const SHELL_CSP: &str = "default-src 'self'; connect-src 'self' wss: https:; frame-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; worker-src 'self'";
const SERVICE_WORKER_ALLOWED: &str = "service-worker-allowed";
const X_FORWARDED_FOR: &str = "x-forwarded-for";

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

async fn shell_asset(Path(path): Path<String>, headers: HeaderMap) -> Response {
    if path.contains("..") || path.contains('\\') {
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
async fn fallback(method: Method, headers: HeaderMap) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found();
    }
    let wants_html = headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.to_ascii_lowercase().contains("text/html"));
    if !wants_html {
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

/// Frames are capped at one Noise message; control frames are checked
/// against their smaller limit after reading.
fn limit(ws: WebSocketUpgrade) -> WebSocketUpgrade {
    ws.max_message_size(MAX_NOISE_MESSAGE)
        .max_frame_size(MAX_NOISE_MESSAGE)
}

/// Accepts the upgrade either way: a refused socket is closed with 4429 so
/// clients see the protocol's close code rather than an HTTP error.
fn upgrade<F, Fut>(relay: Arc<Relay>, ip: IpAddr, ws: WebSocketUpgrade, run: F) -> Response
where
    F: FnOnce(Arc<Relay>, axum::extract::ws::WebSocket, PreAuthPermit) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let admission = relay.admit_socket(ip);
    limit(ws).on_upgrade(move |mut socket| async move {
        match admission {
            Ok(permit) => run(relay, socket, permit).await,
            Err(scope) => {
                relay.metrics.inc(RATE_LIMITED, &[("scope", scope)]);
                close_ws(
                    &mut socket,
                    codeg_relay_proto::close::RATE_LIMITED,
                    "rate limited",
                )
                .await;
            }
        }
    })
}

async fn ws_host(
    State(relay): State<Arc<Relay>>,
    ClientIp(ip): ClientIp,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade(relay, ip, ws, control::control_socket)
}

async fn ws_data(
    State(relay): State<Arc<Relay>>,
    ClientIp(ip): ClientIp,
    Path(conn_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade(relay, ip, ws, move |relay, socket, permit| {
        device::data_socket(relay, socket, conn_id, permit)
    })
}

async fn ws_device(
    State(relay): State<Arc<Relay>>,
    ClientIp(ip): ClientIp,
    Path(host_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let key = crate::limits::ip_key(ip);
    upgrade(relay, ip, ws, move |relay, socket, permit| {
        device::device_socket(relay, socket, host_id, key, permit)
    })
}

async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// The public router.
pub fn app(relay: Arc<Relay>) -> Router {
    let mut router = Router::new()
        .route("/v1", get(v1_info))
        .route("/v1/ping", get(ping))
        .route("/healthz", get(healthz))
        .route("/v1/host", get(ws_host))
        .route("/v1/host/data/{conn_id}", get(ws_data))
        .route("/v1/connect/{host_id}", get(ws_device))
        .route("/sw.js", get(|| async { not_found() }))
        .route("/__relay/{*path}", get(shell_asset));
    if !relay.metrics_separate {
        router = router.route("/metrics", get(metrics));
    }
    router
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
    fn shell_bundle_has_the_entry_points() {
        assert!(assets().contains_key("index.html"));
        assert!(assets().contains_key("__relay/sw.js"));
        assert!(assets().contains_key("__relay/shell.js"));
    }
}
