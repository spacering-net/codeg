//! Doubles for the managed MCP launcher (plan §11.4.1 "MCP 启动器"):
//!
//! - [`FakeMcpLaunchIssuer`]: issues descriptors with predictable credentials
//!   (`cred-1`, `cred-2`, …), records them, verifies them, and can be told
//!   to be unavailable or to treat an activation as revoked. For the seam
//!   (X1) and the launcher (C2).
//! - [`FakeRelayEndpoint`]: a relay listening on `127.0.0.1:<random port>`
//!   that answers the handshake exactly as `schema/mcp-relay.fixture.json`
//!   describes (checking credentials with a [`FakeMcpLaunchIssuer`]) and then
//!   echoes every byte back, so a launcher test can send a line and read it
//!   back. It records every handshake.
//!
//! The endpoint runs on plain threads (no runtime needed) and stops when
//! dropped.

use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::ids::ActivationId;
use crate::mcp_launch::{
    response_head, McpLaunchDescriptor, McpLaunchError, McpLaunchIssuer, McpServerRef,
    RelayRequest, RELAY_STATUS_BAD_REQUEST, RELAY_STATUS_SWITCHING,
};

/// Longest handshake head the fake endpoint reads.
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// How long a fake endpoint connection waits for bytes before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct IssuerState {
    next: u64,
    /// Credential, descriptor, and the reference as issued (with its `env`,
    /// which the descriptor does not carry).
    issued: Vec<(String, McpLaunchDescriptor, McpServerRef)>,
    revoked: BTreeSet<ActivationId>,
    unavailable: Option<String>,
    /// Released credentials, in order: they no longer verify.
    released: Vec<String>,
}

/// A programmable [`McpLaunchIssuer`] that records what it issued.
#[derive(Default)]
pub struct FakeMcpLaunchIssuer {
    port: AtomicU16,
    state: Mutex<IssuerState>,
}

impl FakeMcpLaunchIssuer {
    /// An issuer whose descriptors point at `127.0.0.1:port` (set it later
    /// with [`FakeMcpLaunchIssuer::set_port`], or let
    /// [`FakeRelayEndpoint::start`] do it).
    pub fn new(port: u16) -> Arc<Self> {
        let issuer = Self::default();
        issuer.port.store(port, Ordering::SeqCst);
        Arc::new(issuer)
    }

    /// Points later descriptors at `127.0.0.1:port`.
    pub fn set_port(&self, port: u16) {
        self.port.store(port, Ordering::SeqCst);
    }

    /// Makes [`McpLaunchIssuer::issue`] fail with
    /// [`McpLaunchError::Unavailable`] (`Some(reason)`), or work again
    /// (`None`).
    pub fn set_unavailable(&self, reason: Option<&str>) {
        self.lock().unavailable = reason.map(str::to_owned);
    }

    /// Treats `activation` as revoked: its credentials fail verification
    /// with [`McpLaunchError::Revoked`].
    pub fn revoke(&self, activation: &ActivationId) {
        self.lock().revoked.insert(activation.clone());
    }

    /// Every descriptor issued so far, in order.
    pub fn issued(&self) -> Vec<McpLaunchDescriptor> {
        self.lock()
            .issued
            .iter()
            .map(|(_, descriptor, _)| descriptor.clone())
            .collect()
    }

    /// Every credential released so far, in order.
    pub fn released(&self) -> Vec<String> {
        self.lock().released.clone()
    }

    /// Every server reference issued so far, in order, as the caller passed
    /// it (`env` included).
    pub fn issued_servers(&self) -> Vec<McpServerRef> {
        self.lock()
            .issued
            .iter()
            .map(|(_, _, server)| server.clone())
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IssuerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl McpLaunchIssuer for FakeMcpLaunchIssuer {
    fn issue(&self, server: &McpServerRef) -> Result<McpLaunchDescriptor, McpLaunchError> {
        let mut state = self.lock();
        if let Some(reason) = &state.unavailable {
            return Err(McpLaunchError::Unavailable(reason.clone()));
        }
        state.next += 1;
        let credential = format!("cred-{}", state.next);
        let descriptor =
            McpLaunchDescriptor::new(self.port.load(Ordering::SeqCst), credential.clone(), server);
        state
            .issued
            .push((credential, descriptor.clone(), server.clone()));
        Ok(descriptor)
    }

    fn verify(&self, server_id: &str, credential: &str) -> Result<McpServerRef, McpLaunchError> {
        let state = self.lock();
        let Some((_, _, server)) = state
            .issued
            .iter()
            .find(|(issued, _, _)| issued == credential)
            .filter(|_| !state.released.iter().any(|gone| gone == credential))
        else {
            return Err(McpLaunchError::UnknownCredential);
        };
        if server.server_id != server_id {
            return Err(McpLaunchError::ServerMismatch {
                expected: server.server_id.clone(),
                requested: server_id.to_owned(),
            });
        }
        if state.revoked.contains(&server.activation) {
            return Err(McpLaunchError::Revoked {
                instance: server.instance.clone(),
            });
        }
        Ok(server.clone())
    }

    fn release(&self, credentials: &[String]) {
        self.lock().released.extend(credentials.iter().cloned());
    }
}

/// One handshake the fake endpoint saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedHandshake {
    /// The request head as received.
    pub head: String,
    /// The status answered.
    pub status: u16,
    /// The server the credential resolved to, when it did.
    pub server: Option<McpServerRef>,
}

/// A relay endpoint for tests: the handshake, then an echo.
pub struct FakeRelayEndpoint {
    port: u16,
    stop: Arc<AtomicBool>,
    handshakes: Arc<Mutex<Vec<RecordedHandshake>>>,
    accept: Option<JoinHandle<()>>,
}

impl FakeRelayEndpoint {
    /// Binds `127.0.0.1:0`, points `issuer` at the bound port, and serves
    /// until dropped.
    ///
    /// # Errors
    ///
    /// The bind error.
    pub fn start(issuer: Arc<FakeMcpLaunchIssuer>) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        issuer.set_port(port);
        let stop = Arc::new(AtomicBool::new(false));
        let handshakes = Arc::new(Mutex::new(Vec::new()));
        let accept = {
            let stop = Arc::clone(&stop);
            let handshakes = Arc::clone(&handshakes);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let issuer = Arc::clone(&issuer);
                    let handshakes = Arc::clone(&handshakes);
                    std::thread::spawn(move || serve_relay(stream, &issuer, &handshakes));
                }
            })
        };
        Ok(Self {
            port,
            stop,
            handshakes,
            accept: Some(accept),
        })
    }

    /// The bound port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `http://127.0.0.1:<port>`, as descriptors carry it.
    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Every handshake so far, in order.
    pub fn handshakes(&self) -> Vec<RecordedHandshake> {
        self.handshakes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for FakeRelayEndpoint {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

/// Reads a request head (up to the empty line); returns it and the bytes
/// read past it.
fn read_head(stream: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = find_head_end(&buffer) {
            let rest = buffer.split_off(end);
            return Ok((String::from_utf8_lossy(&buffer).into_owned(), rest));
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "handshake head too long",
            ));
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed during the handshake",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// The index just past the head's empty line (`\r\n\r\n` or `\n\n`).
fn find_head_end(buffer: &[u8]) -> Option<usize> {
    let crlf = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4);
    let lf = buffer
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|at| at + 2);
    match (crlf, lf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn serve_relay(
    mut stream: TcpStream,
    issuer: &FakeMcpLaunchIssuer,
    handshakes: &Mutex<Vec<RecordedHandshake>>,
) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let Ok((head, rest)) = read_head(&mut stream) else {
        return;
    };
    let (status, server) = match RelayRequest::parse(&head) {
        Err(rejection) => (rejection.status, None),
        Ok(request) => match issuer.verify(&request.server_id, &request.credential) {
            Ok(server) => (RELAY_STATUS_SWITCHING, Some(server)),
            Err(error) => (error.relay_status(), None),
        },
    };
    handshakes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RecordedHandshake {
            head,
            status,
            server,
        });
    if stream.write_all(response_head(status).as_bytes()).is_err() {
        return;
    }
    if status != RELAY_STATUS_SWITCHING {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    // The connection is a byte pipe now: echo everything back.
    if !rest.is_empty() && stream.write_all(&rest).is_err() {
        return;
    }
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if stream.write_all(&chunk[..read]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

/// The status a fake endpoint answers for `head` with `issuer`, without a
/// connection: for tests of the handshake rules alone.
pub fn handshake_status(issuer: &FakeMcpLaunchIssuer, head: &str) -> u16 {
    match RelayRequest::parse(head) {
        Err(rejection) => rejection.status,
        Ok(request) => match issuer.verify(&request.server_id, &request.credential) {
            Ok(_) => RELAY_STATUS_SWITCHING,
            Err(error) => error.relay_status(),
        },
    }
}

/// A head the fake endpoint answers with 400 (for tests that need a
/// malformed handshake).
pub const MALFORMED_HEAD: &str = "not an http request\r\n\r\n";

/// The status [`MALFORMED_HEAD`] gets.
pub const MALFORMED_HEAD_STATUS: u16 = RELAY_STATUS_BAD_REQUEST;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_launch::{RELAY_STATUS_GONE, RELAY_STATUS_UNAUTHORIZED};

    fn server(id: &str) -> McpServerRef {
        McpServerRef {
            instance: "acme.sentry".parse().expect("valid instance"),
            activation: ActivationId::new("a1").expect("valid activation"),
            server_id: id.to_owned(),
            env: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn mcp_fake_issuer_issues_verifies_and_revokes() {
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let descriptor = issuer.issue(&server("sentry")).expect("issue");
        assert_eq!(descriptor.credential, "cred-1");
        assert_eq!(descriptor.endpoint, "http://127.0.0.1:4100");
        assert_eq!(issuer.issued(), vec![descriptor.clone()]);
        assert_eq!(
            issuer.verify("sentry", "cred-1").expect("verify"),
            server("sentry")
        );
        assert!(matches!(
            issuer.verify("other", "cred-1"),
            Err(McpLaunchError::ServerMismatch { .. })
        ));
        assert_eq!(
            issuer.verify("sentry", "cred-9"),
            Err(McpLaunchError::UnknownCredential)
        );
        issuer.revoke(&descriptor.activation);
        assert!(matches!(
            issuer.verify("sentry", "cred-1"),
            Err(McpLaunchError::Revoked { .. })
        ));
        issuer.set_unavailable(Some("listener down"));
        assert!(matches!(
            issuer.issue(&server("sentry")),
            Err(McpLaunchError::Unavailable(_))
        ));
    }

    #[test]
    fn mcp_fake_issuer_verify_returns_the_env_as_issued() {
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let mut parameterized = server("sentry");
        parameterized
            .env
            .insert("SENTRY_PROJECT".to_owned(), "web".to_owned());
        let descriptor = issuer.issue(&parameterized).expect("issue");
        // The descriptor does not carry the env; verify hands it back.
        assert!(!descriptor.to_env_value().contains("SENTRY_PROJECT"));
        assert_eq!(
            issuer
                .verify("sentry", &descriptor.credential)
                .expect("verify"),
            parameterized
        );
        assert_eq!(issuer.issued_servers(), vec![parameterized]);
    }

    #[test]
    fn mcp_fake_endpoint_handshakes_then_echoes() {
        let issuer = FakeMcpLaunchIssuer::new(0);
        let relay = FakeRelayEndpoint::start(Arc::clone(&issuer)).expect("start");
        let descriptor = issuer.issue(&server("sentry")).expect("issue");
        assert_eq!(descriptor.endpoint, relay.endpoint());

        let mut stream =
            TcpStream::connect(descriptor.socket_addr().expect("addr")).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream
            .write_all(descriptor.request_head().expect("head").as_bytes())
            .expect("send head");
        let expected = response_head(RELAY_STATUS_SWITCHING);
        let mut answer = vec![0u8; expected.len()];
        stream.read_exact(&mut answer).expect("read answer");
        assert_eq!(String::from_utf8_lossy(&answer), expected);

        let line = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
        stream.write_all(line).expect("send line");
        let mut echoed = vec![0u8; line.len()];
        stream.read_exact(&mut echoed).expect("read echo");
        assert_eq!(&echoed[..], &line[..]);
        drop(stream);

        let handshakes = relay.handshakes();
        assert_eq!(handshakes.len(), 1);
        assert_eq!(handshakes[0].status, RELAY_STATUS_SWITCHING);
        assert_eq!(handshakes[0].server, Some(server("sentry")));
    }

    #[test]
    fn mcp_fake_endpoint_rejects_bad_and_revoked_credentials() {
        let issuer = FakeMcpLaunchIssuer::new(0);
        let relay = FakeRelayEndpoint::start(Arc::clone(&issuer)).expect("start");
        let mut descriptor = issuer.issue(&server("sentry")).expect("issue");

        let ask = |head: String| -> String {
            let mut stream = TcpStream::connect(("127.0.0.1", relay.port())).expect("connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            stream.write_all(head.as_bytes()).expect("send");
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer);
            answer
        };

        descriptor.credential = "forged".to_owned();
        let answer = ask(descriptor.request_head().expect("head"));
        assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");

        descriptor.credential = "cred-1".to_owned();
        issuer.revoke(&descriptor.activation);
        let answer = ask(descriptor.request_head().expect("head"));
        assert!(answer.starts_with("HTTP/1.1 410 "), "{answer}");

        assert_eq!(
            handshake_status(&issuer, MALFORMED_HEAD),
            MALFORMED_HEAD_STATUS
        );
        let statuses: Vec<u16> = relay.handshakes().iter().map(|h| h.status).collect();
        assert_eq!(statuses, [RELAY_STATUS_UNAUTHORIZED, RELAY_STATUS_GONE]);
    }
}
