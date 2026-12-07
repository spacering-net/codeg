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

use codeg_extension::mcp_launch::McpLaunchDescriptor;
use tokio::net::TcpStream;

use crate::Failure;

use super::not_implemented;

/// Runs the launcher; `Ok` carries the exit code.
pub async fn run() -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    Err(not_implemented("C2"))
}

/// Step 2: connects and completes the handshake; the stream is the raw
/// pipe afterwards (bytes read past the response head are not lost).
pub async fn handshake(descriptor: &McpLaunchDescriptor) -> Result<TcpStream, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = descriptor;
    Err(not_implemented("C2"))
}

/// Step 3: copies stdin to `stream` and `stream` to stdout until either
/// side ends.
pub async fn relay(stream: TcpStream) -> Result<(), Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = stream;
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn mcp_launch_handshake_matches_the_fixture() {
        // Against the fake endpoint: the request head is byte-for-byte the
        // fixture's request; a 101 answer yields the stream.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn mcp_launch_rejections_end_with_their_meaning() {
        // Each rejection of the fixture (400, 401, 403, 404, 410, 503): a
        // failure whose message explains it; nothing on stdout.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn mcp_launch_relays_both_ways_until_close() {
        // Bytes written to the fake stdin reach the endpoint and the
        // endpoint's bytes reach stdout, including bytes that came with the
        // 101 response; closing the socket ends the relay.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn mcp_launch_without_descriptor_explains_itself() {
        // CODEG_EXT_MCP_LAUNCH unset: MissingEnv's message on stderr, exit 2.
    }
}
