//! Handles: a phone's push token sealed under the gateway's own key, so the
//! gateway keeps no database (design §3.1, §3.2).
//!
//! ```text
//! handle = "h1." + base64url_nopad( kid[1] ‖ nonce[24] ‖ XChaCha20-Poly1305(K[kid], nonce, aad, pt) )
//! aad    = "codeg-push/handle/1" ‖ kid
//! pt     = target[1] ‖ issued_at[4, u32 BE seconds] ‖ token_len[2, u16 BE] ‖ token
//! ```
//!
//! Every node holds the same `handle-keys.json`: a handle registered on one
//! node may be sent through another. Rotation adds a key and makes it
//! `current`; older keys keep opening handles until they are removed.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::b64::{b64u_decode, b64u_encode};

/// What every handle starts with.
pub const HANDLE_PREFIX: &str = "h1.";
/// Longest handle accepted. A sealed 512-byte token is 750
/// characters; the computers store up to 1024 bytes.
pub const HANDLE_MAX_LEN: usize = 1024;

const AAD_PREFIX: &[u8] = b"codeg-push/handle/1";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// `target ‖ issued_at ‖ token_len`.
const PT_HEADER_LEN: usize = 1 + 4 + 2;

/// APNs device tokens, raw bytes (Apple does not promise a fixed length).
pub const APNS_TOKEN_MIN: usize = 8;
pub const APNS_TOKEN_MAX: usize = 128;
/// FCM Firebase Installation IDs, UTF-8, treated as opaque.
pub const FCM_TOKEN_MIN: usize = 1;
pub const FCM_TOKEN_MAX: usize = 512;

/// Where a handle's notifications go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    ApnsProduction,
    ApnsSandbox,
    Fcm,
}

impl Target {
    fn to_byte(self) -> u8 {
        match self {
            Target::ApnsProduction => 1,
            Target::ApnsSandbox => 2,
            Target::Fcm => 3,
        }
    }

    fn from_byte(byte: u8) -> Option<Target> {
        match byte {
            1 => Some(Target::ApnsProduction),
            2 => Some(Target::ApnsSandbox),
            3 => Some(Target::Fcm),
            _ => None,
        }
    }

    /// The `platform` label of metrics and logs.
    pub fn platform(self) -> &'static str {
        match self {
            Target::ApnsProduction | Target::ApnsSandbox => "apns",
            Target::Fcm => "fcm",
        }
    }

    /// Whether `token` is a token this target can have.
    pub fn accepts(self, token: &[u8]) -> bool {
        match self {
            Target::ApnsProduction | Target::ApnsSandbox => {
                (APNS_TOKEN_MIN..=APNS_TOKEN_MAX).contains(&token.len())
            }
            Target::Fcm => {
                (FCM_TOKEN_MIN..=FCM_TOKEN_MAX).contains(&token.len())
                    && std::str::from_utf8(token).is_ok()
            }
        }
    }
}

/// An opened handle. `Debug` leaves the token out: it must never reach a
/// log line.
#[derive(Clone, PartialEq, Eq)]
pub struct Opened {
    pub target: Target,
    pub issued_at: u32,
    pub token: Vec<u8>,
}

impl fmt::Debug for Opened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Opened")
            .field("target", &self.target)
            .field("issued_at", &self.issued_at)
            .finish_non_exhaustive()
    }
}

/// Why a handle did not open. The gateway answers every one of them the same
/// way (410 `handle_invalid`); the variants are for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    #[error("not a handle")]
    Malformed,
    #[error("sealed under a key this gateway does not have")]
    UnknownKey,
    #[error("does not authenticate")]
    Forged,
    #[error("sealed content is not valid")]
    BadContent,
}

/// Why a handle key file was refused.
#[derive(Debug, thiserror::Error)]
pub enum KeyFileError {
    #[error("not valid JSON of the form {{\"current\": 1, \"keys\": {{\"1\": \"<base64 of 32 bytes>\"}}}}: {0}")]
    Json(String),
    #[error("key id {0:?} is not a number from 1 to 255")]
    KeyId(String),
    #[error("key {0} is not the base64 of 32 bytes")]
    Key(u8),
    #[error("\"current\" ({0}) is not one of the keys")]
    Current(u8),
    #[error("every key id from 1 to 255 is taken; remove retired keys first")]
    Full,
}

/// `handle-keys.json` as stored.
#[derive(Serialize, Deserialize)]
struct KeyFile {
    current: u8,
    keys: BTreeMap<String, String>,
}

/// The gateway's handle keys: the one new handles are sealed with and every
/// key old handles may still be under.
#[derive(Clone)]
pub struct HandleKeys {
    current: u8,
    keys: BTreeMap<u8, [u8; KEY_LEN]>,
}

impl fmt::Debug for HandleKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandleKeys")
            .field("current", &self.current)
            .field("kids", &self.keys.keys().collect::<Vec<_>>())
            .finish()
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    // The system's random source does not fail on any platform the gateway
    // runs on; if it ever does, nothing may be sealed with a weak nonce.
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system random source failed");
    bytes
}

fn aad(kid: u8) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_PREFIX.len() + 1);
    aad.extend_from_slice(AAD_PREFIX);
    aad.push(kid);
    aad
}

impl HandleKeys {
    /// A key set of one fresh key, id 1.
    pub fn generate() -> HandleKeys {
        HandleKeys {
            current: 1,
            keys: BTreeMap::from([(1, random::<KEY_LEN>())]),
        }
    }

    /// Adds a fresh key under the next free id and makes it current; the
    /// others stay for opening.
    pub fn rotate(&mut self) -> Result<u8, KeyFileError> {
        let next = match self.keys.keys().next_back() {
            None => 1,
            Some(255) => return Err(KeyFileError::Full),
            Some(last) => last + 1,
        };
        self.keys.insert(next, random::<KEY_LEN>());
        self.current = next;
        Ok(next)
    }

    pub fn parse(bytes: &[u8]) -> Result<HandleKeys, KeyFileError> {
        let file: KeyFile =
            serde_json::from_slice(bytes).map_err(|error| KeyFileError::Json(error.to_string()))?;
        let mut keys = BTreeMap::new();
        for (id, encoded) in &file.keys {
            let kid = id
                .parse::<u8>()
                .ok()
                .filter(|kid| *kid != 0 && id == &kid.to_string())
                .ok_or_else(|| KeyFileError::KeyId(id.clone()))?;
            let key: [u8; KEY_LEN] = STANDARD
                .decode(encoded.trim())
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or(KeyFileError::Key(kid))?;
            keys.insert(kid, key);
        }
        if !keys.contains_key(&file.current) {
            return Err(KeyFileError::Current(file.current));
        }
        Ok(HandleKeys {
            current: file.current,
            keys,
        })
    }

    pub fn load(path: &Path) -> Result<HandleKeys, crate::PushError> {
        let bytes = std::fs::read(path).map_err(|source| crate::PushError::Io {
            path: path.to_owned(),
            source,
        })?;
        HandleKeys::parse(&bytes).map_err(|source| crate::PushError::HandleKeys {
            path: path.to_owned(),
            source,
        })
    }

    /// The file's JSON, pretty-printed.
    pub fn to_json(&self) -> String {
        let file = KeyFile {
            current: self.current,
            keys: self
                .keys
                .iter()
                .map(|(kid, key)| (kid.to_string(), STANDARD.encode(key)))
                .collect(),
        };
        let mut json = serde_json::to_string_pretty(&file).unwrap_or_default();
        json.push('\n');
        json
    }

    pub fn current(&self) -> u8 {
        self.current
    }

    pub fn kids(&self) -> impl Iterator<Item = u8> + '_ {
        self.keys.keys().copied()
    }

    /// Seals `token` for `target` under the current key. The caller has
    /// checked the token with [`Target::accepts`].
    pub fn seal(&self, target: Target, token: &[u8], issued_at: u32) -> String {
        let kid = self.current;
        let key = &self.keys[&kid];
        let nonce = random::<NONCE_LEN>();
        let token_len = u16::try_from(token.len()).unwrap_or(u16::MAX);
        let mut pt = Vec::with_capacity(PT_HEADER_LEN + token.len());
        pt.push(target.to_byte());
        pt.extend_from_slice(&issued_at.to_be_bytes());
        pt.extend_from_slice(&token_len.to_be_bytes());
        pt.extend_from_slice(token);
        let cipher = XChaCha20Poly1305::new(&Key::from(*key));
        let aad = aad(kid);
        let sealed = cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &pt,
                    aad: &aad,
                },
            )
            // Only inputs of gigabytes make this fail.
            .expect("sealing a handle failed");
        let mut raw = Vec::with_capacity(1 + NONCE_LEN + sealed.len());
        raw.push(kid);
        raw.extend_from_slice(&nonce);
        raw.extend_from_slice(&sealed);
        format!("{HANDLE_PREFIX}{}", b64u_encode(&raw))
    }

    /// Opens a handle sealed under any of the keys.
    pub fn open(&self, handle: &str) -> Result<Opened, HandleError> {
        if handle.len() > HANDLE_MAX_LEN {
            return Err(HandleError::Malformed);
        }
        let encoded = handle
            .strip_prefix(HANDLE_PREFIX)
            .ok_or(HandleError::Malformed)?;
        let raw = b64u_decode(encoded).ok_or(HandleError::Malformed)?;
        if raw.len() < 1 + NONCE_LEN + TAG_LEN + PT_HEADER_LEN + 1 {
            return Err(HandleError::Malformed);
        }
        let kid = raw[0];
        let key = self.keys.get(&kid).ok_or(HandleError::UnknownKey)?;
        let nonce: [u8; NONCE_LEN] = raw[1..1 + NONCE_LEN]
            .try_into()
            .map_err(|_| HandleError::Malformed)?;
        let cipher = XChaCha20Poly1305::new(&Key::from(*key));
        let aad = aad(kid);
        let pt = cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &raw[1 + NONCE_LEN..],
                    aad: &aad,
                },
            )
            .map_err(|_| HandleError::Forged)?;
        parse_plaintext(&pt)
    }
}

fn parse_plaintext(pt: &[u8]) -> Result<Opened, HandleError> {
    if pt.len() < PT_HEADER_LEN {
        return Err(HandleError::BadContent);
    }
    let target = Target::from_byte(pt[0]).ok_or(HandleError::BadContent)?;
    let issued_at = u32::from_be_bytes([pt[1], pt[2], pt[3], pt[4]]);
    let token_len = usize::from(u16::from_be_bytes([pt[5], pt[6]]));
    let token = &pt[PT_HEADER_LEN..];
    if token.len() != token_len || !target.accepts(token) {
        return Err(HandleError::BadContent);
    }
    Ok(Opened {
        target,
        issued_at,
        token: token.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const APNS_TOKEN: [u8; 32] = [0xab; 32];

    #[test]
    fn seal_and_open_round_trip_every_target() {
        let keys = HandleKeys::generate();
        for (target, token) in [
            (Target::ApnsProduction, APNS_TOKEN.to_vec()),
            (Target::ApnsSandbox, vec![1u8; 8]),
            (Target::Fcm, b"fid-example".to_vec()),
            (Target::Fcm, vec![b'f'; FCM_TOKEN_MAX]),
        ] {
            let handle = keys.seal(target, &token, 1_766_000_000);
            assert!(handle.starts_with("h1."), "{handle}");
            assert!(handle.len() <= HANDLE_MAX_LEN, "{}", handle.len());
            let opened = keys.open(&handle).unwrap();
            assert_eq!(opened.target, target);
            assert_eq!(opened.issued_at, 1_766_000_000);
            assert_eq!(opened.token, token);
        }
    }

    #[test]
    fn handle_layout_matches_the_design() {
        let keys = HandleKeys::generate();
        let handle = keys.seal(Target::ApnsProduction, &APNS_TOKEN, 7);
        let raw = b64u_decode(&handle[3..]).unwrap();
        assert_eq!(raw[0], 1, "kid first");
        // kid + nonce + (7 header bytes + token) + tag
        assert_eq!(raw.len(), 1 + 24 + 7 + APNS_TOKEN.len() + 16);
        // No padding, URL-safe alphabet.
        assert!(!handle.contains('=') && !handle.contains('+') && !handle.contains('/'));
        // The longest token: 3 + base64(1 + 24 + 7 + 512 + 16) = 750
        // characters, well within what computers store.
        let long = keys.seal(Target::Fcm, &[b'x'; 512], 7);
        assert_eq!(long.len(), 750);
    }

    #[test]
    fn sealing_twice_gives_different_handles() {
        let keys = HandleKeys::generate();
        let a = keys.seal(Target::Fcm, b"same", 1);
        let b = keys.seal(Target::Fcm, b"same", 1);
        assert_ne!(a, b);
    }

    #[test]
    fn tampering_is_detected() {
        let keys = HandleKeys::generate();
        let handle = keys.seal(Target::ApnsProduction, &APNS_TOKEN, 1);
        let mut raw = b64u_decode(&handle[3..]).unwrap();
        for index in [1, 25, raw.len() - 1] {
            raw[index] ^= 0x01;
            let forged = format!("h1.{}", b64u_encode(&raw));
            assert_eq!(keys.open(&forged), Err(HandleError::Forged), "byte {index}");
            raw[index] ^= 0x01;
        }
        // The kid is bound through the AAD: moving the same ciphertext under
        // another existing key id does not open.
        let mut rotated = keys.clone();
        rotated.rotate().unwrap();
        raw[0] = 2;
        let moved = format!("h1.{}", b64u_encode(&raw));
        assert_eq!(rotated.open(&moved), Err(HandleError::Forged));
    }

    #[test]
    fn malformed_handles_are_refused() {
        let keys = HandleKeys::generate();
        let good = keys.seal(Target::Fcm, b"fid", 1);
        for bad in [
            "",
            "h1.",
            "h2.AAAA",
            "h1.!!!!",
            &good[..20],
            &format!("h1.{}", "A".repeat(HANDLE_MAX_LEN)),
        ] {
            assert_eq!(keys.open(bad), Err(HandleError::Malformed), "{bad:?}");
        }
        assert_eq!(keys.open(&good[3..]), Err(HandleError::Malformed));
    }

    #[test]
    fn unknown_kid_is_refused() {
        let a = HandleKeys::generate();
        let mut b = HandleKeys::generate();
        b.rotate().unwrap();
        let handle = b.seal(Target::Fcm, b"fid", 1);
        assert_eq!(a.open(&handle), Err(HandleError::UnknownKey));
        // Same kid, other key material: does not authenticate.
        let other = HandleKeys::generate();
        let handle = other.seal(Target::Fcm, b"fid", 1);
        assert_eq!(a.open(&handle), Err(HandleError::Forged));
    }

    #[test]
    fn rotation_keeps_old_handles_until_the_key_is_removed() {
        let mut keys = HandleKeys::generate();
        let old = keys.seal(Target::ApnsSandbox, &APNS_TOKEN, 1);
        assert_eq!(keys.rotate().unwrap(), 2);
        assert_eq!(keys.current(), 2);
        let new = keys.seal(Target::ApnsSandbox, &APNS_TOKEN, 1);
        assert_eq!(b64u_decode(&new[3..]).unwrap()[0], 2);
        assert!(keys.open(&old).is_ok());
        assert!(keys.open(&new).is_ok());

        // Through the file, as every node loads it.
        let reloaded = HandleKeys::parse(keys.to_json().as_bytes()).unwrap();
        assert!(reloaded.open(&old).is_ok());
        assert_eq!(reloaded.current(), 2);

        // The operator deletes kid 1 after 60 days.
        let mut file: serde_json::Value = serde_json::from_str(&keys.to_json()).unwrap();
        file["keys"].as_object_mut().unwrap().remove("1");
        let retired = HandleKeys::parse(file.to_string().as_bytes()).unwrap();
        assert_eq!(retired.open(&old), Err(HandleError::UnknownKey));
        assert!(retired.open(&new).is_ok());
    }

    #[test]
    fn rotation_stops_at_255() {
        let mut keys = HandleKeys::generate();
        for _ in 2..=255 {
            keys.rotate().unwrap();
        }
        assert_eq!(keys.current(), 255);
        assert!(matches!(keys.rotate(), Err(KeyFileError::Full)));
    }

    #[test]
    fn key_file_is_checked() {
        let key = STANDARD.encode([7u8; 32]);
        let ok = format!(r#"{{"current": 2, "keys": {{"1": "{key}", "2": "{key}"}}}}"#);
        let keys = HandleKeys::parse(ok.as_bytes()).unwrap();
        assert_eq!(keys.kids().collect::<Vec<_>>(), vec![1, 2]);

        let short = STANDARD.encode([7u8; 31]);
        for (bad, expect) in [
            ("not json".to_owned(), "Json"),
            (
                format!(r#"{{"current": 1, "keys": {{"0": "{key}"}}}}"#),
                "KeyId",
            ),
            (
                format!(r#"{{"current": 1, "keys": {{"256": "{key}"}}}}"#),
                "KeyId",
            ),
            (
                format!(r#"{{"current": 1, "keys": {{"01": "{key}"}}}}"#),
                "KeyId",
            ),
            (
                format!(r#"{{"current": 1, "keys": {{"1": "{short}"}}}}"#),
                "Key(",
            ),
            (
                format!(r#"{{"current": 3, "keys": {{"1": "{key}"}}}}"#),
                "Current",
            ),
            (r#"{"current": 1, "keys": {}}"#.to_owned(), "Current"),
        ] {
            let error = HandleKeys::parse(bad.as_bytes()).unwrap_err();
            assert!(format!("{error:?}").starts_with(expect), "{bad}: {error:?}");
        }
    }

    #[test]
    fn debug_output_carries_no_secrets() {
        let keys = HandleKeys::generate();
        let text = format!("{keys:?}");
        assert!(!text.contains(&STANDARD.encode(keys.keys[&1])));
        let opened = Opened {
            target: Target::Fcm,
            issued_at: 1,
            token: b"secret-fid".to_vec(),
        };
        assert!(!format!("{opened:?}").contains("secret-fid"));
    }

    #[test]
    fn targets_check_token_lengths() {
        assert!(Target::ApnsProduction.accepts(&[0; 8]));
        assert!(Target::ApnsProduction.accepts(&[0; 128]));
        assert!(!Target::ApnsProduction.accepts(&[0; 7]));
        assert!(!Target::ApnsSandbox.accepts(&[0; 129]));
        assert!(Target::Fcm.accepts(b"x"));
        assert!(!Target::Fcm.accepts(b""));
        assert!(!Target::Fcm.accepts(&[b'x'; 513]));
        assert!(!Target::Fcm.accepts(&[0xff, 0xfe]));
    }
}
