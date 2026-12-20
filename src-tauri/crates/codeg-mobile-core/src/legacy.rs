//! Bringing over the computers the previous native apps kept.
//!
//! This app replaces `codeg-ios` and `codeg-android` under their bundle ids
//! and signing, so on its first start it can read what they stored: a list
//! of servers (address, name) and each one's access token. Both were plain
//! API clients: no relay, no pairing data.
//!
//! - iOS: the defaults key `codeg.servers.v1` (the JSON of `[ServerProfile]`:
//!   `id` a UUID, `name`, `urlString`, `createdAt`), the tokens in the
//!   Keychain (service `com.codeg.ios.server-token`, account the UUID).
//! - Android: the Preferences DataStore `codeg_prefs`, whose
//!   `server_profiles` is the JSON of `[ServerProfile]` (`id`, `name`,
//!   `baseUrl`); the tokens sealed by the Keystore key `codeg_secret_key` in
//!   preferences `codeg_secrets`, keyed by the id.
//!
//! The platform reads them ([`LegacyApp`], the app's native plugin); this
//! module parses them and keeps the import's state ([`PendingImports`]).
//! Taking over happens once: every server with a token is moved into this
//! app's own stores (the token into the [`SecretStore`] under
//! [`pending_token_key`], the rest into `legacy-import.json`), then the
//! previous app's data is erased. Each pending server is then paired like a
//! computer added by address and token (the app does that, as it keeps
//! computers); one that cannot be reached yet stays pending and is tried
//! again later, so a computer that is off on the day of the update is not
//! lost.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::direct::{base_string, normalize_base_url, DirectError};
use crate::secrets::{write_private_atomically, SecretError, SecretStore};

/// How the previous app stored its server list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyFormat {
    /// iOS: the JSON of `[ServerProfile]` (Foundation's `JSONEncoder`).
    IosUserDefaults,
    /// Android: the bytes of a Preferences DataStore file (protobuf
    /// `PreferenceMap`) with the JSON list under `server_profiles`.
    AndroidDataStore,
}

impl LegacyFormat {
    /// The name the native plugin gives the format.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ios-user-defaults" => Some(Self::IosUserDefaults),
            "android-datastore" => Some(Self::AndroidDataStore),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LegacyError {
    #[error("the previous app's data could not be read: {0}")]
    Read(String),
    #[error("the previous app's server list is unreadable: {0}")]
    Format(String),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error("could not save the computers to import: {0}")]
    Io(#[from] std::io::Error),
}

/// What the previous app left on the phone, read by the platform.
pub trait LegacyApp {
    /// Its server list as it stored it; none when it kept none (or the
    /// phone never had it).
    fn server_list(&self) -> Result<Option<(LegacyFormat, Vec<u8>)>, LegacyError>;
    /// The token it kept for server `id`.
    fn token(&self, id: &str) -> Result<Option<String>, LegacyError>;
    /// Deletes all it kept: list, tokens, settings.
    fn erase(&self) -> Result<(), LegacyError>;
}

/// A server of the previous app, as listed there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyServer {
    pub id: String,
    pub name: String,
    pub address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IosProfile {
    id: String,
    #[serde(default)]
    name: String,
    url_string: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AndroidProfile {
    id: String,
    #[serde(default)]
    name: String,
    base_url: String,
}

/// The DataStore key codeg-android kept its servers under.
const ANDROID_PROFILES_KEY: &str = "server_profiles";

pub fn parse_server_list(
    format: LegacyFormat,
    bytes: &[u8],
) -> Result<Vec<LegacyServer>, LegacyError> {
    let bad = |err: serde_json::Error| LegacyError::Format(err.to_string());
    match format {
        LegacyFormat::IosUserDefaults => {
            let profiles: Vec<IosProfile> = serde_json::from_slice(bytes).map_err(bad)?;
            Ok(profiles
                .into_iter()
                .map(|p| LegacyServer {
                    id: p.id,
                    name: p.name,
                    address: p.url_string,
                })
                .collect())
        }
        LegacyFormat::AndroidDataStore => {
            let Some(json) = datastore_string(bytes, ANDROID_PROFILES_KEY)? else {
                return Ok(Vec::new());
            };
            let profiles: Vec<AndroidProfile> = serde_json::from_str(&json).map_err(bad)?;
            Ok(profiles
                .into_iter()
                .map(|p| LegacyServer {
                    id: p.id,
                    name: p.name,
                    address: p.base_url,
                })
                .collect())
        }
    }
}

/// The string under `key` in a Preferences DataStore file: a protobuf
/// `PreferenceMap { map<string, Value> preferences = 1; }`, where `Value`
/// is a oneof whose `string` is field 5. Read by hand (a few lines) rather
/// than with a protobuf library for one key.
fn datastore_string(bytes: &[u8], key: &str) -> Result<Option<String>, LegacyError> {
    let mut found = None;
    for field in proto::Fields::new(bytes) {
        let (number, value) = field?;
        let proto::Value::Bytes(entry) = value else {
            continue;
        };
        if number != 1 {
            continue;
        }
        // A map entry: key = 1 (string), value = 2 (Value).
        let mut entry_key = None;
        let mut entry_value = None;
        for field in proto::Fields::new(entry) {
            match field? {
                (1, proto::Value::Bytes(k)) => entry_key = Some(k),
                (2, proto::Value::Bytes(v)) => entry_value = Some(v),
                _ => {}
            }
        }
        if entry_key != Some(key.as_bytes()) {
            continue;
        }
        let Some(value) = entry_value else { continue };
        for field in proto::Fields::new(value) {
            if let (5, proto::Value::Bytes(s)) = field? {
                let text = std::str::from_utf8(s)
                    .map_err(|err| LegacyError::Format(format!("{key}: {err}")))?;
                // The last entry wins, as protobuf parsers do.
                found = Some(text.to_string());
            }
        }
    }
    Ok(found)
}

/// Just enough protobuf wire format to walk a message's fields.
mod proto {
    use super::LegacyError;

    pub(super) enum Value<'a> {
        Varint,
        Fixed,
        Bytes(&'a [u8]),
    }

    pub(super) struct Fields<'a> {
        rest: &'a [u8],
        failed: bool,
    }

    impl<'a> Fields<'a> {
        pub(super) fn new(bytes: &'a [u8]) -> Self {
            Self {
                rest: bytes,
                failed: false,
            }
        }

        fn varint(&mut self) -> Result<u64, LegacyError> {
            let mut value = 0u64;
            for shift in (0..64).step_by(7) {
                let (&byte, rest) = self.rest.split_first().ok_or_else(|| truncated("varint"))?;
                self.rest = rest;
                value |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    return Ok(value);
                }
            }
            Err(LegacyError::Format("varint too long".into()))
        }

        fn take(&mut self, len: usize) -> Result<&'a [u8], LegacyError> {
            if self.rest.len() < len {
                return Err(truncated("field"));
            }
            let (taken, rest) = self.rest.split_at(len);
            self.rest = rest;
            Ok(taken)
        }

        fn field(&mut self) -> Result<(u64, Value<'a>), LegacyError> {
            let tag = self.varint()?;
            let value = match tag & 7 {
                0 => {
                    self.varint()?;
                    Value::Varint
                }
                1 => {
                    self.take(8)?;
                    Value::Fixed
                }
                2 => {
                    let len = usize::try_from(self.varint()?).map_err(|_| truncated("length"))?;
                    Value::Bytes(self.take(len)?)
                }
                5 => {
                    self.take(4)?;
                    Value::Fixed
                }
                wire => {
                    return Err(LegacyError::Format(format!("wire type {wire}")));
                }
            };
            Ok((tag >> 3, value))
        }
    }

    fn truncated(what: &str) -> LegacyError {
        LegacyError::Format(format!("truncated {what}"))
    }

    impl<'a> Iterator for Fields<'a> {
        type Item = Result<(u64, Value<'a>), LegacyError>;

        fn next(&mut self) -> Option<Self::Item> {
            if self.failed || self.rest.is_empty() {
                return None;
            }
            let field = self.field();
            self.failed = field.is_err();
            Some(field)
        }
    }
}

/// The key a pending server's token is kept under until it is imported.
pub fn pending_token_key(id: &str) -> String {
    format!("legacy/{id}/token")
}

/// A server of the previous app waiting to be added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingServer {
    /// Its id in the previous app.
    pub id: String,
    pub name: String,
    pub address: String,
    /// Why it cannot be added and trying again will not help (an error
    /// code, e.g. `unauthorized`: the computer no longer takes its token).
    /// Shown until the user forgets it.
    #[serde(default)]
    pub failed: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportFile {
    /// The previous app's data was read (whatever was in it).
    #[serde(default)]
    taken_over: bool,
    /// And then deleted.
    #[serde(default)]
    erased: bool,
    #[serde(default)]
    pending: Vec<PendingServer>,
}

/// What trying to add a pending server came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterFailure {
    /// It may work later (the computer was off, or on another network).
    Retry,
    /// It will not: keep it listed with the reason until the user forgets it.
    GiveUp,
}

/// Whether a failure to pair with a pending server is worth trying again.
pub fn after_failure(err: &DirectError) -> AfterFailure {
    match err {
        // The token was changed on the computer (or it was never right), or
        // the address is not one: the user has to add it again.
        DirectError::Unauthorized | DirectError::InvalidUrl(_) => AfterFailure::GiveUp,
        // Off, elsewhere, too old (until updated), full (until a device is
        // removed), a proxy in front misbehaving: all may change.
        _ => AfterFailure::Retry,
    }
}

/// The previous app's servers on their way into this app
/// (`legacy-import.json` in the app's data directory; their tokens in the
/// secret store).
pub struct PendingImports {
    path: PathBuf,
    data: ImportFile,
}

impl PendingImports {
    /// A missing or unreadable file is a fresh start: the previous app's
    /// data is read again (taking over is idempotent).
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                tracing::error!(
                    target: "codeg_mobile::legacy",
                    "{} is unreadable, starting over: {err}",
                    path.display()
                );
                ImportFile::default()
            }),
            Err(_) => ImportFile::default(),
        };
        Self { path, data }
    }

    fn save(&self) -> Result<(), LegacyError> {
        let bytes = serde_json::to_vec_pretty(&self.data)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        write_private_atomically(&self.path, &bytes)?;
        Ok(())
    }

    pub fn pending(&self) -> &[PendingServer] {
        &self.data.pending
    }

    /// Those worth trying (not given up on).
    pub fn to_try(&self) -> Vec<PendingServer> {
        self.data
            .pending
            .iter()
            .filter(|p| p.failed.is_none())
            .cloned()
            .collect()
    }

    /// Whether the previous app's data was dealt with entirely.
    pub fn is_settled(&self) -> bool {
        self.data.taken_over && self.data.erased
    }

    /// Moves the previous app's servers here (once) and erases its data.
    /// A server without a token, or with an address that is not one, is
    /// left out: it could never be added. Returns how many were taken.
    ///
    /// Safe to run again after a failure or a crash: nothing is erased
    /// before everything was kept here, and keeping is idempotent.
    pub fn take_over(
        &mut self,
        old: &dyn LegacyApp,
        secrets: &dyn SecretStore,
    ) -> Result<usize, LegacyError> {
        let mut taken = 0;
        if !self.data.taken_over {
            let servers = match old.server_list()? {
                None => Vec::new(),
                Some((format, bytes)) => match parse_server_list(format, &bytes) {
                    Ok(servers) => servers,
                    Err(err) => {
                        // Nothing else will ever read it: the previous app
                        // is gone.
                        tracing::error!(
                            target: "codeg_mobile::legacy",
                            "the previous app's servers are lost: {err}"
                        );
                        Vec::new()
                    }
                },
            };
            let mut pending: Vec<PendingServer> = Vec::new();
            let mut bases = Vec::new();
            for server in servers {
                let Ok(base) = normalize_base_url(&server.address) else {
                    tracing::warn!(
                        target: "codeg_mobile::legacy",
                        "not importing {:?}: not an address",
                        server.address
                    );
                    continue;
                };
                // The same computer listed twice would be paired twice.
                let base = base_string(&base);
                if bases.contains(&base) {
                    continue;
                }
                let Some(token) = old.token(&server.id)?.filter(|t| !t.trim().is_empty()) else {
                    tracing::warn!(
                        target: "codeg_mobile::legacy",
                        "not importing {}: the previous app kept no token for it",
                        server.address
                    );
                    continue;
                };
                secrets.set(&pending_token_key(&server.id), &token)?;
                bases.push(base);
                pending.push(PendingServer {
                    id: server.id,
                    name: server.name,
                    address: server.address,
                    failed: None,
                });
            }
            taken = pending.len();
            self.data.pending.extend(pending);
            self.data.taken_over = true;
            self.save()?;
        }
        if !self.data.erased {
            old.erase()?;
            self.data.erased = true;
            self.save()?;
        }
        Ok(taken)
    }

    /// Done with `id` (added, or forgotten by the user): drops it and its
    /// token.
    pub fn finish(&mut self, id: &str, secrets: &dyn SecretStore) -> Result<(), LegacyError> {
        secrets.remove(&pending_token_key(id))?;
        let before = self.data.pending.len();
        self.data.pending.retain(|p| p.id != id);
        if self.data.pending.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// Stops trying `id`: `code` says why.
    pub fn give_up(&mut self, id: &str, code: &str) -> Result<(), LegacyError> {
        if let Some(server) = self.data.pending.iter_mut().find(|p| p.id == id) {
            server.failed = Some(code.to_string());
            self.save()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::secrets::FileSecretStore;

    const IOS_LIST: &[u8] = include_bytes!("../fixtures/legacy/ios-codeg.servers.v1.json");
    const ANDROID_DATASTORE: &[u8] =
        include_bytes!("../fixtures/legacy/android-codeg_prefs.preferences_pb");

    #[test]
    fn reads_the_ios_apps_list() {
        let servers = parse_server_list(LegacyFormat::IosUserDefaults, IOS_LIST).unwrap();
        assert_eq!(
            servers,
            vec![
                LegacyServer {
                    id: "6F9619FF-8B86-D011-B42D-00C04FC964FF".into(),
                    name: "Studio Mac".into(),
                    address: "http://192.168.1.20:3080".into(),
                },
                LegacyServer {
                    id: "0E984725-C51C-4BF4-9960-E1C80E27ABA0".into(),
                    name: "Büro (HTTPS)".into(),
                    address: "https://codeg.example.com/codeg/".into(),
                },
                LegacyServer {
                    id: "A1B2C3D4-0000-4000-8000-000000000003".into(),
                    name: "".into(),
                    address: "10.0.0.7:3080".into(),
                },
            ]
        );
    }

    #[test]
    fn reads_the_android_apps_datastore() {
        let servers = parse_server_list(LegacyFormat::AndroidDataStore, ANDROID_DATASTORE).unwrap();
        assert_eq!(
            servers,
            vec![
                LegacyServer {
                    id: "3f2c1a9e-5b7d-4e21-9c3a-1d2e3f4a5b6c".into(),
                    name: "Work laptop".into(),
                    address: "http://192.168.31.8:3080".into(),
                },
                LegacyServer {
                    id: "8a7b6c5d-4e3f-4a1b-8c2d-0e1f2a3b4c5d".into(),
                    name: "家里的 Mac".into(),
                    address: "https://codeg.example.org".into(),
                },
            ]
        );
    }

    #[test]
    fn a_datastore_without_servers_has_none() {
        // `theme_mode` = "dark" alone.
        let bytes = b"\x0a\x14\x0a\x0atheme_mode\x12\x06\x2a\x04dark";
        assert_eq!(
            parse_server_list(LegacyFormat::AndroidDataStore, bytes).unwrap(),
            vec![]
        );
        assert_eq!(
            parse_server_list(LegacyFormat::AndroidDataStore, b"").unwrap(),
            vec![]
        );
    }

    #[test]
    fn a_damaged_list_is_an_error() {
        let cut = &ANDROID_DATASTORE[..ANDROID_DATASTORE.len() / 2];
        assert!(parse_server_list(LegacyFormat::AndroidDataStore, cut).is_err());
        assert!(parse_server_list(LegacyFormat::IosUserDefaults, b"{").is_err());
    }

    #[test]
    fn names_the_formats_as_the_plugin_does() {
        assert_eq!(
            LegacyFormat::from_name("ios-user-defaults"),
            Some(LegacyFormat::IosUserDefaults)
        );
        assert_eq!(
            LegacyFormat::from_name("android-datastore"),
            Some(LegacyFormat::AndroidDataStore)
        );
        assert_eq!(LegacyFormat::from_name("x"), None);
    }

    /// The previous iOS app, with tokens for some servers.
    struct OldApp {
        list: Option<Vec<u8>>,
        tokens: Vec<(&'static str, &'static str)>,
        erase_fails: bool,
        erased: RefCell<bool>,
    }

    impl OldApp {
        fn ios(tokens: Vec<(&'static str, &'static str)>) -> Self {
            Self {
                list: Some(IOS_LIST.to_vec()),
                tokens,
                erase_fails: false,
                erased: RefCell::new(false),
            }
        }
    }

    impl LegacyApp for OldApp {
        fn server_list(&self) -> Result<Option<(LegacyFormat, Vec<u8>)>, LegacyError> {
            if *self.erased.borrow() {
                return Ok(None);
            }
            Ok(self
                .list
                .clone()
                .map(|bytes| (LegacyFormat::IosUserDefaults, bytes)))
        }

        fn token(&self, id: &str) -> Result<Option<String>, LegacyError> {
            Ok(self
                .tokens
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, t)| t.to_string()))
        }

        fn erase(&self) -> Result<(), LegacyError> {
            if self.erase_fails {
                return Err(LegacyError::Read("locked".into()));
            }
            *self.erased.borrow_mut() = true;
            Ok(())
        }
    }

    const STUDIO: &str = "6F9619FF-8B86-D011-B42D-00C04FC964FF";
    const BURO: &str = "0E984725-C51C-4BF4-9960-E1C80E27ABA0";

    #[test]
    fn takes_over_the_servers_with_tokens_once_then_erases_the_old_data() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let old = OldApp::ios(vec![(STUDIO, "shared-1"), (BURO, "cdt_abc")]);
        let mut imports = PendingImports::load(dir.path().join("legacy-import.json"));
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 2);
        assert!(*old.erased.borrow());
        assert!(imports.is_settled());
        let ids: Vec<_> = imports.pending().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, [STUDIO, BURO]);
        assert_eq!(
            secrets.get(&pending_token_key(STUDIO)).unwrap().as_deref(),
            Some("shared-1")
        );
        // Kept across starts, and not taken over again.
        let mut again = PendingImports::load(dir.path().join("legacy-import.json"));
        assert_eq!(again.pending(), imports.pending());
        assert_eq!(again.take_over(&old, &secrets).unwrap(), 0);
        assert_eq!(again.pending().len(), 2);
    }

    #[test]
    fn a_computer_listed_twice_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let list = br#"[
            {"id":"A","name":"Mac","urlString":"http://10.0.0.2:3080/","createdAt":1},
            {"id":"B","name":"Mac again","urlString":"10.0.0.2:3080","createdAt":2},
            {"id":"C","name":"Bad","urlString":"ftp://x","createdAt":3}
        ]"#;
        let mut old = OldApp::ios(vec![("A", "t"), ("B", "t"), ("C", "t")]);
        old.list = Some(list.to_vec());
        let mut imports = PendingImports::load(dir.path().join("legacy-import.json"));
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 1);
        assert_eq!(imports.pending()[0].id, "A");
        assert_eq!(secrets.get(&pending_token_key("B")).unwrap(), None);
    }

    #[test]
    fn erasing_is_tried_again_when_it_failed() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let path = dir.path().join("legacy-import.json");
        let mut old = OldApp::ios(vec![(STUDIO, "shared-1")]);
        old.erase_fails = true;
        let mut imports = PendingImports::load(&path);
        assert!(imports.take_over(&old, &secrets).is_err());
        // What was read is kept: the next start does not read it twice.
        let mut imports = PendingImports::load(&path);
        assert_eq!(imports.pending().len(), 1);
        assert!(!imports.is_settled());
        old.erase_fails = false;
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 0);
        assert!(*old.erased.borrow());
        assert_eq!(imports.pending().len(), 1);
        assert!(imports.is_settled());
    }

    #[test]
    fn a_phone_without_the_previous_app_has_nothing_to_import() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let mut old = OldApp::ios(vec![]);
        old.list = None;
        let mut imports = PendingImports::load(dir.path().join("legacy-import.json"));
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 0);
        assert!(imports.pending().is_empty());
        assert!(imports.is_settled());
    }

    #[test]
    fn finishing_or_giving_up_on_a_server() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let path = dir.path().join("legacy-import.json");
        let old = OldApp::ios(vec![(STUDIO, "shared-1"), (BURO, "shared-2")]);
        let mut imports = PendingImports::load(&path);
        imports.take_over(&old, &secrets).unwrap();
        imports.give_up(BURO, "unauthorized").unwrap();
        let to_try: Vec<_> = imports.to_try().into_iter().map(|p| p.id).collect();
        assert_eq!(to_try, [STUDIO]);
        imports.finish(STUDIO, &secrets).unwrap();
        assert_eq!(secrets.get(&pending_token_key(STUDIO)).unwrap(), None);
        let again = PendingImports::load(&path);
        assert_eq!(again.pending().len(), 1);
        assert_eq!(again.pending()[0].failed.as_deref(), Some("unauthorized"));
    }

    #[test]
    fn only_a_refused_token_or_a_bad_address_stops_the_retries() {
        assert_eq!(
            after_failure(&DirectError::Unauthorized),
            AfterFailure::GiveUp
        );
        assert_eq!(
            after_failure(&DirectError::InvalidUrl("x".into())),
            AfterFailure::GiveUp
        );
        for err in [
            DirectError::Unreachable("off".into()),
            DirectError::LocalNetworkDenied("denied".into()),
            DirectError::HostTooOld {
                version: "0.55.0".into(),
            },
            DirectError::DevicesFull,
            DirectError::Certificate("self-signed".into()),
        ] {
            assert_eq!(after_failure(&err), AfterFailure::Retry, "{err}");
        }
    }
}
