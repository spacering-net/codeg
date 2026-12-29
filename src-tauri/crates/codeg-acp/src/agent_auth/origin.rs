//! Whether the client asking for a sign-in is on this computer (DESIGN §8A
//! v3.3): decided per request. `codeg-server` never says so, whatever the
//! peer's address: a tunnel ends there too. A remote client is never given a
//! sign-in that opens a browser here.

use std::net::IpAddr;

/// Where a sign-in request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientOrigin {
    /// The desktop app's own webview (a Tauri command).
    Desktop,
    /// Direct access: the desktop's web service or codeg-server, on its own
    /// listener.
    Direct {
        /// The peer address, when the listener knows it and it says where the
        /// client is (the desktop's web service only).
        peer: Option<IpAddr>,
        /// A proxy in front of the listener passed the request on (forwarding
        /// headers, or proxy authentication): the peer is the proxy, not the
        /// client.
        forwarded: bool,
    },
    /// A relay tunnel.
    Relay,
}

impl ClientOrigin {
    /// Local: the desktop's webview, or a direct request whose peer is a
    /// loopback address and that no proxy passed on. Everything else is
    /// remote: the relay, another device over direct access, the Codeg app
    /// (it reaches the computer from the phone, over direct access or a
    /// relay), a direct request with no known peer.
    pub fn is_local(&self) -> bool {
        match self {
            Self::Desktop => true,
            Self::Direct {
                peer: Some(peer),
                forwarded: false,
            } => is_loopback(*peer),
            Self::Direct { .. } | Self::Relay => false,
        }
    }
}

/// `127.0.0.0/8`, `::1`, and an IPv4 loopback address mapped into IPv6
/// (`::ffff:127.0.0.1`, what a dual-stack listener reports).
pub fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}
