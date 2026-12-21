//! Every computer's push subscription key: a P-256 key pair and a 16-byte
//! `auth` secret of that computer's own (RFC 8291), so one computer cannot
//! make a notification that reads as another's, and the phone tells which
//! computer a push is from by the key that opens it.
//!
//! All of them are kept in one secret, [`KEYS_SECRET`], as the JSON of a
//! [`KeyRing`]. It is the one item the phone's own decryption reads: the
//! iOS Notification Service Extension (through the keychain access group
//! the app and the extension share) and Android's messaging service (in
//! the app's process, from the same sealed store). Its format is theirs as
//! much as this module's: `{"v":1,"hosts":{"<computer id>":{"name","d","p",
//! "auth"}}}`, every value base64url without padding.

use std::collections::BTreeMap;

use codeg_relay_proto::{b64u_decode, b64u_encode};
use serde::{Deserialize, Serialize};

use crate::secrets::{SecretError, SecretStore};

/// The secret holding every computer's key ([`KeyRing`]).
pub const KEYS_SECRET: &str = "push.keys";
/// The ring's format, for the native readers.
const RING_VERSION: u8 = 1;

/// One computer's subscription key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKey {
    /// The computer's name: the title of its notifications.
    pub name: String,
    /// The private scalar (32 bytes).
    pub d: String,
    /// The public point, uncompressed (65 bytes): the subscription's
    /// `p256dh`.
    pub p: String,
    /// The subscription's `auth` secret (16 bytes).
    pub auth: String,
}

impl std::fmt::Debug for HostKey {
    // The private half and the auth secret open the computer's pushes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKey")
            .field("name", &self.name)
            .field("p", &self.p)
            .finish_non_exhaustive()
    }
}

impl HostKey {
    /// A fresh key for the computer named `name`.
    pub fn generate(name: &str) -> Self {
        let secret = loop {
            // A random 32-byte string is a valid scalar but for a chance of
            // about 2^-32 (at or above the group order, or zero).
            if let Ok(secret) = p256::SecretKey::from_slice(&rand::random::<[u8; 32]>()) {
                break secret;
            }
        };
        let public = secret.public_key().to_sec1_bytes();
        Self {
            name: name.to_string(),
            d: b64u_encode(&secret.to_bytes()[..]),
            p: b64u_encode(&public),
            auth: b64u_encode(rand::random::<[u8; 16]>()),
        }
    }

    /// Whether the key is whole: a scalar whose public point is `p`, and an
    /// auth secret of the right length. A damaged one is made again.
    pub fn is_valid(&self) -> bool {
        let Some(secret) = b64u_decode(&self.d)
            .ok()
            .filter(|d| d.len() == 32)
            .and_then(|d| p256::SecretKey::from_slice(&d).ok())
        else {
            return false;
        };
        let public_matches = b64u_decode(&self.p)
            .is_ok_and(|p| p.as_slice() == &*secret.public_key().to_sec1_bytes());
        public_matches && b64u_decode(&self.auth).is_ok_and(|auth| auth.len() == 16)
    }

    /// Which key the computer was given ([`super::fingerprint`] of the
    /// public half and the auth secret).
    pub fn fingerprint(&self) -> String {
        super::fingerprint(&format!("{}.{}", self.p, self.auth))
    }
}

/// Every computer's key, by the computer's id (`HostRecord::id`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRing {
    #[serde(default = "ring_version")]
    pub v: u8,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostKey>,
}

fn ring_version() -> u8 {
    RING_VERSION
}

impl KeyRing {
    /// The ring in `secrets`; an empty one when there is none. A ring that
    /// cannot be read is started afresh: its computers get new keys and are
    /// subscribed again, which is all a lost ring costs.
    pub fn load(secrets: &dyn SecretStore) -> Result<Self, SecretError> {
        let Some(json) = secrets.get(KEYS_SECRET)? else {
            return Ok(Self::empty());
        };
        Ok(serde_json::from_str(&json).unwrap_or_else(|err| {
            tracing::warn!(
                target: "codeg_mobile::push",
                "the push keys are unreadable, starting afresh: {err}"
            );
            Self::empty()
        }))
    }

    pub fn save(&self, secrets: &dyn SecretStore) -> Result<(), SecretError> {
        if self.hosts.is_empty() {
            return secrets.remove(KEYS_SECRET);
        }
        let json = serde_json::to_string(self)
            .map_err(|err| SecretError::Storage(format!("push keys: {err}")))?;
        secrets.set(KEYS_SECRET, &json)
    }

    fn empty() -> Self {
        Self {
            v: RING_VERSION,
            hosts: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aes_gcm::aead::Aead;
    use aes_gcm::{Aes128Gcm, Key, KeyInit, Nonce};

    /// Opens an RFC 8291 `aes128gcm` body with `key`, as the phone's Swift
    /// and Kotlin code does: the plaintext, or None when the key does not
    /// open it.
    pub(crate) fn open(key: &HostKey, body: &[u8]) -> Option<Vec<u8>> {
        let secret = p256::SecretKey::from_slice(&b64u_decode(&key.d).ok()?).ok()?;
        let ua_public = b64u_decode(&key.p).ok()?;
        let auth = b64u_decode(&key.auth).ok()?;
        if body.len() < 21 {
            return None;
        }
        let (salt, rest) = body.split_at(16);
        let idlen = rest[4] as usize;
        let rest = &rest[5..];
        if idlen != 65 || rest.len() < idlen + 17 {
            return None;
        }
        let (as_public, sealed) = rest.split_at(idlen);
        let sender = p256::PublicKey::from_sec1_bytes(as_public).ok()?;
        let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), sender.as_affine());
        let hkdf = |salt: &[u8], ikm: &[u8], info: &[u8], len: usize| {
            let mut out = vec![0u8; len];
            hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), ikm)
                .expand(info, &mut out)
                .map(|()| out)
                .ok()
        };
        let mut info = b"WebPush: info\0".to_vec();
        info.extend_from_slice(&ua_public);
        info.extend_from_slice(as_public);
        let ikm = hkdf(&auth, shared.raw_secret_bytes(), &info, 32)?;
        let cek = hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16)?;
        let nonce = hkdf(salt, &ikm, b"Content-Encoding: nonce\0", 12)?;
        let record = Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(&cek))
            .decrypt(Nonce::from_slice(&nonce), sealed)
            .ok()?;
        // The last record: the plaintext, 0x02, then zeros.
        let end = record.iter().rposition(|byte| *byte != 0)?;
        (record[end] == 0x02).then(|| record[..end].to_vec())
    }

    #[derive(Deserialize)]
    struct Vectors {
        vectors: Vec<Vector>,
    }

    #[derive(Deserialize)]
    struct Vector {
        name: String,
        key: VectorKey,
        body: String,
        plaintext: String,
    }

    #[derive(Deserialize)]
    struct VectorKey {
        d: String,
        p: String,
        auth: String,
    }

    fn vectors() -> Vec<Vector> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../apps/codeg-mobile/push-vectors.json"
        );
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str::<Vectors>(&text).unwrap().vectors
    }

    fn host_key(key: &VectorKey) -> HostKey {
        HostKey {
            name: "Mac".into(),
            d: key.d.clone(),
            p: key.p.clone(),
            auth: key.auth.clone(),
        }
    }

    #[test]
    fn a_new_key_is_whole_and_its_own() {
        let a = HostKey::generate("Mac");
        let b = HostKey::generate("Mac");
        assert!(a.is_valid() && b.is_valid());
        assert_eq!(b64u_decode(&a.d).unwrap().len(), 32);
        let public = b64u_decode(&a.p).unwrap();
        assert_eq!(public.len(), 65);
        assert_eq!(public[0], 0x04);
        assert_eq!(b64u_decode(&a.auth).unwrap().len(), 16);
        assert_ne!(a.d, b.d);
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert!(!format!("{a:?}").contains(&a.d));
        assert!(!format!("{a:?}").contains(&a.auth));
    }

    #[test]
    fn a_damaged_key_is_not_whole() {
        let key = HostKey::generate("Mac");
        let other = HostKey::generate("Mac");
        let mismatched = HostKey {
            p: other.p.clone(),
            ..key.clone()
        };
        let short_auth = HostKey {
            auth: b64u_encode([0u8; 8]),
            ..key.clone()
        };
        let garbage = HostKey {
            d: "not base64!".into(),
            ..key
        };
        for bad in [mismatched, short_auth, garbage] {
            assert!(!bad.is_valid());
        }
    }

    #[test]
    fn the_ring_is_kept_in_one_secret_and_removed_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = crate::secrets::FileSecretStore::new(dir.path().join("s.json"));
        assert_eq!(KeyRing::load(&secrets).unwrap(), KeyRing::empty());
        let mut ring = KeyRing::load(&secrets).unwrap();
        ring.hosts.insert("h1".into(), HostKey::generate("Mac"));
        ring.save(&secrets).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&secrets.get(KEYS_SECRET).unwrap().unwrap()).unwrap();
        assert_eq!(json["v"], 1);
        assert_eq!(json["hosts"]["h1"]["name"], "Mac");
        for field in ["d", "p", "auth"] {
            assert!(json["hosts"]["h1"][field].is_string(), "{field}");
        }
        assert_eq!(KeyRing::load(&secrets).unwrap(), ring);
        ring.hosts.clear();
        ring.save(&secrets).unwrap();
        assert_eq!(secrets.get(KEYS_SECRET).unwrap(), None);
        secrets.set(KEYS_SECRET, "{broken").unwrap();
        assert_eq!(KeyRing::load(&secrets).unwrap(), KeyRing::empty());
    }

    /// The vectors the Swift and Kotlin tests open too.
    #[test]
    fn opens_every_cross_language_vector_with_its_own_key_only() {
        let vectors = vectors();
        assert!(vectors.len() >= 4);
        assert!(vectors.iter().any(|v| v.name.starts_with("rfc8291")));
        for (i, vector) in vectors.iter().enumerate() {
            let key = host_key(&vector.key);
            assert!(key.is_valid(), "{}", vector.name);
            let body = b64u_decode(&vector.body).unwrap();
            let opened = open(&key, &body).unwrap_or_else(|| panic!("{}", vector.name));
            assert_eq!(
                String::from_utf8(opened).unwrap(),
                vector.plaintext,
                "{}",
                vector.name
            );
            let other = host_key(&vectors[(i + 1) % vectors.len()].key);
            assert!(open(&other, &body).is_none(), "{}", vector.name);
        }
    }
}
