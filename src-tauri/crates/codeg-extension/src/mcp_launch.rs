//! The managed launcher for extension MCP servers (plan §10.3, §11.4.1
//! "MCP 启动器").
//!
//! An extension's MCP server is never started by the agent. Instead:
//!
//! 1. When a session gets the server, the seam (X1) asks the
//!    [`McpLaunchIssuer`] for a [`McpLaunchDescriptor`] bound to the
//!    extension's activation, and injects into the agent's MCP config the
//!    command `<absolute path of codeg-cli> extension mcp-launch`
//!    ([`MCP_LAUNCH_ARGS`]) with the descriptor's JSON in the environment
//!    variable [`MCP_LAUNCH_ENV`].
//! 2. When the agent starts that command, the launcher (C2) connects to the
//!    descriptor's endpoint and sends the relay handshake
//!    ([`McpLaunchDescriptor::request_head`]): `GET /ext/mcp-relay/<serverId>`
//!    with `Connection: Upgrade`, `Upgrade: codeg-ext-mcp` and the
//!    credential as a bearer token.
//! 3. Codeg (P1) checks the request ([`RelayRequest::parse`]) and the
//!    credential ([`McpLaunchIssuer::verify`]); under the revocation gate it
//!    checks the activation, spawns the real server from the manifest and
//!    registers it; then answers `101 Switching Protocols`
//!    ([`response_head`]).
//! 4. From then on the connection is a raw byte pipe: the launcher copies
//!    its stdin to the socket and the socket to its stdout; Codeg copies the
//!    socket to the server's stdin and its stdout back.
//!
//! The relay route lives on the local CLI listener, outside the routes the
//! CLI access switch controls, and is authenticated by the credential alone.
//! A credential works only for its server and activation: revoking the
//! activation ends the servers and refuses further handshakes, including
//! those of descriptors cached in a forked or resumed session.
//!
//! `schema/mcp-relay.fixture.json` holds a complete handshake and its
//! rejections, byte for byte; P1 and C2 test against it.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::error::ExtError;
use crate::ids::{ActivationId, InstanceId};

/// The environment variable that carries the descriptor's JSON to the
/// launcher.
pub const MCP_LAUNCH_ENV: &str = "CODEG_EXT_MCP_LAUNCH";

/// The launcher's arguments after the `codeg-cli` executable.
pub const MCP_LAUNCH_ARGS: [&str; 2] = ["extension", "mcp-launch"];

/// The descriptor format this build writes and reads.
pub const DESCRIPTOR_FORMAT: u32 = 1;

/// The relay route, followed by the (percent-encoded) server id.
pub const RELAY_PATH_PREFIX: &str = "/ext/mcp-relay/";

/// The relay handshake's HTTP method.
pub const RELAY_METHOD: &str = "GET";

/// The relay handshake's `Upgrade` protocol token.
pub const RELAY_UPGRADE: &str = "codeg-ext-mcp";

/// The handshake succeeded; the connection is now a byte pipe.
pub const RELAY_STATUS_SWITCHING: u16 = 101;
/// Not a relay request (wrong method, or not an upgrade to
/// [`RELAY_UPGRADE`]).
pub const RELAY_STATUS_BAD_REQUEST: u16 = 400;
/// No credential, or one Codeg did not issue.
pub const RELAY_STATUS_UNAUTHORIZED: u16 = 401;
/// The credential belongs to another server.
pub const RELAY_STATUS_FORBIDDEN: u16 = 403;
/// No such route (the path is not under [`RELAY_PATH_PREFIX`]).
pub const RELAY_STATUS_NOT_FOUND: u16 = 404;
/// The activation the credential belongs to was revoked (the extension was
/// disabled, updated or removed).
pub const RELAY_STATUS_GONE: u16 = 410;
/// The server could not be started.
pub const RELAY_STATUS_UNAVAILABLE: u16 = 503;

/// Longest server id accepted in a relay path, in bytes (the manifest's
/// contribution ids are at most 64).
pub const MAX_SERVER_ID_BYTES: usize = 64;

/// One extension MCP server of one activation: what a descriptor's
/// credential is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct McpServerRef {
    /// The extension instance.
    pub instance: InstanceId,
    /// Its activation.
    pub activation: ActivationId,
    /// The server's `id` in the manifest's `contributes.mcp`.
    pub server_id: String,
    /// Environment overrides `session.open.before` gave this server for this
    /// session (`McpInjection::env`), applied over the manifest's declared
    /// `env` before `${setting:…}` expansion. Bound to the credential like
    /// the rest: [`McpLaunchIssuer::verify`] hands back the reference as
    /// issued, so the relay spawns the server with it. The descriptor never
    /// carries it (the agent could change it there). Empty when no hook
    /// parameterized the server.
    pub env: BTreeMap<String, String>,
}

/// What the launcher needs to reach its server: the JSON in
/// [`MCP_LAUNCH_ENV`].
///
/// The credential works only for this server of this activation, so the
/// agent seeing it is harmless; it is still kept out of logs (`Debug` hides
/// it).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpLaunchDescriptor {
    /// The descriptor format ([`DESCRIPTOR_FORMAT`]).
    pub format: u32,
    /// Where the relay listens: `http://127.0.0.1:<port>`.
    pub endpoint: String,
    /// The bearer credential for the handshake.
    pub credential: String,
    /// The extension instance.
    pub ext: InstanceId,
    /// The activation the credential is bound to.
    pub activation: ActivationId,
    /// The server's `id` in the manifest.
    pub server_id: String,
}

impl fmt::Debug for McpLaunchDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpLaunchDescriptor")
            .field("format", &self.format)
            .field("endpoint", &self.endpoint)
            .field("credential", &"<redacted>")
            .field("ext", &self.ext)
            .field("activation", &self.activation)
            .field("server_id", &self.server_id)
            .finish()
    }
}

impl McpLaunchDescriptor {
    /// A descriptor for `server`, reachable at `127.0.0.1:port`.
    pub fn new(port: u16, credential: impl Into<String>, server: &McpServerRef) -> Self {
        Self {
            format: DESCRIPTOR_FORMAT,
            endpoint: format!("http://127.0.0.1:{port}"),
            credential: credential.into(),
            ext: server.instance.clone(),
            activation: server.activation.clone(),
            server_id: server.server_id.clone(),
        }
    }

    /// The server this descriptor reaches, without the hook's environment
    /// overrides (the descriptor does not carry them; the issuer's `verify`
    /// returns the reference as issued, overrides included).
    pub fn server(&self) -> McpServerRef {
        McpServerRef {
            instance: self.ext.clone(),
            activation: self.activation.clone(),
            server_id: self.server_id.clone(),
            env: BTreeMap::new(),
        }
    }

    /// The JSON to put in [`MCP_LAUNCH_ENV`].
    pub fn to_env_value(&self) -> String {
        // Strings and ids only: serializing cannot fail.
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads the JSON of [`MCP_LAUNCH_ENV`].
    ///
    /// # Errors
    ///
    /// [`McpLaunchError::InvalidDescriptor`] for malformed JSON, another
    /// format, or an endpoint that is not loopback HTTP.
    pub fn from_env_value(value: &str) -> Result<Self, McpLaunchError> {
        let descriptor: Self = serde_json::from_str(value)
            .map_err(|error| McpLaunchError::InvalidDescriptor(error.to_string()))?;
        if descriptor.format != DESCRIPTOR_FORMAT {
            return Err(McpLaunchError::InvalidDescriptor(format!(
                "descriptor format {} is not {DESCRIPTOR_FORMAT}; use the codeg-cli of the \
                 running Codeg",
                descriptor.format
            )));
        }
        descriptor.socket_addr()?;
        if descriptor.server_id.is_empty() || descriptor.credential.is_empty() {
            return Err(McpLaunchError::InvalidDescriptor(
                "the descriptor has no server id or credential".to_owned(),
            ));
        }
        Ok(descriptor)
    }

    /// Reads the descriptor from this process's [`MCP_LAUNCH_ENV`].
    ///
    /// # Errors
    ///
    /// [`McpLaunchError::MissingEnv`] when the variable is not set, or what
    /// [`McpLaunchDescriptor::from_env_value`] returns.
    pub fn from_env() -> Result<Self, McpLaunchError> {
        let value = std::env::var(MCP_LAUNCH_ENV).map_err(|_| McpLaunchError::MissingEnv)?;
        Self::from_env_value(&value)
    }

    /// The address to connect to: the endpoint's, which must be HTTP on a
    /// loopback address.
    ///
    /// # Errors
    ///
    /// [`McpLaunchError::InvalidDescriptor`] otherwise.
    pub fn socket_addr(&self) -> Result<SocketAddr, McpLaunchError> {
        let invalid = || {
            McpLaunchError::InvalidDescriptor(format!(
                "endpoint {:?} is not http://<loopback address>:<port>",
                self.endpoint
            ))
        };
        let authority = self.endpoint.strip_prefix("http://").ok_or_else(invalid)?;
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        let address: SocketAddr = authority.parse().map_err(|_| invalid())?;
        if !is_loopback(address.ip()) || address.port() == 0 {
            return Err(invalid());
        }
        Ok(address)
    }

    /// The relay path: `/ext/mcp-relay/<serverId>`.
    pub fn relay_path(&self) -> String {
        relay_path(&self.server_id)
    }

    /// The handshake request's head, exactly as the launcher sends it (CRLF
    /// line ends, empty line at the end, no body).
    ///
    /// # Errors
    ///
    /// As [`McpLaunchDescriptor::socket_addr`].
    pub fn request_head(&self) -> Result<String, McpLaunchError> {
        let address = self.socket_addr()?;
        Ok(format!(
            "{RELAY_METHOD} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\n\
             Upgrade: {RELAY_UPGRADE}\r\nAuthorization: Bearer {credential}\r\n\r\n",
            path = self.relay_path(),
            credential = self.credential,
        ))
    }
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

/// The relay path of `server_id`: [`RELAY_PATH_PREFIX`] followed by the id,
/// percent-encoding every byte outside `A-Z a-z 0-9 - . _ ~`.
pub fn relay_path(server_id: &str) -> String {
    let mut path = String::with_capacity(RELAY_PATH_PREFIX.len() + server_id.len());
    path.push_str(RELAY_PATH_PREFIX);
    for byte in server_id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            path.push(char::from(byte));
        } else {
            path.push_str(&format!("%{byte:02X}"));
        }
    }
    path
}

/// The server id of a relay path; `None` when the path is not a relay path
/// or its id is malformed (empty, too long, bad escape, not UTF-8, contains
/// `/`).
pub fn parse_relay_path(path: &str) -> Option<String> {
    let encoded = path.strip_prefix(RELAY_PATH_PREFIX)?;
    if encoded.is_empty() || encoded.contains('/') {
        return None;
    }
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = encoded.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let id = String::from_utf8(decoded).ok()?;
    (!id.is_empty() && id.len() <= MAX_SERVER_ID_BYTES && !id.contains('/')).then_some(id)
}

/// The head of a relay handshake response with `status`. For 101 it carries
/// `Connection: Upgrade` and `Upgrade: codeg-ext-mcp`; for a rejection,
/// `Connection: close` and an empty body.
pub fn response_head(status: u16) -> String {
    if status == RELAY_STATUS_SWITCHING {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {RELAY_UPGRADE}\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 {status} {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            reason_phrase(status)
        )
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        410 => "Gone",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// A relay handshake request as the relay endpoint read it.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayRequest {
    /// The server id from the path.
    pub server_id: String,
    /// The bearer credential.
    pub credential: String,
}

impl fmt::Debug for RelayRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayRequest")
            .field("server_id", &self.server_id)
            .field("credential", &"<redacted>")
            .finish()
    }
}

/// Why a relay handshake is refused, with the status to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayRejection {
    /// The HTTP status.
    pub status: u16,
    /// Why, for logs.
    pub reason: &'static str,
}

impl RelayRequest {
    /// Reads a handshake request head (request line and headers, up to the
    /// empty line; CRLF or LF line ends; header names case-insensitive).
    /// Checks the form only; the credential is checked by
    /// [`McpLaunchIssuer::verify`].
    ///
    /// # Errors
    ///
    /// [`RELAY_STATUS_BAD_REQUEST`] for a malformed head, another method, or
    /// no upgrade to [`RELAY_UPGRADE`]; [`RELAY_STATUS_NOT_FOUND`] for
    /// another path; [`RELAY_STATUS_UNAUTHORIZED`] without a bearer
    /// credential.
    pub fn parse(head: &str) -> Result<Self, RelayRejection> {
        let reject = |status: u16, reason: &'static str| RelayRejection { status, reason };
        let mut lines = head.lines().map(|line| line.trim_end_matches('\r'));
        let request_line = lines
            .next()
            .ok_or_else(|| reject(RELAY_STATUS_BAD_REQUEST, "empty request"))?;
        let mut parts = request_line.split(' ');
        let (Some(method), Some(target), Some(version), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(reject(RELAY_STATUS_BAD_REQUEST, "malformed request line"));
        };
        if !version.starts_with("HTTP/1.") {
            return Err(reject(RELAY_STATUS_BAD_REQUEST, "not HTTP/1.x"));
        }
        if method != RELAY_METHOD {
            return Err(reject(RELAY_STATUS_BAD_REQUEST, "the relay only takes GET"));
        }
        let path = target.split('?').next().unwrap_or(target);
        let server_id = parse_relay_path(path)
            .ok_or_else(|| reject(RELAY_STATUS_NOT_FOUND, "not a relay path"))?;

        let mut connection_upgrade = false;
        let mut upgrade_ok = false;
        let mut credential = None;
        for line in lines {
            if line.is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else {
                return Err(reject(RELAY_STATUS_BAD_REQUEST, "malformed header"));
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("connection") {
                connection_upgrade |= value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
            } else if name.eq_ignore_ascii_case("upgrade") {
                upgrade_ok |= value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case(RELAY_UPGRADE));
            } else if name.eq_ignore_ascii_case("authorization") {
                if let Some((scheme, token)) = value.split_once(' ') {
                    if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
                        credential = Some(token.trim().to_owned());
                    }
                }
            }
        }
        if !(connection_upgrade && upgrade_ok) {
            return Err(reject(
                RELAY_STATUS_BAD_REQUEST,
                "not an upgrade to codeg-ext-mcp",
            ));
        }
        let credential =
            credential.ok_or_else(|| reject(RELAY_STATUS_UNAUTHORIZED, "no bearer credential"))?;
        Ok(Self {
            server_id,
            credential,
        })
    }
}

/// Why issuing or checking a launch failed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum McpLaunchError {
    /// Codeg cannot relay right now (the local listener is not running).
    /// The seam then leaves the server out of the session.
    #[error("extension MCP servers are unavailable: {0}")]
    Unavailable(String),
    /// The credential is not one Codeg issued (or it was forgotten).
    #[error("unknown MCP launch credential")]
    UnknownCredential,
    /// The credential belongs to another server.
    #[error("the MCP launch credential is for server {expected:?}, not {requested:?}")]
    ServerMismatch {
        /// The server the credential is for.
        expected: String,
        /// The server the handshake asked for.
        requested: String,
    },
    /// The activation the credential is bound to was revoked.
    #[error("extension {instance} was disabled or updated; start a new session")]
    Revoked {
        /// The extension instance.
        instance: InstanceId,
    },
    /// The launcher was started without [`MCP_LAUNCH_ENV`].
    #[error("CODEG_EXT_MCP_LAUNCH is not set: this command is started by Codeg for an agent")]
    MissingEnv,
    /// The descriptor is malformed.
    #[error("invalid MCP launch descriptor: {0}")]
    InvalidDescriptor(String),
    /// Anything else, in the shared error vocabulary.
    #[error(transparent)]
    Ext(#[from] ExtError),
}

impl McpLaunchError {
    /// The relay handshake status for this error.
    pub fn relay_status(&self) -> u16 {
        match self {
            McpLaunchError::UnknownCredential => RELAY_STATUS_UNAUTHORIZED,
            McpLaunchError::ServerMismatch { .. } => RELAY_STATUS_FORBIDDEN,
            McpLaunchError::Revoked { .. } => RELAY_STATUS_GONE,
            McpLaunchError::MissingEnv | McpLaunchError::InvalidDescriptor(_) => {
                RELAY_STATUS_BAD_REQUEST
            }
            McpLaunchError::Unavailable(_) | McpLaunchError::Ext(_) => RELAY_STATUS_UNAVAILABLE,
        }
    }
}

/// Issues and checks launch descriptors (P1 implements it in the root crate;
/// injected through `codeg_acp::acp::ext_bridge`). Every method is cheap and
/// synchronous: they never wait on I/O, so the seam may call them while
/// building a session's MCP list.
pub trait McpLaunchIssuer: Send + Sync {
    /// A descriptor for `server`, with a fresh credential bound to it.
    ///
    /// # Errors
    ///
    /// [`McpLaunchError::Unavailable`] when the relay cannot be reached (the
    /// seam then injects nothing for this server and leaves a note in the
    /// session).
    fn issue(&self, server: &McpServerRef) -> Result<McpLaunchDescriptor, McpLaunchError>;

    /// The server a handshake's credential is bound to, as it was issued
    /// (its `env` included), checked against the server id the handshake
    /// asked for.
    ///
    /// # Errors
    ///
    /// [`McpLaunchError::UnknownCredential`], [`McpLaunchError::ServerMismatch`],
    /// or [`McpLaunchError::Revoked`] when the issuer already knows the
    /// activation is gone. The caller still checks the activation under the
    /// revocation gate before spawning.
    fn verify(&self, server_id: &str, credential: &str) -> Result<McpServerRef, McpLaunchError>;

    /// Forgets `credentials`, issued for a launch whose agent connection is
    /// gone: a later handshake with one of them is refused. A server one of
    /// them already started runs on until it ends. Unknown credentials are
    /// skipped. The default forgets nothing.
    fn release(&self, credentials: &[String]) {
        let _ = credentials;
    }
}

/// The issuer when extensions are not there: nothing can be issued, nothing
/// verifies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoopMcpLaunchIssuer;

impl McpLaunchIssuer for NoopMcpLaunchIssuer {
    fn issue(&self, _server: &McpServerRef) -> Result<McpLaunchDescriptor, McpLaunchError> {
        Err(McpLaunchError::Unavailable(
            "extensions are not enabled".to_owned(),
        ))
    }

    fn verify(&self, _server_id: &str, _credential: &str) -> Result<McpServerRef, McpLaunchError> {
        Err(McpLaunchError::UnknownCredential)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> McpServerRef {
        McpServerRef {
            instance: "acme.sentry".parse().expect("valid instance"),
            activation: ActivationId::new("a1").expect("valid activation"),
            server_id: "sentry".to_owned(),
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn mcp_launch_descriptor_env_round_trip_and_redaction() {
        let descriptor = McpLaunchDescriptor::new(43123, "cred-123", &server());
        let env = descriptor.to_env_value();
        let back = McpLaunchDescriptor::from_env_value(&env).expect("parse");
        assert_eq!(back, descriptor);
        assert_eq!(back.server(), server());
        assert!(env.contains("\"serverId\":\"sentry\""));
        assert!(!format!("{descriptor:?}").contains("cred-123"));
        assert_eq!(
            descriptor.socket_addr().expect("addr"),
            "127.0.0.1:43123".parse::<SocketAddr>().expect("addr")
        );
    }

    #[test]
    fn mcp_launch_descriptor_rejects_non_loopback_and_other_formats() {
        let mut descriptor = McpLaunchDescriptor::new(43123, "c", &server());
        descriptor.endpoint = "http://10.0.0.5:43123".to_owned();
        assert!(matches!(
            McpLaunchDescriptor::from_env_value(&descriptor.to_env_value()),
            Err(McpLaunchError::InvalidDescriptor(_))
        ));
        descriptor.endpoint = "https://127.0.0.1:43123".to_owned();
        assert!(descriptor.socket_addr().is_err());
        descriptor.endpoint = "http://[::1]:43123".to_owned();
        assert!(descriptor.socket_addr().is_ok());

        let mut other = McpLaunchDescriptor::new(1, "c", &server());
        other.format = 2;
        assert!(matches!(
            McpLaunchDescriptor::from_env_value(&other.to_env_value()),
            Err(McpLaunchError::InvalidDescriptor(_))
        ));
        assert!(McpLaunchDescriptor::from_env_value("{").is_err());
    }

    #[test]
    fn mcp_launch_handshake_head_parses_back() {
        let descriptor = McpLaunchDescriptor::new(43123, "cred-123", &server());
        let head = descriptor.request_head().expect("head");
        assert_eq!(
            head,
            "GET /ext/mcp-relay/sentry HTTP/1.1\r\nHost: 127.0.0.1:43123\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\nAuthorization: Bearer cred-123\r\n\r\n"
        );
        let request = RelayRequest::parse(&head).expect("parse");
        assert_eq!(request.server_id, "sentry");
        assert_eq!(request.credential, "cred-123");
        assert!(!format!("{request:?}").contains("cred-123"));
        assert_eq!(
            response_head(RELAY_STATUS_SWITCHING),
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\n\r\n"
        );
        assert!(response_head(RELAY_STATUS_GONE).starts_with("HTTP/1.1 410 Gone\r\n"));
    }

    #[test]
    fn mcp_launch_handshake_rejections() {
        let cases = [
            ("POST /ext/mcp-relay/s HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\nAuthorization: Bearer c\r\n\r\n", RELAY_STATUS_BAD_REQUEST),
            ("GET /ext/other/s HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\nAuthorization: Bearer c\r\n\r\n", RELAY_STATUS_NOT_FOUND),
            ("GET /ext/mcp-relay/s HTTP/1.1\r\nUpgrade: codeg-ext-mcp\r\nAuthorization: Bearer c\r\n\r\n", RELAY_STATUS_BAD_REQUEST),
            ("GET /ext/mcp-relay/s HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nAuthorization: Bearer c\r\n\r\n", RELAY_STATUS_BAD_REQUEST),
            ("GET /ext/mcp-relay/s HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\n\r\n", RELAY_STATUS_UNAUTHORIZED),
            ("GET /ext/mcp-relay/s HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: codeg-ext-mcp\r\nAuthorization: Basic Yzpj\r\n\r\n", RELAY_STATUS_UNAUTHORIZED),
            ("", RELAY_STATUS_BAD_REQUEST),
        ];
        for (head, status) in cases {
            let rejection = RelayRequest::parse(head).expect_err(head);
            assert_eq!(rejection.status, status, "{head:?}");
        }
        // Header names and the connection token list are case-insensitive.
        let lenient = "GET /ext/mcp-relay/s HTTP/1.1\nconnection: keep-alive, upgrade\nUPGRADE: Codeg-Ext-Mcp\nauthorization: bearer c\n\n";
        assert_eq!(RelayRequest::parse(lenient).expect("parse").credential, "c");
    }

    #[test]
    fn mcp_launch_relay_path_encodes_and_decodes() {
        assert_eq!(relay_path("sentry"), "/ext/mcp-relay/sentry");
        assert_eq!(relay_path("a b/c"), "/ext/mcp-relay/a%20b%2Fc");
        assert_eq!(
            parse_relay_path("/ext/mcp-relay/a%20b").as_deref(),
            Some("a b")
        );
        assert_eq!(parse_relay_path("/ext/mcp-relay/a%2Fb"), None);
        assert_eq!(parse_relay_path("/ext/mcp-relay/"), None);
        assert_eq!(parse_relay_path("/ext/mcp-relay/a/b"), None);
        assert_eq!(parse_relay_path("/ext/mcp-relay/%zz"), None);
        assert_eq!(parse_relay_path(&relay_path(&"x".repeat(65))), None);
        assert_eq!(parse_relay_path("/other/sentry"), None);
    }

    #[test]
    fn mcp_launch_noop_issuer_issues_nothing() {
        let issuer = NoopMcpLaunchIssuer;
        assert!(matches!(
            issuer.issue(&server()),
            Err(McpLaunchError::Unavailable(_))
        ));
        assert_eq!(
            issuer.verify("sentry", "x"),
            Err(McpLaunchError::UnknownCredential)
        );
        assert_eq!(
            McpLaunchError::Revoked {
                instance: server().instance
            }
            .relay_status(),
            RELAY_STATUS_GONE
        );
    }
}
