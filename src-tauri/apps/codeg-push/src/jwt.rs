//! Signed JWTs for the two upstreams: ES256 provider tokens for APNs (the
//! `.p8` key) and RS256 assertions for Google's OAuth token endpoint (the
//! FCM service account), both PKCS#8 keys signed with ring.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, RsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING, RSA_PKCS1_SHA256,
};
use serde::Serialize;

use crate::b64::b64u_encode;

/// Why a key was refused or a signature could not be made.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("not a PEM \"PRIVATE KEY\" (PKCS#8)")]
    Pem,
    #[error("not a P-256 PKCS#8 key: {0}")]
    Ecdsa(String),
    #[error("not an RSA PKCS#8 key of 2048 bits or more: {0}")]
    Rsa(String),
    #[error("signing failed")]
    Sign,
}

/// The DER inside a PEM `PRIVATE KEY` block (what Apple's `.p8` files and
/// Google's service-account `private_key` hold).
pub(crate) fn pem_pkcs8(pem: &str) -> Result<Vec<u8>, KeyError> {
    const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
    const END: &str = "-----END PRIVATE KEY-----";
    let start = pem.find(BEGIN).ok_or(KeyError::Pem)? + BEGIN.len();
    let end = pem[start..].find(END).ok_or(KeyError::Pem)? + start;
    let body: String = pem[start..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    STANDARD.decode(body).map_err(|_| KeyError::Pem)
}

fn encode_part<T: Serialize>(value: &T) -> String {
    // Plain structs of strings and numbers always serialize.
    b64u_encode(&serde_json::to_vec(value).unwrap_or_default())
}

/// `header.claims`, the signing input.
fn signing_input<H: Serialize, C: Serialize>(header: &H, claims: &C) -> String {
    format!("{}.{}", encode_part(header), encode_part(claims))
}

/// An ES256 signer (APNs provider tokens). `Debug` shows no key material.
pub struct Es256Key {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl fmt::Debug for Es256Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Es256Key")
    }
}

impl Es256Key {
    pub fn from_pkcs8(der: &[u8]) -> Result<Es256Key, KeyError> {
        let rng = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &rng)
            .map_err(|error| KeyError::Ecdsa(error.to_string()))?;
        Ok(Es256Key { pair, rng })
    }

    pub fn from_pem(pem: &str) -> Result<Es256Key, KeyError> {
        Es256Key::from_pkcs8(&pem_pkcs8(pem)?)
    }

    /// A compact JWS: `header.claims.signature`, the signature in JOSE's
    /// fixed `r ‖ s` form.
    pub fn sign<H: Serialize, C: Serialize>(
        &self,
        header: &H,
        claims: &C,
    ) -> Result<String, KeyError> {
        let input = signing_input(header, claims);
        let signature = self
            .pair
            .sign(&self.rng, input.as_bytes())
            .map_err(|_| KeyError::Sign)?;
        Ok(format!("{input}.{}", b64u_encode(signature.as_ref())))
    }

    #[cfg(test)]
    pub fn public_key(&self) -> Vec<u8> {
        use ring::signature::KeyPair as _;
        self.pair.public_key().as_ref().to_vec()
    }
}

/// An RS256 signer (the FCM service account). `Debug` shows no key
/// material.
pub struct Rs256Key {
    pair: RsaKeyPair,
    rng: SystemRandom,
}

impl fmt::Debug for Rs256Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Rs256Key")
    }
}

impl Rs256Key {
    pub fn from_pem(pem: &str) -> Result<Rs256Key, KeyError> {
        let pair = RsaKeyPair::from_pkcs8(&pem_pkcs8(pem)?)
            .map_err(|error| KeyError::Rsa(error.to_string()))?;
        Ok(Rs256Key {
            pair,
            rng: SystemRandom::new(),
        })
    }

    pub fn sign<H: Serialize, C: Serialize>(
        &self,
        header: &H,
        claims: &C,
    ) -> Result<String, KeyError> {
        let input = signing_input(header, claims);
        let mut signature = vec![0u8; self.pair.public().modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &self.rng,
                input.as_bytes(),
                &mut signature,
            )
            .map_err(|_| KeyError::Sign)?;
        Ok(format!("{input}.{}", b64u_encode(&signature)))
    }

    #[cfg(test)]
    pub fn public_key(&self) -> Vec<u8> {
        self.pair.public().as_ref().to_vec()
    }
}

/// Test helpers shared by the unit tests: split and verify a compact JWS.
#[cfg(test)]
pub(crate) mod verify {
    use ring::signature::{UnparsedPublicKey, VerificationAlgorithm};

    use crate::b64::b64u_decode;

    /// `(header, claims)` of a token whose signature verifies.
    pub fn verify(
        token: &str,
        algorithm: &'static dyn VerificationAlgorithm,
        public_key: &[u8],
    ) -> Option<(serde_json::Value, serde_json::Value)> {
        let (input, signature) = token.rsplit_once('.')?;
        let signature = b64u_decode(signature)?;
        UnparsedPublicKey::new(algorithm, public_key)
            .verify(input.as_bytes(), &signature)
            .ok()?;
        let (header, claims) = input.split_once('.')?;
        Some((
            serde_json::from_slice(&b64u_decode(header)?).ok()?,
            serde_json::from_slice(&b64u_decode(claims)?).ok()?,
        ))
    }
}

/// A fresh P-256 key in the form of Apple's `.p8` files: for tests (here
/// and in the computer's end-to-end tests), never for a real deployment.
pub fn generate_p8() -> String {
    let rng = SystemRandom::new();
    let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .expect("generating a P-256 key");
    pem("PRIVATE KEY", der.as_ref())
}

fn pem(label: &str, der: &[u8]) -> String {
    let body = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

#[cfg(test)]
mod tests {
    use ring::signature::{ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256};
    use serde_json::json;

    use super::verify::verify;
    use super::*;

    use crate::test_keys::TEST_RSA_PEM;

    #[test]
    fn es256_tokens_verify_with_the_public_key() {
        let key = Es256Key::from_pem(&generate_p8()).unwrap();
        let token = key
            .sign(
                &json!({"alg": "ES256", "kid": "KEY123"}),
                &json!({"iss": "TEAM", "iat": 1}),
            )
            .unwrap();
        let (header, claims) = verify(&token, &ECDSA_P256_SHA256_FIXED, &key.public_key()).unwrap();
        assert_eq!(header["kid"], "KEY123");
        assert_eq!(claims["iss"], "TEAM");
        // JOSE's fixed-size signature: 64 bytes.
        let signature = token.rsplit('.').next().unwrap();
        assert_eq!(crate::b64::b64u_decode(signature).unwrap().len(), 64);
        // Another key's public half does not verify it.
        let other = Es256Key::from_pem(&generate_p8()).unwrap();
        assert!(verify(&token, &ECDSA_P256_SHA256_FIXED, &other.public_key()).is_none());
    }

    #[test]
    fn rs256_tokens_verify_with_the_public_key() {
        let key = Rs256Key::from_pem(TEST_RSA_PEM).unwrap();
        let token = key
            .sign(
                &json!({"alg": "RS256", "typ": "JWT"}),
                &json!({"iss": "sa@x"}),
            )
            .unwrap();
        let (header, claims) =
            verify(&token, &RSA_PKCS1_2048_8192_SHA256, &key.public_key()).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(claims["iss"], "sa@x");
        let mut tampered = token.clone();
        tampered.insert(5, 'x');
        assert!(verify(&tampered, &RSA_PKCS1_2048_8192_SHA256, &key.public_key()).is_none());
    }

    #[test]
    fn keys_of_the_wrong_kind_are_refused() {
        assert!(matches!(Es256Key::from_pem("nope"), Err(KeyError::Pem)));
        assert!(matches!(
            Es256Key::from_pem(TEST_RSA_PEM),
            Err(KeyError::Ecdsa(_))
        ));
        assert!(matches!(
            Rs256Key::from_pem(&generate_p8()),
            Err(KeyError::Rsa(_))
        ));
        assert!(matches!(
            pem_pkcs8("-----BEGIN PRIVATE KEY-----\n!!\n-----END PRIVATE KEY-----"),
            Err(KeyError::Pem)
        ));
    }

    #[test]
    fn pem_with_crlf_and_escaped_newlines_parses() {
        // Service-account JSON carries the key with `\n`; serde turns them
        // into newlines. Windows editors add `\r`.
        let pem = generate_p8().replace('\n', "\r\n");
        assert!(Es256Key::from_pem(&pem).is_ok());
    }
}
