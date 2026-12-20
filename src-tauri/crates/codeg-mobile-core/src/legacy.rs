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
//! Taking over happens once: every server listed there is moved into this
//! app's own stores (its token into the [`SecretStore`] under
//! [`pending_token_key`], the rest into `legacy-import.json`), then the
//! previous app's data is erased. Nothing is erased while it cannot be read
//! whole: a damaged list is left in place and read again the next time. A
//! server that can never be added (no token kept, not an address) stays
//! listed with the reason until the user forgets it.
//!
//! Each pending server is then paired like a computer added by address and
//! token ([`ImportQueue::import`]; the app keeps the computer); one that
//! cannot be reached yet stays pending and is tried again later, so a
//! computer that is off on the day of the update is not lost. A plain
//! `http://` one is not contacted before the user agreed to it in the
//! launcher ([`PendingImports::allow_plaintext`]), as for every computer
//! added by an `http://` address.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::direct::{base_string, normalize_base_url, DirectError, Paired};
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
    /// The user agreed to reach it over plain `http://`. Until then it is
    /// not contacted.
    #[serde(default)]
    pub plaintext_allowed: bool,
    /// What the last try ran into (an error code) when trying again may
    /// help, e.g. `local_network`: the user can do something about it.
    #[serde(default)]
    pub last_error: Option<String>,
}

impl PendingServer {
    /// Its address is plain `http://` (given without a scheme included).
    pub fn is_plaintext(&self) -> bool {
        normalize_base_url(&self.address).is_ok_and(|base| base.scheme() == "http")
    }

    /// It waits for the user to agree to plain `http://`.
    pub fn needs_consent(&self) -> bool {
        self.is_plaintext() && !self.plaintext_allowed
    }
}

/// The error code of a server the previous app kept no (readable) token
/// for: it has to be added again by hand.
pub const NO_TOKEN: &str = "no_token";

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

/// What trying to add one pending server came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    Added,
    /// The computer is in the list already (added again by hand).
    Listed,
    /// It may work later (the computer was off, or on another network): the
    /// error code.
    Retry(&'static str),
    /// It will not: kept listed with the code until the user forgets it.
    GiveUp(&'static str),
}

impl Attempt {
    /// Pairing failed with `err`: whether that is worth trying again.
    pub fn after(err: &DirectError) -> Self {
        match err {
            // The token was changed on the computer (or it was never right),
            // or the address is not one: the user has to add it again.
            DirectError::Unauthorized | DirectError::InvalidUrl(_) => Self::GiveUp(err.code()),
            // Off, elsewhere, too old (until updated), full (until a device
            // is removed), a proxy in front misbehaving: all may change.
            _ => Self::Retry(err.code()),
        }
    }
}

/// Pairs with a pending server (its token exchanged for a device token of
/// this phone): plain `http://` only once the user agreed to it.
pub async fn pair_pending(
    client: &reqwest::Client,
    server: &PendingServer,
    token: &str,
    device_name: &str,
) -> Result<Paired, DirectError> {
    crate::direct::pair(
        client,
        &server.address,
        token,
        device_name,
        server.plaintext_allowed,
    )
    .await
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

    /// Those worth trying: not given up on, and not waiting for the user to
    /// agree to plain `http://`.
    pub fn to_try(&self) -> Vec<PendingServer> {
        self.data
            .pending
            .iter()
            .filter(|p| p.failed.is_none() && !p.needs_consent())
            .cloned()
            .collect()
    }

    /// Whether the previous app's data was dealt with entirely.
    pub fn is_settled(&self) -> bool {
        self.data.taken_over && self.data.erased
    }

    /// Moves the previous app's servers here (once) and erases its data.
    /// Returns how many were taken.
    ///
    /// When the list cannot be read or parsed (or a token cannot be read),
    /// fails and leaves the previous app's data as it is: it is read again
    /// the next time. A server that could never be added (no token kept, an
    /// address that is not one) is kept anyway, given up on with the reason,
    /// so the user sees what did not come over.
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
                Some((format, bytes)) => parse_server_list(format, &bytes)?,
            };
            let mut pending: Vec<PendingServer> = Vec::new();
            // The computers taken with a token: one listed twice would be
            // paired twice.
            let mut bases = Vec::new();
            for server in servers {
                if self.data.pending.iter().any(|p| p.id == server.id) {
                    continue;
                }
                let base = normalize_base_url(&server.address)
                    .ok()
                    .map(|base| base_string(&base));
                if base.as_ref().is_some_and(|base| bases.contains(base)) {
                    continue;
                }
                let token = old.token(&server.id)?.filter(|t| !t.trim().is_empty());
                let failed = match (base, token) {
                    (None, _) => {
                        tracing::warn!(
                            target: "codeg_mobile::legacy",
                            "{:?} from the previous app is not an address",
                            server.address
                        );
                        Some("invalid_url")
                    }
                    (Some(_), None) => {
                        tracing::warn!(
                            target: "codeg_mobile::legacy",
                            "the previous app kept no token for {}",
                            server.address
                        );
                        Some(NO_TOKEN)
                    }
                    (Some(base), Some(token)) => {
                        secrets.set(&pending_token_key(&server.id), &token)?;
                        bases.push(base);
                        None
                    }
                };
                pending.push(PendingServer {
                    id: server.id,
                    name: server.name,
                    address: server.address,
                    failed: failed.map(str::to_string),
                    plaintext_allowed: false,
                    last_error: None,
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
    /// token. Whether it was pending.
    pub fn finish(&mut self, id: &str, secrets: &dyn SecretStore) -> Result<bool, LegacyError> {
        secrets.remove(&pending_token_key(id))?;
        let before = self.data.pending.len();
        self.data.pending.retain(|p| p.id != id);
        let was_pending = self.data.pending.len() != before;
        if was_pending {
            self.save()?;
        }
        Ok(was_pending)
    }

    /// Stops trying `id`: `code` says why.
    pub fn give_up(&mut self, id: &str, code: &str) -> Result<(), LegacyError> {
        if let Some(server) = self.data.pending.iter_mut().find(|p| p.id == id) {
            server.failed = Some(code.to_string());
            self.save()?;
        }
        Ok(())
    }

    /// Trying `id` ran into `code`; it is tried again later.
    fn note(&mut self, id: &str, code: &str) -> Result<(), LegacyError> {
        if let Some(server) = self.data.pending.iter_mut().find(|p| p.id == id) {
            if server.last_error.as_deref() != Some(code) {
                server.last_error = Some(code.to_string());
                self.save()?;
            }
        }
        Ok(())
    }

    /// The user agreed to reach `id` over plain `http://`.
    pub fn allow_plaintext(&mut self, id: &str) -> Result<(), LegacyError> {
        if let Some(server) = self.data.pending.iter_mut().find(|p| p.id == id) {
            server.plaintext_allowed = true;
            self.save()?;
        }
        Ok(())
    }
}

/// The pending imports as the app shares them between the launcher's calls.
pub struct ImportQueue {
    imports: Mutex<PendingImports>,
    /// Held while servers are being paired: one import at a time, and
    /// forgetting a server waits for it, so a server the user forgot is not
    /// added after all.
    importing: tokio::sync::Mutex<()>,
}

impl ImportQueue {
    pub fn new(imports: PendingImports) -> Self {
        Self {
            imports: Mutex::new(imports),
            importing: tokio::sync::Mutex::new(()),
        }
    }

    /// The imports themselves (not to be held across an await).
    pub fn imports(&self) -> MutexGuard<'_, PendingImports> {
        self.imports.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tries every server worth trying at once (or `only` that one, if it
    /// is worth trying), `attempt` adding one given its token (pairing with
    /// [`pair_pending`], then keeping the computer). Returns how many were
    /// added.
    pub async fn import<F, Fut>(
        &self,
        secrets: &dyn SecretStore,
        only: Option<&str>,
        attempt: F,
    ) -> usize
    where
        F: Fn(PendingServer, String) -> Fut,
        Fut: Future<Output = Attempt>,
    {
        let _importing = self.importing.lock().await;
        let mut to_try = self.imports().to_try();
        if let Some(only) = only {
            to_try.retain(|server| server.id == only);
        }
        let attempt = &attempt;
        let tries = to_try.into_iter().map(|server| {
            let token = secrets.get(&pending_token_key(&server.id));
            async move {
                let id = server.id.clone();
                let outcome = match token {
                    Ok(Some(token)) => attempt(server, token).await,
                    Ok(None) => Attempt::GiveUp(NO_TOKEN),
                    Err(err) => {
                        tracing::warn!(
                            target: "codeg_mobile::legacy",
                            "could not read the token to import {}: {err}",
                            server.address
                        );
                        Attempt::Retry("storage")
                    }
                };
                (id, outcome)
            }
        });
        let outcomes = futures_util::future::join_all(tries).await;
        let mut added = 0;
        let mut imports = self.imports();
        for (id, outcome) in outcomes {
            let kept = match outcome {
                Attempt::Added => {
                    added += 1;
                    imports.finish(&id, secrets).map(drop)
                }
                Attempt::Listed => imports.finish(&id, secrets).map(drop),
                Attempt::Retry(code) => imports.note(&id, code),
                Attempt::GiveUp(code) => imports.give_up(&id, code),
            };
            if let Err(err) = kept {
                tracing::warn!(
                    target: "codeg_mobile::legacy",
                    "could not update the computers to import: {err}"
                );
            }
        }
        added
    }

    /// Drops `id` (the user does not want it), once no import is under way.
    /// False when it was not pending any more: the import it waited for
    /// added it (or found it among the computers), and the user should be
    /// told it is there.
    pub async fn forget(&self, id: &str, secrets: &dyn SecretStore) -> Result<bool, LegacyError> {
        let _importing = self.importing.lock().await;
        self.imports().finish(id, secrets)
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
        read_fails: bool,
        token_fails: bool,
        erase_fails: bool,
        erased: RefCell<bool>,
    }

    impl OldApp {
        fn ios(tokens: Vec<(&'static str, &'static str)>) -> Self {
            Self {
                list: Some(IOS_LIST.to_vec()),
                tokens,
                read_fails: false,
                token_fails: false,
                erase_fails: false,
                erased: RefCell::new(false),
            }
        }
    }

    impl LegacyApp for OldApp {
        fn server_list(&self) -> Result<Option<(LegacyFormat, Vec<u8>)>, LegacyError> {
            if self.read_fails {
                return Err(LegacyError::Read("locked".into()));
            }
            if *self.erased.borrow() {
                return Ok(None);
            }
            Ok(self
                .list
                .clone()
                .map(|bytes| (LegacyFormat::IosUserDefaults, bytes)))
        }

        fn token(&self, id: &str) -> Result<Option<String>, LegacyError> {
            if self.token_fails {
                return Err(LegacyError::Read("interaction not allowed".into()));
            }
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
    const UNNAMED: &str = "A1B2C3D4-0000-4000-8000-000000000003";

    fn failures(imports: &PendingImports) -> Vec<(&str, Option<&str>)> {
        imports
            .pending()
            .iter()
            .map(|p| (p.id.as_str(), p.failed.as_deref()))
            .collect()
    }

    #[test]
    fn takes_over_the_servers_once_then_erases_the_old_data() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let old = OldApp::ios(vec![(STUDIO, "shared-1"), (BURO, "cdt_abc")]);
        let mut imports = PendingImports::load(dir.path().join("legacy-import.json"));
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 3);
        assert!(*old.erased.borrow());
        assert!(imports.is_settled());
        // The one without a token is kept, given up on: the user sees it.
        assert_eq!(
            failures(&imports),
            [(STUDIO, None), (BURO, None), (UNNAMED, Some(NO_TOKEN))]
        );
        assert_eq!(
            secrets.get(&pending_token_key(STUDIO)).unwrap().as_deref(),
            Some("shared-1")
        );
        // Kept across starts, and not taken over again.
        let mut again = PendingImports::load(dir.path().join("legacy-import.json"));
        assert_eq!(again.pending(), imports.pending());
        assert_eq!(again.take_over(&old, &secrets).unwrap(), 0);
        assert_eq!(again.pending().len(), 3);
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
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 2);
        assert_eq!(
            failures(&imports),
            [("A", None), ("C", Some("invalid_url"))]
        );
        assert_eq!(secrets.get(&pending_token_key("B")).unwrap(), None);
        assert_eq!(secrets.get(&pending_token_key("C")).unwrap(), None);
    }

    #[test]
    fn a_damaged_list_is_left_in_place_and_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let path = dir.path().join("legacy-import.json");
        let mut old = OldApp::ios(vec![(STUDIO, "shared-1")]);
        old.list = Some(IOS_LIST[..IOS_LIST.len() / 2].to_vec());
        let mut imports = PendingImports::load(&path);
        assert!(matches!(
            imports.take_over(&old, &secrets),
            Err(LegacyError::Format(_))
        ));
        assert!(!*old.erased.borrow());
        assert!(!imports.is_settled());
        assert!(imports.pending().is_empty());
        // Next start, readable again (say, a write the old app had not
        // finished): taken over then.
        old.list = Some(IOS_LIST.to_vec());
        let mut imports = PendingImports::load(&path);
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 3);
        assert!(*old.erased.borrow());
    }

    #[test]
    fn an_unreadable_store_is_left_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let path = dir.path().join("legacy-import.json");
        for broken in ["list", "token"] {
            let mut old = OldApp::ios(vec![(STUDIO, "shared-1")]);
            old.read_fails = broken == "list";
            old.token_fails = broken == "token";
            let mut imports = PendingImports::load(&path);
            assert!(imports.take_over(&old, &secrets).is_err(), "{broken}");
            assert!(!*old.erased.borrow(), "{broken}");
            assert!(!imports.is_settled(), "{broken}");
            assert!(PendingImports::load(&path).pending().is_empty(), "{broken}");
        }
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
        assert_eq!(imports.pending().len(), 3);
        assert!(!imports.is_settled());
        old.erase_fails = false;
        assert_eq!(imports.take_over(&old, &secrets).unwrap(), 0);
        assert!(*old.erased.borrow());
        assert_eq!(imports.pending().len(), 3);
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
    fn plain_http_waits_for_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let path = dir.path().join("legacy-import.json");
        let old = OldApp::ios(vec![(STUDIO, "shared-1"), (BURO, "shared-2")]);
        let mut imports = PendingImports::load(&path);
        imports.take_over(&old, &secrets).unwrap();
        // Studio is http://, Büro https://.
        assert!(imports.pending()[0].needs_consent());
        assert!(!imports.pending()[1].needs_consent());
        let to_try: Vec<_> = imports.to_try().into_iter().map(|p| p.id).collect();
        assert_eq!(to_try, [BURO]);
        imports.allow_plaintext(STUDIO).unwrap();
        let again = PendingImports::load(&path);
        assert!(again.pending()[0].plaintext_allowed);
        let to_try: Vec<_> = again.to_try().into_iter().map(|p| p.id).collect();
        assert_eq!(to_try, [STUDIO, BURO]);
    }

    #[test]
    fn finishing_or_giving_up_on_a_server() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
        let path = dir.path().join("legacy-import.json");
        let old = OldApp::ios(vec![(STUDIO, "shared-1"), (BURO, "shared-2")]);
        let mut imports = PendingImports::load(&path);
        imports.take_over(&old, &secrets).unwrap();
        imports.allow_plaintext(STUDIO).unwrap();
        imports.give_up(BURO, "unauthorized").unwrap();
        let to_try: Vec<_> = imports.to_try().into_iter().map(|p| p.id).collect();
        assert_eq!(to_try, [STUDIO]);
        imports.finish(STUDIO, &secrets).unwrap();
        assert_eq!(secrets.get(&pending_token_key(STUDIO)).unwrap(), None);
        let again = PendingImports::load(&path);
        assert_eq!(
            failures(&again),
            [(BURO, Some("unauthorized")), (UNNAMED, Some(NO_TOKEN))]
        );
    }

    #[test]
    fn only_a_refused_token_or_a_bad_address_stops_the_retries() {
        assert_eq!(
            Attempt::after(&DirectError::Unauthorized),
            Attempt::GiveUp("unauthorized")
        );
        assert!(matches!(
            Attempt::after(&DirectError::InvalidUrl("x".into())),
            Attempt::GiveUp(_)
        ));
        for err in [
            DirectError::Unreachable("off".into()),
            DirectError::LocalNetworkDenied("denied".into()),
            DirectError::HostTooOld {
                version: "0.55.0".into(),
            },
            DirectError::DevicesFull,
            DirectError::Certificate("self-signed".into()),
        ] {
            assert_eq!(Attempt::after(&err), Attempt::Retry(err.code()), "{err}");
        }
    }

    mod importing {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        use super::*;
        use crate::direct::api_client;

        /// A queue holding one server at `address` with a token.
        fn queue_with(dir: &std::path::Path, address: &str) -> (ImportQueue, FileSecretStore) {
            let secrets = FileSecretStore::new(dir.join("secrets.json"));
            let list = serde_json::to_vec(&serde_json::json!([
                {"id": "S", "name": "Mac", "urlString": address, "createdAt": 1}
            ]))
            .unwrap();
            let mut old = OldApp::ios(vec![("S", "shared")]);
            old.list = Some(list);
            let mut imports = PendingImports::load(dir.join("legacy-import.json"));
            imports.take_over(&old, &secrets).unwrap();
            (ImportQueue::new(imports), secrets)
        }

        /// Pairs as the app does, without keeping the computer.
        async fn pair(server: PendingServer, token: String) -> Attempt {
            match pair_pending(&api_client(), &server, &token, "Codeg iOS").await {
                Ok(_) => Attempt::Added,
                Err(err) => Attempt::after(&err),
            }
        }

        #[tokio::test]
        async fn no_request_reaches_an_http_computer_before_the_user_agrees() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let connections = Arc::new(AtomicUsize::new(0));
            let counted = connections.clone();
            tokio::spawn(async move {
                // Accepts and hangs up: pairing fails, and is retried.
                while let Ok((socket, _)) = listener.accept().await {
                    counted.fetch_add(1, Ordering::SeqCst);
                    drop(socket);
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let (queue, secrets) = queue_with(dir.path(), &address);
            assert_eq!(queue.import(&secrets, None, pair).await, 0);
            assert_eq!(connections.load(Ordering::SeqCst), 0);
            assert!(queue.imports().pending()[0].needs_consent());

            queue.imports().allow_plaintext("S").unwrap();
            assert_eq!(queue.import(&secrets, None, pair).await, 0);
            assert!(connections.load(Ordering::SeqCst) > 0);
            let server = queue.imports().pending()[0].clone();
            assert_eq!(server.failed, None);
            assert_eq!(server.last_error.as_deref(), Some("unreachable"));
        }

        #[tokio::test]
        async fn forgetting_waits_for_the_import_under_way() {
            let dir = tempfile::tempdir().unwrap();
            let (queue, secrets) = queue_with(dir.path(), "https://codeg.example.com");
            let started = tokio::sync::Notify::new();
            let release = tokio::sync::Notify::new();
            let order = Mutex::new(Vec::new());
            let (started, release, order) = (&started, &release, &order);
            let import = queue.import(&secrets, None, move |_, _| async move {
                started.notify_one();
                release.notified().await;
                order.lock().unwrap().push("added");
                Attempt::Added
            });
            let forget = async {
                started.notified().await;
                let forgotten = queue.forget("S", &secrets);
                tokio::pin!(forgotten);
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), &mut forgotten)
                        .await
                        .is_err(),
                    "forgotten while being added"
                );
                release.notify_one();
                // Added by the import it waited for: not pending any more.
                assert!(!forgotten.await.unwrap());
                order.lock().unwrap().push("forgotten");
            };
            let (added, ()) = tokio::join!(import, forget);
            assert_eq!(added, 1);
            assert_eq!(*order.lock().unwrap(), ["added", "forgotten"]);
            assert!(queue.imports().pending().is_empty());
            assert_eq!(secrets.get(&pending_token_key("S")).unwrap(), None);
        }

        #[tokio::test]
        async fn importing_one_tries_only_that_one() {
            let dir = tempfile::tempdir().unwrap();
            let secrets = FileSecretStore::new(dir.path().join("secrets.json"));
            let old = OldApp::ios(vec![(STUDIO, "shared-1"), (BURO, "shared-2")]);
            let mut imports = PendingImports::load(dir.path().join("legacy-import.json"));
            imports.take_over(&old, &secrets).unwrap();
            imports.allow_plaintext(STUDIO).unwrap();
            let queue = ImportQueue::new(imports);
            let tried = &Mutex::new(Vec::new());
            let added = queue
                .import(&secrets, Some(STUDIO), move |server, _| async move {
                    tried.lock().unwrap().push(server.id);
                    Attempt::Added
                })
                .await;
            assert_eq!(added, 1);
            assert_eq!(*tried.lock().unwrap(), [STUDIO]);
            // Büro is left to the next import; forgetting it still works.
            assert!(queue.forget(BURO, &secrets).await.unwrap());
            // Studio became a computer: forgetting it says so.
            assert!(!queue.forget(STUDIO, &secrets).await.unwrap());
        }

        #[tokio::test]
        async fn a_missing_token_gives_up() {
            let dir = tempfile::tempdir().unwrap();
            let (queue, secrets) = queue_with(dir.path(), "https://codeg.example.com");
            secrets.remove(&pending_token_key("S")).unwrap();
            let tried = &AtomicUsize::new(0);
            let added = queue
                .import(&secrets, None, move |_, _| async move {
                    tried.fetch_add(1, Ordering::SeqCst);
                    Attempt::Added
                })
                .await;
            assert_eq!((added, tried.load(Ordering::SeqCst)), (0, 0));
            assert_eq!(failures(&queue.imports()), [("S", Some(NO_TOKEN))]);
        }
    }
}
