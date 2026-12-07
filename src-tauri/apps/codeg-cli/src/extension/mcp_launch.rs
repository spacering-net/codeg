//! `codeg-cli extension mcp-launch` (extensions plan §10.3 "撤销已注入的
//! MCP", §11.4.1 "MCP 启动器"; `codeg_extension::mcp_launch`). Stream C2.
//!
//! Codeg injects this command (absolute path of the matching codeg-cli,
//! arguments `extension mcp-launch`, no others) into an agent's MCP config,
//! with the launch descriptor's JSON in `CODEG_EXT_MCP_LAUNCH`. It:
//!
//! 1. reads the descriptor (`McpLaunchDescriptor::from_env`); missing or
//!    malformed → exit with a message on stderr (stdout belongs to MCP);
//! 2. connects to the descriptor's loopback endpoint (no proxy, never the
//!    discovery files) and sends `McpLaunchDescriptor::request_head`;
//!    anything but `101` ends it with the status's meaning (410: the
//!    extension was disabled or updated, start a new session), and so does
//!    a `101` without `Connection: Upgrade` and `Upgrade: codeg-ext-mcp`;
//! 3. relays bytes both ways — stdin → socket, socket → stdout — until
//!    either side closes; the socket is read on its own, so Codeg closing
//!    it is seen even while the agent does not read its stdout; what is
//!    still queued for the agent then gets [`DRAIN_TIMEOUT`]; then exits (a
//!    stdin reader or stdout writer blocked on a pipe is left to
//!    `shutdown_background`, as `main` does).
//!
//! Never writes anything but relayed bytes to stdout. Tested against
//! `schema/mcp-relay.fixture.json` and `codeg_extension::testing::mcp`'s fake
//! endpoint.

use std::net::SocketAddr;
use std::time::Duration;

use codeg_extension::mcp_launch::{
    McpLaunchDescriptor, McpLaunchError, MCP_LAUNCH_ENV, RELAY_STATUS_BAD_REQUEST,
    RELAY_STATUS_FORBIDDEN, RELAY_STATUS_GONE, RELAY_STATUS_NOT_FOUND, RELAY_STATUS_SWITCHING,
    RELAY_STATUS_UNAUTHORIZED, RELAY_STATUS_UNAVAILABLE, RELAY_UPGRADE,
};
use codeg_protocol::cli_run::wire::Subtype;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::Failure;

/// Longest handshake answer head read (it is a few dozen bytes).
const MAX_RESPONSE_HEAD_BYTES: usize = 16 * 1024;

/// How long connecting and the handshake may take: Codeg answers after it
/// started the server.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// Bytes copied at a time in each direction.
const RELAY_BUFFER_BYTES: usize = 64 * 1024;

/// How long the agent gets, once the relay ended, to take what is still
/// queued for its stdout (and Codeg to take the write shutdown).
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Most bytes from Codeg held for an agent that does not read its stdout;
/// past it the agent is taken to be stuck and the relay ends.
const MAX_PENDING_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// Runs the launcher; `Ok` carries the exit code.
pub async fn run() -> Result<i32, Failure> {
    let value = std::env::var_os(MCP_LAUNCH_ENV).map(|value| value.to_string_lossy().into_owned());
    run_with(value).await
}

/// [`run`] with the value of `CODEG_EXT_MCP_LAUNCH` given (`None`: not set).
async fn run_with(env_value: Option<String>) -> Result<i32, Failure> {
    let descriptor = descriptor_from(env_value)?;
    let stream = handshake(&descriptor).await?;
    relay(stream).await?;
    Ok(0)
}

/// Step 1: the descriptor; missing or malformed is a usage failure whose
/// message is `McpLaunchError`'s (printed on stderr only).
fn descriptor_from(env_value: Option<String>) -> Result<McpLaunchDescriptor, Failure> {
    let descriptor = match env_value {
        None => Err(McpLaunchError::MissingEnv),
        Some(value) => McpLaunchDescriptor::from_env_value(&value),
    };
    descriptor.map_err(descriptor_failure)
}

fn descriptor_failure(error: McpLaunchError) -> Failure {
    Failure::usage("mcp_launch_descriptor", error.to_string())
}

/// Step 2: connects and completes the handshake; the stream is the raw
/// pipe afterwards (bytes read past the response head are not lost).
pub async fn handshake(descriptor: &McpLaunchDescriptor) -> Result<TcpStream, Failure> {
    let address = descriptor.socket_addr().map_err(descriptor_failure)?;
    let head = descriptor.request_head().map_err(descriptor_failure)?;
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, exchange(descriptor, address, &head)).await {
        Ok(result) => result,
        Err(_) => {
            let seconds = HANDSHAKE_TIMEOUT.as_secs();
            Err(Failure::new(
                Subtype::ErrorRuntimeUnavailable,
                "relay_timeout",
                format!("Codeg's MCP relay at {address} did not answer within {seconds} s"),
            ))
        }
    }
}

/// Connects (a plain TCP connection to the loopback address: no proxy),
/// sends the head and reads the answer's head.
async fn exchange(
    descriptor: &McpLaunchDescriptor,
    address: SocketAddr,
    head: &str,
) -> Result<TcpStream, Failure> {
    let lost = |error: std::io::Error| {
        Failure::new(
            Subtype::ErrorRuntimeUnavailable,
            "relay_unreachable",
            format!(
                "cannot reach Codeg's MCP relay at {address}: {error}; is Codeg still running?"
            ),
        )
    };
    let mut stream = TcpStream::connect(address).await.map_err(lost)?;
    stream.write_all(head.as_bytes()).await.map_err(lost)?;
    let raw = read_response_head(&mut stream).await?;
    let Some(answer) = parse_answer(&raw) else {
        let line = String::from_utf8_lossy(&raw);
        let line = line.lines().next().unwrap_or_default();
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "relay_bad_answer",
            format!("Codeg's MCP relay at {address} answered with something unexpected: {line:?}"),
        ));
    };
    if answer.status != RELAY_STATUS_SWITCHING {
        return Err(rejected(descriptor, answer.status));
    }
    if !answer.switches_to_relay {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "relay_bad_answer",
            format!(
                "Codeg's MCP relay at {address} answered 101 without switching to \
                 {RELAY_UPGRADE} (`HTTP/1.1`, `Connection: Upgrade` and `Upgrade: \
                 {RELAY_UPGRADE}` are required); nothing was relayed"
            ),
        ));
    }
    Ok(stream)
}

/// The answer's head, up to and including its empty line, read one byte at
/// a time so that nothing after it is taken off the stream.
async fn read_response_head<R>(stream: &mut R) -> Result<Vec<u8>, Failure>
where
    R: AsyncRead + Unpin,
{
    let mut head = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_RESPONSE_HEAD_BYTES {
            return Err(Failure::new(
                Subtype::ErrorDuringExecution,
                "relay_bad_answer",
                "Codeg's MCP relay answered the handshake with an endless head",
            ));
        }
        let read = stream.read(&mut byte).await.map_err(|error| {
            Failure::new(
                Subtype::ErrorRuntimeUnavailable,
                "relay_closed",
                format!("the MCP relay connection broke during the handshake: {error}"),
            )
        })?;
        if read == 0 {
            return Err(Failure::new(
                Subtype::ErrorRuntimeUnavailable,
                "relay_closed",
                "Codeg closed the MCP relay connection during the handshake",
            ));
        }
        head.push(byte[0]);
    }
    Ok(head)
}

/// What the launcher reads from the handshake's answer.
#[derive(Debug, PartialEq, Eq)]
struct AnswerHead {
    /// The three-digit status.
    status: u16,
    /// `HTTP/1.1`, a `Connection` header with the `upgrade` token and the
    /// `Upgrade` header(s) naming exactly [`RELAY_UPGRADE`] (names and
    /// tokens case-insensitive, as HTTP has them), and the whole head well
    /// formed (status line and every header line, RFC 9112): only then is
    /// the connection the relay's pipe.
    switches_to_relay: bool,
}

/// Parses an answer head (`HTTP/1.x NNN …` status line, then headers);
/// `None` when the status line is not one.
fn parse_answer(head: &[u8]) -> Option<AnswerHead> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let mut parts = lines.next()?.splitn(3, ' ');
    let version = parts.next()?;
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return None;
    }
    let code = parts.next()?;
    if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let status: u16 = code.parse().ok()?;
    // reason-phrase: optional, no control characters but tab.
    let mut well_formed = parts.next().is_none_or(field_text);
    let mut connection_upgrade = false;
    let mut protocols: Vec<&str> = Vec::new();
    let mut ended = false;
    for line in lines {
        if line.is_empty() {
            ended = true;
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            well_formed = false;
            continue;
        };
        if !is_token(name) || !field_text(value) {
            well_formed = false;
            continue;
        }
        if name.eq_ignore_ascii_case("connection") {
            connection_upgrade |= value
                .split(',')
                .any(|token| http_trim(token).eq_ignore_ascii_case("upgrade"));
        } else if name.eq_ignore_ascii_case("upgrade") {
            protocols.extend(
                value
                    .split(',')
                    .map(http_trim)
                    .filter(|token| !token.is_empty()),
            );
        }
    }
    let switches_to_relay = well_formed
        && ended
        && version == "HTTP/1.1"
        && connection_upgrade
        && matches!(
            protocols.as_slice(),
            [only] if is_token(only) && only.eq_ignore_ascii_case(RELAY_UPGRADE)
        );
    Some(AnswerHead {
        status,
        switches_to_relay,
    })
}

/// An HTTP token (RFC 9110 `tchar`s, at least one): header names and
/// protocol names.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// A field value or reason phrase: no control characters but tab (bytes
/// past ASCII are `obs-text`).
fn field_text(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte == b'\t' || !byte.is_ascii_control())
}

/// `text` without the optional whitespace (space and tab only) around it.
fn http_trim(text: &str) -> &str {
    text.trim_matches(|c| c == ' ' || c == '\t')
}

/// What a refused handshake means for the person reading the agent's log.
fn rejected(descriptor: &McpLaunchDescriptor, status: u16) -> Failure {
    let (code, meaning) = match status {
        RELAY_STATUS_BAD_REQUEST => (
            "relay_bad_request",
            "Codeg refused the handshake as malformed (400); use the codeg-cli that comes with \
             the running Codeg",
        ),
        RELAY_STATUS_UNAUTHORIZED => (
            "relay_unauthorized",
            "Codeg does not know this launch credential (401): it was never issued or Codeg \
             restarted since; start a new session",
        ),
        RELAY_STATUS_FORBIDDEN => (
            "relay_forbidden",
            "the launch credential belongs to another server (403)",
        ),
        RELAY_STATUS_NOT_FOUND => (
            "relay_not_found",
            "there is no MCP relay at this address (404): the port is not Codeg's, or Codeg is \
             too old",
        ),
        RELAY_STATUS_GONE => (
            "relay_gone",
            "the extension was disabled or updated (410); start a new session to use its MCP \
             server again",
        ),
        RELAY_STATUS_UNAVAILABLE => (
            "relay_unavailable",
            "Codeg could not start the server (503); see the extension's log in Codeg",
        ),
        _ => ("relay_refused", "Codeg refused the handshake"),
    };
    let ext = &descriptor.ext;
    let server = &descriptor.server_id;
    let mut message = format!("extension MCP server {ext}/{server}: {meaning}");
    if !message.contains(&format!("({status})")) {
        message.push_str(&format!(" (HTTP {status})"));
    }
    Failure::new(Subtype::ErrorDuringExecution, code, message)
}

/// Step 3: copies stdin to `stream` and `stream` to stdout until either
/// side ends.
pub async fn relay(stream: TcpStream) -> Result<(), Failure> {
    relay_with(
        stream,
        tokio::io::stdin(),
        tokio::io::stdout(),
        DRAIN_TIMEOUT,
    )
    .await
}

/// [`relay`] with the agent's side and the drain time given. Ends when
/// either direction ends: `input` closed (the agent is done; Codeg is told
/// by a write shutdown) or the socket closed (Codeg ended the server).
///
/// The socket is read independently of writing to `output`: what Codeg
/// sends is queued (up to [`MAX_PENDING_OUTPUT_BYTES`]) while `output`
/// takes it, so an agent that keeps its stdin open but stops reading its
/// stdout does not hide Codeg closing the socket. Once the relay ended,
/// the queue gets `drain` to be written and flushed. A reader or writer
/// still blocked on the process's stdin or stdout is left to `main`'s
/// `shutdown_background`.
async fn relay_with<I, O>(
    stream: TcpStream,
    mut input: I,
    mut output: O,
    drain: Duration,
) -> Result<(), Failure>
where
    I: AsyncRead + Unpin,
    O: AsyncWrite + Unpin,
{
    let (mut from_codeg, mut to_codeg) = stream.into_split();
    let upstream = async {
        let copied = pipe(&mut input, &mut to_codeg).await;
        let _ = tokio::time::timeout(drain, to_codeg.shutdown()).await;
        copied
    };
    tokio::pin!(upstream);
    let mut chunk = vec![0u8; RELAY_BUFFER_BYTES];
    // Read from Codeg, not yet written to `output`.
    let mut pending: Vec<u8> = Vec::new();
    // Written to `output` and not flushed since.
    let mut unflushed = false;
    // Every branch's future is cancel-safe (a write that did not complete
    // wrote nothing; a read that did not complete read nothing).
    let ended: std::io::Result<()> = loop {
        tokio::select! {
            copied = &mut upstream => break copied.map(|_| ()),
            read = from_codeg.read(&mut chunk) => match read {
                Ok(0) => break Ok(()),
                Ok(read) => {
                    if pending.len() + read > MAX_PENDING_OUTPUT_BYTES {
                        let mib = MAX_PENDING_OUTPUT_BYTES / (1024 * 1024);
                        return Err(stalled(format!(
                            "the agent stopped reading the MCP server's output (more than \
                             {mib} MiB waiting); the relay was ended"
                        )));
                    }
                    pending.extend_from_slice(&chunk[..read]);
                }
                Err(error) => break Err(error),
            },
            step = deliver(&mut output, &pending), if !pending.is_empty() || unflushed => {
                match step {
                    Ok(0) => unflushed = false,
                    Ok(written) => {
                        pending.drain(..written);
                        unflushed = true;
                    }
                    Err(error) => break Err(error),
                }
            }
        }
    };
    let waiting = pending.len();
    let drained = tokio::time::timeout(drain, async {
        output.write_all(&pending).await?;
        output.flush().await
    })
    .await;
    ended.map_err(broken)?;
    match drained {
        Ok(result) => result.map_err(broken),
        Err(_) => {
            let millis = drain.as_millis();
            Err(stalled(format!(
                "the MCP relay ended, but the agent did not take the last {waiting} byte(s) of \
                 the server's output within {millis} ms"
            )))
        }
    }
}

/// One step towards `output`: writes some of `pending`, or flushes when
/// nothing is pending. `Ok(0)` means flushed; otherwise the bytes written.
async fn deliver<O>(output: &mut O, pending: &[u8]) -> std::io::Result<usize>
where
    O: AsyncWrite + Unpin,
{
    if pending.is_empty() {
        output.flush().await?;
        return Ok(0);
    }
    match output.write(pending).await? {
        0 => Err(std::io::ErrorKind::WriteZero.into()),
        written => Ok(written),
    }
}

fn broken(error: std::io::Error) -> Failure {
    Failure::new(
        Subtype::ErrorDuringExecution,
        "relay_broken",
        format!("the MCP relay broke: {error}"),
    )
}

fn stalled(message: String) -> Failure {
    Failure::new(Subtype::ErrorDuringExecution, "relay_stalled", message)
}

/// Copies until `reader` ends, flushing after every chunk (an MCP message
/// must not wait in a buffer).
async fn pipe<R, W>(reader: &mut R, writer: &mut W) -> std::io::Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0u8; RELAY_BUFFER_BYTES];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(total);
        }
        writer.write_all(&buffer[..read]).await?;
        writer.flush().await?;
        total += read as u64;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_extension::ids::ActivationId;
    use codeg_extension::mcp_launch::{response_head, McpLaunchIssuer, McpServerRef};
    use codeg_extension::testing::mcp::{FakeMcpLaunchIssuer, FakeRelayEndpoint};
    use serde_json::Value;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    const FIXTURE: &str =
        include_str!("../../../../crates/codeg-extension/schema/mcp-relay.fixture.json");

    /// The drain time in tests: short, so a stalled agent ends them quickly.
    const TEST_DRAIN: Duration = Duration::from_millis(200);

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("the relay fixture")
    }

    fn server_ref(id: &str) -> McpServerRef {
        McpServerRef {
            instance: "acme.sentry".parse().expect("valid instance"),
            activation: ActivationId::new("a1").expect("valid activation"),
            server_id: id.to_string(),
            env: Default::default(),
        }
    }

    /// The handshake, then the relay, with the agent's side given.
    async fn launch<I, O>(
        descriptor: &McpLaunchDescriptor,
        input: I,
        output: O,
    ) -> Result<(), Failure>
    where
        I: AsyncRead + Unpin,
        O: AsyncWrite + Unpin,
    {
        let stream = handshake(descriptor).await?;
        relay_with(stream, input, output, TEST_DRAIN).await
    }

    async fn read_request_head(socket: &mut TcpStream) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            match socket.read_u8().await {
                Ok(byte) => head.push(byte),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    /// A one-connection relay that reads the request head, answers
    /// `answer` and closes; it returns the head it read.
    async fn answering(answer: Vec<u8>) -> (u16, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let head = read_request_head(&mut socket).await;
            socket.write_all(&answer).await.expect("answer");
            let _ = socket.shutdown().await;
            head
        });
        (port, task)
    }

    #[tokio::test]
    async fn mcp_launch_handshake_matches_the_fixture() {
        let fixture = fixture();
        let env = fixture["env"]["CODEG_EXT_MCP_LAUNCH"]
            .as_str()
            .expect("the descriptor's JSON");
        let descriptor = descriptor_from(Some(env.to_string())).expect("descriptor");
        assert_eq!(
            descriptor.request_head().expect("head"),
            fixture["request"]["raw"].as_str().expect("request")
        );

        // A runtime answering exactly the fixture's 101.
        let response = fixture["response"]["raw"].as_str().expect("response");
        let (port, runtime) = answering(response.as_bytes().to_vec()).await;
        let mut local = descriptor.clone();
        local.endpoint = format!("http://127.0.0.1:{port}");
        handshake(&local).await.expect("switched");
        assert_eq!(
            runtime.await.expect("runtime"),
            local.request_head().expect("head")
        );

        // The fake relay endpoint checks it the way Codeg does.
        let issuer = FakeMcpLaunchIssuer::new(0);
        let endpoint = FakeRelayEndpoint::start(Arc::clone(&issuer)).expect("start the relay");
        let issued = issuer.issue(&server_ref("sentry")).expect("issue");
        assert_eq!(issued.endpoint, endpoint.endpoint());
        let _stream = handshake(&issued).await.expect("switched");
        let handshakes = endpoint.handshakes();
        assert_eq!(handshakes.len(), 1);
        assert_eq!(handshakes[0].head, issued.request_head().expect("head"));
        assert_eq!(handshakes[0].status, RELAY_STATUS_SWITCHING);
        assert_eq!(handshakes[0].server, Some(server_ref("sentry")));
    }

    #[tokio::test]
    async fn mcp_launch_rejections_end_with_their_meaning() {
        // Every refusal of the fixture, byte for byte, then a 503.
        let fixture = fixture();
        let mut answers: Vec<(u16, String)> = fixture["rejections"]
            .as_array()
            .expect("rejections")
            .iter()
            .map(|rejection| {
                let status = rejection["status"].as_u64().expect("status");
                let raw = rejection["responseRaw"].as_str().expect("raw");
                (u16::try_from(status).expect("a status"), raw.to_string())
            })
            .collect();
        answers.push((
            RELAY_STATUS_UNAVAILABLE,
            response_head(RELAY_STATUS_UNAVAILABLE),
        ));
        let expected_codes = [
            (RELAY_STATUS_BAD_REQUEST, "relay_bad_request"),
            (RELAY_STATUS_UNAUTHORIZED, "relay_unauthorized"),
            (RELAY_STATUS_FORBIDDEN, "relay_forbidden"),
            (RELAY_STATUS_NOT_FOUND, "relay_not_found"),
            (RELAY_STATUS_GONE, "relay_gone"),
            (RELAY_STATUS_UNAVAILABLE, "relay_unavailable"),
        ];
        for (status, raw) in answers {
            let (port, runtime) = answering(raw.into_bytes()).await;
            let descriptor = McpLaunchDescriptor::new(port, "cred", &server_ref("sentry"));
            let mut output: Vec<u8> = Vec::new();
            let failure = launch(&descriptor, tokio::io::empty(), &mut output)
                .await
                .expect_err("refused");
            assert_eq!(failure.exit_code(), 1, "{status}");
            let code = expected_codes
                .iter()
                .find(|(known, _)| *known == status)
                .map(|(_, code)| *code)
                .expect("a known status");
            assert_eq!(failure.code, code, "{status}");
            assert!(
                failure.message.contains(&format!("({status})")),
                "{status}: {}",
                failure.message
            );
            assert!(
                failure.message.contains("acme.sentry/sentry"),
                "{}",
                failure.message
            );
            assert!(output.is_empty(), "{status}");
            runtime.await.expect("runtime");
        }
        let gone = rejected(
            &McpLaunchDescriptor::new(1, "c", &server_ref("sentry")),
            410,
        );
        assert!(
            gone.message.contains("start a new session"),
            "{}",
            gone.message
        );

        // The refusals the fake endpoint gives for what Codeg issued.
        let issuer = FakeMcpLaunchIssuer::new(0);
        let endpoint = FakeRelayEndpoint::start(Arc::clone(&issuer)).expect("start the relay");
        let issued = issuer.issue(&server_ref("sentry")).expect("issue");
        let mut forged = issued.clone();
        forged.credential = "forged".to_string();
        let mut missing = issued.clone();
        missing.credential = String::new();
        let mut other = issued.clone();
        other.server_id = "other".to_string();
        for (descriptor, code) in [
            (&forged, "relay_unauthorized"),
            (&missing, "relay_unauthorized"),
            (&other, "relay_forbidden"),
        ] {
            let failure = handshake(descriptor).await.expect_err("refused");
            assert_eq!(failure.code, code);
        }
        issuer.revoke(&issued.activation);
        let failure = handshake(&issued).await.expect_err("revoked");
        assert_eq!(failure.code, "relay_gone");
        let statuses: Vec<u16> = endpoint
            .handshakes()
            .iter()
            .map(|handshake| handshake.status)
            .collect();
        assert_eq!(
            statuses,
            [
                RELAY_STATUS_UNAUTHORIZED,
                RELAY_STATUS_UNAUTHORIZED,
                RELAY_STATUS_FORBIDDEN,
                RELAY_STATUS_GONE
            ]
        );

        // Nothing listening: refuse to start.
        let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let failure = handshake(&McpLaunchDescriptor::new(port, "c", &server_ref("sentry")))
            .await
            .expect_err("nobody there");
        assert_eq!(failure.code, "relay_unreachable");
        assert_eq!(failure.exit_code(), 4);
    }

    #[tokio::test]
    async fn mcp_launch_relays_both_ways_until_close() {
        // Through the fake endpoint, which echoes: a line out comes back;
        // the agent closing stdin ends the relay.
        let issuer = FakeMcpLaunchIssuer::new(0);
        let _endpoint = FakeRelayEndpoint::start(Arc::clone(&issuer)).expect("start the relay");
        let issued = issuer.issue(&server_ref("sentry")).expect("issue");
        let stream = handshake(&issued).await.expect("switched");
        let (mut agent_writes, launcher_stdin) = tokio::io::duplex(4096);
        let (launcher_stdout, mut agent_reads) = tokio::io::duplex(4096);
        let relaying = tokio::spawn(relay_with(
            stream,
            launcher_stdin,
            launcher_stdout,
            TEST_DRAIN,
        ));
        let line = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
        agent_writes.write_all(line).await.expect("write");
        let mut echoed = vec![0u8; line.len()];
        agent_reads.read_exact(&mut echoed).await.expect("echo");
        assert_eq!(&echoed[..], &line[..]);
        drop(agent_writes);
        relaying
            .await
            .expect("the relay task")
            .expect("ended by the agent");

        // A runtime that sends bytes right behind its 101, answers a ping
        // and closes: the early bytes reach stdout, and the socket closing
        // ends the relay while stdin is still open.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let runtime = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let _head = read_request_head(&mut socket).await;
            let mut answer = response_head(RELAY_STATUS_SWITCHING).into_bytes();
            answer.extend_from_slice(b"early\n");
            socket.write_all(&answer).await.expect("answer");
            let mut ping = [0u8; 5];
            socket.read_exact(&mut ping).await.expect("ping");
            socket.write_all(b"pong\n").await.expect("pong");
            ping
        });
        let descriptor = McpLaunchDescriptor::new(port, "cred", &server_ref("sentry"));
        let stream = handshake(&descriptor).await.expect("switched");
        let (mut agent_writes, launcher_stdin) = tokio::io::duplex(4096);
        let (launcher_stdout, mut agent_reads) = tokio::io::duplex(4096);
        let relaying = tokio::spawn(relay_with(
            stream,
            launcher_stdin,
            launcher_stdout,
            TEST_DRAIN,
        ));
        let mut early = [0u8; 6];
        agent_reads
            .read_exact(&mut early)
            .await
            .expect("early bytes");
        assert_eq!(&early, b"early\n");
        agent_writes.write_all(b"ping\n").await.expect("ping");
        let mut pong = [0u8; 5];
        agent_reads.read_exact(&mut pong).await.expect("pong");
        assert_eq!(&pong, b"pong\n");
        assert_eq!(&runtime.await.expect("runtime"), b"ping\n");
        relaying
            .await
            .expect("the relay task")
            .expect("ended by Codeg");
        drop(agent_writes);
    }

    #[tokio::test]
    async fn mcp_launch_refuses_an_incomplete_upgrade() {
        // A 101 is relayed only with HTTP/1.1, `Connection: Upgrade` and
        // `Upgrade: codeg-ext-mcp` (alone); anything else ends before a
        // byte is relayed.
        for answer in [
            "HTTP/1.1 101 Switching Protocols\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: keep-alive\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp, websocket\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\nUpgrade: h2c\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\nbroken\r\n\r\n",
            "HTTP/1.0 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 1010 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: \u{b}codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\u{a0}\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\u{c}\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection : Upgrade\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n Upgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nX-Bad\u{1}: 1\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching\u{0}Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\nX: y\r\n\r\n",
        ] {
            let (port, runtime) = answering(answer.as_bytes().to_vec()).await;
            let descriptor = McpLaunchDescriptor::new(port, "cred", &server_ref("sentry"));
            let failure = handshake(&descriptor).await.expect_err(answer);
            assert_eq!(failure.code, "relay_bad_answer", "{answer:?}");
            runtime.await.expect("runtime");
        }

        // Header names and tokens are case-insensitive, Connection may
        // carry more tokens, and spaces and tabs may surround them.
        let answer = "HTTP/1.1 101 Switching Protocols\r\nconnection: keep-alive,\tupgrade\r\n\
                      UPGRADE: \t Codeg-Ext-Mcp \r\n\r\n";
        let (port, runtime) = answering(answer.as_bytes().to_vec()).await;
        let descriptor = McpLaunchDescriptor::new(port, "cred", &server_ref("sentry"));
        handshake(&descriptor).await.expect("switched");
        runtime.await.expect("runtime");
    }

    #[tokio::test]
    async fn mcp_launch_ends_when_codeg_closes_while_the_agent_does_not_read() {
        // The agent keeps stdin open and never reads stdout; Codeg sends
        // more than the pipe holds and closes. The relay sees the close,
        // gives the queue its drain time and ends.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let runtime = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let _head = read_request_head(&mut socket).await;
            let answer = response_head(RELAY_STATUS_SWITCHING);
            socket.write_all(answer.as_bytes()).await.expect("answer");
            socket
                .write_all(&vec![b'x'; 256 * 1024])
                .await
                .expect("output");
        });
        let descriptor = McpLaunchDescriptor::new(port, "cred", &server_ref("sentry"));
        let stream = handshake(&descriptor).await.expect("switched");
        let (_agent_writes, launcher_stdin) = tokio::io::duplex(64);
        let (launcher_stdout, _agent_reads) = tokio::io::duplex(64);
        let ended = tokio::time::timeout(
            Duration::from_secs(20),
            relay_with(stream, launcher_stdin, launcher_stdout, TEST_DRAIN),
        )
        .await
        .expect("the relay ends although the agent reads nothing");
        let failure = ended.expect_err("the output was not taken");
        assert_eq!(failure.code, "relay_stalled");
        runtime.await.expect("runtime");
    }

    #[tokio::test]
    async fn mcp_launch_without_descriptor_explains_itself() {
        let failure = run_with(None).await.expect_err("no descriptor");
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(failure.message, McpLaunchError::MissingEnv.to_string());

        let failure = run_with(Some("{".to_string()))
            .await
            .expect_err("bad descriptor");
        assert_eq!(failure.exit_code(), 2);
        assert!(
            failure.message.starts_with("invalid MCP launch descriptor"),
            "{}",
            failure.message
        );
    }
}
