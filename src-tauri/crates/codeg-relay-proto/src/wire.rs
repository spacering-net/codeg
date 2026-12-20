//! Relay control frames (WebSocket text frames holding one JSON object with a
//! `"t"` field) and the `GET /v1` document.
//!
//! Unknown fields are ignored; an unknown `"t"` fails to deserialize, which
//! the receiver turns into close 4400.

use serde::{Deserialize, Serialize};

/// `LIMITS` of `ready` and of an SRN token's `lim`. `bps == 0` means
/// unlimited; `hosts == 0` means not applicable (access-key relays).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub hosts: u32,
    pub devices: u32,
    pub conns: u32,
    pub bps: u64,
}

impl Limits {
    /// What an access-key relay grants unless configured otherwise.
    pub const ACCESS_KEY_DEFAULT: Limits = Limits {
        hosts: 0,
        devices: 64,
        conns: 64,
        bps: 0,
    };
}

/// `GET /v1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct V1Info {
    pub protocol: u32,
    pub features: Vec<String>,
    /// `"access-key"` or `"srn"` (see [`crate::auth_mode`]). Kept as a
    /// string so a newer relay cannot make the whole document unreadable.
    pub auth: String,
    pub version: String,
}

impl V1Info {
    pub fn has_feature(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }
}

/// The relay login credential of `auth`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Credential {
    #[serde(rename = "access-key")]
    AccessKey { key: String },
    #[serde(rename = "srn")]
    Srn { token: String },
}

// Credentials never show up in logs.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credential::AccessKey { .. } => f.write_str("Credential::AccessKey(..)"),
            Credential::Srn { .. } => f.write_str("Credential::Srn(..)"),
        }
    }
}

/// One entry of `devices.sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEntry {
    pub tag: String,
    pub token_hash: String,
}

/// `kind` of `conn.open`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnKind {
    Pair,
    Resume,
    /// An account pairing (§8.5): the Device showed a SpaceRing pairing
    /// ticket instead of a pairing gate.
    Account,
}

/// Frames the Host sends on its control connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all_fields = "camelCase")]
pub enum HostToRelay {
    #[serde(rename = "hello")]
    Hello {
        v: u32,
        /// b64u Ed25519 public key.
        host_pk: String,
        #[serde(default)]
        caps: Vec<String>,
    },
    #[serde(rename = "auth")]
    Auth {
        /// b64u Ed25519 signature over [`crate::pop_message`].
        sig: String,
        cred: Credential,
        /// Continuation key: b64u of 32 random bytes, fixed for the lifetime
        /// of one physical link (one runner on one relay, across its
        /// reconnects). After an unexpected disconnect only a login carrying
        /// the same key takes over the connections the relay kept; the relay
        /// stores the SHA-256 of the decoded bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cont: Option<String>,
    },
    #[serde(rename = "pair.arm")]
    PairArm {
        /// b64u SHA-256 of the gate.
        gate_hash: String,
        exp: i64,
    },
    #[serde(rename = "pair.disarm")]
    PairDisarm,
    #[serde(rename = "devices.sync")]
    DevicesSync { rev: u64, devices: Vec<DeviceEntry> },
    #[serde(rename = "auth.refresh")]
    AuthRefresh { token: String },
    #[serde(rename = "ping")]
    Ping { n: u64 },
    #[serde(rename = "pong")]
    Pong { n: u64 },
}

/// Frames the relay sends on a Host control connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all_fields = "camelCase")]
pub enum RelayToHost {
    #[serde(rename = "challenge")]
    Challenge {
        /// b64u of 32 random bytes.
        nonce: String,
    },
    #[serde(rename = "ready")]
    Ready {
        host_id: String,
        limits: Limits,
        #[serde(default)]
        features: Vec<String>,
        /// Token expiry for SRN logins, `null` for access keys.
        #[serde(default)]
        expires_at: Option<i64>,
    },
    #[serde(rename = "error")]
    Error {
        code: String,
        #[serde(default)]
        message: String,
    },
    #[serde(rename = "devices.synced")]
    DevicesSynced { rev: u64 },
    #[serde(rename = "devices.rejected")]
    DevicesRejected { rev: u64, code: String, max: u32 },
    #[serde(rename = "auth.ok")]
    AuthOk { expires_at: i64 },
    #[serde(rename = "conn.open")]
    ConnOpen {
        conn_id: String,
        ticket: String,
        kind: ConnKind,
        /// Present for `resume`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
    },
    #[serde(rename = "conn.gone")]
    ConnGone { conn_id: String },
    #[serde(rename = "drain")]
    Drain { grace_ms: u32 },
    #[serde(rename = "ping")]
    Ping { n: u64 },
    #[serde(rename = "pong")]
    Pong { n: u64 },
}

/// First frame of a Device connection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum DeviceHello {
    #[serde(rename = "pair")]
    Pair {
        v: u32,
        /// b64u of the 32-byte gate.
        gate: String,
    },
    #[serde(rename = "resume")]
    Resume {
        v: u32,
        tag: String,
        /// b64u of the device token `T`.
        token: String,
    },
    /// An account pairing (§8.5).
    #[serde(rename = "account")]
    Account {
        v: u32,
        /// The SpaceRing pairing ticket, a compact JWS.
        ticket: String,
    },
}

// The gate and the device token are credentials.
impl std::fmt::Debug for DeviceHello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeviceHello::Pair { v, .. } => f.debug_struct("Pair").field("v", v).finish(),
            DeviceHello::Resume { v, tag, .. } => f
                .debug_struct("Resume")
                .field("v", v)
                .field("tag", tag)
                .finish(),
            DeviceHello::Account { v, .. } => f.debug_struct("Account").field("v", v).finish(),
        }
    }
}

/// `{"t":"accepted","connId":…}`, sent by the relay to the Device once the
/// Host's data connection is spliced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AcceptedWire", into = "AcceptedWire")]
pub struct DeviceAccepted {
    pub conn_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all_fields = "camelCase")]
enum AcceptedWire {
    #[serde(rename = "accepted")]
    Accepted { conn_id: String },
}

impl From<AcceptedWire> for DeviceAccepted {
    fn from(wire: AcceptedWire) -> Self {
        let AcceptedWire::Accepted { conn_id } = wire;
        DeviceAccepted { conn_id }
    }
}

impl From<DeviceAccepted> for AcceptedWire {
    fn from(accepted: DeviceAccepted) -> Self {
        AcceptedWire::Accepted {
            conn_id: accepted.conn_id,
        }
    }
}

/// `{"t":"ticket","ticket":…}`, the first frame of a Host data connection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "TicketWire", into = "TicketWire")]
pub struct DataTicket {
    pub ticket: String,
}

impl std::fmt::Debug for DataTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DataTicket(..)")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
enum TicketWire {
    #[serde(rename = "ticket")]
    Ticket { ticket: String },
}

impl From<TicketWire> for DataTicket {
    fn from(wire: TicketWire) -> Self {
        let TicketWire::Ticket { ticket } = wire;
        DataTicket { ticket }
    }
}

impl From<DataTicket> for TicketWire {
    fn from(ticket: DataTicket) -> Self {
        TicketWire::Ticket {
            ticket: ticket.ticket,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn to_value<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap()
    }

    #[test]
    fn host_frames_match_protocol_shapes() {
        let cases = [
            (
                HostToRelay::Hello {
                    v: 1,
                    host_pk: "pk".into(),
                    caps: vec![],
                },
                json!({"t":"hello","v":1,"hostPk":"pk","caps":[]}),
            ),
            (
                HostToRelay::Auth {
                    sig: "s".into(),
                    cred: Credential::AccessKey {
                        key: "crk_x".into(),
                    },
                    cont: None,
                },
                json!({"t":"auth","sig":"s","cred":{"type":"access-key","key":"crk_x"}}),
            ),
            (
                HostToRelay::Auth {
                    sig: "s".into(),
                    cred: Credential::Srn { token: "j".into() },
                    cont: Some("c".into()),
                },
                json!({"t":"auth","sig":"s","cred":{"type":"srn","token":"j"},"cont":"c"}),
            ),
            (
                HostToRelay::PairArm {
                    gate_hash: "g".into(),
                    exp: 5,
                },
                json!({"t":"pair.arm","gateHash":"g","exp":5}),
            ),
            (HostToRelay::PairDisarm, json!({"t":"pair.disarm"})),
            (
                HostToRelay::DevicesSync {
                    rev: 3,
                    devices: vec![DeviceEntry {
                        tag: "a".into(),
                        token_hash: "h".into(),
                    }],
                },
                json!({"t":"devices.sync","rev":3,"devices":[{"tag":"a","tokenHash":"h"}]}),
            ),
            (
                HostToRelay::AuthRefresh { token: "j".into() },
                json!({"t":"auth.refresh","token":"j"}),
            ),
            (HostToRelay::Ping { n: 7 }, json!({"t":"ping","n":7})),
            (HostToRelay::Pong { n: 7 }, json!({"t":"pong","n":7})),
        ];
        for (frame, expected) in cases {
            assert_eq!(to_value(&frame), expected);
            let back: HostToRelay = serde_json::from_value(expected).unwrap();
            assert_eq!(back, frame);
        }
    }

    #[test]
    fn relay_frames_match_protocol_shapes() {
        let cases = [
            (
                RelayToHost::Challenge { nonce: "n".into() },
                json!({"t":"challenge","nonce":"n"}),
            ),
            (
                RelayToHost::Ready {
                    host_id: "h".into(),
                    limits: Limits::ACCESS_KEY_DEFAULT,
                    features: vec!["shell".into()],
                    expires_at: None,
                },
                json!({"t":"ready","hostId":"h","limits":{"hosts":0,"devices":64,"conns":64,"bps":0},"features":["shell"],"expiresAt":null}),
            ),
            (
                RelayToHost::Error {
                    code: "bad_key".into(),
                    message: "m".into(),
                },
                json!({"t":"error","code":"bad_key","message":"m"}),
            ),
            (
                RelayToHost::DevicesSynced { rev: 1 },
                json!({"t":"devices.synced","rev":1}),
            ),
            (
                RelayToHost::DevicesRejected {
                    rev: 1,
                    code: "device_limit".into(),
                    max: 4,
                },
                json!({"t":"devices.rejected","rev":1,"code":"device_limit","max":4}),
            ),
            (
                RelayToHost::AuthOk { expires_at: 9 },
                json!({"t":"auth.ok","expiresAt":9}),
            ),
            (
                RelayToHost::ConnOpen {
                    conn_id: "c".into(),
                    ticket: "k".into(),
                    kind: ConnKind::Pair,
                    tag: None,
                },
                json!({"t":"conn.open","connId":"c","ticket":"k","kind":"pair"}),
            ),
            (
                RelayToHost::ConnOpen {
                    conn_id: "c".into(),
                    ticket: "k".into(),
                    kind: ConnKind::Resume,
                    tag: Some("g".into()),
                },
                json!({"t":"conn.open","connId":"c","ticket":"k","kind":"resume","tag":"g"}),
            ),
            (
                RelayToHost::ConnGone {
                    conn_id: "c".into(),
                },
                json!({"t":"conn.gone","connId":"c"}),
            ),
            (
                RelayToHost::Drain { grace_ms: 30_000 },
                json!({"t":"drain","graceMs":30000}),
            ),
        ];
        for (frame, expected) in cases {
            assert_eq!(to_value(&frame), expected);
            let back: RelayToHost = serde_json::from_value(expected).unwrap();
            assert_eq!(back, frame);
        }
    }

    #[test]
    fn unknown_fields_ignored_unknown_type_rejected() {
        let frame: RelayToHost =
            serde_json::from_str(r#"{"t":"drain","graceMs":1,"extra":true}"#).unwrap();
        assert_eq!(frame, RelayToHost::Drain { grace_ms: 1 });
        let frame: HostToRelay = serde_json::from_str(r#"{"t":"pair.disarm","extra":1}"#).unwrap();
        assert_eq!(frame, HostToRelay::PairDisarm);
        assert!(serde_json::from_str::<RelayToHost>(r#"{"t":"nope"}"#).is_err());
        assert!(serde_json::from_str::<HostToRelay>(r#"{"v":1}"#).is_err());
        assert!(serde_json::from_str::<HostToRelay>(r#"{"t":"ping"}"#).is_err());
    }

    #[test]
    fn device_frames() {
        let pair = DeviceHello::Pair {
            v: 1,
            gate: "g".into(),
        };
        assert_eq!(to_value(&pair), json!({"t":"pair","v":1,"gate":"g"}));
        let resume: DeviceHello =
            serde_json::from_str(r#"{"t":"resume","v":1,"tag":"a","token":"secret-token"}"#)
                .unwrap();
        assert_eq!(
            resume,
            DeviceHello::Resume {
                v: 1,
                tag: "a".into(),
                token: "secret-token".into()
            }
        );
        assert!(!format!("{resume:?}").contains("secret-token"));
        let cred = Credential::AccessKey {
            key: "crk_secret".into(),
        };
        assert!(!format!("{cred:?}").contains("crk_secret"));

        let accepted = DeviceAccepted {
            conn_id: "c".into(),
        };
        assert_eq!(to_value(&accepted), json!({"t":"accepted","connId":"c"}));
        let back: DeviceAccepted =
            serde_json::from_str(r#"{"t":"accepted","connId":"c","x":1}"#).unwrap();
        assert_eq!(back, accepted);
        assert!(serde_json::from_str::<DeviceAccepted>(r#"{"t":"ticket","connId":"c"}"#).is_err());

        let ticket = DataTicket { ticket: "k".into() };
        assert_eq!(to_value(&ticket), json!({"t":"ticket","ticket":"k"}));
        let back: DataTicket = serde_json::from_str(r#"{"t":"ticket","ticket":"k"}"#).unwrap();
        assert_eq!(back, ticket);
        assert!(serde_json::from_str::<DataTicket>(r#"{"ticket":"k"}"#).is_err());
    }

    #[test]
    fn v1_info() {
        let info: V1Info = serde_json::from_str(
            r#"{"protocol":1,"features":["access-key","shell","drain"],"auth":"access-key","version":"0.1.0"}"#,
        )
        .unwrap();
        assert!(info.has_feature("shell"));
        assert!(!info.has_feature("srn-token"));
        assert_eq!(info.auth, "access-key");
    }
}
