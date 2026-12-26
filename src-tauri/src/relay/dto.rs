//! What the relay commands answer and the relay events carry: serde
//! mirrors of `src/lib/remote-access/types.ts`, field for field (camelCase).
//! Timestamps the frontend reads as `number` are Unix milliseconds.

use std::collections::BTreeMap;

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
    /// Some relay is switched on (SpaceRing or a self-hosted relay).
    pub enabled: bool,
    pub host_id: Option<String>,
    pub srn: RelaySrnAccount,
    pub links: Vec<RelayLinkStatus>,
    pub max_own_relays: u32,
    /// Whether this computer reaches its relays through its proxy settings
    /// (`false`: always directly).
    pub use_proxy: bool,
    pub online_devices: u32,
    pub pairing: Option<RelayPairing>,
    /// Present even while SpaceRing is off, so the region dialog shown when
    /// it is first turned on has the list and the latencies to offer.
    pub srn_region: RelaySrnRegionStatus,
    /// How far this computer's clock is off SpaceRing's (seconds,
    /// SpaceRing's minus this one's), when off by more than five minutes:
    /// pairing codes and sign-ins may fail until the clock is set right.
    pub clock_skew_secs: Option<i64>,
}

/// How the selected SpaceRing region stands in the current region config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SrnRegionState {
    Ok,
    /// Still served, but about to stop: the user should pick another.
    Retired,
    /// No longer in the config: the SpaceRing links are stopped.
    Missing,
    /// No region chosen yet.
    Unset,
}

/// A region switch in progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionSwitching {
    pub to: String,
}

/// How the last region switch ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionSwitchResult {
    /// The region selected before; `None` when none was.
    pub from: Option<String>,
    pub to: String,
    pub ok: bool,
    /// Unix seconds, like `refreshedAt`.
    pub at: i64,
}

/// One region of the config, with this computer's latency to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaySrnRegion {
    pub id: String,
    /// English name; `names` holds the translations by locale, and the
    /// frontend picks the one of its language.
    pub name: String,
    pub names: BTreeMap<String, String>,
    /// `None` until measured, or when unreachable.
    pub rtt_ms: Option<u32>,
    /// `None` until measured.
    pub reachable: Option<bool>,
    pub retired: bool,
}

/// The SpaceRing region part of [`RelayStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaySrnRegionStatus {
    pub selected: Option<String>,
    pub selected_state: SrnRegionState,
    pub switching: Option<RegionSwitching>,
    pub last_switch: Option<RegionSwitchResult>,
    /// The node the SpaceRing link is on; for diagnostics only, never shown.
    pub node: Option<String>,
    pub regions: Vec<RelaySrnRegion>,
    /// `rev` of the region config in effect.
    pub rev: u64,
    /// Unix seconds of the last successful fetch of the region config.
    pub refreshed_at: Option<i64>,
    /// Why the last fetch failed; cleared by the next success.
    pub refresh_error: Option<String>,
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
    /// The device has a live (not expired) push subscription.
    pub push: bool,
    /// The phone's device group: its direct-access device has the same one
    /// (`web::device_groups`). Null when it is the only one of its phone.
    pub group: Option<String>,
}

/// How a device asking to be let in through a relay came: with the QR
/// code's pairing secret (`pair`, both sides show a code to compare), or
/// with a SpaceRing pairing ticket of the account this computer's relay
/// login is for (`account`, protocol §8.5: nothing to compare).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalSource {
    Pair,
    Account,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayApprovalRequest {
    pub id: String,
    pub device_name: String,
    pub user_agent: String,
    pub relay_id: String,
    pub relay_name: String,
    pub source: ApprovalSource,
    /// The six-digit code both sides show; pairings by QR code only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sas: Option<String>,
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
            url: Some("https://relay.codeg.app".into()),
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
            use_proxy: true,
            online_devices: 1,
            pairing: Some(RelayPairing {
                link: "https://relay.codeg.app/#pair=x".into(),
                alternatives: vec![RelayPairingLink {
                    relay_id: "own-1".into(),
                    relay_name: "Home".into(),
                    url: "https://relay.example.com/#pair=x".into(),
                }],
                expires_at: 1_700_000_000_000,
            }),
            srn_region: RelaySrnRegionStatus {
                selected: Some("cn".into()),
                selected_state: SrnRegionState::Ok,
                switching: Some(RegionSwitching { to: "jp".into() }),
                last_switch: Some(RegionSwitchResult {
                    from: Some("jp".into()),
                    to: "cn".into(),
                    ok: true,
                    at: 1_765_000_000,
                }),
                node: Some("cn-2".into()),
                regions: vec![
                    RelaySrnRegion {
                        id: "cn".into(),
                        name: "Mainland China".into(),
                        names: [("zh-CN".to_string(), "中国大陆".to_string())].into(),
                        rtt_ms: Some(35),
                        reachable: Some(true),
                        retired: false,
                    },
                    RelaySrnRegion {
                        id: "jp".into(),
                        name: "Japan".into(),
                        names: BTreeMap::new(),
                        rtt_ms: None,
                        reachable: None,
                        retired: true,
                    },
                ],
                rev: 7,
                refreshed_at: Some(1_765_000_000),
                refresh_error: None,
            },
            clock_skew_secs: Some(-420),
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            json!({
                "enabled": true,
                "hostId": "h",
                "srn": {"signedIn": true, "needsScope": false, "displayName": "Ada"},
                "links": [{
                    "id": "srn", "kind": "srn", "name": "SpaceRing",
                    "url": "https://relay.codeg.app", "enabled": true,
                    "state": "online",
                    "error": {"code": "unreachable", "message": "m"},
                    "limits": {"hosts": 2, "devices": 4, "conns": 4, "bps": 2_097_152},
                    "tier": "free", "region": null, "shell": true
                }],
                "maxOwnRelays": 5,
                "useProxy": true,
                "onlineDevices": 1,
                "pairing": {
                    "link": "https://relay.codeg.app/#pair=x",
                    "alternatives": [{
                        "relayId": "own-1", "relayName": "Home",
                        "url": "https://relay.example.com/#pair=x"
                    }],
                    "expiresAt": 1_700_000_000_000i64
                },
                "srnRegion": {
                    "selected": "cn",
                    "selectedState": "ok",
                    "switching": {"to": "jp"},
                    "lastSwitch": {"from": "jp", "to": "cn", "ok": true, "at": 1_765_000_000},
                    "node": "cn-2",
                    "regions": [
                        {
                            "id": "cn", "name": "Mainland China",
                            "names": {"zh-CN": "中国大陆"},
                            "rttMs": 35, "reachable": true, "retired": false
                        },
                        {
                            "id": "jp", "name": "Japan", "names": {},
                            "rttMs": null, "reachable": null, "retired": true
                        }
                    ],
                    "rev": 7,
                    "refreshedAt": 1_765_000_000,
                    "refreshError": null
                },
                "clockSkewSecs": -420
            })
        );
    }

    #[test]
    fn an_unset_region_serializes_with_nulls() {
        let region = RelaySrnRegionStatus {
            selected: None,
            selected_state: SrnRegionState::Unset,
            switching: None,
            last_switch: None,
            node: None,
            regions: Vec::new(),
            rev: 1,
            refreshed_at: None,
            refresh_error: Some("timed out".into()),
        };
        assert_eq!(
            serde_json::to_value(&region).unwrap(),
            json!({
                "selected": null, "selectedState": "unset", "switching": null,
                "lastSwitch": null, "node": null, "regions": [], "rev": 1,
                "refreshedAt": null, "refreshError": "timed out"
            })
        );
        let states = [
            (SrnRegionState::Ok, "ok"),
            (SrnRegionState::Retired, "retired"),
            (SrnRegionState::Missing, "missing"),
            (SrnRegionState::Unset, "unset"),
        ];
        for (state, text) in states {
            assert_eq!(serde_json::to_value(state).unwrap(), json!(text));
        }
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
            push: true,
            group: Some("g".into()),
        };
        assert_eq!(
            serde_json::to_value(&device).unwrap(),
            json!({
                "id": 3, "name": "Phone", "userAgent": "UA", "pairedAt": 1,
                "lastSeenAt": null, "online": false, "viaRelayId": null,
                "lastRelayId": "own-1",
                "excludedFrom": [{"relayId": "srn", "reason": "over_limit"}],
                "push": true, "group": "g"
            })
        );
        let approval = RelayApprovalRequest {
            id: "a".into(),
            device_name: "Phone".into(),
            user_agent: "UA".into(),
            relay_id: "own-2".into(),
            relay_name: "Home".into(),
            source: ApprovalSource::Pair,
            sas: Some("012345".into()),
            expires_at: 9,
            no_capacity: true,
        };
        assert_eq!(
            serde_json::to_value(&approval).unwrap(),
            json!({
                "id": "a", "deviceName": "Phone", "userAgent": "UA",
                "relayId": "own-2", "relayName": "Home", "source": "pair",
                "sas": "012345", "expiresAt": 9, "noCapacity": true
            })
        );
        // An account pairing has no code to compare.
        let account = RelayApprovalRequest {
            source: ApprovalSource::Account,
            sas: None,
            ..approval
        };
        let value = serde_json::to_value(&account).unwrap();
        assert_eq!(value["source"], json!("account"));
        assert!(value.get("sas").is_none());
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
