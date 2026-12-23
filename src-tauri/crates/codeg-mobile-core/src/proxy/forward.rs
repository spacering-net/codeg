//! Forwarding a page's request to its computer.
//!
//! The request leaves with the computer's own address in `Origin` and
//! `Referer`, this phone's device token in `Authorization` (whatever the page
//! sent is dropped), and only the computer's own cookies ([`cookies`]). The
//! body streams both ways: uploads are not buffered, and the answer goes to
//! the WebView as it arrives (event streams, long downloads). A WebSocket
//! handshake is forwarded as one; once the computer switches protocols, the
//! two connections are spliced byte for byte. Static files go through the
//! proxy's own cache ([`cache`]), which also reads the build of the
//! `/mobile` document on its way.

use futures_util::TryStreamExt;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::StatusCode;
use http_body_util::{BodyDataStream, BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use url::Url;

use super::cache::{self, Fetcher, Route, StaticCache};
use super::guard::{is_websocket_upgrade, own_origin};
use super::{
    cookies, full, is_document_navigation, native, AppInfo, Body, BoxError, Clients, Target,
    Upstream,
};
use crate::direct::base_string;

/// Headers that describe one connection, not the message: never forwarded.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Response headers the WebView must not get from a computer: they would
/// act on the whole loopback host, which every computer's page shares
/// (`Clear-Site-Data` would wipe every computer's storage), or are about
/// the computer's own address (`Alt-Svc`, HSTS).
pub(super) const RESPONSE_DROPPED: &[&str] =
    &["strict-transport-security", "alt-svc", "clear-site-data"];

pub(super) fn is_hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP.contains(&name.as_str())
}

pub(super) async fn forward(
    app: &AppInfo,
    clients: &Clients,
    cache: &StaticCache,
    target: &Target,
    port: u16,
    mut req: Request<Incoming>,
) -> Response<Body> {
    let fetcher = || Fetcher {
        clients: clients.clone(),
        target: target.clone(),
        port,
    };
    let route = cache.route(req.method(), req.uri(), req.headers(), target);
    match route {
        Route::Asset => return cache.serve_asset(app, fetcher(), req).await,
        Route::Page => cache::ask_for_whole_page(req.headers_mut()),
        Route::UncachedAsset | Route::Other => {}
    }
    let res = match &target.upstream {
        Upstream::Direct { base, token } => {
            direct(app, clients, target, base, token, port, req).await
        }
        Upstream::Relay { connection } => super::tunnel::forward(app, connection, target, req).await,
    };
    match route {
        Route::Page => cache.watch_page(fetcher(), res),
        Route::UncachedAsset => cache.uncached_asset(target, res),
        Route::Asset | Route::Other => res,
    }
}

/// The request headers the computer gets.
fn upstream_headers(
    incoming: &HeaderMap,
    host_id: &str,
    base: &Url,
    token: &str,
    port: u16,
) -> HeaderMap {
    let own = own_origin(port);
    let base = base_string(base);
    let mut headers = HeaderMap::with_capacity(incoming.len() + 2);
    for (name, value) in incoming {
        if is_hop_by_hop(name)
            || matches!(
                *name,
                header::HOST
                    | header::COOKIE
                    | header::AUTHORIZATION
                    | header::ORIGIN
                    | header::REFERER
            )
        {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    let cookie = cookies::outbound_cookie(
        incoming
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok()),
        host_id,
    );
    if let Some(value) = cookie.and_then(|c| HeaderValue::from_str(&c).ok()) {
        headers.insert(header::COOKIE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
        headers.insert(header::AUTHORIZATION, value);
    }
    // The guard admitted only this port's own Origin.
    if incoming.contains_key(header::ORIGIN) {
        if let Some(origin) = Url::parse(&base)
            .ok()
            .map(|u| u.origin().ascii_serialization())
        {
            if let Ok(value) = HeaderValue::from_str(&origin) {
                headers.insert(header::ORIGIN, value);
            }
        }
    }
    if let Some(referer) = incoming.get(header::REFERER).and_then(|v| v.to_str().ok()) {
        if let Some(rest) = referer.strip_prefix(own.as_str()) {
            if let Ok(value) = HeaderValue::from_str(&format!("{base}{rest}")) {
                headers.insert(header::REFERER, value);
            }
        }
    }
    headers
}

/// A redirect to the computer's own address points at the listener instead.
fn rewrite_location(location: &str, base: &str, own: &str) -> Option<String> {
    let rest = location.strip_prefix(base)?;
    (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?'))
        .then(|| format!("{own}{rest}"))
}

/// The response headers the WebView gets.
pub(super) fn downstream_headers(
    incoming: &HeaderMap,
    host_id: &str,
    base: &Url,
    port: u16,
) -> HeaderMap {
    let own = own_origin(port);
    let base = base_string(base);
    let mut headers = HeaderMap::with_capacity(incoming.len());
    for (name, value) in incoming {
        if is_hop_by_hop(name) || RESPONSE_DROPPED.contains(&name.as_str()) {
            continue;
        }
        if *name == header::SET_COOKIE {
            let renamed = value
                .to_str()
                .ok()
                .and_then(|v| cookies::inbound_set_cookie(v, host_id))
                .and_then(|v| HeaderValue::from_str(&v).ok());
            if let Some(renamed) = renamed {
                headers.append(header::SET_COOKIE, renamed);
            }
            continue;
        }
        if *name == header::LOCATION {
            if let Some(rewritten) = value
                .to_str()
                .ok()
                .and_then(|v| rewrite_location(v, &base, &own))
                .and_then(|v| HeaderValue::from_str(&v).ok())
            {
                headers.append(header::LOCATION, rewritten);
                continue;
            }
        }
        headers.append(name.clone(), value.clone());
    }
    headers
}

/// The computer could not be reached. The page's own document (a reload, or
/// the page restored after the app was away) goes back to the launcher, which
/// shows why and offers to try again or pick another computer; the page's
/// other requests get a `502` its own error handling deals with.
pub(super) fn unreachable(
    app: &AppInfo,
    target: &Target,
    headers: &HeaderMap,
    code: &'static str,
) -> Response<Body> {
    let mut res = if is_document_navigation(headers) {
        native::to_launcher_with_error(app, &target.host_id, code)
    } else {
        Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-codeg-native-error", code)
            .body(full("The computer could not be reached"))
            .expect("static response")
    };
    res.extensions_mut().insert(NotFromComputer {
        refused: matches!(code, "revoked" | "unauthorized"),
    });
    res
}

/// Tells the page that its request did not leave the phone: sending it again
/// cannot make the computer do anything twice. Without this, an
/// [`unreachable`] computer may have got the request and only its answer was
/// lost.
pub(super) fn never_sent(mut res: Response<Body>) -> Response<Body> {
    res.headers_mut()
        .insert("x-codeg-native-unsent", HeaderValue::from_static("1"));
    res
}

/// Marks an answer the proxy made up in place of the computer's: the
/// launcher page that stands in for an unreachable computer's document is
/// not that computer's build.
#[derive(Clone, Copy, Debug)]
pub(super) struct NotFromComputer {
    /// The computer no longer lets this phone in.
    pub refused: bool,
}

fn bad_gateway(
    app: &AppInfo,
    target: &Target,
    headers: &HeaderMap,
    err: &reqwest::Error,
) -> Response<Body> {
    tracing::warn!(target: "codeg_mobile::proxy", "the computer did not answer: {err}");
    let code = if crate::direct::is_local_network_denied(err) {
        "local_network"
    } else {
        "unreachable"
    };
    let res = unreachable(app, target, headers, code);
    if err.is_connect() {
        never_sent(res)
    } else {
        res
    }
}

pub(super) fn has_body(headers: &HeaderMap) -> bool {
    let declared_empty = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0");
    !declared_empty
        && (headers.contains_key(header::CONTENT_LENGTH)
            || headers.contains_key(header::TRANSFER_ENCODING))
}

async fn direct(
    app: &AppInfo,
    clients: &Clients,
    target: &Target,
    base: &Url,
    token: &str,
    port: u16,
    mut req: Request<Incoming>,
) -> Response<Body> {
    let host_id = target.host_id.as_str();
    let path_and_query = req.uri().path_and_query().map_or("/", |p| p.as_str());
    let url = format!("{}{path_and_query}", base_string(base));
    let mut headers = upstream_headers(req.headers(), host_id, base, token, port);

    if is_websocket_upgrade(req.headers()) {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        let on_upgrade = hyper::upgrade::on(&mut req);
        let res = match clients.upgrade.get(&url).headers(headers).send().await {
            Ok(res) => res,
            Err(err) => return bad_gateway(app, target, req.headers(), &err),
        };
        if res.status() != StatusCode::SWITCHING_PROTOCOLS {
            return respond(res, host_id, base, port);
        }
        let mut builder = Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
        if let Some(out) = builder.headers_mut() {
            *out = downstream_headers(res.headers(), host_id, base, port);
            out.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            out.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        }
        tokio::spawn(async move {
            let upstream = match res.upgrade().await {
                Ok(io) => io,
                Err(err) => {
                    tracing::warn!(target: "codeg_mobile::proxy", "computer's WebSocket: {err}");
                    return;
                }
            };
            let downstream = match on_upgrade.await {
                Ok(io) => io,
                Err(err) => {
                    tracing::debug!(target: "codeg_mobile::proxy", "page's WebSocket: {err}");
                    return;
                }
            };
            let mut upstream = upstream;
            let mut downstream = TokioIo::new(downstream);
            if let Err(err) = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await {
                tracing::debug!(target: "codeg_mobile::proxy", "WebSocket ended: {err}");
            }
        });
        return builder.body(full("")).expect("static response");
    }

    let mut request = clients
        .http
        .request(req.method().clone(), &url)
        .headers(headers);
    let request_headers = req.headers().clone();
    if has_body(req.headers()) {
        let stream = BodyDataStream::new(req.into_body());
        request = request.body(reqwest::Body::wrap_stream(stream));
    }
    match request.send().await {
        Ok(res) => respond(res, host_id, base, port),
        Err(err) => bad_gateway(app, target, &request_headers, &err),
    }
}

fn respond(res: reqwest::Response, host_id: &str, base: &Url, port: u16) -> Response<Body> {
    let mut builder = Response::builder().status(res.status());
    if let Some(out) = builder.headers_mut() {
        *out = downstream_headers(res.headers(), host_id, base, port);
    }
    let stream = res
        .bytes_stream()
        .map_ok(Frame::data)
        .map_err(|err| -> BoxError { Box::new(err) });
    builder
        .body(BodyExt::boxed_unsync(StreamBody::new(stream)))
        .expect("headers copied from a valid response")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef";
    const PORT: u16 = 41234;

    fn map(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[test]
    fn the_computer_gets_its_own_address_and_this_phones_token() {
        let base = Url::parse("https://codeg.example.com/codeg").unwrap();
        let out = upstream_headers(
            &map(&[
                ("host", "127.0.0.1:41234"),
                ("origin", "http://127.0.0.1:41234"),
                ("referer", "http://127.0.0.1:41234/mobile?c=1"),
                ("authorization", "Bearer from-the-page"),
                (
                    "cookie",
                    "lang=en; codeg_native_41234=s; codeg_h0123456789abcdef_sid=1",
                ),
                ("connection", "keep-alive"),
                ("accept-encoding", "gzip, br"),
                ("x-codeg-request", "1"),
            ]),
            ID,
            &base,
            "cdt_token",
            PORT,
        );
        assert_eq!(out.get("authorization").unwrap(), "Bearer cdt_token");
        assert_eq!(out.get("origin").unwrap(), "https://codeg.example.com");
        assert_eq!(
            out.get("referer").unwrap(),
            "https://codeg.example.com/codeg/mobile?c=1"
        );
        assert_eq!(out.get("cookie").unwrap(), "lang=en; sid=1");
        assert_eq!(out.get("accept-encoding").unwrap(), "gzip, br");
        assert_eq!(out.get("x-codeg-request").unwrap(), "1");
        assert!(out.get("host").is_none());
        assert!(out.get("connection").is_none());
    }

    #[test]
    fn the_webview_gets_the_computers_answer_confined_to_its_port() {
        let base = Url::parse("http://10.0.0.2:3080").unwrap();
        let out = downstream_headers(
            &map(&[
                ("content-type", "text/html"),
                ("set-cookie", "sid=1; Secure"),
                ("set-cookie", "b=2"),
                ("location", "http://10.0.0.2:3080/login?x=1"),
                ("clear-site-data", "\"*\""),
                ("strict-transport-security", "max-age=1"),
                ("transfer-encoding", "chunked"),
            ]),
            ID,
            &base,
            PORT,
        );
        let cookies: Vec<_> = out.get_all("set-cookie").iter().collect();
        assert_eq!(
            cookies,
            [
                "codeg_h0123456789abcdef_sid=1; Path=/; HttpOnly",
                "codeg_h0123456789abcdef_b=2; Path=/; HttpOnly"
            ]
        );
        assert_eq!(
            out.get("location").unwrap(),
            "http://127.0.0.1:41234/login?x=1"
        );
        assert_eq!(out.get("content-type").unwrap(), "text/html");
        for gone in [
            "clear-site-data",
            "strict-transport-security",
            "transfer-encoding",
        ] {
            assert!(out.get(gone).is_none(), "{gone}");
        }
    }

    #[test]
    fn redirects_elsewhere_are_left_alone() {
        let own = "http://127.0.0.1:41234";
        assert_eq!(
            rewrite_location("/login", "http://10.0.0.2:3080", own),
            None
        );
        assert_eq!(
            rewrite_location("https://github.com/x", "http://10.0.0.2:3080", own),
            None
        );
        // Another port that merely starts the same.
        assert_eq!(
            rewrite_location("http://10.0.0.2:30801/x", "http://10.0.0.2:3080", own),
            None
        );
        assert_eq!(
            rewrite_location("http://10.0.0.2:3080", "http://10.0.0.2:3080", own).as_deref(),
            Some(own)
        );
    }

    #[test]
    fn only_requests_with_a_body_send_one() {
        assert!(!has_body(&map(&[])));
        assert!(!has_body(&map(&[("content-length", "0")])));
        assert!(has_body(&map(&[("content-length", "12")])));
        assert!(has_body(&map(&[("transfer-encoding", "chunked")])));
    }
}
