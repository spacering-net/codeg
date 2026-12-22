//! The Codeg mobile app's core, free of Tauri so it builds and is tested on
//! any desktop.
//!
//! The app shows each computer's own `/mobile` page: nothing of Codeg's UI is
//! bundled into the app, so the app and the computer can never disagree about
//! it. A computer is reached through a loopback proxy ([`proxy`]): every
//! computer the phone knows gets a port of its own on `127.0.0.1`, which the
//! WebView sees as a separate, secure origin. The proxy forwards the page's
//! requests, WebSockets and streams to the computer and adds the phone's
//! credentials on the way, so the page itself never holds them.
//!
//! - [`hosts`]: the computers this phone knows, and their ports.
//! - [`secrets`]: where their credentials are kept.
//! - [`direct`]: reaching a computer's web service directly (LAN, or its own
//!   HTTPS address) and pairing with it.
//! - [`local_network`]: Android's permission to reach computers on the LAN.
//! - [`relay`]: reaching a computer through a relay (end-to-end encrypted
//!   tunnel, `codeg-relay-client`).
//! - [`routes`]: asking a computer for the route the phone lacks, so one
//!   scan gives both.
//! - [`pair_link`]: what a scanned QR code (or a pasted link) asks for.
//! - [`srn`]: the person's SpaceRing account, whose computers are added
//!   without a code.
//! - [`legacy`]: bringing over the computers the previous native apps kept.
//! - [`proxy`]: the loopback proxy.
//! - [`device`]: how the phone names itself to a computer.
//! - [`push`]: native push notifications (the phone's push address, each
//!   computer's key and subscription).
//! - [`revoke`]: telling a removed computer to forget the phone, again
//!   until it hears.

pub mod device;
pub mod direct;
pub mod hosts;
pub mod legacy;
pub mod local_network;
pub mod ops;
pub mod pair_link;
pub mod proxy;
pub mod push;
pub mod relay;
pub mod revoke;
pub mod routes;
pub mod secrets;
pub mod srn;

/// The version of the contract between the app and a computer's `/mobile`
/// page: what `/__codeg_native/v1/*` offers and what the page may expect of
/// the app. A computer that reports a lower `nativeContract` (or none) from
/// `/api/health` is too old to be opened.
pub const NATIVE_CONTRACT: u32 = 1;

/// Unix time in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}
