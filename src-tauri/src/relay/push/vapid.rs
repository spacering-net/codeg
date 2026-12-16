//! This Host's VAPID key (RFC 8292): the P-256 key a browser binds a push
//! subscription to (`applicationServerKey`), and with which every push
//! request proves it comes from this Host.

use codeg_relay_proto::b64u_encode;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::json;

/// How long a push request's token is valid. RFC 8292 allows at most a day;
/// some push services refuse more than that.
pub const VAPID_TOKEN_SECS: i64 = 12 * 3600;

/// The VAPID key pair.
pub struct VapidKey {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl VapidKey {
    /// A new key and its PKCS#8 document, which is what gets stored.
    pub fn generate() -> Result<(Self, Vec<u8>), String> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| "could not make a push key".to_string())?;
        let key = Self::from_pkcs8(pkcs8.as_ref())?;
        Ok((key, pkcs8.as_ref().to_vec()))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, String> {
        let rng = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8, &rng)
            .map_err(|error| format!("the stored push key cannot be used: {error}"))?;
        Ok(Self { pair, rng })
    }

    /// The uncompressed public key (65 bytes).
    pub fn public_key(&self) -> &[u8] {
        self.pair.public_key().as_ref()
    }

    /// [`Self::public_key`] in base64url, as `applicationServerKey` and the
    /// `k` of the `Authorization` header take it.
    pub fn public_key_b64u(&self) -> String {
        b64u_encode(self.public_key())
    }

    /// The signed JWT of RFC 8292 §2: `aud` the push service's origin,
    /// `exp` a Unix time, `sub` a contact URI (this Host's page origin).
    pub fn token(&self, aud: &str, exp: i64, sub: &str) -> Result<String, String> {
        let header = b64u_encode(json!({"typ": "JWT", "alg": "ES256"}).to_string());
        let claims = b64u_encode(json!({"aud": aud, "exp": exp, "sub": sub}).to_string());
        let signing_input = format!("{header}.{claims}");
        let signature = self
            .pair
            .sign(&self.rng, signing_input.as_bytes())
            .map_err(|_| "could not sign the push token".to_string())?;
        Ok(format!(
            "{signing_input}.{}",
            b64u_encode(signature.as_ref())
        ))
    }

    /// The `Authorization` header value: `vapid t=<jwt>, k=<public key>`.
    pub fn authorization(&self, aud: &str, exp: i64, sub: &str) -> Result<String, String> {
        Ok(format!(
            "vapid t={}, k={}",
            self.token(aud, exp, sub)?,
            self.public_key_b64u()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_relay_proto::b64u_decode;
    use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};

    #[test]
    fn the_token_verifies_with_the_public_key() {
        let (key, pkcs8) = VapidKey::generate().unwrap();
        assert_eq!(key.public_key().len(), 65);
        assert_eq!(key.public_key()[0], 0x04);

        let token = key
            .token(
                "https://fcm.googleapis.com",
                1_800_000_000,
                "https://h.example",
            )
            .unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: serde_json::Value =
            serde_json::from_slice(&b64u_decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header, json!({"typ": "JWT", "alg": "ES256"}));
        let claims: serde_json::Value =
            serde_json::from_slice(&b64u_decode(parts[1]).unwrap()).unwrap();
        assert_eq!(
            claims,
            json!({"aud": "https://fcm.googleapis.com", "exp": 1_800_000_000i64,
                   "sub": "https://h.example"})
        );
        let signature = b64u_decode(parts[2]).unwrap();
        assert_eq!(signature.len(), 64);
        let signing_input = format!("{}.{}", parts[0], parts[1]);

        // The same key read back from storage verifies it too.
        let reread = VapidKey::from_pkcs8(&pkcs8).unwrap();
        assert_eq!(reread.public_key(), key.public_key());
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, reread.public_key())
            .verify(signing_input.as_bytes(), &signature)
            .expect("the token verifies");
        // Not over anything else.
        assert!(
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key.public_key())
                .verify(b"other", &signature)
                .is_err()
        );
    }

    #[test]
    fn the_authorization_header_carries_token_and_key() {
        let (key, _) = VapidKey::generate().unwrap();
        let value = key
            .authorization("https://web.push.apple.com", 1, "https://h.example")
            .unwrap();
        let rest = value.strip_prefix("vapid t=").unwrap();
        let (token, k) = rest.split_once(", k=").unwrap();
        assert_eq!(token.split('.').count(), 3);
        assert_eq!(k, key.public_key_b64u());
    }
}
