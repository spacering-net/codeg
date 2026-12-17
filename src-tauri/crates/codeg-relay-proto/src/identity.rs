//! The Host's long-term identity: an Ed25519 key (relay login proof, SRN
//! registration, Noise key binding) and an X25519 key (Noise static key).
//!
//! Secret serialization ([`HostIdentity::to_secret_bytes`]) is a fixed
//! 65-byte layout:
//!
//! ```text
//! [0]       version = 1
//! [1..33]   Ed25519 secret seed (RFC 8032 private key)
//! [33..65]  X25519 private key (as used by Noise, unclamped)
//! ```

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use zeroize::Zeroize;

use crate::codec::host_id_from_pk;
use crate::consts::{NOISE_BINDING_CONTEXT, POP_CONTEXT, REGISTER_CONTEXT};
use crate::noise::x25519_public_key;

pub const IDENTITY_SECRET_VERSION: u8 = 1;
pub const IDENTITY_SECRET_LEN: usize = 65;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("identity secret must be 65 bytes, got {0}")]
    Length(usize),
    #[error("unsupported identity secret version {0}")]
    Version(u8),
    #[error("X25519 is unavailable in the Noise backend")]
    X25519,
}

/// The secret halves are wiped when an identity is dropped (`SigningKey`
/// does so itself).
#[derive(Clone)]
pub struct HostIdentity {
    signing: SigningKey,
    noise_private: [u8; 32],
    noise_public: [u8; 32],
}

impl Drop for HostIdentity {
    fn drop(&mut self) {
        self.noise_private.zeroize();
    }
}

impl std::fmt::Debug for HostIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostIdentity")
            .field("host_id", &self.host_id())
            .finish_non_exhaustive()
    }
}

impl HostIdentity {
    /// A fresh identity from the OS random number generator.
    pub fn generate() -> Result<Self, IdentityError> {
        let mut seed = [0u8; 32];
        let mut noise_private = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        OsRng.fill_bytes(&mut noise_private);
        let identity = Self::from_parts(seed, noise_private);
        seed.zeroize();
        noise_private.zeroize();
        identity
    }

    /// The by-value copies of both secrets are wiped on every return path.
    pub fn from_parts(
        mut ed25519_seed: [u8; 32],
        mut noise_private: [u8; 32],
    ) -> Result<Self, IdentityError> {
        let identity = match x25519_public_key(&noise_private) {
            Ok(noise_public) => Ok(HostIdentity {
                signing: SigningKey::from_bytes(&ed25519_seed),
                noise_private,
                noise_public,
            }),
            Err(_) => Err(IdentityError::X25519),
        };
        ed25519_seed.zeroize();
        noise_private.zeroize();
        identity
    }

    /// See the module documentation for the layout.
    pub fn to_secret_bytes(&self) -> [u8; IDENTITY_SECRET_LEN] {
        let mut out = [0u8; IDENTITY_SECRET_LEN];
        out[0] = IDENTITY_SECRET_VERSION;
        out[1..33].copy_from_slice(self.signing.as_bytes());
        out[33..65].copy_from_slice(&self.noise_private);
        out
    }

    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, IdentityError> {
        if bytes.len() != IDENTITY_SECRET_LEN {
            return Err(IdentityError::Length(bytes.len()));
        }
        if bytes[0] != IDENTITY_SECRET_VERSION {
            return Err(IdentityError::Version(bytes[0]));
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&bytes[1..33]);
        let mut noise_private = [0u8; 32];
        noise_private.copy_from_slice(&bytes[33..65]);
        let identity = Self::from_parts(seed, noise_private);
        seed.zeroize();
        noise_private.zeroize();
        identity
    }

    /// `base32lower(SHA-256(ed25519_pk)[0..16])`.
    pub fn host_id(&self) -> String {
        host_id_from_pk(&self.ed25519_pk())
    }

    pub fn ed25519_pk(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    /// X25519 public key (`hostNoisePk` before b64u).
    pub fn noise_pk(&self) -> [u8; 32] {
        self.noise_public
    }

    /// X25519 private key, for [`crate::NoiseResponder`].
    pub fn noise_private_key(&self) -> &[u8; 32] {
        &self.noise_private
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.signing
    }

    /// Relay login proof (`auth.sig`) for the relay at `origin` (already
    /// normalized, see [`crate::normalize_origin`]) and the 32-byte
    /// challenge nonce.
    pub fn sign_pop(&self, origin: &str, nonce: &[u8]) -> [u8; 64] {
        self.signing.sign(&pop_message(origin, nonce)).to_bytes()
    }

    /// SRN registration proof (`sig` of `POST /relay/hosts`).
    pub fn sign_register(&self, srn: u64, ts: i64) -> [u8; 64] {
        self.signing
            .sign(&register_message(srn, &self.host_id(), ts))
            .to_bytes()
    }

    /// `noiseSig` of msg2: binds the Noise static key `host_noise_pk` (this
    /// identity's [`Self::noise_pk`]) to the Ed25519 key `hostId` is derived
    /// from.
    pub fn sign_noise_binding(&self, host_noise_pk: &[u8; 32]) -> [u8; 64] {
        self.signing
            .sign(&noise_binding_message(host_noise_pk))
            .to_bytes()
    }
}

/// `UTF8("codeg-relay/1\n" + origin + "\n") || nonce`.
pub fn pop_message(origin: &str, nonce: &[u8]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(POP_CONTEXT.len() + origin.len() + 1 + nonce.len());
    msg.extend_from_slice(POP_CONTEXT.as_bytes());
    msg.extend_from_slice(origin.as_bytes());
    msg.push(b'\n');
    msg.extend_from_slice(nonce);
    msg
}

/// `UTF8("codeg-relay/register\n" + srn + "\n" + host_id + "\n" + ts)`.
pub fn register_message(srn: u64, host_id: &str, ts: i64) -> Vec<u8> {
    format!("{REGISTER_CONTEXT}{srn}\n{host_id}\n{ts}").into_bytes()
}

/// `UTF8("codeg-relay/noise\n") || host_noise_pk`.
pub fn noise_binding_message(host_noise_pk: &[u8; 32]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(NOISE_BINDING_CONTEXT.len() + host_noise_pk.len());
    msg.extend_from_slice(NOISE_BINDING_CONTEXT.as_bytes());
    msg.extend_from_slice(host_noise_pk);
    msg
}

/// Checks msg2's `noiseSig`: `host_pk` signed `host_noise_pk`. The caller
/// still checks `host_id_from_pk(host_pk)` against the expected `hostId`.
pub fn verify_noise_binding(host_pk: &[u8; 32], host_noise_pk: &[u8; 32], sig: &[u8; 64]) -> bool {
    verify_ed25519(host_pk, &noise_binding_message(host_noise_pk), sig)
}

/// Checks a relay login proof (strict Ed25519: no small-order keys or `R`,
/// canonical `S`).
pub fn verify_pop(pk: &[u8; 32], origin: &str, nonce: &[u8], sig: &[u8]) -> bool {
    verify_ed25519(pk, &pop_message(origin, nonce), sig)
}

/// Checks an SRN registration proof.
pub fn verify_register(pk: &[u8; 32], srn: u64, host_id: &str, ts: i64, sig: &[u8]) -> bool {
    verify_ed25519(pk, &register_message(srn, host_id, ts), sig)
}

pub(crate) fn verify_ed25519(pk: &[u8; 32], msg: &[u8], sig: &[u8]) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(pk) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(sig) else {
        return false;
    };
    key.verify_strict(msg, &sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed() -> HostIdentity {
        HostIdentity::from_parts([1u8; 32], [2u8; 32]).unwrap()
    }

    #[test]
    fn secret_round_trip() {
        let id = HostIdentity::generate().unwrap();
        let bytes = id.to_secret_bytes();
        assert_eq!(bytes[0], IDENTITY_SECRET_VERSION);
        let back = HostIdentity::from_secret_bytes(&bytes).unwrap();
        assert_eq!(back.host_id(), id.host_id());
        assert_eq!(back.noise_pk(), id.noise_pk());
        assert_eq!(back.noise_private_key(), id.noise_private_key());
        assert_eq!(back.ed25519_pk(), id.ed25519_pk());

        assert_eq!(
            HostIdentity::from_secret_bytes(&bytes[..64]).unwrap_err(),
            IdentityError::Length(64)
        );
        let mut wrong = bytes;
        wrong[0] = 2;
        assert_eq!(
            HostIdentity::from_secret_bytes(&wrong).unwrap_err(),
            IdentityError::Version(2)
        );
    }

    #[test]
    fn noise_public_key_matches_snow() {
        let id = fixed();
        let other = HostIdentity::from_parts([1u8; 32], [3u8; 32]).unwrap();
        assert_ne!(id.noise_pk(), other.noise_pk());
        assert_eq!(id.noise_pk(), x25519_public_key(&[2u8; 32]).unwrap());
    }

    #[test]
    fn pop_sign_and_verify() {
        let id = fixed();
        let nonce = [9u8; 32];
        let origin = "https://relay.example.com";
        let sig = id.sign_pop(origin, &nonce);
        let pk = id.ed25519_pk();
        assert!(verify_pop(&pk, origin, &nonce, &sig));
        assert!(!verify_pop(&pk, "https://other.example.com", &nonce, &sig));
        assert!(!verify_pop(&pk, origin, &[8u8; 32], &sig));
        assert!(!verify_pop(&pk, origin, &nonce, &sig[..63]));
        let mut bad = sig;
        bad[0] ^= 1;
        assert!(!verify_pop(&pk, origin, &nonce, &bad));
        // The small-order identity point is not a valid key under strict checks.
        let mut identity_point = [0u8; 32];
        identity_point[0] = 1;
        assert!(!verify_pop(&identity_point, origin, &nonce, &sig));
    }

    #[test]
    fn pop_message_layout() {
        let msg = pop_message("https://r.example", &[0xab, 0xcd]);
        let mut expected = b"codeg-relay/1\nhttps://r.example\n".to_vec();
        expected.extend_from_slice(&[0xab, 0xcd]);
        assert_eq!(msg, expected);
    }

    #[test]
    fn register_sign_and_verify() {
        let id = fixed();
        let host_id = id.host_id();
        assert_eq!(
            register_message(1234, &host_id, 1_700_000_000),
            format!("codeg-relay/register\n1234\n{host_id}\n1700000000").into_bytes()
        );
        let sig = id.sign_register(1234, 1_700_000_000);
        let pk = id.ed25519_pk();
        assert!(verify_register(&pk, 1234, &host_id, 1_700_000_000, &sig));
        assert!(!verify_register(&pk, 1235, &host_id, 1_700_000_000, &sig));
        assert!(!verify_register(&pk, 1234, &host_id, 1_700_000_001, &sig));
    }

    #[test]
    fn noise_binding_sign_and_verify() {
        let id = fixed();
        let noise_pk = id.noise_pk();
        let mut expected = b"codeg-relay/noise\n".to_vec();
        expected.extend_from_slice(&noise_pk);
        assert_eq!(noise_binding_message(&noise_pk), expected);

        let sig = id.sign_noise_binding(&noise_pk);
        let pk = id.ed25519_pk();
        assert!(verify_noise_binding(&pk, &noise_pk, &sig));
        // Another Noise key, another identity, a tampered signature.
        let other = HostIdentity::from_parts([4u8; 32], [5u8; 32]).unwrap();
        assert!(!verify_noise_binding(&pk, &other.noise_pk(), &sig));
        assert!(!verify_noise_binding(&other.ed25519_pk(), &noise_pk, &sig));
        let mut bad = sig;
        bad[63] ^= 1;
        assert!(!verify_noise_binding(&pk, &noise_pk, &bad));
        // Not interchangeable with a login proof over the same bytes.
        assert!(!verify_pop(&pk, "", &noise_pk, &sig));
    }

    #[test]
    fn debug_hides_keys() {
        let id = fixed();
        let text = format!("{id:?}");
        assert!(text.contains(&id.host_id()));
        assert!(!text.contains("signing"));
    }
}
