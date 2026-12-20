//! Errors of pairing, resuming and the tunnel, each with a stable code.

/// Everything that can go wrong on the Device side. [`Error::code`] is a
/// stable string for the app (and its translations) to branch on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Not a pairing link, a link this client cannot read, or a link for
    /// another Host than the page origin it came from names.
    #[error("invalid pairing link: {0}")]
    InvalidLink(String),
    /// The link's `exp` has passed, or every relay kept refusing its gate
    /// (4401) for longer than a freshly armed gate needs to arrive.
    #[error("the pairing link has expired")]
    LinkExpired,
    /// Another device won this pairing secret (4410).
    #[error("the pairing link was already used by another device")]
    PairingUsed,
    /// No relay could be reached (network errors, timeouts, draining relays).
    #[error("no relay could be reached: {0}")]
    Unreachable(String),
    /// Every relay answered that the Host is not online there (4404).
    #[error("the computer is offline")]
    HostOffline,
    /// The Host does not know this device any more: its own `auth.fail` or
    /// `bye{revoked}`, or every relay refusing the device (4403).
    #[error("this device was removed from the computer ({reason})")]
    Revoked { reason: String },
    /// The person at the Host denied the pairing, or let it time out.
    #[error("the pairing was denied ({reason})")]
    Denied { reason: String },
    /// A relay limits how fast this network connects (4429, HTTP 429 or 503).
    #[error("rate limited by the relay")]
    RateLimited,
    /// The relay that has the Host refuses this device for one of the Host's
    /// limits (4413, or 4403 while other relays do not have the Host).
    #[error("the computer is over a connection or device limit")]
    OverLimit,
    /// msg2's identity is not the Host the link names (§9.2).
    #[error("the computer could not prove it is the one the link names")]
    HostIdentity,
    /// An account pairing reached the computer's relay, but the computer's
    /// Codeg cannot take account pairings yet (4426).
    #[error("Codeg on the computer is too old for adding it from a SpaceRing account")]
    HostOutdated,
    /// The relays do not know account pairings yet: they closed on the
    /// `account` hello as on a protocol error.
    #[error("the relay does not take SpaceRing account pairings yet")]
    RelayOutdated,
    /// The relay or the computer refused the account pairing's ticket
    /// (4401): used, expired, or for another device. A new attempt asks for
    /// a new ticket.
    #[error("the pairing ticket was refused")]
    TicketRefused,
    /// The Host refused the WebSocket (`WS_REJECT`).
    #[error("the WebSocket was rejected with {status}")]
    WsRejected { status: u16 },
    /// The tunnel is not ready, or ended.
    #[error("the tunnel is closed: {0}")]
    TunnelClosed(String),
    /// The HTTP exchange or WebSocket ended: reset by the Host, or already
    /// closed on this side.
    #[error("the stream ended: {0}")]
    StreamClosed(String),
    /// A request this client will not send (path, head over one frame,
    /// a request body that failed).
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// The peer broke the protocol, or a stored pairing is unreadable.
    #[error("protocol error: {0}")]
    Protocol(String),
}

impl Error {
    /// A stable code per variant.
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidLink(_) => "invalid_link",
            Error::LinkExpired => "link_expired",
            Error::PairingUsed => "pairing_used",
            Error::Unreachable(_) => "unreachable",
            Error::HostOffline => "host_offline",
            Error::Revoked { .. } => "revoked",
            Error::Denied { .. } => "denied",
            Error::RateLimited => "rate_limited",
            Error::OverLimit => "over_limit",
            Error::HostIdentity => "host_identity",
            Error::HostOutdated => "host_outdated",
            Error::RelayOutdated => "relay_outdated",
            Error::TicketRefused => "ticket_refused",
            Error::WsRejected { .. } => "ws_rejected",
            Error::TunnelClosed(_) => "tunnel_closed",
            Error::StreamClosed(_) => "stream_closed",
            Error::InvalidRequest(_) => "invalid_request",
            Error::Protocol(_) => "protocol",
        }
    }
}

/// Why a tunnel ended ([`crate::Tunnel::closed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The Host removed this device: `bye{revoked}` or `auth.fail`.
    Revoked { reason: String },
    /// The Host said `bye` for another reason (`update_host`, …).
    Bye { reason: String },
    /// The connection ended: the relay or the Host closed it, the socket
    /// failed, or a write or a flow-control window stalled. `code` is the
    /// WebSocket close code when there was one.
    Network { code: Option<u16> },
    /// A protocol violation by either side (4400).
    Protocol { detail: String },
    /// Nothing arrived within the idle limit, or a [`crate::Tunnel::ping_now`]
    /// probe went unanswered.
    Idle,
    /// Closed on this side ([`crate::Tunnel::close`], or every handle dropped).
    Local,
}

impl CloseReason {
    pub(crate) fn describe(&self) -> String {
        match self {
            CloseReason::Revoked { reason } => format!("revoked ({reason})"),
            CloseReason::Bye { reason } => format!("bye ({reason})"),
            CloseReason::Network { code: Some(code) } => format!("connection closed ({code})"),
            CloseReason::Network { code: None } => "connection lost".to_string(),
            CloseReason::Protocol { detail } => format!("protocol error: {detail}"),
            CloseReason::Idle => "the host stopped answering".to_string(),
            CloseReason::Local => "closed".to_string(),
        }
    }

    /// The error a call on a tunnel that ended this way fails with.
    pub(crate) fn to_error(&self) -> Error {
        match self {
            CloseReason::Revoked { reason } => Error::Revoked {
                reason: reason.clone(),
            },
            CloseReason::Protocol { detail } => Error::Protocol(detail.clone()),
            other => Error::TunnelClosed(other.describe()),
        }
    }
}
