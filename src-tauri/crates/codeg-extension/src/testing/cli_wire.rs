//! A fake Codeg runtime for the CLI's online extension commands (stream C2):
//! an HTTP/1.1 server on `127.0.0.1:<random port>` that answers like a
//! runtime's local listener.
//!
//! - `POST /api/health` and `POST /api/cli_hello` answer as a real runtime
//!   does: the hello proof is computed with the token, so the CLI's runtime
//!   check passes, and the capabilities include
//!   [`crate::cli_wire::CLI_CAPABILITY`]. By default the proof is the one
//!   for a `--url` / `CODEG_URL` connection (port left out);
//!   [`FakeCliServer::set_port_bound_hello`] switches to the discovery-file
//!   form.
//! - Every other `/api/…` route needs `Authorization: Bearer <token>`
//!   (401 otherwise) and answers with the replies queued for it
//!   ([`FakeCliServer::reply`], first in first out), then with its sticky
//!   reply ([`FakeCliServer::reply_always`]), else 404. Errors use the CLI's
//!   error body.
//! - Every request is recorded ([`FakeCliServer::requests`]).
//!
//! One request per connection (`Connection: close`); bodies need a
//! `Content-Length`. Runs on plain threads and stops when dropped.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use codeg_protocol::cli_run::hello;
use codeg_protocol::cli_run::wire::{
    BuildKind, ErrorBody, ErrorInfo, HelloRequest, HelloResponse, RuntimeKind, Subtype, API_VERSION,
};
use serde::Serialize;
use serde_json::Value;

use crate::cli_wire::{API_PREFIX, CLI_CAPABILITY};

/// The token a [`FakeCliServer`] expects.
pub const FAKE_CLI_TOKEN: &str = "fake-cli-token";

/// The version the fake runtime reports.
pub const FAKE_RUNTIME_VERSION: &str = "0.0.0-fake";

/// How long a connection waits for the request before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Largest request body the fake reads.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// One answer of the fake runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeReply {
    /// The HTTP status.
    pub status: u16,
    /// The JSON body.
    pub body: Value,
}

impl FakeReply {
    /// `200` with `body`.
    pub fn ok(body: impl Serialize) -> Self {
        Self {
            status: 200,
            body: serde_json::to_value(body).unwrap_or(Value::Null),
        }
    }

    /// An error answer with the CLI's error body: `subtype`
    /// `error_usage` for a 4xx status, `error_during_execution` otherwise.
    pub fn error(status: u16, code: &str, message: &str) -> Self {
        let subtype = if (400..500).contains(&status) {
            Subtype::ErrorUsage
        } else {
            Subtype::ErrorDuringExecution
        };
        let body = ErrorBody {
            subtype,
            error: ErrorInfo {
                code: code.to_owned(),
                message: message.to_owned(),
                next_steps: Vec::new(),
            },
        };
        Self {
            status,
            body: serde_json::to_value(body).unwrap_or(Value::Null),
        }
    }
}

/// One request the fake runtime received.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedRequest {
    /// The request path, e.g. `/api/cli_ext_list`.
    pub path: String,
    /// Whether it carried the right bearer token.
    pub authorized: bool,
    /// Its JSON body (`null` when empty or not JSON).
    pub body: Value,
}

#[derive(Default)]
struct State {
    queued: BTreeMap<String, VecDeque<FakeReply>>,
    sticky: BTreeMap<String, FakeReply>,
    requests: Vec<RecordedRequest>,
    port_bound_hello: bool,
}

/// The fake runtime.
pub struct FakeCliServer {
    port: u16,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl FakeCliServer {
    /// Binds `127.0.0.1:0` and serves until dropped.
    ///
    /// # Errors
    ///
    /// The bind error.
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let accept = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let state = Arc::clone(&state);
                    std::thread::spawn(move || serve(stream, port, &state));
                }
            })
        };
        Ok(Self {
            port,
            state,
            stop,
            accept: Some(accept),
        })
    }

    /// The bound port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `http://127.0.0.1:<port>`: what `--url` / `CODEG_URL` should be.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The token the server expects ([`FAKE_CLI_TOKEN`]).
    pub fn token(&self) -> &'static str {
        FAKE_CLI_TOKEN
    }

    /// Queues one reply for `route` (a [`crate::cli_wire::route`] constant,
    /// or any path under `/api`).
    pub fn reply(&self, route: &str, reply: FakeReply) {
        self.lock()
            .queued
            .entry(route.to_owned())
            .or_default()
            .push_back(reply);
    }

    /// Sets the reply `route` gets whenever its queue is empty.
    pub fn reply_always(&self, route: &str, reply: FakeReply) {
        self.lock().sticky.insert(route.to_owned(), reply);
    }

    /// Answers hello with the discovery-file proof (bound to the port)
    /// instead of the `--url` one.
    pub fn set_port_bound_hello(&self, bound: bool) {
        self.lock().port_bound_hello = bound;
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.lock().requests.clone()
    }

    /// The bodies of the requests to `route`, in order.
    pub fn bodies(&self, route: &str) -> Vec<Value> {
        let path = format!("{API_PREFIX}{route}");
        self.lock()
            .requests
            .iter()
            .filter(|request| request.path == path)
            .map(|request| request.body.clone())
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for FakeCliServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

struct ParsedRequest {
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> io::Result<ParsedRequest> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(_method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed request line",
        ));
    };
    let path = target.split('?').next().unwrap_or(target).to_owned();
    let mut content_length = 0usize;
    let mut authorization = None;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().unwrap_or(0);
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.to_owned());
        }
    }
    if content_length > MAX_BODY_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;
    Ok(ParsedRequest {
        path,
        authorization,
        body,
    })
}

fn serve(mut stream: TcpStream, port: u16, state: &Mutex<State>) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let Ok(request) = read_request(&stream) else {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    };
    let reply = answer(&request, port, state);
    let body = serde_json::to_vec(&reply.body).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.status,
        reason_phrase(reply.status),
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn answer(request: &ParsedRequest, port: u16, state: &Mutex<State>) -> FakeReply {
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    let authorized = request
        .authorization
        .as_deref()
        .is_some_and(|value| value == format!("Bearer {FAKE_CLI_TOKEN}"));
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    state.requests.push(RecordedRequest {
        path: request.path.clone(),
        authorized,
        body: body.clone(),
    });

    let health = format!("{API_PREFIX}/health");
    let hello_path = format!("{API_PREFIX}/cli_hello");
    if request.path == health {
        return FakeReply::ok(serde_json::json!({
            "status": "ok",
            "version": FAKE_RUNTIME_VERSION
        }));
    }
    if request.path == hello_path {
        let Ok(hello_request) = serde_json::from_value::<HelloRequest>(body) else {
            return FakeReply::error(400, "invalid_request", "malformed hello");
        };
        let bound = state.port_bound_hello.then_some(port);
        return FakeReply::ok(HelloResponse {
            proof: hello::proof(FAKE_CLI_TOKEN, &hello_request.nonce, bound),
            runtime: RuntimeKind::Server,
            build: BuildKind::current(),
            version: FAKE_RUNTIME_VERSION.to_owned(),
            api_version: API_VERSION,
            capabilities: vec!["run".to_owned(), CLI_CAPABILITY.to_owned()],
        });
    }
    if !authorized {
        return FakeReply::error(401, "unauthorized", "missing or wrong token");
    }
    let Some(route) = request.path.strip_prefix(API_PREFIX) else {
        return FakeReply::error(404, "not_found", "not under /api");
    };
    if let Some(reply) = state
        .queued
        .get_mut(route)
        .and_then(|queue| queue.pop_front())
    {
        return reply;
    }
    if let Some(reply) = state.sticky.get(route) {
        return reply.clone();
    }
    FakeReply::error(404, "not_found", "no reply set for this route")
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_wire::{route, ListExtensionsResponse, UninstallResponse};
    use serde_json::json;

    /// A minimal blocking client: one POST, returns the status and the JSON
    /// body.
    fn post(server: &FakeCliServer, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let payload = serde_json::to_vec(&body).expect("body");
        let mut head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            server.port(),
            payload.len()
        );
        if let Some(token) = token {
            head.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).expect("head");
        stream.write_all(&payload).expect("payload");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("response");
        let (head, body) = response.split_once("\r\n\r\n").expect("head end");
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status");
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    #[test]
    fn cli_wire_fake_hello_proves_the_token() {
        let server = FakeCliServer::start().expect("start");
        let (status, body) = post(
            &server,
            "/api/cli_hello",
            None,
            json!({ "nonce": "abc123", "clientVersion": "1.0.0", "apiVersion": API_VERSION }),
        );
        assert_eq!(status, 200);
        let answer: HelloResponse = serde_json::from_value(body).expect("hello");
        assert!(hello::verify(FAKE_CLI_TOKEN, "abc123", None, &answer.proof));
        assert!(answer.capabilities.iter().any(|c| c == CLI_CAPABILITY));

        server.set_port_bound_hello(true);
        let (_, body) = post(
            &server,
            "/api/cli_hello",
            None,
            json!({ "nonce": "n2", "clientVersion": "1.0.0", "apiVersion": API_VERSION }),
        );
        let answer: HelloResponse = serde_json::from_value(body).expect("hello");
        assert!(hello::verify(
            FAKE_CLI_TOKEN,
            "n2",
            Some(server.port()),
            &answer.proof
        ));
    }

    #[test]
    fn cli_wire_fake_routes_answer_queued_then_sticky_replies() {
        let server = FakeCliServer::start().expect("start");
        server.reply(
            route::LIST,
            FakeReply::ok(ListExtensionsResponse {
                extensions: Vec::new(),
            }),
        );
        server.reply_always(
            route::UNINSTALL,
            FakeReply::ok(UninstallResponse { removed: true }),
        );

        let path = crate::cli_wire::url_path(route::LIST);
        let (status, body) = post(&server, &path, Some(server.token()), json!({}));
        assert_eq!(status, 200);
        assert_eq!(body, json!({ "extensions": [] }));
        // The queued reply is used up: no sticky one for this route.
        let (status, _) = post(&server, &path, Some(server.token()), json!({}));
        assert_eq!(status, 404);

        let uninstall = crate::cli_wire::url_path(route::UNINSTALL);
        for _ in 0..2 {
            let (status, body) = post(
                &server,
                &uninstall,
                Some(server.token()),
                json!({ "id": "acme.jira" }),
            );
            assert_eq!(status, 200);
            assert_eq!(body, json!({ "removed": true }));
        }
        assert_eq!(server.bodies(route::UNINSTALL).len(), 2);
        assert_eq!(
            server.bodies(route::UNINSTALL)[0],
            json!({ "id": "acme.jira" })
        );
    }

    #[test]
    fn cli_wire_fake_refuses_without_the_token() {
        let server = FakeCliServer::start().expect("start");
        server.reply_always(route::LIST, FakeReply::ok(json!({ "extensions": [] })));
        let (status, body) = post(
            &server,
            &crate::cli_wire::url_path(route::LIST),
            Some("wrong"),
            json!({}),
        );
        assert_eq!(status, 401);
        let error: ErrorBody = serde_json::from_value(body).expect("error body");
        assert_eq!(error.error.code, "unauthorized");
        assert!(!server.requests()[0].authorized);
    }
}
