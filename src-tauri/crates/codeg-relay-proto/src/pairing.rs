//! Pairing material: the pairing secret `S` and what derives from it, the
//! pairing link, the SAS code, device token hashes and relay access keys.

use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::codec::{
    b64u_decode, b64u_decode_array, b64u_encode, ct_eq, hkdf32, is_valid_host_id, normalize_origin,
    sha256, OriginError,
};
use crate::consts::{
    ACCESS_KEY_PREFIX, HKDF_INFO_GATE, HKDF_INFO_PSK, HKDF_INFO_SAS, KEY_LINK_FRAGMENT,
    PAIR_LINK_FRAGMENT, PROTOCOL_VERSION,
};

/// Links and keys are small; anything bigger is not ours.
const MAX_LINK_LEN: usize = 16 * 1024;
/// Largest `exp` a link may carry: JavaScript's `Number.MAX_SAFE_INTEGER`,
/// so the Shell reads every accepted value exactly.
const MAX_LINK_EXP: i64 = (1 << 53) - 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error("not a pairing link")]
    NotPairingLink,
    #[error("pairing link payload is not valid base64url")]
    Encoding,
    #[error("pairing link payload is not valid: {0}")]
    Payload(String),
    #[error("unsupported pairing link version {0}")]
    Version(u32),
    #[error("not a relay access link")]
    NotKeyLink,
    #[error("invalid relay access key")]
    AccessKey,
    #[error(transparent)]
    Origin(#[from] OriginError),
}

/// The 32-byte pairing secret `S`. The gate goes to relays (hashed), the
/// PSK into the Noise handshake; a relay that learns the gate still cannot
/// complete the handshake. Wiped when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingSecret([u8; 32]);

impl Drop for PairingSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for PairingSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairingSecret(..)")
    }
}

impl PairingSecret {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        PairingSecret(bytes)
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        PairingSecret(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// `HKDF(S, "codeg-relay/gate", 32)`, presented by the Device to the relay.
    pub fn gate(&self) -> [u8; 32] {
        hkdf32(&self.0, HKDF_INFO_GATE)
    }

    /// `SHA-256(gate)`, armed on relays.
    pub fn gate_hash(&self) -> [u8; 32] {
        sha256(&self.gate())
    }

    /// b64u of [`Self::gate_hash`], as sent in `pair.arm`.
    pub fn gate_hash_b64u(&self) -> String {
        b64u_encode(self.gate_hash())
    }

    /// `HKDF(S, "codeg-relay/psk", 32)`.
    pub fn psk(&self) -> [u8; 32] {
        hkdf32(&self.0, HKDF_INFO_PSK)
    }
}

/// Relay side of the pairing gate: whether the gate a Device presented
/// (b64u) matches the armed `gateHash` (b64u), in constant time.
pub fn gate_matches(gate_b64u: &str, armed_gate_hash_b64u: &str) -> bool {
    let (Ok(gate), Ok(armed)) = (
        b64u_decode_array::<32>(gate_b64u),
        b64u_decode_array::<32>(armed_gate_hash_b64u),
    ) else {
        return false;
    };
    ct_eq(&sha256(&gate), &armed)
}

/// `format("%06u", u32be(HKDF(handshakeHash, "codeg-relay/sas", 4)) mod 1000000)`.
pub fn sas_code(handshake_hash: &[u8]) -> String {
    let okm = hkdf32(handshake_hash, HKDF_INFO_SAS);
    let value = u32::from_be_bytes([okm[0], okm[1], okm[2], okm[3]]) % 1_000_000;
    format!("{value:06}")
}

/// `b64u(SHA-256(T))` of a device token `T`.
pub fn token_hash(token: &[u8]) -> String {
    b64u_encode(sha256(token))
}

/// Relay side of a device resume: whether `token_b64u` (the device's `T`)
/// hashes to the synced `token_hash_b64u`, in constant time.
pub fn token_matches(token_b64u: &str, token_hash_b64u: &str) -> bool {
    let (Ok(token), Ok(expected)) = (
        b64u_decode(token_b64u),
        b64u_decode_array::<32>(token_hash_b64u),
    ) else {
        return false;
    };
    ct_eq(&sha256(&token), &expected)
}

/// `{"id","url"}` entry of a pairing link, `pair.ok` and `relays.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRelay {
    pub id: String,
    /// Normalized relay origin.
    pub url: String,
}

/// The JSON inside `#pair=`. Field order is part of the format (the link
/// is compared byte for byte in the shared vectors).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingLink {
    pub v: u32,
    pub host_id: String,
    /// b64u X25519 public key.
    pub host_noise_pk: String,
    /// b64u pairing secret `S`.
    pub s: String,
    pub relays: Vec<LinkRelay>,
    pub name: String,
    /// Unix seconds.
    pub exp: i64,
}

impl std::fmt::Debug for PairingLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingLink")
            .field("v", &self.v)
            .field("host_id", &self.host_id)
            .field("host_noise_pk", &self.host_noise_pk)
            .field("relays", &self.relays)
            .field("name", &self.name)
            .field("exp", &self.exp)
            .finish_non_exhaustive()
    }
}

impl PairingLink {
    pub fn new(
        host_id: String,
        host_noise_pk: &[u8; 32],
        secret: &PairingSecret,
        relays: Vec<LinkRelay>,
        name: String,
        exp: i64,
    ) -> Self {
        PairingLink {
            v: PROTOCOL_VERSION,
            host_id,
            host_noise_pk: b64u_encode(host_noise_pk),
            s: b64u_encode(secret.as_bytes()),
            relays,
            name,
            exp,
        }
    }

    /// `https://<shell origin>/#pair=<b64u(UTF8(JSON))>`. `shell_origin` is
    /// a normalized origin (no trailing slash).
    pub fn encode(&self, shell_origin: &str) -> String {
        // Serializing a struct of strings, numbers and vectors cannot fail.
        let json = serde_json::to_vec(self).unwrap_or_default();
        format!(
            "{}/#{PAIR_LINK_FRAGMENT}{}",
            shell_origin.trim_end_matches('/'),
            b64u_encode(json)
        )
    }

    /// Parses and validates a pairing link (or just its `#pair=…` fragment).
    pub fn decode(link: &str) -> Result<PairingLink, PairingError> {
        if link.len() > MAX_LINK_LEN {
            return Err(PairingError::NotPairingLink);
        }
        let fragment = link
            .split_once('#')
            .map(|(_, fragment)| fragment)
            .ok_or(PairingError::NotPairingLink)?;
        let payload = fragment
            .strip_prefix(PAIR_LINK_FRAGMENT)
            .ok_or(PairingError::NotPairingLink)?;
        let json = b64u_decode(payload).map_err(|_| PairingError::Encoding)?;
        let parsed: PairingLink =
            serde_json::from_slice(&json).map_err(|e| PairingError::Payload(e.to_string()))?;
        parsed.validate()?;
        Ok(parsed)
    }

    fn validate(&self) -> Result<(), PairingError> {
        if self.v != PROTOCOL_VERSION {
            return Err(PairingError::Version(self.v));
        }
        if !is_valid_host_id(&self.host_id) {
            return Err(PairingError::Payload("hostId".into()));
        }
        self.host_noise_pk_bytes()?;
        self.secret()?;
        if !(0..=MAX_LINK_EXP).contains(&self.exp) {
            return Err(PairingError::Payload("exp".into()));
        }
        if self.relays.is_empty() {
            return Err(PairingError::Payload("relays".into()));
        }
        for relay in &self.relays {
            if relay.id.is_empty() {
                return Err(PairingError::Payload("relays.id".into()));
            }
            if normalize_origin(&relay.url).as_deref() != Ok(relay.url.as_str()) {
                return Err(PairingError::Payload("relays.url".into()));
            }
        }
        Ok(())
    }

    pub fn host_noise_pk_bytes(&self) -> Result<[u8; 32], PairingError> {
        b64u_decode_array::<32>(&self.host_noise_pk)
            .map_err(|_| PairingError::Payload("hostNoisePk".into()))
    }

    pub fn secret(&self) -> Result<PairingSecret, PairingError> {
        b64u_decode_array::<32>(&self.s)
            .map(PairingSecret::from_bytes)
            .map_err(|_| PairingError::Payload("s".into()))
    }
}

/// A self-hosted relay's access key: `crk_` + b64u(32 random bytes). Relays
/// store [`AccessKey::hash`], the SHA-256 of the whole key string (prefix
/// included).
#[derive(Clone, PartialEq, Eq)]
pub struct AccessKey(String);

impl std::fmt::Debug for AccessKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessKey(..)")
    }
}

impl AccessKey {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        AccessKey(format!("{ACCESS_KEY_PREFIX}{}", b64u_encode(bytes)))
    }

    pub fn parse(text: &str) -> Result<Self, PairingError> {
        let text = text.trim();
        let body = text
            .strip_prefix(ACCESS_KEY_PREFIX)
            .ok_or(PairingError::AccessKey)?;
        b64u_decode_array::<32>(body).map_err(|_| PairingError::AccessKey)?;
        Ok(AccessKey(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `SHA-256(key)` over the UTF-8 key string.
    pub fn hash(&self) -> [u8; 32] {
        sha256(self.0.as_bytes())
    }

    /// Constant-time check of a presented key against a stored hash.
    pub fn matches_hash(&self, stored_hash: &[u8]) -> bool {
        ct_eq(&self.hash(), stored_hash)
    }

    /// `https://<origin>/#key=crk_…`.
    pub fn relay_link(&self, origin: &str) -> String {
        format!(
            "{}/#{KEY_LINK_FRAGMENT}{}",
            origin.trim_end_matches('/'),
            self.0
        )
    }

    /// Splits a relay access link into its normalized origin and key.
    pub fn parse_relay_link(link: &str) -> Result<(String, AccessKey), PairingError> {
        let link = link.trim();
        if link.len() > MAX_LINK_LEN {
            return Err(PairingError::NotKeyLink);
        }
        let (base, fragment) = link.split_once('#').ok_or(PairingError::NotKeyLink)?;
        let key = fragment
            .strip_prefix(KEY_LINK_FRAGMENT)
            .ok_or(PairingError::NotKeyLink)?;
        let origin = normalize_origin(base)?;
        Ok((origin, AccessKey::parse(key)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_derivations_are_distinct_and_stable() {
        let secret = PairingSecret::from_bytes([5u8; 32]);
        assert_ne!(secret.gate(), secret.psk());
        assert_eq!(secret.gate(), PairingSecret::from_bytes([5u8; 32]).gate());
        assert_eq!(secret.gate_hash(), sha256(&secret.gate()));
        assert_eq!(secret.gate_hash_b64u(), b64u_encode(secret.gate_hash()));
        assert_ne!(PairingSecret::generate(), PairingSecret::generate());
        assert_eq!(format!("{secret:?}"), "PairingSecret(..)");
    }

    #[test]
    fn gate_check() {
        let secret = PairingSecret::generate();
        let gate = b64u_encode(secret.gate());
        let armed = secret.gate_hash_b64u();
        assert!(gate_matches(&gate, &armed));
        assert!(!gate_matches(&b64u_encode(secret.psk()), &armed));
        assert!(!gate_matches("not base64!", &armed));
        assert!(!gate_matches(&gate, ""));
    }

    #[test]
    fn sas_is_six_digits() {
        for seed in 0u8..20 {
            let code = sas_code(&[seed; 32]);
            assert_eq!(code.len(), 6);
            assert!(code.bytes().all(|b| b.is_ascii_digit()));
        }
        assert_ne!(sas_code(&[1u8; 32]), sas_code(&[2u8; 32]));
    }

    #[test]
    fn token_hashes() {
        let token = [7u8; 32];
        let hash = token_hash(&token);
        assert_eq!(hash, b64u_encode(sha256(&token)));
        assert!(token_matches(&b64u_encode(token), &hash));
        assert!(!token_matches(&b64u_encode([8u8; 32]), &hash));
        assert!(!token_matches("A===", &hash));
    }

    fn sample_link() -> PairingLink {
        let host_pk = [3u8; 32];
        PairingLink::new(
            crate::codec::host_id_from_pk(&[4u8; 32]),
            &host_pk,
            &PairingSecret::from_bytes([6u8; 32]),
            vec![LinkRelay {
                id: "srn-1".into(),
                url: "https://relay.codeg.app".into(),
            }],
            "Mac \"studio\" 💻".into(),
            1_800_000_000,
        )
    }

    #[test]
    fn link_round_trip_and_field_order() {
        let link = sample_link();
        let text = link.encode("https://relay.codeg.app");
        assert!(text.starts_with("https://relay.codeg.app/#pair="));
        let decoded = PairingLink::decode(&text).unwrap();
        assert_eq!(decoded, link);
        assert_eq!(
            decoded.secret().unwrap(),
            PairingSecret::from_bytes([6u8; 32])
        );
        assert_eq!(decoded.host_noise_pk_bytes().unwrap(), [3u8; 32]);
        // Only the fragment matters, and a trailing slash on the origin is dropped.
        let fragment = &text[text.find('#').unwrap()..];
        assert_eq!(PairingLink::decode(fragment).unwrap(), link);
        assert_eq!(link.encode("https://relay.codeg.app/"), text);

        let payload = text.split_once("#pair=").unwrap().1;
        let json = String::from_utf8(b64u_decode(payload).unwrap()).unwrap();
        let order = [
            "\"v\"",
            "\"hostId\"",
            "\"hostNoisePk\"",
            "\"s\"",
            "\"relays\"",
            "\"name\"",
            "\"exp\"",
        ];
        let positions: Vec<usize> = order.iter().map(|key| json.find(key).unwrap()).collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{json}");
        assert!(!format!("{link:?}").contains(&link.s));
    }

    #[test]
    fn bad_links_rejected() {
        assert_eq!(
            PairingLink::decode("https://r.example/"),
            Err(PairingError::NotPairingLink)
        );
        assert_eq!(
            PairingLink::decode("https://r.example/#key=crk_x"),
            Err(PairingError::NotPairingLink)
        );
        assert_eq!(
            PairingLink::decode("https://r.example/#pair=@@"),
            Err(PairingError::Encoding)
        );
        let encode = |value: serde_json::Value| {
            format!("https://r.example/#pair={}", b64u_encode(value.to_string()))
        };
        let good = serde_json::to_value(sample_link()).unwrap();

        let mut wrong_version = good.clone();
        wrong_version["v"] = 2.into();
        assert_eq!(
            PairingLink::decode(&encode(wrong_version)),
            Err(PairingError::Version(2))
        );
        for (field, value) in [
            ("hostId", serde_json::Value::from("short")),
            ("hostNoisePk", serde_json::Value::from("AAAA")),
            ("s", serde_json::Value::from("AAAA")),
            ("relays", serde_json::json!([])),
            (
                "relays",
                serde_json::json!([{"id":"a","url":"https://R.example/"}]),
            ),
            (
                "relays",
                serde_json::json!([{"id":"","url":"https://r.example"}]),
            ),
            ("exp", serde_json::Value::from("soon")),
            ("exp", serde_json::Value::from(-1)),
            ("exp", serde_json::Value::from(9_007_199_254_740_992_i64)),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert!(
                matches!(
                    PairingLink::decode(&encode(bad)),
                    Err(PairingError::Payload(_))
                ),
                "{field}"
            );
        }
        // The largest `exp` JavaScript reads exactly is still accepted.
        let mut latest = good;
        latest["exp"] = 9_007_199_254_740_991_i64.into();
        assert!(PairingLink::decode(&encode(latest)).is_ok());
    }

    #[test]
    fn access_keys() {
        let key = AccessKey::generate();
        assert!(key.as_str().starts_with("crk_"));
        assert_eq!(key.as_str().len(), 4 + 43);
        assert_eq!(AccessKey::parse(key.as_str()).unwrap(), key);
        assert_eq!(key.hash(), sha256(key.as_str().as_bytes()));
        assert!(key.matches_hash(&key.hash()));
        assert!(!key.matches_hash(&AccessKey::generate().hash()));
        assert_eq!(format!("{key:?}"), "AccessKey(..)");

        assert_eq!(AccessKey::parse("crk_short"), Err(PairingError::AccessKey));
        assert_eq!(
            AccessKey::parse(&key.as_str()[4..]),
            Err(PairingError::AccessKey)
        );

        let link = key.relay_link("https://relay.example.com");
        assert_eq!(
            link,
            format!("https://relay.example.com/#key={}", key.as_str())
        );
        let (origin, parsed) = AccessKey::parse_relay_link(&link).unwrap();
        assert_eq!(origin, "https://relay.example.com");
        assert_eq!(parsed, key);

        let (origin, _) = AccessKey::parse_relay_link(&format!(
            "WSS://Relay.Example.com:443#key={}",
            key.as_str()
        ))
        .unwrap();
        assert_eq!(origin, "https://relay.example.com");
        assert_eq!(
            AccessKey::parse_relay_link("https://relay.example.com/"),
            Err(PairingError::NotKeyLink)
        );
        assert_eq!(
            AccessKey::parse_relay_link(&format!(
                "https://relay.example.com/x#key={}",
                key.as_str()
            )),
            Err(PairingError::Origin(OriginError::Path))
        );
    }
}
