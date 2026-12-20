//! Native push notifications from the computers this phone knows (APNs on
//! iOS, FCM on Android), end-to-end encrypted the way Web Push is.
//!
//! The phone hands its push address (an APNs device token, or FCM's
//! Firebase installation ID) to the push gateway (`push.codeg.app`,
//! [`gateway`]), which seals it into a `handle` only the gateway can open.
//! For every computer with push on, the phone makes a P-256 key and an
//! `auth` secret of that computer's own ([`keys`]) and subscribes there
//! with the handle and the key's public half (`POST
//! /api/push_native_subscribe`, [`computer`]), over the route the computer
//! is reached by. The computer encrypts each push for that key (RFC 8291)
//! and posts the ciphertext to the gateway, which forwards it; the phone's
//! own code (the iOS Notification Service Extension, the Android messaging
//! service) finds the computer by the key that opens it.
//!
//! [`PushSync`] keeps every computer's subscription in line with what it
//! should be: subscribed while its switch is on and the phone may show
//! notifications, with the current handle and key; unsubscribed otherwise.
//! The private keys never leave the app and the phone's native code: the
//! computer's page only gets a switch (`/__codeg_native/v1/push`).

pub mod computer;
pub mod gateway;
pub mod keys;
pub mod registration;
mod sync;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::direct::DirectError;
use crate::hosts::HostStoreError;
use crate::secrets::SecretError;

pub use sync::{BoxFuture, Goal, PushHosts, PushSync};

/// The push gateway every phone registers with.
pub const GATEWAY_URL: &str = "https://push.codeg.app";
/// Replaces [`GATEWAY_URL`] (a base URL, without `/v1/…`): tests and
/// staging gateways.
pub const GATEWAY_ENV: &str = "CODEG_PUSH_GATEWAY";

/// The gateway to register with: [`GATEWAY_ENV`] when it holds a URL,
/// else [`GATEWAY_URL`].
pub fn gateway_url() -> url::Url {
    std::env::var(GATEWAY_ENV)
        .ok()
        .and_then(|value| url::Url::parse(value.trim()).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .unwrap_or_else(|| url::Url::parse(GATEWAY_URL).expect("a static URL"))
}

/// Whether the phone lets Codeg show notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Granted,
    Denied,
    /// Not asked yet: asking shows the system's question.
    Prompt,
    /// The phone has no push service Codeg can use (an Android phone
    /// without Google Play services), or this build has none.
    Unsupported,
}

/// The APNs environment a device token belongs to: a development-signed
/// build gets sandbox tokens, TestFlight and the App Store production ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApnsEnv {
    Production,
    Sandbox,
}

/// The phone's push address, as the gateway's `/v1/register` takes it:
/// `{"platform":"apns","env":…,"token":"<hex>"}` or
/// `{"platform":"fcm","token":"<FID>"}`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all = "lowercase")]
pub enum PushToken {
    Apns { env: ApnsEnv, token: String },
    Fcm { token: String },
}

impl PushToken {
    /// `apns` or `fcm`: what the computer is told (`platform`).
    pub fn platform(&self) -> &'static str {
        match self {
            Self::Apns { .. } => "apns",
            Self::Fcm { .. } => "fcm",
        }
    }
}

impl std::fmt::Debug for PushToken {
    // The address lets anyone holding a provider key reach the phone.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Apns { env, .. } => f
                .debug_struct("Apns")
                .field("env", env)
                .finish_non_exhaustive(),
            Self::Fcm { .. } => f.debug_struct("Fcm").finish_non_exhaustive(),
        }
    }
}

/// What the phone's push service says right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceState {
    pub permission: Permission,
    /// None until the system has given the app an address (iOS asks APNs
    /// at every launch; Android's FID comes a moment after start).
    pub token: Option<PushToken>,
}

impl DeviceState {
    /// A phone (or build) without push.
    pub fn unsupported() -> Self {
        Self {
            permission: Permission::Unsupported,
            token: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("notifications are turned off for Codeg")]
    PermissionDenied,
    #[error("this phone has no push service Codeg can use")]
    Unsupported,
    #[error("the phone's push service has not given Codeg an address yet")]
    NoToken,
    #[error("the push gateway refused this phone's address")]
    BadToken,
    #[error("the push gateway asks to wait before trying again")]
    RateLimited,
    #[error("the push gateway could not be used: {0}")]
    Gateway(String),
    #[error("the computer's Codeg cannot send native push notifications")]
    HostUnsupported,
    #[error("the computer refused ({status}): {detail}")]
    Refused { status: u16, detail: String },
    #[error(transparent)]
    Computer(#[from] DirectError),
    #[error(transparent)]
    Storage(#[from] SecretError),
    #[error(transparent)]
    Hosts(#[from] HostStoreError),
}

impl PushError {
    /// What the page keys its message on (`{"error": code}`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::PermissionDenied => "permission_denied",
            Self::Unsupported => "unsupported",
            Self::NoToken => "no_token",
            Self::BadToken => "bad_token",
            Self::RateLimited => "rate_limited",
            Self::Gateway(_) => "gateway",
            Self::HostUnsupported => "host_unsupported",
            Self::Refused { .. } => "refused",
            Self::Computer(err) => err.code(),
            Self::Storage(_) | Self::Hosts(_) => "storage",
        }
    }

    /// The HTTP status the page gets with [`Self::code`].
    pub fn http_status(&self) -> u16 {
        match self {
            Self::PermissionDenied => 403,
            Self::Unsupported | Self::HostUnsupported => 501,
            Self::NoToken | Self::RateLimited => 503,
            Self::Storage(_) | Self::Hosts(_) => 500,
            Self::BadToken | Self::Gateway(_) | Self::Refused { .. } | Self::Computer(_) => 502,
        }
    }
}

/// A short digest of `text`, for noting in `hosts.json` which handle and
/// key a computer was given without keeping either there.
pub fn fingerprint(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_what_the_gateway_registers() {
        let apns = PushToken::Apns {
            env: ApnsEnv::Production,
            token: "a0b1".into(),
        };
        assert_eq!(
            serde_json::to_value(&apns).unwrap(),
            serde_json::json!({ "platform": "apns", "env": "production", "token": "a0b1" })
        );
        let sandbox = PushToken::Apns {
            env: ApnsEnv::Sandbox,
            token: "a0b1".into(),
        };
        assert_eq!(serde_json::to_value(&sandbox).unwrap()["env"], "sandbox");
        let fcm = PushToken::Fcm {
            token: "fid-1".into(),
        };
        assert_eq!(
            serde_json::to_value(&fcm).unwrap(),
            serde_json::json!({ "platform": "fcm", "token": "fid-1" })
        );
        assert_eq!(fcm.platform(), "fcm");
        assert!(!format!("{apns:?}{fcm:?}").contains("a0b1"));
        assert!(!format!("{fcm:?}").contains("fid-1"));
    }

    #[test]
    fn permissions_have_the_names_the_page_reads() {
        for (permission, name) in [
            (Permission::Granted, "granted"),
            (Permission::Denied, "denied"),
            (Permission::Prompt, "prompt"),
            (Permission::Unsupported, "unsupported"),
        ] {
            assert_eq!(serde_json::to_value(permission).unwrap(), name);
        }
    }

    #[test]
    fn the_gateway_defaults_to_codegs_own() {
        // The variable is not set in the tests.
        if std::env::var(GATEWAY_ENV).is_err() {
            assert_eq!(gateway_url().as_str(), "https://push.codeg.app/");
        }
    }

    #[test]
    fn fingerprints_are_short_and_stable() {
        assert_eq!(fingerprint("h1.abc"), fingerprint("h1.abc"));
        assert_ne!(fingerprint("h1.abc"), fingerprint("h1.abd"));
        assert_eq!(fingerprint("x").len(), 16);
    }
}
