//! Web Push message encryption (RFC 8291, `aes128gcm` of RFC 8188).
//!
//! Every message gets a fresh P-256 key and salt. The browser's subscription
//! key (`p256dh`) and its `auth` secret go into the key derivation, so only
//! that browser can read the message; the push service carries ciphertext.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes128Gcm, Key, KeyInit, Nonce};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};

/// Length of an uncompressed P-256 point (`0x04 || x || y`).
pub const P256_POINT_LEN: usize = 65;
/// Length of the subscription's `auth` secret.
pub const AUTH_SECRET_LEN: usize = 16;
const SALT_LEN: usize = 16;
/// The record size announced in the header. A push message is one record,
/// far below it.
const RECORD_SIZE: u32 = 4096;
/// AES-GCM tag plus the padding delimiter.
const RECORD_OVERHEAD: usize = 16 + 1;
/// A shorter message is padded to this many bytes (RFC 8188 §2: zeros after
/// the delimiter), so the push service cannot tell one kind of message or
/// title from another by its length. The size of the longest payload
/// (`PAYLOAD_MAX_BYTES`); the body stays far below the 4 KB some push
/// services take at most.
pub const PADDED_LEN: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EceError {
    /// The browser's key is not a valid P-256 point.
    BadPublicKey,
    /// The message does not fit in one record.
    TooLarge,
    /// No randomness, or a primitive refused its input.
    Crypto,
}

impl std::fmt::Display for EceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPublicKey => f.write_str("the subscription key is not a valid P-256 key"),
            Self::TooLarge => f.write_str("the push message is too large"),
            Self::Crypto => f.write_str("the push message could not be encrypted"),
        }
    }
}

/// Encrypts `plaintext` for the subscription `(ua_public, auth_secret)`,
/// padded to [`PADDED_LEN`]: the request body to post, header included.
pub fn encrypt(
    ua_public: &[u8; P256_POINT_LEN],
    auth_secret: &[u8; AUTH_SECRET_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, EceError> {
    let rng = SystemRandom::new();
    let mut salt = [0u8; SALT_LEN];
    rng.fill(&mut salt).map_err(|_| EceError::Crypto)?;
    let ephemeral =
        EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(|_| EceError::Crypto)?;
    encrypt_with(
        ephemeral,
        salt,
        ua_public,
        auth_secret,
        plaintext,
        PADDED_LEN,
    )
}

/// [`encrypt`] with the sender's key, salt and padded length given (the
/// RFC's example fixes the first two and pads nothing).
pub(crate) fn encrypt_with(
    ephemeral: EphemeralPrivateKey,
    salt: [u8; SALT_LEN],
    ua_public: &[u8; P256_POINT_LEN],
    auth_secret: &[u8; AUTH_SECRET_LEN],
    plaintext: &[u8],
    padded_len: usize,
) -> Result<Vec<u8>, EceError> {
    // RFC 8291 §4: the record size must be greater than the sealed record.
    if plaintext.len().max(padded_len) + RECORD_OVERHEAD >= RECORD_SIZE as usize {
        return Err(EceError::TooLarge);
    }
    let as_public = ephemeral
        .compute_public_key()
        .map_err(|_| EceError::Crypto)?;
    let as_public: [u8; P256_POINT_LEN] = as_public
        .as_ref()
        .try_into()
        .map_err(|_| EceError::Crypto)?;
    let ecdh_secret = agreement::agree_ephemeral(
        ephemeral,
        &UnparsedPublicKey::new(&ECDH_P256, ua_public),
        |secret| secret.to_vec(),
    )
    .map_err(|_| EceError::BadPublicKey)?;
    let (cek, nonce) =
        derive_cek_and_nonce(&ecdh_secret, auth_secret, ua_public, &as_public, &salt)?;
    let mut body = header(&salt, &as_public);
    body.extend_from_slice(&seal_record(&cek, &nonce, plaintext, padded_len)?);
    Ok(body)
}

/// Whether `point` is an uncompressed point on P-256: an agreement with it
/// succeeds only then.
pub fn is_valid_p256_point(point: &[u8]) -> bool {
    if point.len() != P256_POINT_LEN || point[0] != 0x04 {
        return false;
    }
    let Ok(probe) = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()) else {
        return false;
    };
    agreement::agree_ephemeral(probe, &UnparsedPublicKey::new(&ECDH_P256, point), |_| ()).is_ok()
}

/// The RFC 8291 §3.3–3.4 key schedule: the content encryption key and the
/// nonce of the (only) record.
pub(crate) fn derive_cek_and_nonce(
    ecdh_secret: &[u8],
    auth_secret: &[u8; AUTH_SECRET_LEN],
    ua_public: &[u8; P256_POINT_LEN],
    as_public: &[u8; P256_POINT_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<([u8; 16], [u8; 12]), EceError> {
    // IKM = HKDF(auth_secret, ecdh_secret, "WebPush: info" || 0x00 || ua_public || as_public, 32)
    let mut ikm = [0u8; 32];
    hkdf_expand(
        auth_secret,
        ecdh_secret,
        &[b"WebPush: info\0", ua_public, as_public],
        &mut ikm,
    )?;
    let mut cek = [0u8; 16];
    hkdf_expand(salt, &ikm, &[b"Content-Encoding: aes128gcm\0"], &mut cek)?;
    let mut nonce = [0u8; 12];
    hkdf_expand(salt, &ikm, &[b"Content-Encoding: nonce\0"], &mut nonce)?;
    Ok((cek, nonce))
}

/// `salt || rs || idlen || keyid` (RFC 8188 §2.1), the key id being the
/// sender's public key.
fn header(salt: &[u8; SALT_LEN], as_public: &[u8; P256_POINT_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SALT_LEN + 4 + 1 + P256_POINT_LEN);
    out.extend_from_slice(salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(P256_POINT_LEN as u8);
    out.extend_from_slice(as_public);
    out
}

/// The last (and only) record: the plaintext, the delimiter 0x02, then as
/// many zeros as the plaintext is short of `padded_len`, sealed.
fn seal_record(
    cek: &[u8; 16],
    nonce: &[u8; 12],
    plaintext: &[u8],
    padded_len: usize,
) -> Result<Vec<u8>, EceError> {
    let padding = padded_len.saturating_sub(plaintext.len());
    let mut record = Vec::with_capacity(plaintext.len() + 1 + padding);
    record.extend_from_slice(plaintext);
    record.push(0x02);
    record.resize(record.len() + padding, 0x00);
    Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(cek))
        .encrypt(Nonce::from_slice(nonce), record.as_slice())
        .map_err(|_| EceError::Crypto)
}

/// An output length for `ring::hkdf`.
struct OkmLen(usize);

impl hkdf::KeyType for OkmLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// HKDF-SHA-256 extract with `salt`, then expand with `info` into `out`.
fn hkdf_expand(salt: &[u8], ikm: &[u8], info: &[&[u8]], out: &mut [u8]) -> Result<(), EceError> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm);
    prk.expand(info, OkmLen(out.len()))
        .and_then(|okm| okm.fill(out))
        .map_err(|_| EceError::Crypto)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_relay_proto::{b64u_decode, b64u_encode};

    // RFC 8291 Section 5 and Appendix A.
    const PLAINTEXT: &str = "V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24";
    const AS_PUBLIC: &str =
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const AS_PRIVATE: &str = "yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw";
    const UA_PUBLIC: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const AUTH_SECRET: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const ECDH_SECRET: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
    const CEK: &str = "oIhVW04MRdy2XN9CiKLxTg";
    const NONCE: &str = "4h_95klXJ5E_qnoN";
    const HEADER: &str = concat!(
        "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
        "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
    );
    const CIPHERTEXT: &str = concat!(
        "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEs",
        "bI_0LpXMuGvnzQ",
    );
    const BODY: &str = concat!(
        "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
        "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT",
        "pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN",
    );

    fn bytes(text: &str) -> Vec<u8> {
        b64u_decode(text).unwrap()
    }

    fn array<const N: usize>(text: &str) -> [u8; N] {
        bytes(text).try_into().unwrap()
    }

    #[test]
    fn the_key_schedule_matches_rfc_8291() {
        let (cek, nonce) = derive_cek_and_nonce(
            &bytes(ECDH_SECRET),
            &array(AUTH_SECRET),
            &array(UA_PUBLIC),
            &array(AS_PUBLIC),
            &array(SALT),
        )
        .unwrap();
        assert_eq!(b64u_encode(cek), CEK);
        assert_eq!(b64u_encode(nonce), NONCE);
        assert_eq!(b64u_encode(header(&array(SALT), &array(AS_PUBLIC))), HEADER);
        let sealed = seal_record(&cek, &nonce, &bytes(PLAINTEXT), 0).unwrap();
        assert_eq!(b64u_encode(sealed), CIPHERTEXT);
    }

    /// The whole message, the ECDH included, from the RFC's sender key.
    #[test]
    #[allow(deprecated)]
    fn the_message_matches_rfc_8291() {
        let as_private = bytes(AS_PRIVATE);
        let fixed = ring::test::rand::FixedSliceRandom { bytes: &as_private };
        let ephemeral = EphemeralPrivateKey::generate(&ECDH_P256, &fixed).unwrap();
        assert_eq!(
            b64u_encode(ephemeral.compute_public_key().unwrap().as_ref()),
            AS_PUBLIC
        );
        let body = encrypt_with(
            ephemeral,
            array(SALT),
            &array(UA_PUBLIC),
            &array(AUTH_SECRET),
            &bytes(PLAINTEXT),
            0,
        )
        .unwrap();
        assert_eq!(b64u_encode(body), BODY);
    }

    /// The record of RFC 8188 §2: the plaintext, 0x02, then zeros.
    #[test]
    fn short_messages_are_padded_to_one_length() {
        let (cek, nonce) = (array::<16>(CEK), array::<12>(NONCE));
        let open = |sealed: Vec<u8>| {
            Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(&cek))
                .decrypt(Nonce::from_slice(&nonce), sealed.as_slice())
                .unwrap()
        };
        let record = open(seal_record(&cek, &nonce, b"{}", PADDED_LEN).unwrap());
        assert_eq!(record.len(), PADDED_LEN + 1);
        assert_eq!(&record[..3], b"{}\x02");
        assert!(record[3..].iter().all(|byte| *byte == 0));

        let full = vec![b'a'; PADDED_LEN];
        let record = open(seal_record(&cek, &nonce, &full, PADDED_LEN).unwrap());
        assert_eq!(record.len(), PADDED_LEN + 1);
        assert_eq!(record[PADDED_LEN], 0x02);

        // A longer one is not cut, only delimited.
        let long = vec![b'a'; PADDED_LEN + 5];
        let record = open(seal_record(&cek, &nonce, &long, PADDED_LEN).unwrap());
        assert_eq!(record.len(), PADDED_LEN + 6);
        assert_eq!(record[PADDED_LEN + 5], 0x02);

        // Every message of the notifier is as long as any other.
        let short = encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), b"{}").unwrap();
        let longer = encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), &full).unwrap();
        assert_eq!(short.len(), longer.len());
        assert!(short.len() < 4096);
    }

    #[test]
    fn a_fresh_message_has_a_fresh_salt_and_key() {
        let a = encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), b"{}").unwrap();
        let b = encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), b"{}").unwrap();
        assert_eq!(a.len(), 86 + PADDED_LEN + RECORD_OVERHEAD);
        assert_ne!(a[..16], b[..16]);
        assert_ne!(a[21..86], b[21..86]);
    }

    #[test]
    fn points_off_the_curve_are_refused() {
        assert!(is_valid_p256_point(&bytes(UA_PUBLIC)));
        let mut off = bytes(UA_PUBLIC);
        off[64] ^= 1;
        assert!(!is_valid_p256_point(&off));
        let mut compressed_tag = bytes(UA_PUBLIC);
        compressed_tag[0] = 0x02;
        assert!(!is_valid_p256_point(&compressed_tag));
        assert!(!is_valid_p256_point(&bytes(UA_PUBLIC)[..33]));
        assert!(!is_valid_p256_point(&[0u8; 65]));
        let mut off = array::<65>(UA_PUBLIC);
        off[1] ^= 1;
        assert_eq!(
            encrypt(&off, &array(AUTH_SECRET), b"x"),
            Err(EceError::BadPublicKey)
        );
    }

    #[test]
    fn a_message_over_one_record_is_refused() {
        let big = vec![b'a'; RECORD_SIZE as usize];
        assert_eq!(
            encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), &big),
            Err(EceError::TooLarge)
        );
        // The record size must exceed the sealed record, not just equal it.
        let exact = vec![b'a'; RECORD_SIZE as usize - RECORD_OVERHEAD];
        assert_eq!(
            encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), &exact),
            Err(EceError::TooLarge)
        );
        let fits = vec![b'a'; RECORD_SIZE as usize - RECORD_OVERHEAD - 1];
        assert!(encrypt(&array(UA_PUBLIC), &array(AUTH_SECRET), &fits).is_ok());
    }
}
