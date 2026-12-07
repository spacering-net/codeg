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
//!    extension was disabled or updated, start a new session);
//! 3. relays bytes both ways — stdin → socket, socket → stdout — until
//!    either side closes; then exits (a stdin reader blocked on a pipe is
//!    left to `shutdown_background`, as `main` does).
//!
//! Never writes anything but relayed bytes to stdout. Tested against
//! `schema/mcp-relay.fixture.json` and `codeg_extension::testing::mcp`'s fake
//! endpoint.

use std::net::SocketAddr;
use std::time::Duration;

use codeg_extension::mcp_launch::{
    McpLaunchDescriptor, McpLaunchError, MCP_LAUNCH_ENV, RELAY_STATUS_BAD_REQUEST,
    RELAY_STATUS_FORBIDDEN, RELAY_STATUS_GONE, RELAY_STATUS_NOT_FOUND, RELAY_STATUS_SWITCHING,
    RELAY_STATUS_UNAUTHORIZED, RELAY_STATUS_UNAVAILABLE,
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
    let answer = read_response_head(&mut stream).await?;
    let Some(status) = status_of(&answer) else {
        let line = String::from_utf8_lossy(&answer);
        let line = line.lines().next().unwrap_or_default();
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "relay_bad_answer",
            format!("Codeg's MCP relay at {address} answered with something unexpected: {line:?}"),
        ));
    };
    if status == RELAY_STATUS_SWITCHING {
        Ok(stream)
    } else {
        Err(rejected(descriptor, status))
    }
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

/// The status code of an `HTTP/1.x NNN …` status line.
fn status_of(head: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(head).ok()?;
    let line = text.split("\r\n").next()?;
    let mut parts = line.splitn(3, ' ');
    if !parts.next()?.starts_with("HTTP/1.") {
        return None;
    }
    parts.next()?.parse().ok()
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
    relay_with(stream, tokio::io::stdin(), tokio::io::stdout()).await
}

/// [`relay`] with the agent's side given. Ends when either direction ends:
/// `input` closed (the agent is done; Codeg is told by a write shutdown) or
/// the socket closed (Codeg ended the server). A reader still blocked on
/// the process's stdin is left to `main`'s `shutdown_background`.
async fn relay_with<I, O>(stream: TcpStream, mut input: I, mut output: O) -> Result<(), Failure>
where
    I: AsyncRead + Unpin,
    O: AsyncWrite + Unpin,
{
    let (mut from_codeg, mut to_codeg) = stream.into_split();
    let upstream = async {
        let copied = pipe(&mut input, &mut to_codeg).await;
        let _ = to_codeg.shutdown().await;
        copied
    };
    let downstream = pipe(&mut from_codeg, &mut output);
    let ended = tokio::select! {
        copied = upstream => copied,
        copied = downstream => copied,
    };
    ended.map(|_| ()).map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "relay_broken",
            format!("the MCP relay broke: {error}"),
        )
    })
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

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("the relay fixture")
    }

    fn server_ref(id: &str) -> McpServerRef {
        McpServerRef {
            instance: "acme.sentry".parse().expect("valid instance"),
            activation: ActivationId::new("a1").expect("valid activation"),
            server_id: id.to_string(),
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
        relay_with(stream, input, output).await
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
        let relaying = tokio::spawn(relay_with(stream, launcher_stdin, launcher_stdout));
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
        let relaying = tokio::spawn(relay_with(stream, launcher_stdin, launcher_stdout));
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
