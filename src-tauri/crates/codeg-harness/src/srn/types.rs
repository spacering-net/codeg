//! The app's account as the frontend sees it: the state the `srn_*`
//! commands and routes answer, the `srn://account-changed` event, and what a
//! sign-out reports.
//!
//! None of it holds a token, a code, a verifier or a state. The one secret-ish
//! value is the pending sign-in's `authorizationUrl`, whose fragment holds the
//! request ID: the person needs it to open the page again or copy the link,
//! so the state carries it — and the event, which goes to every window, does
//! not.

use serde::{Deserialize, Serialize};

use crate::app_error::AppCommandError;

/// Why an online check is asked for (`srn_check_online`'s `trigger`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckTrigger {
    /// A window came to the front (Codeg sends this itself), or the
    /// frontend has no better reason: at most hourly, and not within a
    /// minute of a check that got no answer.
    #[default]
    Foreground,
    /// The network came back (the webview's `online` event): at most
    /// hourly, counted from the last check SpaceRing answered, and not
    /// within ten seconds of the last check (every window sends it).
    Online,
    /// The person asked: not throttled, but it joins a check under way and
    /// waits out SpaceRing's `Retry-After` (failing with `rateLimited`).
    User,
}

/// The `srn://account-changed` event: something about the account changed —
/// the status, the identity, the online check, a problem. The app's windows
/// and its web clients. A window reads the rest with `srn_account`.
pub const ACCOUNT_CHANGED_EVENT: &str = "srn://account-changed";

/// Who is signed in, as shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnIdentity {
    /// The SRN number.
    pub srn: u64,
    /// The display name; may be empty (show `SRN <srn>` then).
    pub name: String,
    /// The picture's path on SpaceRing (`/api/avatars/…`), for `srn_asset`;
    /// `null` for none.
    pub avatar_path: Option<String>,
}

/// The online check: whether SpaceRing has confirmed the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OnlineStatus {
    /// Not checked yet since Codeg started (the identity is the one kept
    /// with the token).
    Unchecked,
    /// The last check confirmed it.
    Confirmed,
    /// The last check could not: offline, SpaceRing unavailable or busy. The
    /// identity is kept; `problem` says why.
    Unconfirmed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnOnline {
    pub status: OnlineStatus,
    /// A check is under way.
    pub checking: bool,
    /// When the last check ended, whatever it found (RFC 3339, UTC).
    pub checked_at: Option<String>,
    /// When SpaceRing last confirmed the account.
    pub confirmed_at: Option<String>,
    /// Why the last check did not confirm it (`unconfirmed` only).
    pub problem: Option<AppCommandError>,
}

/// The account.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SrnAccountState {
    /// Codeg is still reading the keychain, just after it started.
    Loading,
    /// No sign-in on this computer. `problem` says why, when the last
    /// sign-in failed or SpaceRing ended the sign-in (`revoked`).
    SignedOut {
        #[serde(skip_serializing_if = "Option::is_none")]
        problem: Option<AppCommandError>,
    },
    /// A sign-in is waiting for the browser.
    Pending {
        /// The authorization page: "open the page again", "copy the link".
        authorization_url: String,
        /// When the sign-in gives up waiting (RFC 3339, UTC).
        expires_at: String,
        /// The browser has come back; Codeg is completing the sign-in.
        completing: bool,
        /// The browser could not be opened (`openBrowser`): the link is the
        /// way.
        #[serde(skip_serializing_if = "Option::is_none")]
        problem: Option<AppCommandError>,
    },
    SignedIn {
        account: SrnIdentity,
        online: SrnOnline,
        /// The sign-in includes SpaceRing's relay (`relay:host`). One from
        /// before the relay does not: signing in again grants it.
        relay_scope: bool,
    },
    /// The keychain holds a sign-in that could not be read. Not "signed
    /// out": `problem` says what failed (`keychainRead`, `credentialInvalid`,
    /// or a later sign-in's failure).
    CredentialUnreadable { problem: AppCommandError },
}

impl SrnAccountState {
    /// The status as serialized (`status`), as the event names it too.
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::SignedOut { .. } => "signedOut",
            Self::Pending { .. } => "pending",
            Self::SignedIn { .. } => "signedIn",
            Self::CredentialUnreadable { .. } => "credentialUnreadable",
        }
    }
}

/// Where the account may be managed from, for the caller that asked for a
/// [`SrnAccountSummary`]. Decided by the server, from how the request came
/// in and who made it (`web::handlers::srn_account` in the root package).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SrnManage {
    /// Right here: signing in and out works as it is.
    Here,
    /// Here, confirmed with the access token: a direct-access browser
    /// signed in with its own device token, which the account's commands
    /// refuse (`shared_token_required`) unless the token comes with them.
    WithAccessToken,
    /// Only on the computer: through a relay, from a desktop app's web
    /// service (its sign-in opens the computer's own browser), or where the
    /// process has no account at all.
    OnComputer,
}

/// The online check, as the summary shows it: no times, no problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnSummaryOnline {
    pub status: OnlineStatus,
    pub checking: bool,
}

/// The account as anyone signed in to this Codeg may see it — a device
/// paired through a relay included (`srn_account_summary`): who, and
/// whether SpaceRing has confirmed it. Unlike [`SrnAccountState`] it holds
/// no authorization page, no scopes, no problem and no times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnAccountSummary {
    /// As in [`SrnAccountState`]: `loading`, `signedOut`, `pending`,
    /// `signedIn`, `credentialUnreadable`.
    pub status: &'static str,
    /// Who, when `signedIn`.
    pub account: Option<SrnIdentity>,
    /// The online check, when `signedIn`.
    pub online: Option<SrnSummaryOnline>,
    pub manage: SrnManage,
}

impl SrnAccountSummary {
    /// The summary of `state`, for a caller that may manage it as `manage`
    /// says.
    pub fn of(state: &SrnAccountState, manage: SrnManage) -> Self {
        let (account, online) = match state {
            SrnAccountState::SignedIn {
                account,
                online,
                relay_scope: _,
            } => (
                Some(account.clone()),
                Some(SrnSummaryOnline {
                    status: online.status,
                    checking: online.checking,
                }),
            ),
            SrnAccountState::Loading
            | SrnAccountState::SignedOut { .. }
            | SrnAccountState::Pending { .. }
            | SrnAccountState::CredentialUnreadable { .. } => (None, None),
        };
        Self {
            status: state.status_name(),
            account,
            online,
            manage,
        }
    }

    /// A process with no account: nobody is signed in.
    pub fn without_account(manage: SrnManage) -> Self {
        Self {
            status: "signedOut",
            account: None,
            online: None,
            manage,
        }
    }
}

/// What the event carries: the status and who, nothing more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnAccountChanged {
    /// As in [`SrnAccountState`]: `loading`, `signedOut`, `pending`,
    /// `signedIn`, `credentialUnreadable`.
    pub status: &'static str,
    /// Who, when `signedIn`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<SrnIdentity>,
}

/// Whether SpaceRing confirmed a sign-out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteSignOut {
    /// SpaceRing ended the connection.
    Confirmed,
    /// Signed out on this computer only: SpaceRing could not be reached or
    /// did not answer, or the token could not be read to tell it. The
    /// connection is listed on the website until it is removed there or
    /// expires.
    Unconfirmed,
    /// There was no sign-in to end.
    NotSignedIn,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnSignOutResult {
    /// The account now (`signedOut`).
    pub state: SrnAccountState,
    pub remote: RemoteSignOut,
    /// `unconfirmed` only: where the connection can be removed — the
    /// website's `/console/clients/` (`/zh/console/clients/` for a Chinese
    /// interface).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manage_connections_url: Option<String>,
    /// `unconfirmed` only: `signedOutLocally`, with `url` and the `reason`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<AppCommandError>,
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn problem() -> AppCommandError {
        AppCommandError::network("offline").with_detail("dns: no such host")
    }

    fn identity() -> SrnIdentity {
        SrnIdentity {
            srn: 10086,
            name: "Xintao".into(),
            avatar_path: Some("/api/avatars/u/1.png".into()),
        }
    }

    fn signed_in() -> SrnAccountState {
        SrnAccountState::SignedIn {
            account: identity(),
            online: SrnOnline {
                status: OnlineStatus::Unconfirmed,
                checking: true,
                checked_at: Some("2026-12-21T08:00:00Z".into()),
                confirmed_at: Some("2026-12-20T08:00:00Z".into()),
                problem: Some(problem()),
            },
            relay_scope: true,
        }
    }

    fn every_state() -> Vec<SrnAccountState> {
        vec![
            SrnAccountState::Loading,
            SrnAccountState::SignedOut { problem: None },
            SrnAccountState::SignedOut {
                problem: Some(problem()),
            },
            SrnAccountState::Pending {
                authorization_url: "https://spacering.net/authorize/#request=secret".into(),
                expires_at: "2026-12-21T08:10:00Z".into(),
                completing: false,
                problem: Some(problem()),
            },
            signed_in(),
            SrnAccountState::CredentialUnreadable { problem: problem() },
        ]
    }

    /// Every key anywhere in `value`.
    fn keys(value: &Value, into: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    into.push(key.clone());
                    keys(inner, into);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| keys(item, into)),
            _ => {}
        }
    }

    #[test]
    fn the_status_name_is_the_serialized_status() {
        for state in every_state() {
            let serialized = serde_json::to_value(&state).unwrap();
            assert_eq!(serialized["status"], state.status_name());
        }
    }

    #[test]
    fn a_signed_in_summary_is_who_and_whether_confirmed() {
        let summary = SrnAccountSummary::of(&signed_in(), SrnManage::WithAccessToken);
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            json!({
                "status": "signedIn",
                "account": {
                    "srn": 10086,
                    "name": "Xintao",
                    "avatarPath": "/api/avatars/u/1.png",
                },
                "online": { "status": "unconfirmed", "checking": true },
                "manage": "withAccessToken",
            })
        );
    }

    /// No authorization page, no relay scope, no problem and no times — in
    /// any state.
    #[test]
    fn a_summary_carries_no_secret_problem_or_time() {
        for state in every_state() {
            let summary = SrnAccountSummary::of(&state, SrnManage::OnComputer);
            let serialized = serde_json::to_value(&summary).unwrap();
            assert_eq!(serialized["status"], state.status_name());
            let mut found = Vec::new();
            keys(&serialized, &mut found);
            for forbidden in [
                "authorizationUrl",
                "relayScope",
                "problem",
                "detail",
                "expiresAt",
                "checkedAt",
                "confirmedAt",
                "completing",
            ] {
                assert!(
                    !found.iter().any(|key| key == forbidden),
                    "{forbidden} in {serialized}"
                );
            }
            let text = serialized.to_string();
            assert!(!text.contains("secret"), "{text}");
            assert!(!text.contains("no such host"), "{text}");
            if state.status_name() != "signedIn" {
                assert_eq!(serialized["account"], Value::Null);
                assert_eq!(serialized["online"], Value::Null);
            }
        }
    }

    #[test]
    fn the_manage_values_are_camel_case() {
        for (manage, name) in [
            (SrnManage::Here, "here"),
            (SrnManage::WithAccessToken, "withAccessToken"),
            (SrnManage::OnComputer, "onComputer"),
        ] {
            assert_eq!(serde_json::to_value(manage).unwrap(), json!(name));
        }
    }

    #[test]
    fn no_account_is_signed_out() {
        let summary = SrnAccountSummary::without_account(SrnManage::OnComputer);
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            json!({
                "status": "signedOut",
                "account": null,
                "online": null,
                "manage": "onComputer",
            })
        );
    }
}
