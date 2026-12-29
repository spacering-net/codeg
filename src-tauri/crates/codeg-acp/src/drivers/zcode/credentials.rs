//! zcode driver: `credentials`. ZCode's own store of sign-ins, which Codeg only
//! reads.
//!
//! `<home>/v2/credentials.json` has a text for each name, sealed (AES-256-GCM)
//! one by one:
//!
//! - `enc:v1:` under a secret from the environment, or one made of what the
//!   computer is called;
//! - `enc:v2:env:` under a secret from the environment or a file;
//! - `enc:v2:os:` under a key in the system's keyring, which only Codeg's app
//!   gets at: its server has none ([`keyring_store`]);
//! - without a prefix it is as it reads.
//!
//! One that can't be opened is told from one that isn't there, so that the user
//! hears what to do about it. Nothing is written back: a token that is made of
//! these stays in memory.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use sha2::{Digest, Sha256};

use crate::keyring_store;

const SECRET_VAR: &str = "ZCODE_CREDENTIAL_SECRET";
const SECRET_FILE_VAR: &str = "ZCODE_CREDENTIAL_SECRET_FILE";

/// What the key is under in the system's keyring; its account is the sha256 of
/// the store's path.
const KEYRING_SERVICE: &str = "ZCode Credential Encryption";

/// What the secret in a file may be long.
const SECRET_BYTES: std::ops::RangeInclusive<usize> = 32..=4096;

type Key = [u8; 32];

/// The sha256 of `text`, as hex.
pub(super) fn fingerprint(text: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// Where a store is, and what opens it.
pub(super) struct Store {
    file: PathBuf,
    /// Those of [`SECRET_VAR`] and [`SECRET_FILE_VAR`].
    secret: Option<String>,
    secret_file: Option<PathBuf>,
    /// What is made of the computer.
    fallback: String,
    /// What the system's keyring gave, by the fingerprint of the key that was
    /// wanted: asking may put a question to the user, so it is done once. An
    /// error may be the user's no, and counts until [`Self::ask_again`].
    asked: Mutex<HashMap<String, Result<Option<Key>, ()>>>,
    ask: fn(&str, &str) -> Result<Option<String>, String>,
}

/// It may hold a key.
impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

/// What the store has under a name.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Entry {
    Open(String),
    /// There is one, and nothing here opens it.
    Sealed,
    Missing,
}

impl Store {
    /// The store of the ZCode home `home`, for a process whose environment has
    /// `var` and whose user's home is `user_home`.
    pub(super) fn new(
        home: &Path,
        user_home: &Path,
        var: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let named = |name: &str| var(name).filter(|value| !value.trim().is_empty());
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        };
        let user = user_name().unwrap_or_else(|| "unknown".to_owned());
        Self {
            file: home.join("v2").join("credentials.json"),
            secret: named(SECRET_VAR),
            secret_file: named(SECRET_FILE_VAR).map(PathBuf::from),
            fallback: format!(
                "zcode-credential-fallback:{platform}:{}:{user}",
                user_home.display()
            ),
            asked: Mutex::default(),
            ask: keyring_store::get_secret_in,
        }
    }

    /// What is in it now.
    pub(super) fn read(&self) -> Credentials<'_> {
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        let entries: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&text).unwrap_or_default();
        let texts = entries.into_iter().filter_map(|(name, value)| match value {
            serde_json::Value::String(text) => Some((name, text)),
            _ => None,
        });
        Credentials {
            store: self,
            entries: texts.collect(),
        }
    }

    /// `value` as it was before it was sealed.
    pub(super) fn open(&self, value: &str) -> Option<String> {
        let Some(sealed) = value.strip_prefix("enc:") else {
            return Some(value.to_owned());
        };
        if let Some(sealed) = sealed.strip_prefix("v1:") {
            let given = self.secret.as_deref().map(str::trim);
            let mut secrets = given.into_iter().chain([self.fallback.as_str()]);
            return secrets.find_map(|secret| unseal(&Sha256::digest(secret).into(), sealed));
        }
        if let Some(sealed) = sealed.strip_prefix("v2:os:") {
            let (wanted, sealed) = sealed.split_once(':')?;
            return unseal(&self.system_key(wanted)?, sealed);
        }
        let (_, sealed) = sealed.strip_prefix("v2:env:")?.split_once(':')?;
        unseal(&self.given_key()?, sealed)
    }

    /// Put a question to the user again that got no key.
    pub(super) fn ask_again(&self) {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        asked.retain(|_, answer| answer.is_ok());
    }

    /// The key with the fingerprint `wanted`, when the system has it.
    fn system_key(&self, wanted: &str) -> Option<Key> {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = asked.get(wanted) {
            return known.unwrap_or_default();
        }
        let account = fingerprint(self.file.to_string_lossy().as_bytes());
        let answer = (self.ask)(KEYRING_SERVICE, &account).map_err(|error| {
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::credentials",
                "[zcode] the key of ZCode's sign-ins can't be read: {error}"
            );
        });
        let key = answer.map(|text| {
            // Windows keeps a text as UTF-16.
            let text = text?.replace('\0', "");
            let key = URL_SAFE_NO_PAD.decode(text.trim()).ok()?;
            let key: Key = key.try_into().ok()?;
            fingerprint(key).starts_with(wanted).then_some(key)
        });
        asked.insert(wanted.to_owned(), key);
        key.unwrap_or_default()
    }

    /// The key made of the secret somebody has set.
    fn given_key(&self) -> Option<Key> {
        if let Some(secret) = &self.secret {
            return Some(Sha256::digest(secret).into());
        }
        let beside = || self.file.with_file_name("credential-secret");
        let file = self.secret_file.clone().unwrap_or_else(beside);
        let secret = std::fs::read(file).ok()?;
        SECRET_BYTES
            .contains(&secret.len())
            .then(|| Sha256::digest(&secret).into())
    }
}

/// Open `<nonce>.<tag>.<text>`, each as base64url.
fn unseal(key: &Key, sealed: &str) -> Option<String> {
    let mut parts = sealed.split('.').map(|part| URL_SAFE_NO_PAD.decode(part));
    let nonce = parts.next()?.ok()?;
    let tag = parts.next()?.ok()?;
    let mut text = parts.next()?.ok()?;
    text.extend(tag);
    let nonce = Nonce::try_assume_unique_for_key(&nonce).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let text = key.open_in_place(nonce, Aad::empty(), &mut text).ok()?;
    String::from_utf8(text.to_vec()).ok()
}

/// The store as it was read.
pub(super) struct Credentials<'a> {
    store: &'a Store,
    entries: BTreeMap<String, String>,
}

impl Credentials<'_> {
    pub(super) fn get(&self, name: &str) -> Entry {
        let Some(value) = self.entries.get(name) else {
            return Entry::Missing;
        };
        match self.store.open(value) {
            Some(value) => match value.trim() {
                "" => Entry::Missing,
                value => Entry::Open(value.to_owned()),
            },
            None => Entry::Sealed,
        }
    }

    /// The text under `name`, when it can be read.
    pub(super) fn text(&self, name: &str) -> Option<String> {
        match self.get(name) {
            Entry::Open(text) => Some(text),
            Entry::Sealed | Entry::Missing => None,
        }
    }

    /// The names there are.
    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

/// Who the system says runs Codeg, as Node reads it.
#[cfg(unix)]
fn user_name() -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `entry`, `buffer` and `found` outlive the call and are as long as
    // it is told; `pw_name` points into `buffer`, which nothing touches before the
    // name is copied out of it.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let failed = libc::getpwuid_r(
            libc::geteuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        if failed != 0 || found.is_null() || entry.pw_name.is_null() {
            return None;
        }
        let name = std::ffi::CStr::from_ptr(entry.pw_name);
        Some(name.to_string_lossy().into_owned())
    }
}

#[cfg(not(unix))]
fn user_name() -> Option<String> {
    std::env::var("USERNAME").ok()
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;

    use super::*;

    /// `text` sealed with `key`, as ZCode writes it.
    pub(in crate::drivers::zcode) fn seal(key: &Key, text: &str) -> String {
        let nonce = [7_u8; 12];
        let mut sealed = text.as_bytes().to_vec();
        let sealing = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap());
        let tag = sealing
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::empty(),
                &mut sealed,
            )
            .unwrap();
        let part = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
        format!("{}.{}.{}", part(&nonce), part(tag.as_ref()), part(&sealed))
    }

    fn store(home: &Path, vars: &[(&str, &str)]) -> Store {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        std::fs::create_dir_all(home.join("v2")).unwrap();
        let mut store = Store::new(home, Path::new("/home/me"), |name| vars.get(name).cloned());
        store.ask = |_, _| Err("a test has no keyring".to_owned());
        store
    }

    #[test]
    fn a_value_is_opened_by_whatever_it_was_sealed_with() {
        let home = tempfile::tempdir().unwrap();
        let plain = store(home.path(), &[]);
        assert_eq!(plain.open("as it is").as_deref(), Some("as it is"));
        let by_computer = seal(&Sha256::digest(&plain.fallback).into(), "one");
        assert_eq!(plain.open(&format!("enc:v1:{by_computer}")).as_deref(), Some("one"));

        // Set later than the value was sealed: both are tried.
        let given = store(home.path(), &[(SECRET_VAR, "a secret")]);
        assert_eq!(given.open(&format!("enc:v1:{by_computer}")).as_deref(), Some("one"));
        let by_secret = seal(&Sha256::digest("a secret").into(), "two");
        assert_eq!(given.open(&format!("enc:v1:{by_secret}")).as_deref(), Some("two"));
        let by_env = format!("enc:v2:env:0123:{by_secret}");
        assert_eq!(given.open(&by_env).as_deref(), Some("two"));
        assert_eq!(plain.open(&by_env), None);

        let secret = "0123456789012345678901234567890123456789";
        std::fs::write(home.path().join("v2/credential-secret"), secret).unwrap();
        let by_file = seal(&Sha256::digest(secret).into(), "three");
        let by_file = format!("enc:v2:env:0123:{by_file}");
        assert_eq!(plain.open(&by_file).as_deref(), Some("three"));
    }

    #[test]
    fn what_nothing_opens_is_told_from_what_isn_t_there() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path(), &[]);
        let by_other = seal(&[1; 32], "secret");
        let entries = json!({
            "v1": format!("enc:v1:{by_other}"),
            "os": format!("enc:v2:os:0123:{by_other}"),
            "new": format!("enc:v3:{by_other}"),
            "torn": "enc:v1:AAAA",
            "blank": " ",
            "plain": " a key ",
            "number": 4,
        });
        std::fs::write(&store.file, entries.to_string()).unwrap();
        let read = store.read();
        for name in ["v1", "os", "new", "torn"] {
            assert!(read.get(name) == Entry::Sealed, "{name}");
        }
        for name in ["blank", "number", "none"] {
            assert!(read.get(name) == Entry::Missing, "{name}");
        }
        assert_eq!(read.text("plain").as_deref(), Some("a key"));
    }

    #[test]
    fn the_system_s_key_is_asked_for_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ASKED: AtomicUsize = AtomicUsize::new(0);

        let home = tempfile::tempdir().unwrap();
        let mut store = store(home.path(), &[]);
        store.ask = |service, account| {
            ASKED.fetch_add(1, Ordering::SeqCst);
            assert_eq!(service, "ZCode Credential Encryption");
            assert_eq!(account.len(), 64);
            Ok(Some(URL_SAFE_NO_PAD.encode([9; 32])))
        };
        let print = &fingerprint([9; 32])[..24];
        let value = format!("enc:v2:os:{print}:{}", seal(&[9; 32], "a token"));
        assert_eq!(store.open(&value).as_deref(), Some("a token"));
        assert_eq!(store.open(&value).as_deref(), Some("a token"));
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);

        // One the system no longer has: also asked for only once.
        let older = format!("enc:v2:os:0000:{}", seal(&[3; 32], "a token"));
        assert_eq!(store.open(&older), None);
        assert_eq!(store.open(&older), None);
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_question_that_got_no_key_is_put_again_only_when_told_to() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ASKED: AtomicUsize = AtomicUsize::new(0);

        let home = tempfile::tempdir().unwrap();
        let mut store = store(home.path(), &[]);
        store.ask = |_, _| match ASKED.fetch_add(1, Ordering::SeqCst) {
            0 => Err("the user said no".to_owned()),
            _ => Ok(Some(URL_SAFE_NO_PAD.encode([9; 32]))),
        };
        let print = &fingerprint([9; 32])[..24];
        let value = format!("enc:v2:os:{print}:{}", seal(&[9; 32], "a token"));
        assert_eq!(store.open(&value), None);
        assert_eq!(store.open(&value), None);
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
        store.ask_again();
        assert_eq!(store.open(&value).as_deref(), Some("a token"));
        store.ask_again();
        assert_eq!(store.open(&value).as_deref(), Some("a token"));
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn nothing_that_opens_the_store_is_shown() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path(), &[(SECRET_VAR, "a secret")]);
        assert!(!format!("{store:?}").contains("a secret"), "{store:?}");
    }
}
