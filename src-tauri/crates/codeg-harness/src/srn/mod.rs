//! Signing in to SpaceRing (SRN), the account behind spacering.net.
//!
//! The desktop app signs in with OAuth 2.0's authorization code grant, PKCE
//! (S256) and a loopback redirect (RFC 8252 §7.3), as `api/clients/` on the
//! SpaceRing side expects of a public client:
//!
//! 1. Codeg makes a `state` and a `verifier` (32 random bytes each), listens on
//!    `127.0.0.1` at a port the system picks, and creates a login request whose
//!    redirect is `http://127.0.0.1:<port>/auth/callback`.
//! 2. The system browser opens the authorization page; the request travels in
//!    its fragment, which no server ever receives.
//! 3. The page sends the browser back to the loopback address with a code (or
//!    `error=access_denied`). The listener takes exactly one such answer, whose
//!    `state` matches, and closes.
//! 4. Codeg exchanges the code once — never again, whatever happens to the
//!    answer — keeps the token in the OS keychain, and confirms who it belongs
//!    to with `/me`.
//!
//! codeg-server signs in to the same account service with one difference:
//! the browser comes back to the web page that started the sign-in
//! (`<origin>/srn-callback/`, the code in the fragment), which hands the code
//! to the server over its own authenticated API (`account::ReturnMode`).
//!
//! What is here, in both runtimes:
//!
//! - [`client`] — the SRN account API (login requests, the code exchange,
//!   `/me`, `logout`, the relay host registration and token, and the relay
//!   region config) under the rules of the Harness client it shares its
//!   pieces with: the user's proxy, HTTPS, bounded answers, and no redirect
//!   followed.
//! - [`pkce`] — the flow's secrets and the opaque values SpaceRing hands out,
//!   none of which can be printed by accident.
//! - [`error`] — what can go wrong, as the stable codes and i18n keys the
//!   frontend explains.
//! - [`account`] — the app-level account service: the current account, the
//!   flow generations, the online check, the relay requests; [`instance`]
//!   makes the process's one service and hands it out; [`relay`] the relay
//!   requests' shapes and failures; [`loopback`] the desktop's one-shot
//!   listener and [`page`] what the browser shows there; [`store`] the
//!   keychain (server: token file) record; [`environment`] which client and
//!   entry this build uses. The desktop's Tauri side is `srn::desktop` in the
//!   root package; the commands are `commands::srn` (desktop) and the web
//!   routes `web::handlers::srn_account`.
//! - `web` (root package) — Codeg Web's own sign-in, both runtimes: the server completes
//!   the flow for the browser and keeps the session in `codeg.db`. Each
//!   browser's own identity, independent of the account above.
//!
//! No command or route hands the token out. The account's event
//! (`srn://account-changed`) reaches the app's own windows and its web
//! clients; it carries the status and who, never a secret. Nothing here
//! logs a token, a code, a verifier, a state or a request ID.

pub mod account;
pub mod client;
pub mod environment;
pub mod error;
pub mod instance;
pub mod loopback;
pub mod page;
pub mod pkce;
pub mod relay;
pub mod store;
pub mod types;

pub use instance::account_service;
pub use relay::{
    RelayApiError, RelayLimits, RelayRegisterRequest, RelayRegisterResponse, RelayRegisterStatus,
    RelayTokenRequest, RelayTokenResponse,
};

// Also under `test-utils`: the root package's `srn::web` tests run against
// the same stand-in.
#[cfg(any(test, feature = "test-utils"))]
pub mod test_support;
#[cfg(test)]
mod tests;
