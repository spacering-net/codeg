//! Codeg relay protocol v1, Device side (`docs/relay-protocol.md` §5, §9,
//! §10, §13.4): pairing with a Host from its pairing link or from a
//! SpaceRing account's pairing ticket, resuming with the stored
//! credentials, and the end-to-end encrypted tunnel that carries HTTP
//! requests and WebSockets to the Host.
//!
//! The Rust twin of the relay Shell's `relay-shell/src/tunnel`
//! (`connect.ts`, `client.ts`, `tunnel.ts`), for native apps. The protocol
//! itself (Noise, frames, wire types) is `codeg-relay-proto`.
//!
//! ```no_run
//! # async fn demo(link: &str) -> Result<(), codeg_relay_client::Error> {
//! use codeg_relay_client::{begin_pairing, resume, HttpRequest, PairOptions};
//! let pairing = begin_pairing(link, PairOptions::default()).await?;
//! println!("compare {}", pairing.sas);
//! let (credentials, tunnel) = pairing.wait_approval().await?;
//! let response = tunnel
//!     .http(
//!         HttpRequest {
//!             method: "GET".into(),
//!             path: "/".into(),
//!             query: String::new(),
//!             headers: vec![],
//!         },
//!         None,
//!     )
//!     .await?;
//! # let _ = (credentials, response, resume);
//! # Ok(())
//! # }
//! ```
//!
//! Requires a tokio runtime.

#![forbid(unsafe_code)]

mod catalog;
mod client;
mod connect;
mod error;
mod tunnel;
mod types;

/// The byte buffer of bodies and binary messages.
pub use bytes::Bytes;
pub use client::{begin_account_pairing, begin_pairing, resume, resume_with, Pairing};
pub use error::{CloseReason, Error};
pub use tunnel::{Tunnel, WebSocket, WsReceiver, WsSender};
pub use types::{
    AccountTarget, BodyStream, Credentials, DeviceKey, HostInfo, HttpRequest, HttpResponse,
    PairOptions, RelayRoute, ResponseBody, ResumeOptions, Timings, WsMessage, MAX_STREAMS,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send<T: Send>(_: &T) {}
    fn assert_send_sync<T: Send + Sync>() {}

    /// The app spawns these on its runtime.
    #[allow(dead_code, unused_must_use)]
    fn futures_and_handles_are_send(
        tunnel: Tunnel,
        pairing: Pairing,
        credentials: Credentials,
        target: AccountTarget,
        mut socket: WebSocket,
    ) {
        assert_send(&begin_pairing("", PairOptions::default()));
        assert_send(&begin_account_pairing(target, PairOptions::default()));
        assert_send(&pairing.wait_approval());
        assert_send(&resume(&credentials));
        assert_send(&tunnel.http(
            HttpRequest {
                method: String::new(),
                path: String::new(),
                query: String::new(),
                headers: Vec::new(),
            },
            None,
        ));
        assert_send(&tunnel.websocket("", "", Vec::new()));
        assert_send(&tunnel.closed());
        assert_send(&socket.sender.send(WsMessage::Text(String::new())));
        assert_send(&socket.receiver.recv());
        assert_send_sync::<Tunnel>();
        assert_send_sync::<Error>();
        assert_send_sync::<Credentials>();
    }
}
