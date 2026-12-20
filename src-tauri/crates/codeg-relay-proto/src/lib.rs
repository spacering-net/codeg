//! Codeg relay protocol, version 1 (`docs/relay-protocol.md`).
//!
//! Shared by the relay server, the Host (desktop and `codeg-server`) and the
//! Rust test clients: relay control frames ([`wire`]), the tunnel frames
//! inside Noise ([`frame`]), Noise sessions ([`noise`]), the Host identity
//! ([`identity`]), pairing material and access keys ([`pairing`]), SRN relay
//! tokens and pairing tickets ([`srn_token`]), the SRN region configuration ([`regions`]) and
//! encodings ([`codec`]). The TypeScript twin in
//! `relay-shell/src/proto` is checked against the same vectors
//! (`tests/vectors.rs`).
//!
//! Pure library: no async runtime, no I/O.

#![forbid(unsafe_code)]

pub mod codec;
pub mod consts;
pub mod frame;
pub mod identity;
pub mod noise;
pub mod pairing;
pub mod regions;
pub mod srn_token;
pub mod wire;

pub use codec::{
    b64u_decode, b64u_decode_array, b64u_encode, ct_eq, hkdf_sha256, host_id_from_pk,
    is_valid_host_id, normalize_origin, sha256, CodecError, OriginError,
};
pub use consts::*;
pub use frame::{
    credit_payload, decode_frame, encode_frame, offers_protocol, padded_len, parse_credit, Ctrl,
    Flags, Frame, FrameError, HttpOpen, Msg1Account, Msg1Pair, Msg1Resume, Msg2, Op, RespOpen,
    WsAccept, WsClose, WsOpen, WsReject,
};
pub use identity::{
    noise_binding_message, pop_message, register_message, verify_noise_binding, verify_pop,
    verify_register, HostIdentity, IdentityError, IDENTITY_SECRET_LEN, IDENTITY_SECRET_VERSION,
};
pub use noise::{
    generate_x25519_private_key, is_small_order_x25519, prologue, x25519_public_key, NoiseError,
    NoiseInitiator, NoiseResponder, NoiseTransport,
};
pub use pairing::{
    gate_matches, sas_code, token_hash, token_matches, AccessKey, LinkRelay, PairingError,
    PairingLink, PairingSecret,
};
pub use regions::{
    parse_regions, validate_regions, Region, RegionNode, RegionRules, RegionsConfig, RegionsError,
    NODES_MAX, REGIONS_MAX, REGIONS_MAX_BYTES, REGION_NODES_MAX,
};
#[cfg(any(test, feature = "test-utils"))]
pub use srn_token::{sign_compact, sign_pair_ticket, sign_relay_token};
pub use srn_token::{
    token_kid, verify_pair_ticket, verify_relay_token, Audience, Jwk, Jwks, PairTicketClaims,
    RelayClaims, TokenError,
};
pub use wire::{
    ConnKind, Credential, DataTicket, DeviceAccepted, DeviceEntry, DeviceHello, HostToRelay,
    Limits, RelayToHost, V1Info,
};
