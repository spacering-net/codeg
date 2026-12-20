//! The two SpaceRing requests that host this Codeg on SpaceRing's relay, as
//! the relay runtime sees them: register this Codeg as a host of the
//! signed-in account (once, when the person turns SpaceRing's relay on), and
//! get a short-lived relay token for it (every time a relay login needs one).
//!
//! The requests themselves are `SrnApi::relay_register` and
//! `SrnApi::relay_token`; the account (`AccountService::relay_register`,
//! `AccountService::relay_token`) adds its token and reads their failures
//! into [`RelayApiError`]. Both go to the selected relay region's entry
//! first and to the main site when that entry does not answer or answers
//! 5xx (`SrnApi::relay_origins`); beyond that, neither is ever retried here:
//! the caller decides.

use serde::{Deserialize, Serialize};

use super::error::SrnError;

/// `POST /api/client/v1/relay/hosts`'s body. `sig` is the host's Ed25519
/// signature over `"codeg-relay/register\n" + srn + "\n" + host_id + "\n" + ts`
/// (`srn` in decimal: [`super::account::AccountService::current_srn`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayRegisterRequest {
    pub host_id: String,
    /// The host's Ed25519 public key, base64url without padding.
    pub host_pk: String,
    /// What SpaceRing's console calls this computer.
    pub name: String,
    /// Unix seconds; SpaceRing accepts five minutes either way.
    pub ts: i64,
    /// Base64url without padding.
    pub sig: String,
}

/// `POST /api/client/v1/relay/token`'s body. `noise_pk` and `noise_sig` are
/// this host's Noise static key and its binding to the host's Ed25519
/// identity (the `noiseSig` of protocol §9.2, over
/// `"codeg-relay/noise\n" || noise_pk`): SpaceRing checks the signature
/// against the registered `host_pk` and lists both to the account's mobile
/// apps, which pair with this host through the relay from that list.
/// `region` is the selected relay region's id, left out when none is
/// selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayTokenRequest {
    pub host_id: String,
    /// The host's X25519 public key, base64url without padding.
    pub noise_pk: String,
    /// Base64url without padding.
    pub noise_sig: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

/// What a registration did on SpaceRing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayRegisterStatus {
    /// A new host.
    Created,
    /// Already this account's.
    Existing,
    /// This account's, removed in the console, and back.
    Restored,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayRegisterResponse {
    pub host_id: String,
    pub status: RelayRegisterStatus,
}

/// What a relay lets this host do (`bps` 0: no limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayLimits {
    pub hosts: u32,
    pub devices: u32,
    pub conns: u32,
    pub bps: u64,
}

/// `POST /api/client/v1/relay/token`'s answer.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayTokenResponse {
    /// The relay token, a compact JWS (protocol §8.2). Secret: kept out of
    /// `Debug`.
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
    /// `free` or `paid`.
    pub tier: String,
    pub limits: RelayLimits,
    /// The revision of the relay region config SpaceRing serves now, when
    /// it said: a newer one than the Host has makes it fetch the config.
    /// The relays themselves come from that config, never from here.
    pub regions_rev: Option<u64>,
}

impl std::fmt::Debug for RelayTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayTokenResponse")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("tier", &self.tier)
            .field("limits", &self.limits)
            .field("regions_rev", &self.regions_rev)
            .finish()
    }
}

/// Why a relay request did not give what was asked for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayApiError {
    /// Nobody is signed in, or SpaceRing no longer accepts the sign-in
    /// (401) — which signs the account out here too. Stop retrying until
    /// the person signs in again.
    #[error("not signed in to SpaceRing")]
    SignedOut,
    /// Signed in, but the sign-in does not include `relay:host` (it predates
    /// it): the person has to sign in again to grant it.
    #[error("the SpaceRing sign-in does not allow hosting on the relay")]
    InsufficientScope,
    /// This host ID belongs to another SpaceRing account (409).
    #[error("this computer is registered to another SpaceRing account")]
    HostTaken,
    /// This computer was removed in SpaceRing's console: registering it
    /// again needs a sign-in made after the removal.
    #[error("this computer was removed in the SpaceRing console")]
    HostRemoved,
    /// The account has no room for another host.
    #[error("the SpaceRing account has no room for another computer")]
    HostLimit,
    /// A token was asked for a host that is not registered (404).
    #[error("this computer is not registered with SpaceRing")]
    HostNotRegistered,
    /// No answer: offline, DNS, TLS, refused, timed out.
    #[error("SpaceRing could not be reached: {0}")]
    Network(String),
    /// SpaceRing asked for a pause (429): no retry before `seconds` (its
    /// `Retry-After`, or a default when it named none).
    #[error("SpaceRing asked to wait {seconds} s")]
    RateLimited { seconds: u64 },
    /// Anything else: another status, an answer that could not be used.
    /// Codeg's own description.
    #[error("{0}")]
    Other(String),
}

impl RelayApiError {
    /// What a relay request's failure means. A 401 is
    /// [`RelayApiError::SignedOut`]; the account also signs out on it.
    pub fn from_srn(error: SrnError) -> Self {
        match error {
            SrnError::Unauthorized => Self::SignedOut,
            SrnError::Network(detail) => Self::Network(detail),
            SrnError::RateLimited { seconds } => Self::RateLimited { seconds },
            SrnError::Status { status, error } => match error.as_deref() {
                Some("insufficient_scope") => Self::InsufficientScope,
                Some("host_taken") => Self::HostTaken,
                Some("host_removed") => Self::HostRemoved,
                Some("host_limit") => Self::HostLimit,
                Some("host_not_registered") => Self::HostNotRegistered,
                _ if status == 401 => Self::SignedOut,
                Some(code) => Self::Other(format!("SpaceRing answered HTTP {status} ({code})")),
                None => Self::Other(format!("SpaceRing answered HTTP {status}")),
            },
            SrnError::InvalidResponse(what) => {
                Self::Other(format!("SpaceRing's answer could not be used: {what}"))
            }
        }
    }
}

/// Whether a granted scope (space-separated) includes `relay:host`.
pub fn grants_relay(scope: Option<&str>) -> bool {
    scope.is_some_and(|scope| {
        scope
            .split(' ')
            .any(|part| part == super::client::RELAY_SCOPE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(status: u16, error: Option<&str>) -> SrnError {
        SrnError::Status {
            status,
            error: error.map(str::to_string),
        }
    }

    #[test]
    fn each_refusal_reads_as_what_it_means() {
        assert_eq!(
            RelayApiError::from_srn(SrnError::Unauthorized),
            RelayApiError::SignedOut
        );
        assert_eq!(
            RelayApiError::from_srn(status(403, Some("insufficient_scope"))),
            RelayApiError::InsufficientScope
        );
        assert_eq!(
            RelayApiError::from_srn(status(409, Some("host_taken"))),
            RelayApiError::HostTaken
        );
        assert_eq!(
            RelayApiError::from_srn(status(403, Some("host_removed"))),
            RelayApiError::HostRemoved
        );
        assert_eq!(
            RelayApiError::from_srn(status(403, Some("host_limit"))),
            RelayApiError::HostLimit
        );
        assert_eq!(
            RelayApiError::from_srn(status(404, Some("host_not_registered"))),
            RelayApiError::HostNotRegistered
        );
        assert_eq!(
            RelayApiError::from_srn(SrnError::Network("timed out".into())),
            RelayApiError::Network("timed out".into())
        );
        assert!(matches!(
            RelayApiError::from_srn(status(503, None)),
            RelayApiError::Other(text) if text.contains("503")
        ));
        let paused = RelayApiError::from_srn(SrnError::RateLimited { seconds: 30 });
        assert_eq!(paused, RelayApiError::RateLimited { seconds: 30 });
        assert!(paused.to_string().contains("30"));
    }

    #[test]
    fn the_relay_scope_is_one_of_the_granted_ones() {
        assert!(grants_relay(Some("profile:read relay:host")));
        assert!(grants_relay(Some("relay:host profile:read")));
        assert!(!grants_relay(Some("profile:read")));
        assert!(!grants_relay(Some("profile:read relay:hosts")));
        assert!(!grants_relay(Some("")));
        assert!(!grants_relay(None));
    }

    #[test]
    fn a_relay_token_is_not_printed() {
        let answer = RelayTokenResponse {
            token: "aaa.bbb.ccc".into(),
            expires_at: 1,
            tier: "free".into(),
            limits: RelayLimits {
                hosts: 2,
                devices: 4,
                conns: 4,
                bps: 2_097_152,
            },
            regions_rev: Some(3),
        };
        assert!(!format!("{answer:?}").contains("aaa.bbb.ccc"));
    }
}
