//! The HTTP half of the bridge: an `HTTP_OPEN` stream becomes an origin-form
//! request to the app router, its response goes back as `RESP_OPEN` and
//! `DATA`.
//!
//! Header values cross the tunnel as JSON strings holding one character per
//! byte (U+0000–U+00FF), which is how a browser's `Headers` represents them,
//! so values that are not ASCII survive unchanged in both directions.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::response::Response;
use axum::Router;
use codeg_relay_proto::{Flags, Frame, HttpOpen, Op, RespOpen, MAX_FRAME_PAYLOAD, STREAM_WINDOW};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::uri::PathAndQuery;
use http::{Method, Request, StatusCode, Uri, Version};
use http_body::SizeHint;
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use super::state::Consume;
use super::{push_data, Inner, RelayDeviceId};
use crate::web::relay_guard::RELAY_HOST;

/// Request headers passed on to the router; everything else is dropped.
const FORWARDED_REQUEST_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "accept",
    "accept-language",
    "range",
    "if-none-match",
    "if-modified-since",
    "if-range",
];

/// Response headers passed back to the Device; everything else is dropped
/// (`set-cookie` and the hop-by-hop headers among them). `content-encoding`
/// passes only as the `gzip` the Device asked for (see [`asks_for_gzip`]).
const FORWARDED_RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "content-disposition",
    "content-range",
    "accept-ranges",
    "etag",
    "last-modified",
    "cache-control",
    "location",
];

/// Codeg's own headers pass both ways.
const CODEG_HEADER_PREFIX: &str = "x-codeg-";

/// Request `DATA` on its way to the router's body.
pub(super) enum BodyChunk {
    /// Credited when the router reads it (or when it is dropped).
    Data(Bytes, Consume),
    /// The Device's `FIN`.
    End,
}

/// A request ready for its body.
pub(super) struct Prepared {
    request: Request<()>,
    content_length: Option<u64>,
    pub head: bool,
}

impl Prepared {
    pub fn into_request(self, body: Option<mpsc::UnboundedReceiver<BodyChunk>>) -> Request<Body> {
        let body = match body {
            Some(rx) => Body::new(RequestBody {
                rx,
                expected: self.content_length,
                received: 0,
                finished: false,
            }),
            None => Body::empty(),
        };
        self.request.map(|()| body)
    }
}

fn forwarded_request_header(name: &str) -> bool {
    FORWARDED_REQUEST_HEADERS.contains(&name) || name.starts_with(CODEG_HEADER_PREFIX)
}

fn forwarded_response_header(name: &str) -> bool {
    FORWARDED_RESPONSE_HEADERS.contains(&name) || name.starts_with(CODEG_HEADER_PREFIX)
}

/// Whether a Device's `accept-encoding` takes `gzip` (and not with `q=0`).
/// The Shell asks for it on every request but a range, and decodes the body
/// itself: the router then compresses text answers as it does for a browser,
/// which makes the App's first load through a relay several times smaller.
/// Any other encoding is never asked of the router.
fn asks_for_gzip(value: &str) -> bool {
    value.split(',').any(|item| {
        let mut parts = item.split(';');
        let coding = parts.next().unwrap_or("").trim();
        coding.eq_ignore_ascii_case("gzip")
            && !parts.any(|param| {
                param
                    .trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            })
    })
}

/// A header value as the JSON string the Shell hands to `Headers`.
fn latin1_string(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// The bytes of a header value received as a JSON string; `None` if it holds
/// a character above U+00FF.
fn latin1_bytes(value: &str) -> Option<Vec<u8>> {
    value
        .chars()
        .map(|c| u8::try_from(u32::from(c)).ok())
        .collect()
}

/// Builds the request an `HTTP_OPEN` describes, or the status to refuse it
/// with: malformed method, target or headers, and any `Upgrade` (WebSockets
/// go through `WS_OPEN`), answer 400. The request carries `device` as an
/// extension.
pub(super) fn prepare(
    open: &HttpOpen,
    has_body: bool,
    bearer: &HeaderValue,
    device: RelayDeviceId,
) -> Result<Prepared, StatusCode> {
    let bad = StatusCode::BAD_REQUEST;
    let method = Method::from_bytes(open.method.as_bytes()).map_err(|_| bad)?;
    if method == Method::CONNECT {
        return Err(bad);
    }
    if !open.path.starts_with('/') || open.path.contains(['?', '#']) || open.query.contains('#') {
        return Err(bad);
    }
    let target = if open.query.is_empty() {
        open.path.clone()
    } else {
        format!("{}?{}", open.path, open.query)
    };
    let path_and_query = PathAndQuery::try_from(target).map_err(|_| bad)?;
    let uri = Uri::from(path_and_query);

    let mut headers = HeaderMap::new();
    let mut gzip = false;
    for (name, value) in &open.headers {
        let name = name.to_ascii_lowercase();
        if name == "upgrade" {
            return Err(bad);
        }
        if name == "accept-encoding" {
            gzip |= asks_for_gzip(value);
            continue;
        }
        if !forwarded_request_header(&name) {
            continue;
        }
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad)?;
        let value = latin1_bytes(value).ok_or(bad)?;
        let value = HeaderValue::from_bytes(&value).map_err(|_| bad)?;
        headers.append(name, value);
    }

    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let content_length = match (lengths.next(), lengths.next()) {
        (None, _) => None,
        (Some(value), None) => {
            let text = value.to_str().map_err(|_| bad)?;
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad);
            }
            Some(text.parse::<u64>().map_err(|_| bad)?)
        }
        (Some(_), Some(_)) => return Err(bad),
    };
    if !has_body && content_length.is_some_and(|length| length != 0) {
        return Err(bad);
    }

    headers.insert(header::AUTHORIZATION, bearer.clone());
    // A part of an encoded body is no part of the file.
    let gzip = gzip && !headers.contains_key(header::RANGE);
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static(if gzip { "gzip" } else { "identity" }),
    );
    headers.insert(header::HOST, HeaderValue::from_static(RELAY_HOST));

    let head = method == Method::HEAD;
    let mut request = Request::new(());
    *request.method_mut() = method;
    *request.uri_mut() = uri;
    *request.version_mut() = Version::HTTP_11;
    *request.headers_mut() = headers;
    request.extensions_mut().insert(device);
    Ok(Prepared {
        request,
        content_length,
        head,
    })
}

/// Whether `request` asks the router for a gzip body (set by [`prepare`]).
fn gzip_requested<B>(request: &Request<B>) -> bool {
    request
        .headers()
        .get(header::ACCEPT_ENCODING)
        .is_some_and(|value| value.as_bytes() == b"gzip")
}

/// The headers of a response as `RESP_OPEN` carries them. `gzip`: the
/// request asked for a gzip body, so a `content-encoding: gzip` passes.
pub(super) fn response_headers(headers: &HeaderMap, gzip: bool) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, value)| {
            forwarded_response_header(name.as_str())
                || (gzip
                    && name.as_str() == header::CONTENT_ENCODING.as_str()
                    && value.as_bytes() == b"gzip")
        })
        .map(|(name, value)| {
            let value = latin1_string(value.as_bytes());
            let value = if *name == header::LOCATION {
                relative_location(&value)
            } else {
                value
            };
            (name.as_str().to_owned(), value)
        })
        .collect()
}

/// A `Location` that points at the Host itself (the bridge gives every
/// request `host: relay.invalid`, so that is the name the router builds
/// absolute URLs with) becomes a path, which the Shell resolves against its
/// own origin. Relative and foreign locations stay as they are.
pub(super) fn relative_location(location: &str) -> String {
    let parsed = if location.starts_with("//") {
        url::Url::parse(&format!("http:{location}"))
    } else {
        url::Url::parse(location)
    };
    let Ok(url) = parsed else {
        return location.to_owned();
    };
    if !url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(RELAY_HOST))
    {
        return location.to_owned();
    }
    // One leading slash only: `//x` would leave the Shell's origin.
    let mut relative = format!("/{}", url.path().trim_start_matches('/'));
    if let Some(query) = url.query() {
        relative.push('?');
        relative.push_str(query);
    }
    if let Some(fragment) = url.fragment() {
        relative.push('#');
        relative.push_str(fragment);
    }
    relative
}

/// The task of one HTTP stream.
pub(super) async fn run(
    inner: Arc<Inner>,
    id: u32,
    request: Result<Request<Body>, StatusCode>,
    head: bool,
    router: Router,
    cancel: CancellationToken,
) {
    tokio::select! {
        _ = cancel.cancelled() => {}
        _ = respond(&inner, id, request, head, router) => {}
    }
}

async fn respond(
    inner: &Arc<Inner>,
    id: u32,
    request: Result<Request<Body>, StatusCode>,
    head: bool,
    router: Router,
) {
    let request = match request {
        Ok(request) => request,
        Err(status) => {
            send_head(inner, id, status.as_u16(), Vec::new(), true);
            return;
        }
    };
    let gzip = gzip_requested(&request);
    let response = call_router(router, request).await;
    let (parts, body) = response.into_parts();
    let status = parts.status.as_u16();
    if !(200..=599).contains(&status) {
        // Never 1xx: the router sees no upgrade through this path.
        send_head(
            inner,
            id,
            StatusCode::BAD_GATEWAY.as_u16(),
            Vec::new(),
            true,
        );
        return;
    }
    let no_body = head || matches!(status, 204 | 205 | 304);
    let headers = response_headers(&parts.headers, gzip);
    if !send_head(inner, id, status, headers, no_body) || no_body {
        return;
    }
    pump_body(inner, id, body).await;
}

async fn call_router(mut router: Router, request: Request<Body>) -> Response {
    use tower_service::Service;

    let ready =
        std::future::poll_fn(|cx| <Router as Service<Request<Body>>>::poll_ready(&mut router, cx))
            .await;
    if let Err(never) = ready {
        match never {}
    }
    match <Router as Service<Request<Body>>>::call(&mut router, request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// Queues `RESP_OPEN`; `true` when the body should follow.
fn send_head(
    inner: &Inner,
    id: u32,
    status: u16,
    headers: Vec<(String, String)>,
    fin: bool,
) -> bool {
    let flags = if fin { Flags::FIN } else { Flags::NONE };
    match Frame::json(Op::RespOpen, flags, id, &RespOpen { status, headers }) {
        Ok(frame) if frame.payload.len() <= MAX_FRAME_PAYLOAD => {
            inner.with_state(|state| state.push(id, frame, None, fin)) && !fin
        }
        _ => {
            // Headers too large for one frame: answer 502 without them.
            tracing::warn!("[RELAY] stream {id}: response headers do not fit one frame");
            let fallback = RespOpen {
                status: StatusCode::BAD_GATEWAY.as_u16(),
                headers: Vec::new(),
            };
            match Frame::json(Op::RespOpen, Flags::FIN, id, &fallback) {
                Ok(frame) => {
                    inner.with_state(|state| state.push(id, frame, None, true));
                }
                Err(_) => {
                    inner.with_state(|state| state.reset_stream(id));
                }
            }
            false
        }
    }
}

/// Streams the response body as `DATA`, at most as far ahead of the window
/// as the stream's queue allows.
async fn pump_body(inner: &Inner, id: u32, mut body: Body) {
    let queue = Arc::new(Semaphore::new(STREAM_WINDOW as usize));
    loop {
        let next =
            std::future::poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut body), cx)).await;
        match next {
            None => {
                push_data(inner, id, &[], Flags::NONE, true, true, &queue).await;
                return;
            }
            Some(Err(err)) => {
                tracing::debug!("[RELAY] stream {id}: response body failed: {err}");
                inner.with_state(|state| state.reset_stream(id));
                return;
            }
            Some(Ok(frame)) => {
                // Trailers have no place in the tunnel.
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                let end = http_body::Body::is_end_stream(&body);
                if data.is_empty() && !end {
                    continue;
                }
                if !push_data(inner, id, &data, Flags::NONE, end, true, &queue).await || end {
                    return;
                }
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum RequestBodyError {
    #[error("the request body was abandoned")]
    Aborted,
    #[error("the request body does not match its Content-Length")]
    Length,
}

/// A request body fed by the Device's `DATA` frames. Each chunk is credited
/// back as the router reads it, so a route that reads slowly (or not at
/// all) holds the Device back by its window, not by Host memory.
struct RequestBody {
    rx: mpsc::UnboundedReceiver<BodyChunk>,
    expected: Option<u64>,
    received: u64,
    finished: bool,
}

impl http_body::Body for RequestBody {
    type Data = Bytes;
    type Error = RequestBodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, RequestBodyError>>> {
        let this = &mut *self;
        if this.finished {
            return Poll::Ready(None);
        }
        match this.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(BodyChunk::Data(bytes, consume))) => {
                drop(consume);
                this.received += bytes.len() as u64;
                if this.expected.is_some_and(|length| this.received > length) {
                    this.finished = true;
                    return Poll::Ready(Some(Err(RequestBodyError::Length)));
                }
                Poll::Ready(Some(Ok(http_body::Frame::data(bytes))))
            }
            Poll::Ready(Some(BodyChunk::End)) => {
                this.finished = true;
                if this.expected.is_some_and(|length| this.received != length) {
                    Poll::Ready(Some(Err(RequestBodyError::Length)))
                } else {
                    Poll::Ready(None)
                }
            }
            // The stream was reset or the tunnel ended mid-body.
            Poll::Ready(None) => {
                this.finished = true;
                Poll::Ready(Some(Err(RequestBodyError::Aborted)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.finished
    }

    fn size_hint(&self) -> SizeHint {
        match self.expected {
            Some(length) => SizeHint::with_exact(length.saturating_sub(self.received)),
            None => SizeHint::default(),
        }
    }
}
