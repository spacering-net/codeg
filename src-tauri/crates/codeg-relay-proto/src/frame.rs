//! Tunnel frames: the plaintext of every Noise transport message.
//!
//! ```text
//! [u8 op][u8 flags][u32be stream][u32be len][payload: len bytes][zero padding]
//! ```
//!
//! The plaintext is padded to the smallest of [`FRAME_PAD_BUCKETS`] that
//! fits, so the relay sees only a coarse size class. A decoder accepts only
//! that exact size for the payload length it reads.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::consts::{FRAME_HEADER_LEN, FRAME_PAD_BUCKETS, MAX_FRAME_PAYLOAD, MAX_FRAME_PLAINTEXT};
use crate::pairing::LinkRelay;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("frame shorter than its header")]
    TooShort,
    #[error("frame plaintext of {0} bytes is larger than one Noise message")]
    PlaintextTooLarge(usize),
    #[error("unknown frame op {0:#04x}")]
    UnknownOp(u8),
    #[error("reserved frame flag bits set: {0:#04x}")]
    BadFlags(u8),
    #[error("frame length {len} exceeds the {remaining} bytes that follow the header")]
    LengthOverflow { len: usize, remaining: usize },
    #[error("frame payload of {0} bytes exceeds the maximum")]
    PayloadTooLarge(usize),
    #[error("{plaintext}-byte frame is not the padded size for a {len}-byte payload")]
    BadPadding { len: usize, plaintext: usize },
    #[error("{op:?} frame on stream {stream}")]
    BadStream { op: Op, stream: u32 },
    #[error("{op:?} frame with a {len}-byte payload")]
    BadPayloadLength { op: Op, len: usize },
    #[error("expected a {expected:?} frame, got {actual:?}")]
    UnexpectedOp { expected: Op, actual: Op },
    #[error("invalid frame JSON: {0}")]
    Json(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Op {
    Ctrl = 0x01,
    HttpOpen = 0x02,
    RespOpen = 0x03,
    WsOpen = 0x04,
    WsAccept = 0x05,
    WsReject = 0x06,
    Data = 0x07,
    WsClose = 0x08,
    Reset = 0x09,
    Credit = 0x0A,
    Rekey = 0x0B,
    Ping = 0x0C,
    Pong = 0x0D,
}

impl Op {
    pub fn from_u8(byte: u8) -> Option<Op> {
        Some(match byte {
            0x01 => Op::Ctrl,
            0x02 => Op::HttpOpen,
            0x03 => Op::RespOpen,
            0x04 => Op::WsOpen,
            0x05 => Op::WsAccept,
            0x06 => Op::WsReject,
            0x07 => Op::Data,
            0x08 => Op::WsClose,
            0x09 => Op::Reset,
            0x0A => Op::Credit,
            0x0B => Op::Rekey,
            0x0C => Op::Ping,
            0x0D => Op::Pong,
            _ => return None,
        })
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Ops that belong to the tunnel as a whole and travel on stream 0.
    pub fn is_connection_level(self) -> bool {
        matches!(self, Op::Ctrl | Op::Rekey | Op::Ping | Op::Pong)
    }

    /// Only `DATA` counts against the flow-control windows.
    pub fn is_flow_controlled(self) -> bool {
        self == Op::Data
    }
}

impl TryFrom<u8> for Op {
    type Error = FrameError;

    fn try_from(byte: u8) -> Result<Self, Self::Error> {
        Op::from_u8(byte).ok_or(FrameError::UnknownOp(byte))
    }
}

/// Frame flags. Bits other than `FIN` and `BINARY` must be zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Flags(u8);

impl Flags {
    pub const NONE: Flags = Flags(0);
    /// Last frame of a body or WebSocket message; on `HTTP_OPEN`/`RESP_OPEN`,
    /// "no body".
    pub const FIN: Flags = Flags(0x01);
    /// The WebSocket message is binary.
    pub const BINARY: Flags = Flags(0x02);
    const KNOWN: u8 = 0x03;

    /// `None` if reserved bits are set.
    pub fn from_bits(bits: u8) -> Option<Flags> {
        if bits & !Self::KNOWN == 0 {
            Some(Flags(bits))
        } else {
            None
        }
    }

    pub fn bits(self) -> u8 {
        self.0
    }

    pub fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_fin(self) -> bool {
        self.contains(Flags::FIN)
    }

    pub fn is_binary(self) -> bool {
        self.contains(Flags::BINARY)
    }
}

impl std::ops::BitOr for Flags {
    type Output = Flags;

    fn bitor(self, rhs: Flags) -> Flags {
        Flags(self.0 | rhs.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub op: Op,
    pub flags: Flags,
    pub stream: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(op: Op, flags: Flags, stream: u32, payload: Vec<u8>) -> Frame {
        Frame {
            op,
            flags,
            stream,
            payload,
        }
    }

    /// A frame whose payload is `value` as JSON.
    pub fn json<T: Serialize>(
        op: Op,
        flags: Flags,
        stream: u32,
        value: &T,
    ) -> Result<Frame, FrameError> {
        let payload = serde_json::to_vec(value).map_err(|e| FrameError::Json(e.to_string()))?;
        Ok(Frame::new(op, flags, stream, payload))
    }

    pub fn ctrl(message: &Ctrl) -> Result<Frame, FrameError> {
        Frame::json(Op::Ctrl, Flags::NONE, 0, message)
    }

    pub fn data(stream: u32, flags: Flags, bytes: Vec<u8>) -> Frame {
        Frame::new(Op::Data, flags, stream, bytes)
    }

    pub fn credit(stream: u32, bytes: u32) -> Frame {
        Frame::new(
            Op::Credit,
            Flags::NONE,
            stream,
            credit_payload(bytes).to_vec(),
        )
    }

    pub fn reset(stream: u32) -> Frame {
        Frame::new(Op::Reset, Flags::NONE, stream, Vec::new())
    }

    pub fn rekey() -> Frame {
        Frame::new(Op::Rekey, Flags::NONE, 0, Vec::new())
    }

    pub fn ping(data: [u8; 8]) -> Frame {
        Frame::new(Op::Ping, Flags::NONE, 0, data.to_vec())
    }

    /// Answers a `PING` with the same 8 bytes.
    pub fn pong(data: [u8; 8]) -> Frame {
        Frame::new(Op::Pong, Flags::NONE, 0, data.to_vec())
    }

    /// Parses the JSON payload (any op).
    pub fn parse_json<T: DeserializeOwned>(&self) -> Result<T, FrameError> {
        serde_json::from_slice(&self.payload).map_err(|e| FrameError::Json(e.to_string()))
    }

    /// Parses a `CTRL` frame's message.
    pub fn parse_ctrl(&self) -> Result<Ctrl, FrameError> {
        self.expect_op(Op::Ctrl)?;
        self.parse_json()
    }

    /// The byte count of a `CREDIT` frame.
    pub fn credit_amount(&self) -> Result<u32, FrameError> {
        self.expect_op(Op::Credit)?;
        parse_credit(&self.payload)
    }

    /// The 8 bytes of a `PING` or `PONG`.
    pub fn ping_data(&self) -> Result<[u8; 8], FrameError> {
        if self.op != Op::Ping && self.op != Op::Pong {
            return Err(FrameError::UnexpectedOp {
                expected: Op::Ping,
                actual: self.op,
            });
        }
        <[u8; 8]>::try_from(self.payload.as_slice()).map_err(|_| FrameError::BadPayloadLength {
            op: self.op,
            len: self.payload.len(),
        })
    }

    fn expect_op(&self, expected: Op) -> Result<(), FrameError> {
        if self.op == expected {
            Ok(())
        } else {
            Err(FrameError::UnexpectedOp {
                expected,
                actual: self.op,
            })
        }
    }

    /// Structural checks shared by the encoder and decoder: payload size,
    /// the stream an op travels on and fixed-size payloads.
    pub fn validate(&self) -> Result<(), FrameError> {
        if self.payload.len() > MAX_FRAME_PAYLOAD {
            return Err(FrameError::PayloadTooLarge(self.payload.len()));
        }
        if self.op.is_connection_level() != (self.stream == 0) {
            return Err(FrameError::BadStream {
                op: self.op,
                stream: self.stream,
            });
        }
        let expected_len = match self.op {
            Op::Rekey | Op::Reset => Some(0),
            Op::Credit => Some(4),
            Op::Ping | Op::Pong => Some(8),
            _ => None,
        };
        match expected_len {
            Some(len) if len != self.payload.len() => Err(FrameError::BadPayloadLength {
                op: self.op,
                len: self.payload.len(),
            }),
            _ => Ok(()),
        }
    }
}

/// Padded plaintext length for a payload of `payload_len` bytes, or `None`
/// when it does not fit in one frame.
pub fn padded_len(payload_len: usize) -> Option<usize> {
    let needed = FRAME_HEADER_LEN.checked_add(payload_len)?;
    FRAME_PAD_BUCKETS
        .iter()
        .copied()
        .find(|bucket| *bucket >= needed)
}

/// Encodes and pads one frame.
pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>, FrameError> {
    frame.validate()?;
    let total =
        padded_len(frame.payload.len()).ok_or(FrameError::PayloadTooLarge(frame.payload.len()))?;
    let len = u32::try_from(frame.payload.len())
        .map_err(|_| FrameError::PayloadTooLarge(frame.payload.len()))?;
    let mut out = Vec::with_capacity(total);
    out.push(frame.op.as_u8());
    out.push(frame.flags.bits());
    out.extend_from_slice(&frame.stream.to_be_bytes());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&frame.payload);
    out.resize(total, 0);
    Ok(out)
}

/// Decodes one frame from a decrypted plaintext. The plaintext must be
/// exactly [`padded_len`] of the payload length; padding content is ignored.
pub fn decode_frame(plaintext: &[u8]) -> Result<Frame, FrameError> {
    if plaintext.len() > MAX_FRAME_PLAINTEXT {
        return Err(FrameError::PlaintextTooLarge(plaintext.len()));
    }
    let header: &[u8; FRAME_HEADER_LEN] = plaintext
        .get(..FRAME_HEADER_LEN)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(FrameError::TooShort)?;
    let op = Op::try_from(header[0])?;
    let flags = Flags::from_bits(header[1]).ok_or(FrameError::BadFlags(header[1]))?;
    let stream = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    let len = u32::from_be_bytes([header[6], header[7], header[8], header[9]]) as usize;
    let remaining = plaintext.len() - FRAME_HEADER_LEN;
    if len > remaining {
        return Err(FrameError::LengthOverflow { len, remaining });
    }
    if padded_len(len) != Some(plaintext.len()) {
        return Err(FrameError::BadPadding {
            len,
            plaintext: plaintext.len(),
        });
    }
    let frame = Frame {
        op,
        flags,
        stream,
        payload: plaintext[FRAME_HEADER_LEN..FRAME_HEADER_LEN + len].to_vec(),
    };
    frame.validate()?;
    Ok(frame)
}

/// `CREDIT` payload: `u32be bytes`.
pub fn credit_payload(bytes: u32) -> [u8; 4] {
    bytes.to_be_bytes()
}

pub fn parse_credit(payload: &[u8]) -> Result<u32, FrameError> {
    <[u8; 4]>::try_from(payload)
        .map(u32::from_be_bytes)
        .map_err(|_| FrameError::BadPayloadLength {
            op: Op::Credit,
            len: payload.len(),
        })
}

/// `HTTP_OPEN`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpOpen {
    pub method: String,
    /// Origin-form path, starting with `/`.
    pub path: String,
    /// Without the leading `?`; may be empty.
    #[serde(default)]
    pub query: String,
    /// `[[name, value], …]` in order; names may repeat.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

/// `RESP_OPEN`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RespOpen {
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

/// `WS_OPEN`. `path` must be one of [`crate::ALLOWED_WS_PATHS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsOpen {
    pub path: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub protocols: Vec<String>,
}

/// `WS_ACCEPT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsAccept {
    /// The negotiated subprotocol, serialized as `null` when none.
    pub protocol: Option<String>,
}

/// `WS_REJECT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsReject {
    pub status: u16,
}

/// `WS_CLOSE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsClose {
    pub code: u16,
    #[serde(default)]
    pub reason: String,
}

/// `CTRL` messages. Reasons are strings (see [`crate::reason`]) so a newer
/// peer's reason does not break the tunnel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all_fields = "camelCase")]
pub enum Ctrl {
    #[serde(rename = "ready")]
    Ready {
        host_version: String,
        build_id: String,
        host_name: String,
    },
    #[serde(rename = "pair.pending")]
    PairPending,
    #[serde(rename = "pair.ok")]
    PairOk { tag: String, relays: Vec<LinkRelay> },
    #[serde(rename = "pair.denied")]
    PairDenied { reason: String },
    #[serde(rename = "auth.fail")]
    AuthFail { reason: String },
    #[serde(rename = "relays.update")]
    RelaysUpdate { relays: Vec<LinkRelay> },
    #[serde(rename = "bye")]
    Bye { reason: String },
    /// Device → Host: whether the Shell page is visible. Sent once after
    /// `ready` and on every change; the Host does not push notifications to
    /// a device whose page is visible.
    #[serde(rename = "presence")]
    Presence { visible: bool },
}

/// Pairing msg1 payload (Device → Host).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Msg1Pair {
    pub proto: Vec<u32>,
    pub name: String,
    pub ua: String,
    /// b64u SHA-256 of the device token `T`.
    pub token_hash: String,
}

/// Account pairing msg1 payload (Device → Host, §8.5): a pairing msg1 that
/// also carries the SpaceRing pairing ticket the Host checks again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Msg1Account {
    pub proto: Vec<u32>,
    pub name: String,
    pub ua: String,
    /// b64u SHA-256 of the device token `T`.
    pub token_hash: String,
    /// The compact JWS the Device showed the relay.
    pub ticket: String,
}

/// Resume msg1 payload (Device → Host).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Msg1Resume {
    pub proto: Vec<u32>,
    pub tag: String,
}

/// msg2 payload (Host → Device), pairing and resume alike.
///
/// `host_pk` and `noise_sig` bind the Noise static key the handshake used to
/// the Host's Ed25519 identity, so a forged pairing link cannot pass another
/// key off as the Host named by its `hostId` (see
/// [`crate::verify_noise_binding`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Msg2 {
    pub proto: u32,
    pub host_version: String,
    pub build_id: String,
    pub host_name: String,
    #[serde(default)]
    pub caps: Vec<String>,
    /// b64u Ed25519 identity public key (32 bytes).
    pub host_pk: String,
    /// b64u Ed25519 signature (64 bytes) over
    /// [`crate::noise_binding_message`] of the Host's Noise static key.
    pub noise_sig: String,
}

/// Whether a msg1 `proto` list offers this crate's tunnel version.
pub fn offers_protocol(proto: &[u32]) -> bool {
    proto.contains(&crate::consts::PROTOCOL_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data(len: usize) -> Frame {
        Frame::data(1, Flags::FIN, vec![0xab; len])
    }

    #[test]
    fn padding_buckets() {
        let cases = [
            (0, 256),
            (246, 256),
            (247, 1024),
            (1014, 1024),
            (1015, 4096),
            (4086, 4096),
            (4087, 16_384),
            (16_374, 16_384),
            (16_375, 65_519),
            (MAX_FRAME_PAYLOAD, 65_519),
        ];
        for (payload, total) in cases {
            assert_eq!(padded_len(payload), Some(total), "{payload}");
            let encoded = encode_frame(&data(payload)).unwrap();
            assert_eq!(encoded.len(), total, "{payload}");
            assert_eq!(decode_frame(&encoded).unwrap(), data(payload));
        }
        assert_eq!(padded_len(MAX_FRAME_PAYLOAD + 1), None);
        assert_eq!(
            encode_frame(&data(MAX_FRAME_PAYLOAD + 1)),
            Err(FrameError::PayloadTooLarge(MAX_FRAME_PAYLOAD + 1))
        );
    }

    #[test]
    fn header_layout() {
        let frame = Frame::data(0x0102_0304, Flags::FIN | Flags::BINARY, b"hi".to_vec());
        let encoded = encode_frame(&frame).unwrap();
        assert_eq!(
            &encoded[..12],
            &[0x07, 0x03, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 2, b'h', b'i']
        );
        assert!(encoded[12..].iter().all(|b| *b == 0));
    }

    #[test]
    fn padding_content_is_ignored() {
        let mut encoded = encode_frame(&data(3)).unwrap();
        encoded[200] = 0xff;
        assert_eq!(decode_frame(&encoded).unwrap(), data(3));
    }

    #[test]
    fn plaintext_must_be_the_padded_size() {
        let encoded = encode_frame(&data(3)).unwrap();
        // Unpadded.
        assert_eq!(
            decode_frame(&encoded[..13]),
            Err(FrameError::BadPadding {
                len: 3,
                plaintext: 13
            })
        );
        // One byte short of the bucket.
        assert_eq!(
            decode_frame(&encoded[..255]),
            Err(FrameError::BadPadding {
                len: 3,
                plaintext: 255
            })
        );
        // Padded to a larger bucket than needed.
        let mut oversized = encoded;
        oversized.resize(1024, 0);
        assert_eq!(
            decode_frame(&oversized),
            Err(FrameError::BadPadding {
                len: 3,
                plaintext: 1024
            })
        );
        // A 247-byte payload needs the 1024 bucket; claiming 246 bytes in it
        // is rejected even though the payload fits.
        let mut shrunk = encode_frame(&data(247)).unwrap();
        shrunk[6..10].copy_from_slice(&246u32.to_be_bytes());
        assert_eq!(
            decode_frame(&shrunk),
            Err(FrameError::BadPadding {
                len: 246,
                plaintext: 1024
            })
        );
    }

    #[test]
    fn malformed_frames_rejected() {
        assert_eq!(decode_frame(&[]), Err(FrameError::TooShort));
        assert_eq!(
            decode_frame(&[7, 0, 0, 0, 0, 1, 0, 0, 0]),
            Err(FrameError::TooShort)
        );
        let mut frame = encode_frame(&data(3)).unwrap();
        frame[0] = 0x0e;
        assert_eq!(decode_frame(&frame), Err(FrameError::UnknownOp(0x0e)));
        frame[0] = 0x00;
        assert_eq!(decode_frame(&frame), Err(FrameError::UnknownOp(0)));
        let mut frame = encode_frame(&data(3)).unwrap();
        frame[1] = 0x04;
        assert_eq!(decode_frame(&frame), Err(FrameError::BadFlags(0x04)));
        let mut frame = encode_frame(&data(3)).unwrap();
        frame[6..10].copy_from_slice(&247u32.to_be_bytes());
        assert_eq!(
            decode_frame(&frame),
            Err(FrameError::LengthOverflow {
                len: 247,
                remaining: 246
            })
        );
        frame[6..10].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            decode_frame(&frame),
            Err(FrameError::LengthOverflow { .. })
        ));
        assert_eq!(
            decode_frame(&[0u8; MAX_FRAME_PLAINTEXT + 1]),
            Err(FrameError::PlaintextTooLarge(MAX_FRAME_PLAINTEXT + 1))
        );
    }

    #[test]
    fn stream_and_fixed_payload_rules() {
        assert!(matches!(
            encode_frame(&Frame::new(Op::Ctrl, Flags::NONE, 1, b"{}".to_vec())),
            Err(FrameError::BadStream { .. })
        ));
        assert!(matches!(
            encode_frame(&Frame::data(0, Flags::NONE, vec![])),
            Err(FrameError::BadStream { .. })
        ));
        assert!(matches!(
            encode_frame(&Frame::new(Op::Ping, Flags::NONE, 0, vec![0; 7])),
            Err(FrameError::BadPayloadLength { .. })
        ));
        assert!(matches!(
            encode_frame(&Frame::new(Op::Reset, Flags::NONE, 1, vec![0])),
            Err(FrameError::BadPayloadLength { .. })
        ));
        // The same rules apply when decoding.
        let mut ping = encode_frame(&Frame::ping([1; 8])).unwrap();
        ping[5] = 1;
        assert!(matches!(
            decode_frame(&ping),
            Err(FrameError::BadStream { .. })
        ));
    }

    #[test]
    fn control_frames_round_trip() {
        for frame in [
            Frame::rekey(),
            Frame::ping([1, 2, 3, 4, 5, 6, 7, 8]),
            Frame::pong([8; 8]),
            Frame::reset(5),
            Frame::credit(7, 65_509),
        ] {
            let decoded = decode_frame(&encode_frame(&frame).unwrap()).unwrap();
            assert_eq!(decoded, frame);
        }
        assert_eq!(Frame::credit(7, 300).credit_amount(), Ok(300));
        assert_eq!(credit_payload(0x0102_0304), [1, 2, 3, 4]);
        assert_eq!(parse_credit(&[0, 0, 1, 0]), Ok(256));
        assert!(parse_credit(&[0, 1, 0]).is_err());
        assert_eq!(Frame::pong([3; 8]).ping_data(), Ok([3; 8]));
        assert!(Frame::reset(1).ping_data().is_err());
        assert!(Frame::reset(1).credit_amount().is_err());
    }

    #[test]
    fn ops_and_flags() {
        for byte in 0x01..=0x0d {
            assert_eq!(Op::from_u8(byte).unwrap().as_u8(), byte);
        }
        assert_eq!(Op::try_from(0x0e), Err(FrameError::UnknownOp(0x0e)));
        assert_eq!(Flags::from_bits(0x03), Some(Flags::FIN | Flags::BINARY));
        assert_eq!(Flags::from_bits(0x80), None);
        assert!(Flags::FIN.is_fin());
        assert!(!Flags::FIN.is_binary());
        assert!((Flags::FIN | Flags::BINARY).contains(Flags::BINARY));
    }

    #[test]
    fn json_payloads() {
        let open = HttpOpen {
            method: "GET".into(),
            path: "/api/x".into(),
            query: "a=1".into(),
            headers: vec![("accept".into(), "*/*".into())],
        };
        let frame = Frame::json(Op::HttpOpen, Flags::FIN, 1, &open).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&frame.payload).unwrap(),
            json!({"method":"GET","path":"/api/x","query":"a=1","headers":[["accept","*/*"]]})
        );
        assert_eq!(frame.parse_json::<HttpOpen>().unwrap(), open);
        assert!(serde_json::from_str::<HttpOpen>(
            r#"{"method":"GET","path":"/","query":"","headers":[["a","b","c"]]}"#
        )
        .is_err());

        let accept = WsAccept { protocol: None };
        assert_eq!(
            serde_json::to_value(accept).unwrap(),
            json!({"protocol": null})
        );
        let resp: RespOpen = serde_json::from_str(r#"{"status":204,"headers":[]}"#).unwrap();
        assert_eq!(resp.status, 204);
        let ws: WsOpen = serde_json::from_str(
            r#"{"path":"/ws/events","query":"","protocols":["codeg-events"]}"#,
        )
        .unwrap();
        assert_eq!(ws.protocols, ["codeg-events"]);
        assert_eq!(
            serde_json::to_value(WsClose {
                code: 1000,
                reason: "bye".into()
            })
            .unwrap(),
            json!({"code":1000,"reason":"bye"})
        );
        assert_eq!(
            serde_json::to_value(WsReject { status: 403 }).unwrap(),
            json!({"status":403})
        );
    }

    #[test]
    fn ctrl_messages() {
        let cases = [
            (
                Ctrl::Ready {
                    host_version: "1.0.0".into(),
                    build_id: "b".into(),
                    host_name: "mac".into(),
                },
                json!({"t":"ready","hostVersion":"1.0.0","buildId":"b","hostName":"mac"}),
            ),
            (Ctrl::PairPending, json!({"t":"pair.pending"})),
            (
                Ctrl::PairOk {
                    tag: "g".into(),
                    relays: vec![LinkRelay {
                        id: "r".into(),
                        url: "https://r.example".into(),
                    }],
                },
                json!({"t":"pair.ok","tag":"g","relays":[{"id":"r","url":"https://r.example"}]}),
            ),
            (
                Ctrl::PairDenied {
                    reason: "timeout".into(),
                },
                json!({"t":"pair.denied","reason":"timeout"}),
            ),
            (
                Ctrl::AuthFail {
                    reason: "unknown_device".into(),
                },
                json!({"t":"auth.fail","reason":"unknown_device"}),
            ),
            (
                Ctrl::RelaysUpdate { relays: vec![] },
                json!({"t":"relays.update","relays":[]}),
            ),
            (
                Ctrl::Bye {
                    reason: "shutdown".into(),
                },
                json!({"t":"bye","reason":"shutdown"}),
            ),
            (
                Ctrl::Presence { visible: true },
                json!({"t":"presence","visible":true}),
            ),
            (
                Ctrl::Presence { visible: false },
                json!({"t":"presence","visible":false}),
            ),
        ];
        for (message, expected) in cases {
            let frame = Frame::ctrl(&message).unwrap();
            assert_eq!(frame.stream, 0);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&frame.payload).unwrap(),
                expected
            );
            assert_eq!(frame.parse_ctrl().unwrap(), message);
        }
        let unknown = Frame::new(Op::Ctrl, Flags::NONE, 0, br#"{"t":"nope"}"#.to_vec());
        assert!(matches!(unknown.parse_ctrl(), Err(FrameError::Json(_))));
        let not_ctrl = Frame::data(1, Flags::NONE, b"{}".to_vec());
        assert!(matches!(
            not_ctrl.parse_ctrl(),
            Err(FrameError::UnexpectedOp { .. })
        ));
    }

    #[test]
    fn handshake_payloads() {
        let msg1: Msg1Pair = serde_json::from_str(
            r#"{"proto":[1],"name":"Phone","ua":"UA","tokenHash":"h","extra":0}"#,
        )
        .unwrap();
        assert!(offers_protocol(&msg1.proto));
        assert_eq!(msg1.token_hash, "h");
        let resume: Msg1Resume = serde_json::from_str(r#"{"proto":[2,1],"tag":"t"}"#).unwrap();
        assert!(offers_protocol(&resume.proto));
        assert!(!offers_protocol(&[2]));
        let msg2 = Msg2 {
            proto: 1,
            host_version: "0.56.0".into(),
            build_id: "abc".into(),
            host_name: "mac".into(),
            caps: vec![],
            host_pk: "pk".into(),
            noise_sig: "sig".into(),
        };
        let expected = json!({
            "proto": 1,
            "hostVersion": "0.56.0",
            "buildId": "abc",
            "hostName": "mac",
            "caps": [],
            "hostPk": "pk",
            "noiseSig": "sig",
        });
        assert_eq!(serde_json::to_value(&msg2).unwrap(), expected);
        assert_eq!(serde_json::from_value::<Msg2>(expected).unwrap(), msg2);
        // The identity binding is mandatory.
        for missing in ["hostPk", "noiseSig"] {
            let mut partial = serde_json::to_value(&msg2).unwrap();
            partial.as_object_mut().unwrap().remove(missing);
            assert!(
                serde_json::from_value::<Msg2>(partial).is_err(),
                "{missing}"
            );
        }
    }
}
