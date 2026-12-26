//! The signed envelope: size caps, base64url, and an Ed25519 signature over
//! the payload bytes.

use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

use super::{MAX_ENVELOPE_BYTES, MAX_PAYLOAD_BYTES};

/// base64url; decoding takes `=` padding or none, encoding writes none.
pub(crate) const BASE64URL: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Unknown fields are ignored.
#[derive(Deserialize)]
struct Envelope {
    payload: String,
    signature: String,
}

/// Why a manifest wasn't taken. The manifest in force stays.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RejectReason {
    /// The envelope or its decoded payload is over the size cap.
    #[error("the manifest is over the size cap")]
    TooLarge,
    /// Not an envelope: bad JSON or base64, or a signature that isn't 64
    /// bytes.
    #[error("malformed envelope: {0}")]
    Malformed(String),
    /// No pinned key verifies the signature.
    #[error("no pinned key verifies the signature")]
    BadSignature,
    /// The payload doesn't parse, or its `sequence` is missing or 0.
    #[error("invalid payload: {0}")]
    InvalidPayload(String),
    /// The payload's `schema_version` is newer than this Codeg reads.
    #[error("schema version {0} is newer than this Codeg reads")]
    UnsupportedSchema(u64),
    /// The sequence is lower than the manifest in force: a rollback.
    #[error("sequence {sequence} is lower than the manifest in force ({current})")]
    Rollback { sequence: u64, current: u64 },
}

/// The payload bytes of `bytes`, once one of `keys` verifies their signature
/// (`verify_strict`).
pub(crate) fn verify(bytes: &[u8], keys: &[[u8; 32]]) -> Result<Vec<u8>, RejectReason> {
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(RejectReason::TooLarge);
    }
    let envelope: Envelope = serde_json::from_slice(bytes)
        .map_err(|error| RejectReason::Malformed(format!("envelope: {error}")))?;
    let payload = BASE64URL
        .decode(envelope.payload.as_bytes())
        .map_err(|error| RejectReason::Malformed(format!("payload: {error}")))?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(RejectReason::TooLarge);
    }
    let signature = BASE64URL
        .decode(envelope.signature.as_bytes())
        .map_err(|error| RejectReason::Malformed(format!("signature: {error}")))?;
    let signature: [u8; 64] = signature.try_into().map_err(|bytes: Vec<u8>| {
        RejectReason::Malformed(format!("signature: {} bytes, not 64", bytes.len()))
    })?;
    let signature = Signature::from_bytes(&signature);
    let verified = keys.iter().any(|key| {
        VerifyingKey::from_bytes(key)
            .is_ok_and(|key| key.verify_strict(&payload, &signature).is_ok())
    });
    if verified {
        Ok(payload)
    } else {
        Err(RejectReason::BadSignature)
    }
}
