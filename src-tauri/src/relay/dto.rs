//! What the relay commands answer and the relay events carry: serde
//! mirrors of `src/lib/remote-access/types.ts`, field for field (camelCase).
//! Timestamps the frontend reads as `number` are Unix milliseconds.

use serde::{Deserialize, Serialize};

/// Self-hosted relays a Host keeps at most (plan §6.1).
pub const MAX_OWN_RELAYS: usize = 5;

/// `relay://status-changed`: anything in [`RelayStatus`] changed (no payload).
pub const RELAY_STATUS_CHANGED_EVENT: &str = "relay://status-changed";
/// `relay://devices-changed`: the device list changed (no payload).
pub const RELAY_DEVICES_CHANGED_EVENT: &str = "relay://devices-changed";
/// `relay://approval-requested`, payload [`RelayApprovalRequest`].
pub const RELAY_APPROVAL_REQUESTED_EVENT: &str = "relay://approval-requested";
/// `relay://approval-resolved`, payload [`RelayApprovalResolved`].
pub const RELAY_APPROVAL_RESOLVED_EVENT: &str = "relay://approval-resolved";

/// Limits a relay applies to this Host (`bps` 0 = unlimited).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayLimits {
    pub hosts: u32,
    pub devices: u32,
    pub conns: u32,
    pub bps: u64,
}

impl From<codeg_relay_proto::Limits> for RelayLimits {
    fn from(limits: codeg_relay_proto::Limits) -> Self {
        RelayLimits {
            hosts: limits.hosts,
            devices: limits.devices,
            conns: limits.conns,
            bps: limits.bps,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayKind {
    Srn,
    Own,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayLinkState {
    Off,
    Connecting,
    Online,
    Error,
    Draining,
}

/// Why a link is in `error`, or why its last attempt failed. `code` is one
/// of `RelayErrorCode` in types.ts (`srn_signed_out`, `key_rejected`, …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayLinkError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayLinkStatus {
    /// `"srn"` or `"own-<n>"`.
    pub id: String,
    pub kind: RelayKind,
    pub name: String,
    pub url: Option<String>,
    pub enabled: bool,
    pub state: RelayLinkState,
    pub error: Option<RelayLinkError>,
    pub limits: Option<RelayLimits>,
    pub tier: Option<String>,
    pub region: Option<String>,
    pub shell: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaySrnAccount {
    pub signed_in: bool,
    pub needs_scope: bool,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayStatus {
    pub enabled: bool,
    pub host_id: Option<String>,
    pub srn: RelaySrnAccount,
    pub links: Vec<RelayLinkStatus>,
    pub max_own_relays: u32,
    pub online_devices: u32,
    pub pairing: Option<RelayPairing>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayPairingLink {
    pub relay_id: String,
    pub relay_name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayPairing {
    pub link: String,
    pub alternatives: Vec<RelayPairingLink>,
    /// Unix ms.
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayExclusionReason {
    OverLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayDeviceExclusion {
    pub relay_id: String,
    pub reason: RelayExclusionReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayDevice {
    pub id: i32,
    pub name: String,
    pub user_agent: String,
    /// Unix ms.
    pub paired_at: i64,
    /// Unix ms.
    pub last_seen_at: Option<i64>,
    pub online: bool,
    /// The relay of the live connection, while online.
    pub via_relay_id: Option<String>,
    /// The relay the last accepted connection came through.
    pub last_relay_id: Option<String>,
    pub excluded_from: Vec<RelayDeviceExclusion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayApprovalRequest {
    pub id: String,
    pub device_name: String,
    pub user_agent: String,
    pub relay_id: String,
    pub relay_name: String,
    pub sas: String,
    /// Unix ms.
    pub expires_at: i64,
    pub no_capacity: bool,
}

/// `relay://approval-resolved`'s payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayApprovalResolved {
    pub id: String,
}

/// What checking a self-hosted relay link found; travels as the `detail` of
/// the command error (`OwnRelayProblem` of types.ts).
pub use crate::relay::link::OwnRelayProblem;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn link() -> RelayLinkStatus {
        RelayLinkStatus {
            id: "srn".into(),
            kind: RelayKind::Srn,
            name: "SpaceRing".into(),
            url: Some("https://relay.spacering.net".into()),
            enabled: true,
            state: RelayLinkState::Online,
            error: Some(RelayLinkError {
                code: "unreachable".into(),
                message: "m".into(),
            }),
            limits: Some(RelayLimits {
                hosts: 2,
                devices: 4,
                conns: 4,
                bps: 2_097_152,
            }),
            tier: Some("free".into()),
            region: None,
            shell: true,
        }
    }

    #[test]
    fn status_serializes_with_the_field_names_of_types_ts() {
        let status = RelayStatus {
            enabled: true,
            host_id: Some("h".into()),
            srn: RelaySrnAccount {
                signed_in: true,
                needs_scope: false,
                display_name: Some("Ada".into()),
            },
            links: vec![link()],
            max_own_relays: 5,
            online_devices: 1,
            pairing: Some(RelayPairing {
                link: "https://relay.spacering.net/#pair=x".into(),
                alternatives: vec![RelayPairingLink {
                    relay_id: "own-1".into(),
                    relay_name: "Home".into(),
                    url: "https://relay.example.com/#pair=x".into(),
                }],
                expires_at: 1_700_000_000_000,
            }),
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            json!({
                "enabled": true,
                "hostId": "h",
                "srn": {"signedIn": true, "needsScope": false, "displayName": "Ada"},
                "links": [{
                    "id": "srn", "kind": "srn", "name": "SpaceRing",
                    "url": "https://relay.spacering.net", "enabled": true,
                    "state": "online",
                    "error": {"code": "unreachable", "message": "m"},
                    "limits": {"hosts": 2, "devices": 4, "conns": 4, "bps": 2_097_152},
                    "tier": "free", "region": null, "shell": true
                }],
                "maxOwnRelays": 5,
                "onlineDevices": 1,
                "pairing": {
                    "link": "https://relay.spacering.net/#pair=x",
                    "alternatives": [{
                        "relayId": "own-1", "relayName": "Home",
                        "url": "https://relay.example.com/#pair=x"
                    }],
                    "expiresAt": 1_700_000_000_000i64
                }
            })
        );
    }

    #[test]
    fn devices_and_approvals_serialize_with_the_field_names_of_types_ts() {
        let device = RelayDevice {
            id: 3,
            name: "Phone".into(),
            user_agent: "UA".into(),
            paired_at: 1,
            last_seen_at: None,
            online: false,
            via_relay_id: None,
            last_relay_id: Some("own-1".into()),
            excluded_from: vec![RelayDeviceExclusion {
                relay_id: "srn".into(),
                reason: RelayExclusionReason::OverLimit,
            }],
        };
        assert_eq!(
            serde_json::to_value(&device).unwrap(),
            json!({
                "id": 3, "name": "Phone", "userAgent": "UA", "pairedAt": 1,
                "lastSeenAt": null, "online": false, "viaRelayId": null,
                "lastRelayId": "own-1",
                "excludedFrom": [{"relayId": "srn", "reason": "over_limit"}]
            })
        );
        let approval = RelayApprovalRequest {
            id: "a".into(),
            device_name: "Phone".into(),
            user_agent: "UA".into(),
            relay_id: "own-2".into(),
            relay_name: "Home".into(),
            sas: "012345".into(),
            expires_at: 9,
            no_capacity: true,
        };
        assert_eq!(
            serde_json::to_value(&approval).unwrap(),
            json!({
                "id": "a", "deviceName": "Phone", "userAgent": "UA",
                "relayId": "own-2", "relayName": "Home", "sas": "012345",
                "expiresAt": 9, "noCapacity": true
            })
        );
        assert_eq!(
            serde_json::to_value(RelayApprovalResolved { id: "a".into() }).unwrap(),
            json!({"id": "a"})
        );
    }

    #[test]
    fn states_kinds_and_problems_use_the_strings_of_types_ts() {
        let states = [
            (RelayLinkState::Off, "off"),
            (RelayLinkState::Connecting, "connecting"),
            (RelayLinkState::Online, "online"),
            (RelayLinkState::Error, "error"),
            (RelayLinkState::Draining, "draining"),
        ];
        for (state, text) in states {
            assert_eq!(serde_json::to_value(state).unwrap(), json!(text));
        }
        assert_eq!(serde_json::to_value(RelayKind::Own).unwrap(), json!("own"));
        let problems = [
            OwnRelayProblem::InvalidLink,
            OwnRelayProblem::NotHttps,
            OwnRelayProblem::Unreachable,
            OwnRelayProblem::Certificate,
            OwnRelayProblem::NotARelay,
            OwnRelayProblem::UnsupportedVersion,
            OwnRelayProblem::NoAccessKeyMode,
            OwnRelayProblem::KeyRejected,
            OwnRelayProblem::Duplicate,
            OwnRelayProblem::TooMany,
        ];
        for problem in problems {
            assert_eq!(
                serde_json::to_value(problem).unwrap(),
                json!(problem.as_str())
            );
        }
    }
}
