//! Adding a computer from the person's SpaceRing account: the computers
//! signed in to SpaceRing's relay with the same account are listed, and one
//! tap asks the chosen one to let this phone in — no code to scan.
//!
//! - [`login`]: signing in to SpaceRing in the system browser (PKCE; the
//!   answer comes back to `https://codeg.app/srn/callback`, an address only
//!   this app can claim, with the code in the fragment).
//! - [`api`]: SpaceRing's client API (`/api/client/v1/*`): the sign-in
//!   requests, the account, its computers, pairing tickets and the relay
//!   region configuration.
//! - [`account`]: the signed-in account as the app keeps it (the token in
//!   the secure store), its computers checked against their own signatures,
//!   and what an attempt to pair with one needs: a fresh ticket and the
//!   nodes to dial, in the order the computer itself tries them.
//! - [`store`]: what is kept besides the token (the installation ID, the
//!   last valid region configuration).
//!
//! The pairing itself is `codeg_relay_client::begin_account_pairing`; what it
//! stores is what a relay QR pairing stores.

pub mod account;
pub mod api;
pub mod login;
#[cfg(test)]
mod server_tests;
pub mod store;

use codeg_relay_proto::RegionRules;
use url::Url;

/// The public client SpaceRing registered for the mobile app.
pub const CLIENT_ID: &str = "codeg-mobile";
/// The only callback SpaceRing returns the mobile client to. iOS and
/// Android give it to this app alone (associated domains, a verified App
/// Link), unlike a custom scheme any app may claim.
pub const REDIRECT_URI: &str = "https://codeg.app/srn/callback";
/// Its origin and path, as the callback is checked.
pub const CALLBACK_HOST: &str = "codeg.app";
pub const CALLBACK_PATH: &str = "/srn/callback";
/// What the mobile client asks for: the profile, and listing the account's
/// computers and asking them to let a device in. Never `relay:host`.
pub const SCOPE: &str = "profile:read relay:pair";
/// SpaceRing's production origin.
pub const ORIGIN: &str = "https://spacering.net";
/// Debug builds only: another SpaceRing origin (a local development server).
pub const ORIGIN_ENV: &str = "CODEG_MOBILE_SRN_ORIGIN";
/// Debug builds only, with [`ORIGIN_ENV`]: the relay host suffix the region
/// configuration's nodes must end with (as the Host's
/// `CODEG_SRN_RELAY_SUFFIX`); loopback `http://` nodes are then allowed too.
pub const RELAY_SUFFIX_ENV: &str = "CODEG_SRN_RELAY_SUFFIX";

/// Which SpaceRing the app talks to, and the rules its region configuration
/// must pass before a node from it is dialed.
#[derive(Debug, Clone)]
pub struct SrnConfig {
    pub origin: Url,
    pub rules: RegionRules,
}

impl SrnConfig {
    /// `https://spacering.net` and the production rules: what every
    /// release build uses.
    pub fn release() -> Self {
        Self {
            origin: Url::parse(ORIGIN).expect("the SpaceRing origin is a URL"),
            rules: RegionRules::production(),
        }
    }

    /// [`Self::release`], unless a debug build is pointed elsewhere by
    /// [`ORIGIN_ENV`] (and [`RELAY_SUFFIX_ENV`]).
    pub fn from_env() -> Self {
        let release = Self::release();
        if !cfg!(debug_assertions) {
            return release;
        }
        let Some(origin) = std::env::var(ORIGIN_ENV)
            .ok()
            .and_then(|text| Url::parse(text.trim()).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https"))
        else {
            return release;
        };
        let mut rules = release.rules;
        if let Ok(suffix) = std::env::var(RELAY_SUFFIX_ENV) {
            let suffix = suffix.trim();
            if !suffix.is_empty() {
                rules.relay_suffix = suffix.to_string();
                rules.allow_loopback_http = true;
            }
        }
        Self { origin, rules }
    }
}

/// Everything that can go wrong with SpaceRing. [`SrnError::code`] is what
/// the launcher branches on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SrnError {
    /// SpaceRing could not be reached (offline, DNS, TLS, timeout).
    #[error("SpaceRing could not be reached: {0}")]
    Network(String),
    /// The token is gone, expired or revoked (a 401), or lacks what the
    /// request needs: the person signs in again.
    #[error("signed out of SpaceRing")]
    SignedOut,
    /// Too many requests; try again in a minute.
    #[error("SpaceRing asks to wait before trying again")]
    RateLimited,
    /// An answer this app does not take (a status it did not expect, or a
    /// body that is not what it should be).
    #[error("unexpected answer from SpaceRing: {0}")]
    Unexpected(String),
    /// The person declined the sign-in on SpaceRing's page.
    #[error("the sign-in was declined")]
    Denied,
    /// The sign-in ended without an answer (the browser was closed).
    #[error("cancelled")]
    Cancelled,
    /// The browser came back with something that is not the answer to this
    /// sign-in (another sign-in's state, another address).
    #[error("the sign-in answer does not belong to this sign-in: {0}")]
    BadCallback(&'static str),
    /// Android does not open `codeg.app` links in this app (not verified,
    /// not chosen by the person), so the sign-in could never come back.
    #[error("Android does not open codeg.app links in Codeg")]
    LinksNotVerified,
    /// The system has no way to sign in on this build (the desktop build
    /// the app is developed with).
    #[error("signing in to SpaceRing is not available here")]
    Unsupported,
    /// The computer is not (or no longer) one of the account's.
    #[error("the computer is not in this SpaceRing account")]
    HostNotFound,
    /// Codeg on the computer predates account pairing (no Noise key listed).
    #[error("Codeg on the computer is too old to be added from SpaceRing")]
    HostOutdated,
    /// No valid relay region configuration to find the computer's nodes in.
    #[error("no relay region configuration: {0}")]
    NoRegions(String),
    /// The secure store or the app's files failed.
    #[error("storage failed: {0}")]
    Storage(String),
}

impl SrnError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Network(_) => "srn_unreachable",
            Self::SignedOut => "srn_signed_out",
            Self::RateLimited => "rate_limited",
            Self::Unexpected(_) | Self::BadCallback(_) => "srn_unexpected",
            Self::Denied => "srn_denied",
            Self::Cancelled => "cancelled",
            Self::LinksNotVerified => "srn_links_not_verified",
            Self::Unsupported => "srn_unsupported",
            Self::HostNotFound => "srn_host_not_found",
            Self::HostOutdated => "host_outdated",
            Self::NoRegions(_) => "srn_unreachable",
            Self::Storage(_) => "storage",
        }
    }
}

impl From<crate::secrets::SecretError> for SrnError {
    fn from(err: crate::secrets::SecretError) -> Self {
        Self::Storage(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_talks_to_spacering_with_the_production_rules() {
        let config = SrnConfig::release();
        assert_eq!(config.origin.as_str(), "https://spacering.net/");
        assert_eq!(config.rules, RegionRules::production());
        assert!(!config.rules.allow_loopback_http);
    }

    #[test]
    fn the_callback_constants_agree() {
        let url = Url::parse(REDIRECT_URI).unwrap();
        assert_eq!(url.host_str(), Some(CALLBACK_HOST));
        assert_eq!(url.path(), CALLBACK_PATH);
        assert_eq!(url.scheme(), "https");
    }
}
