//! Where extension secrets live, the secret key index and the uninstall
//! cleanup log (extensions plan §8.2 "设置密钥"; plan deltas D27).
//! Stream I0.
//!
//! - **Values** go through a [`SecretBackend`]: the OS keyring on the
//!   desktop ([`KeyringSecrets`]: service `codeg-ext-settings` for settings
//!   secrets, `codeg-ext` for the extension's own `secrets/*`, account
//!   `<instance>:<key>`, through `keyring_store::*_in`), owner-only files in
//!   the instance's data directory on a server ([`FileSecrets`]:
//!   `settings-secrets.json`, `secrets.json`, created private from the first
//!   byte through `codeg_extension::platform`, read-modify-write under a
//!   per-instance mutex, a file that cannot be read refuses the write).
//!   Tests use [`MemorySecrets`]. All calls are blocking (the keyring may
//!   prompt): call them off the async threads.
//! - **The index** (`SecretKeyIndex`, the file beside `extensions.lock`,
//!   outside the root so a restore never replaces it): every secret key ever
//!   written, recorded durably *before* the value is written; the
//!   uninstall cleanup log is its `pending_cleanup` flag. Every
//!   read-modify-write of it happens under `extensions.lock` (not a
//!   per-instance lock), so two extensions appending never lose a key.
//! - **Cleanup**: mark the instance pending, delete each listed key (a key
//!   already absent counts as deleted), drop the entry only once every key
//!   is confirmed gone. While pending, the id can neither be installed,
//!   activated, linked, nor have secrets written.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use codeg_extension::atomic;
use codeg_extension::ids::InstanceId;
use codeg_extension::install::{CleanupFailure, CleanupReplay};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::platform;
use codeg_extension::runtime::Revision;
use codeg_extension::settings::{
    secret_account, SecretKeyIndex, SecretStore, SecretValue, SecretsFile, SettingKey,
    SETTINGS_FILES_FORMAT,
};
use codeg_extension::ExtError;

use super::store::{self, io_at, StoreGuard};
use super::{ExtensionsCtx, InstallError};

/// The two stores, in the order a cleanup walks them.
const STORES: [SecretStore; 2] = [SecretStore::Settings, SecretStore::Secrets];

fn unavailable(message: impl Into<String>) -> SecretBackendError {
    SecretBackendError::Unavailable {
        message: message.into(),
    }
}

/// A secret store could not be used (as opposed to: the key is absent).
#[derive(Debug, Clone, thiserror::Error)]
pub enum SecretBackendError {
    /// The store would not open or answer (a denied keychain prompt, an
    /// unreadable secrets file). Never read as "absent".
    #[error("the secret store is unavailable: {message}")]
    Unavailable {
        /// What failed (never a secret).
        message: String,
    },
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<ExtError> for SecretBackendError {
    fn from(error: ExtError) -> Self {
        SecretBackendError::Ext(Box::new(error))
    }
}

impl From<SecretBackendError> for InstallError {
    fn from(error: SecretBackendError) -> Self {
        match error {
            SecretBackendError::Ext(inner) => InstallError::Ext(inner),
            SecretBackendError::Unavailable { message } => InstallError::Storage { message },
        }
    }
}

/// Secret values of extension instances. Blocking.
pub trait SecretBackend: Send + Sync {
    /// The value of `key`; `Ok(None)` when it is not set.
    fn get(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<Option<SecretValue>, SecretBackendError>;

    /// Sets `key`. The caller recorded the key in the index first.
    fn set(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
        value: &SecretValue,
    ) -> Result<(), SecretBackendError>;

    /// Deletes `key`; an absent key is a success.
    fn delete(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<(), SecretBackendError>;
}

/// What the system keychain is on this platform, and what it needs: said
/// with every failure of it, because an extension with a secret setting does
/// not run without it (E2E-D: "installed, but not running").
const KEYRING_HINT: &str = if cfg!(target_os = "linux") {
    "the system keychain is not available (Linux needs a running Secret \
     Service, such as GNOME Keyring or KWallet); start one, then restart the \
     extension"
} else if cfg!(target_os = "macos") {
    "the login keychain could not be used; unlock it, then restart the extension"
} else {
    "the Windows Credential Manager could not be used; restart the extension \
     once it is"
};

/// [`unavailable`] for the system keychain: its own message, then
/// [`KEYRING_HINT`].
fn keyring_unavailable(message: String) -> SecretBackendError {
    unavailable(format!("{message}. {KEYRING_HINT}"))
}

/// The desktop backend: the OS keyring (`keyring_store::{get,set,delete}_secret_in`).
#[derive(Debug, Clone, Copy, Default)]
pub struct KeyringSecrets;

impl SecretBackend for KeyringSecrets {
    fn get(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<Option<SecretValue>, SecretBackendError> {
        crate::keyring_store::get_secret_in(store.keyring_service(), &secret_account(instance, key))
            .map(|value| value.map(SecretValue::new))
            .map_err(keyring_unavailable)
    }

    fn set(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
        value: &SecretValue,
    ) -> Result<(), SecretBackendError> {
        crate::keyring_store::set_secret_in(
            store.keyring_service(),
            &secret_account(instance, key),
            value.expose(),
        )
        .map_err(keyring_unavailable)
    }

    fn delete(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<(), SecretBackendError> {
        crate::keyring_store::delete_secret_in(
            store.keyring_service(),
            &secret_account(instance, key),
        )
        .map_err(keyring_unavailable)
    }
}

/// The server backend: owner-only JSON files (`SecretsFile`) in each
/// instance's data directory.
#[derive(Debug)]
pub struct FileSecrets {
    /// Where the data directories are.
    pub layout: ExtensionsLayout,
    /// One mutex per instance file, serializing its read-modify-writes.
    pub locks: Mutex<BTreeMap<InstanceId, Arc<Mutex<()>>>>,
}

impl FileSecrets {
    /// The files of `layout`'s instances.
    pub fn new(layout: ExtensionsLayout) -> Self {
        Self {
            layout,
            locks: Mutex::new(BTreeMap::new()),
        }
    }
}

impl FileSecrets {
    /// The mutex of `instance`'s files.
    fn instance_lock(&self, instance: &InstanceId) -> Arc<Mutex<()>> {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(locks.entry(instance.clone()).or_default())
    }

    /// The file of `store`, as it is (missing = empty). A file that cannot
    /// be read is an error, never an empty store: writing over it would
    /// lose every other secret in it.
    fn read(path: &Path) -> Result<SecretsFile, SecretBackendError> {
        match atomic::read_if_exists(path) {
            Ok(None) => Ok(SecretsFile {
                format: SETTINGS_FILES_FORMAT,
                values: BTreeMap::new(),
            }),
            Ok(Some(bytes)) => {
                let file: SecretsFile = serde_json::from_slice(&bytes).map_err(|error| {
                    unavailable(format!("{} cannot be read: {error}", path.display()))
                })?;
                if file.format > SETTINGS_FILES_FORMAT {
                    return Err(unavailable(format!(
                        "{} was written by a newer Codeg",
                        path.display()
                    )));
                }
                Ok(file)
            }
            Err(error) => Err(unavailable(format!(
                "{} cannot be read: {error}",
                path.display()
            ))),
        }
    }

    /// Writes `file` owner-only, its directory created owner-only if
    /// missing.
    fn write(path: &Path, file: &SecretsFile) -> Result<(), SecretBackendError> {
        if let Some(dir) = path.parent() {
            platform::create_private_dir_all(dir).map_err(|error| {
                unavailable(format!("cannot create {}: {error}", dir.display()))
            })?;
        }
        let mut out = file.clone();
        out.format = SETTINGS_FILES_FORMAT;
        atomic::write_private_json(path, &out)
            .map_err(|error| unavailable(format!("cannot write {}: {error}", path.display())))
    }
}

fn hold(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl SecretBackend for FileSecrets {
    fn get(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<Option<SecretValue>, SecretBackendError> {
        let lock = self.instance_lock(instance);
        let _held = hold(&lock);
        let file = Self::read(&self.layout.secrets_file(instance, store))?;
        Ok(file.values.get(key.as_str()).cloned())
    }

    fn set(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
        value: &SecretValue,
    ) -> Result<(), SecretBackendError> {
        let lock = self.instance_lock(instance);
        let _held = hold(&lock);
        let path = self.layout.secrets_file(instance, store);
        let mut file = Self::read(&path)?;
        file.values.insert(key.as_str().to_owned(), value.clone());
        Self::write(&path, &file)
    }

    fn delete(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<(), SecretBackendError> {
        let lock = self.instance_lock(instance);
        let _held = hold(&lock);
        let path = self.layout.secrets_file(instance, store);
        let mut file = Self::read(&path)?;
        if file.values.remove(key.as_str()).is_none() {
            return Ok(());
        }
        Self::write(&path, &file)
    }
}

/// The backend this build uses: the keyring on the desktop, files on a
/// server.
pub fn default_secret_backend(layout: &ExtensionsLayout) -> Arc<dyn SecretBackend> {
    #[cfg(feature = "tauri-runtime")]
    {
        let _ = layout;
        Arc::new(KeyringSecrets)
    }
    #[cfg(not(feature = "tauri-runtime"))]
    {
        Arc::new(FileSecrets::new(layout.clone()))
    }
}

#[cfg(any(test, feature = "test-utils"))]
pub use memory::MemorySecrets;

#[cfg(any(test, feature = "test-utils"))]
mod memory {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    use codeg_extension::ids::InstanceId;
    use codeg_extension::settings::{secret_account, SecretStore, SecretValue, SettingKey};

    use super::{SecretBackend, SecretBackendError};

    /// An in-memory backend for tests; `unreadable` makes every call fail as a
    /// denied keychain would.
    #[derive(Debug, Default)]
    pub struct MemorySecrets {
        /// `<service>/<account>` → value.
        pub values: Mutex<BTreeMap<String, SecretValue>>,
        /// Fail every call with `Unavailable`.
        pub unreadable: AtomicBool,
        /// How many times a value was read (`get`), as a keychain would be
        /// asked.
        pub reads: AtomicUsize,
    }

    impl MemorySecrets {
        fn slot(instance: &InstanceId, store: SecretStore, key: &SettingKey) -> String {
            format!(
                "{}/{}",
                store.keyring_service(),
                secret_account(instance, key)
            )
        }

        fn check(&self) -> Result<(), SecretBackendError> {
            if self.unreadable.load(Ordering::SeqCst) {
                Err(SecretBackendError::Unavailable {
                    message: "the test secret store is locked".to_owned(),
                })
            } else {
                Ok(())
            }
        }

        /// How many values are stored.
        pub fn len(&self) -> usize {
            self.values
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
        }

        /// Whether nothing is stored.
        pub fn is_empty(&self) -> bool {
            self.len() == 0
        }
    }

    impl SecretBackend for MemorySecrets {
        fn get(
            &self,
            instance: &InstanceId,
            store: SecretStore,
            key: &SettingKey,
        ) -> Result<Option<SecretValue>, SecretBackendError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.check()?;
            let values = self
                .values
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(values.get(&Self::slot(instance, store, key)).cloned())
        }

        fn set(
            &self,
            instance: &InstanceId,
            store: SecretStore,
            key: &SettingKey,
            value: &SecretValue,
        ) -> Result<(), SecretBackendError> {
            self.check()?;
            let mut values = self
                .values
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            values.insert(Self::slot(instance, store, key), value.clone());
            Ok(())
        }

        fn delete(
            &self,
            instance: &InstanceId,
            store: SecretStore,
            key: &SettingKey,
        ) -> Result<(), SecretBackendError> {
            self.check()?;
            let mut values = self
                .values
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            values.remove(&Self::slot(instance, store, key));
            Ok(())
        }
    }
}

/// The index file (missing = empty). No lock needed to read.
pub fn read_index(layout: &ExtensionsLayout) -> Result<SecretKeyIndex, InstallError> {
    let path = layout.secret_key_index_file();
    match atomic::read_if_exists(path).map_err(io_at(path))? {
        None => Ok(SecretKeyIndex::empty()),
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|error| InstallError::Storage {
            message: format!("{} cannot be read: {error}", path.display()),
        }),
    }
}

/// Writes the index atomically (it holds no secret values), under the lock.
pub fn write_index(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    index: &SecretKeyIndex,
) -> Result<(), InstallError> {
    let _ = guard;
    if index.format > SETTINGS_FILES_FORMAT {
        return Err(InstallError::Storage {
            message: "the secret key index was written by a newer Codeg".to_owned(),
        });
    }
    let path = layout.secret_key_index_file();
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        atomic::create_dir_all_durable(dir).map_err(io_at(dir))?;
    }
    let mut out = index.clone();
    out.format = SETTINGS_FILES_FORMAT;
    atomic::write_json(path, &out).map_err(io_at(path))
}

/// Whether some instance of `instance`'s extension id is pending cleanup in
/// `index` (the barrier is per extension id: the installed copy and the
/// development link alike).
fn barrier(index: &SecretKeyIndex, instance: &InstanceId) -> bool {
    index.instances.iter().any(|(other, entry)| {
        entry.pending_cleanup && other.extension_id() == instance.extension_id()
    })
}

/// Records `key` of `instance` in `store` durably before its value is
/// written. `Ok(true)` when it was new. Refuses while the instance is
/// pending cleanup ([`InstallError::PendingCleanup`]).
pub fn record_key(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
    store: SecretStore,
    key: &SettingKey,
) -> Result<bool, InstallError> {
    let mut index = read_index(layout)?;
    if barrier(&index, instance) {
        return Err(InstallError::PendingCleanup {
            id: instance.extension_id().clone(),
        });
    }
    let new = index.record(instance, store, key);
    if new {
        write_index(layout, guard, &index)?;
    }
    Ok(new)
}

/// Whether `instance` (or, for the barrier, any instance of the same
/// extension id) waits for its cleanup.
pub fn is_pending_cleanup(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
) -> Result<bool, InstallError> {
    Ok(barrier(&read_index(layout)?, instance))
}

/// The keys of `store` the index lists for `instance` (the "which secret
/// keys are set" candidates; the backend says which really have a value).
pub fn recorded_keys(
    index: &SecretKeyIndex,
    instance: &InstanceId,
    store: SecretStore,
) -> Vec<String> {
    index
        .instances
        .get(instance)
        .map(|entry| entry.keys(store).iter().cloned().collect())
        .unwrap_or_default()
}

/// Uninstall, step 1: marks `instance` pending cleanup (the cleanup log
/// entry), durably, under the lock.
pub fn begin_cleanup(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
) -> Result<(), InstallError> {
    let mut index = read_index(layout)?;
    if index.is_pending_cleanup(instance) {
        return Ok(());
    }
    index.mark_pending_cleanup(instance);
    write_index(layout, guard, &index)
}

/// Uninstall, step 2: deletes every listed key of `instance` in both
/// stores; drops the entry when all are confirmed gone. `Ok(true)` when
/// finished, `Ok(false)` when some key could not be deleted (the entry
/// stays pending).
pub fn run_cleanup(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    secrets: &dyn SecretBackend,
    instance: &InstanceId,
) -> Result<bool, InstallError> {
    let mut index = read_index(layout)?;
    if !index.instances.contains_key(instance) {
        return Ok(true);
    }
    let mut failed = false;
    for store in STORES {
        for key in recorded_keys(&index, instance, store) {
            let Ok(setting) = SettingKey::new(&key) else {
                // Never a key a value could have been written under.
                index.forget_key(instance, store, &key);
                continue;
            };
            match secrets.delete(instance, store, &setting) {
                Ok(()) => index.forget_key(instance, store, &key),
                Err(error) => {
                    failed = true;
                    tracing::warn!(
                        target: "codeg_lib::harness::extensions::secrets_index",
                        %instance,
                        "[extensions] a secret of an uninstalled extension could not be deleted yet: {error}"
                    );
                }
            }
        }
    }
    let still_listed = index.finish_cleanup(instance);
    write_index(layout, guard, &index)?;
    Ok(!failed && !still_listed)
}

/// Replays every pending cleanup (startup, before any activation; the
/// backup interface's `replay_cleanup`), under the lock the caller holds.
pub fn replay_all(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    secrets: &dyn SecretBackend,
) -> Result<CleanupReplay, InstallError> {
    let mut replay = CleanupReplay::default();
    for instance in read_index(layout)?.pending_cleanups() {
        match run_cleanup(layout, guard, secrets, &instance) {
            Ok(true) => replay.cleaned.push(instance),
            Ok(false) => replay.failed.push(CleanupFailure {
                instance,
                message: "some secrets could not be deleted yet".to_owned(),
            }),
            Err(error) => replay.failed.push(CleanupFailure {
                instance,
                message: error.to_string(),
            }),
        }
    }
    Ok(replay)
}

// ── The extension's own secrets (`secrets/*`, CCR M3-1, M3-3) ─────────

/// `secrets/get`: the value of `key` in `instance`'s own store
/// (`SecretStore::Secrets`); `Ok(None)` when it is not set, an unreadable
/// store is an error. No lock; the backend runs off the async threads.
pub async fn get_own_secret(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    key: &SettingKey,
) -> Result<Option<SecretValue>, InstallError> {
    let secrets = Arc::clone(&ctx.secrets);
    let owner = instance.clone();
    let key = key.clone();
    store::off_thread(move || {
        secrets
            .get(&owner, SecretStore::Secrets, &key)
            .map_err(InstallError::from)
    })
    .await
}

/// `secrets/set` (CCR M3-1 as amended by M3-3), all on the blocking pool:
/// takes `extensions.lock` (waiting `ctx.lock_wait`); refuses while the id
/// is pending cleanup ([`InstallError::PendingCleanup`]); refuses with
/// [`InstallError::NotFound`] when `still_current()` is false or, for
/// `Revision::Installed`, when `records.json` has no record of the id or
/// one of another revision; records `key` in the index; writes the value
/// through the installer's backend; only then releases the lock. A
/// development link needs no record. Errors never carry the value.
pub async fn set_own_secret(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    key: &SettingKey,
    value: SecretValue,
    revision: Revision,
    still_current: Box<dyn Fn() -> bool + Send>,
) -> Result<(), InstallError> {
    let layout = ctx.layout.clone();
    let wait = ctx.lock_wait;
    let secrets = Arc::clone(&ctx.secrets);
    let owner = instance.clone();
    let key = key.clone();
    store::off_thread(move || {
        let guard = store::lock_blocking(&layout, wait)?;
        if is_pending_cleanup(&layout, &owner)? {
            return Err(InstallError::PendingCleanup {
                id: owner.extension_id().clone(),
            });
        }
        let gone = || InstallError::NotFound {
            instance: owner.to_string(),
        };
        if !still_current() {
            return Err(gone());
        }
        if let Revision::Installed { content_sha256 } = &revision {
            let records = store::load_records_blocking(&layout)?;
            let same = records
                .get(owner.extension_id())
                .is_some_and(|record| record.content_sha256 == *content_sha256);
            if !same {
                return Err(gone());
            }
        }
        record_key(&layout, &guard, &owner, SecretStore::Secrets, &key)?;
        secrets.set(&owner, SecretStore::Secrets, &key, &value)?;
        drop(guard);
        Ok(())
    })
    .await
}

/// `secrets/delete`: `Ok(true)` when a value was there and is gone,
/// `Ok(false)` when there was none. The key stays in the index (a cleanup
/// counts an absent key as deleted). No `extensions.lock`.
pub async fn delete_own_secret(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    key: &SettingKey,
) -> Result<bool, InstallError> {
    let secrets = Arc::clone(&ctx.secrets);
    let owner = instance.clone();
    let key = key.clone();
    store::off_thread(move || {
        if secrets.get(&owner, SecretStore::Secrets, &key)?.is_none() {
            return Ok(false);
        }
        secrets.delete(&owner, SecretStore::Secrets, &key)?;
        Ok(true)
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use codeg_extension::testing::install::minimal_manifest_json;
    use serde_json::json;

    use super::super::store::lock_blocking;
    use super::super::transition::test_kit::{instance, with_settings, Kit};
    use super::*;

    fn layout_in(dir: &tempfile::TempDir) -> ExtensionsLayout {
        ExtensionsLayout::new(dir.path().join("data").join("extensions"))
    }

    fn key(raw: &str) -> SettingKey {
        SettingKey::new(raw).expect("key")
    }

    fn held(layout: &ExtensionsLayout) -> StoreGuard {
        lock_blocking(layout, Duration::from_secs(10)).expect("lock")
    }

    #[tokio::test]
    async fn secrets_index_records_the_key_before_the_value() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [{ "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }] }),
        );
        kit.install_manifest("board", &manifest, &[]).await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        kit.secrets.unreadable.store(true, Ordering::SeqCst);
        let written = access
            .write_secret(
                &board,
                &view.target,
                &key("token"),
                Some(SecretValue::new("s3cret")),
            )
            .await;
        assert!(written.is_err(), "the value write failed");
        let index = read_index(kit.layout()).expect("index");
        assert_eq!(
            recorded_keys(&index, &board, SecretStore::Settings),
            ["token"],
            "the key was recorded before the value"
        );
    }

    #[test]
    fn secrets_index_concurrent_appends_lose_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let writers: Vec<_> = ["acme.one", "acme.two"]
            .into_iter()
            .map(|raw| {
                let layout = layout.clone();
                let owner = instance(raw);
                thread::spawn(move || {
                    for n in 0..50 {
                        let guard = held(&layout);
                        record_key(
                            &layout,
                            &guard,
                            &owner,
                            SecretStore::Settings,
                            &key(&format!("k{n}")),
                        )
                        .expect("record");
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().expect("writer");
        }
        let index = read_index(&layout).expect("index");
        for raw in ["acme.one", "acme.two"] {
            assert_eq!(
                recorded_keys(&index, &instance(raw), SecretStore::Settings).len(),
                50
            );
        }
    }

    #[test]
    fn secrets_index_cleanup_drops_the_entry_only_when_every_key_is_gone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let secrets = MemorySecrets::default();
        let board = instance("acme.board");
        let guard = held(&layout);
        for (store, raw) in [
            (SecretStore::Settings, "token"),
            (SecretStore::Secrets, "cache"),
        ] {
            record_key(&layout, &guard, &board, store, &key(raw)).expect("record");
            secrets
                .set(&board, store, &key(raw), &SecretValue::new("v"))
                .expect("set");
        }
        begin_cleanup(&layout, &guard, &board).expect("begin");
        secrets.unreadable.store(true, Ordering::SeqCst);
        assert!(!run_cleanup(&layout, &guard, &secrets, &board).expect("cleanup"));
        assert!(is_pending_cleanup(&layout, &board).expect("pending"));
        secrets.unreadable.store(false, Ordering::SeqCst);
        let replay = replay_all(&layout, &guard, &secrets).expect("replay");
        assert_eq!(replay.cleaned, std::slice::from_ref(&board));
        assert!(replay.is_clean());
        assert!(secrets.is_empty());
        assert!(read_index(&layout).expect("index").instances.is_empty());
    }

    #[test]
    fn secrets_index_pending_cleanup_blocks_secret_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let guard = held(&layout);
        let board = instance("acme.board");
        begin_cleanup(&layout, &guard, &board).expect("begin");
        for owner in [board, instance("dev:acme.board")] {
            let refused = record_key(
                &layout,
                &guard,
                &owner,
                SecretStore::Settings,
                &key("token"),
            );
            assert!(matches!(refused, Err(InstallError::PendingCleanup { .. })));
        }
        let other = record_key(
            &layout,
            &guard,
            &instance("acme.other"),
            SecretStore::Settings,
            &key("token"),
        );
        assert!(other.expect("another id writes"), "a new key");
    }

    #[test]
    fn secrets_index_replay_does_not_delete_values_written_after_reinstall() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let secrets = MemorySecrets::default();
        let board = instance("acme.board");
        let guard = held(&layout);
        record_key(&layout, &guard, &board, SecretStore::Settings, &key("old")).expect("record");
        secrets
            .set(
                &board,
                SecretStore::Settings,
                &key("old"),
                &SecretValue::new("1"),
            )
            .expect("set");
        // The uninstall could not finish: the entry stays pending.
        begin_cleanup(&layout, &guard, &board).expect("begin");
        secrets.unreadable.store(true, Ordering::SeqCst);
        assert!(!run_cleanup(&layout, &guard, &secrets, &board).expect("cleanup"));
        secrets.unreadable.store(false, Ordering::SeqCst);
        // The reinstall replays it first, then writes a new value.
        assert!(replay_all(&layout, &guard, &secrets)
            .expect("replay")
            .is_clean());
        record_key(&layout, &guard, &board, SecretStore::Settings, &key("new")).expect("record");
        secrets
            .set(
                &board,
                SecretStore::Settings,
                &key("new"),
                &SecretValue::new("2"),
            )
            .expect("set");
        // A later replay finds nothing pending.
        assert!(replay_all(&layout, &guard, &secrets)
            .expect("replay")
            .cleaned
            .is_empty());
        assert_eq!(
            secrets
                .get(&board, SecretStore::Settings, &key("new"))
                .expect("get")
                .map(SecretValue::into_inner),
            Some("2".to_owned())
        );
    }

    #[test]
    fn secrets_index_lives_outside_the_extensions_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        assert!(!layout.secret_key_index_file().starts_with(layout.root()));
        let board = instance("acme.board");
        {
            let guard = held(&layout);
            begin_cleanup(&layout, &guard, &board).expect("begin");
        }
        // A restore replaces the whole root.
        std::fs::remove_dir_all(layout.root()).ok();
        std::fs::create_dir_all(layout.root()).expect("root");
        assert!(is_pending_cleanup(&layout, &board).expect("still pending"));
    }

    #[cfg(unix)]
    #[test]
    fn secrets_index_file_backend_creates_owner_only_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = layout_in(&dir);
        let files = FileSecrets::new(layout.clone());
        let board = instance("acme.board");
        files
            .set(
                &board,
                SecretStore::Settings,
                &key("token"),
                &SecretValue::new("s3cret"),
            )
            .expect("set");
        let path = layout.secrets_file(&board, SecretStore::Settings);
        let mode = |path: &std::path::Path| {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&layout.data_dir(&board)), 0o700);
        assert_eq!(
            files
                .get(&board, SecretStore::Settings, &key("token"))
                .expect("get")
                .map(SecretValue::into_inner),
            Some("s3cret".to_owned())
        );

        std::fs::write(&path, b"not json").expect("corrupt");
        let refused = files.set(
            &board,
            SecretStore::Settings,
            &key("other"),
            &SecretValue::new("x"),
        );
        assert!(refused.is_err(), "an unreadable file refuses the write");
        assert_eq!(std::fs::read(&path).expect("read"), b"not json");
    }

    #[test]
    fn secrets_index_keyring_and_secrets_stores_are_separate() {
        let secrets = MemorySecrets::default();
        let board = instance("acme.board");
        secrets
            .set(
                &board,
                SecretStore::Settings,
                &key("token"),
                &SecretValue::new("a"),
            )
            .expect("set");
        secrets
            .set(
                &board,
                SecretStore::Secrets,
                &key("token"),
                &SecretValue::new("b"),
            )
            .expect("set");
        secrets
            .delete(&board, SecretStore::Settings, &key("token"))
            .expect("delete");
        assert_eq!(
            secrets
                .get(&board, SecretStore::Settings, &key("token"))
                .expect("get"),
            None
        );
        assert_eq!(
            secrets
                .get(&board, SecretStore::Secrets, &key("token"))
                .expect("get")
                .map(SecretValue::into_inner),
            Some("b".to_owned())
        );
        // The keyring backend keeps them under two services, one account.
        assert_ne!(
            SecretStore::Settings.keyring_service(),
            SecretStore::Secrets.keyring_service()
        );
        assert_eq!(secret_account(&board, &key("token")), "acme.board:token");
    }

    fn own(raw: &str) -> SecretValue {
        SecretValue::new(raw)
    }

    #[tokio::test]
    async fn secrets_index_own_secrets_round_trip_and_go_at_uninstall() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        let revision = Revision::Installed {
            content_sha256: kit.record("acme.board").content_sha256,
        };
        assert_eq!(
            get_own_secret(&kit.ctx, &board, &key("token"))
                .await
                .expect("get"),
            None
        );
        set_own_secret(
            &kit.ctx,
            &board,
            &key("token"),
            own("s3cret"),
            revision.clone(),
            Box::new(|| true),
        )
        .await
        .expect("set");
        let index = read_index(kit.layout()).expect("index");
        assert_eq!(
            recorded_keys(&index, &board, SecretStore::Secrets),
            ["token"]
        );
        assert_eq!(
            get_own_secret(&kit.ctx, &board, &key("token"))
                .await
                .expect("get")
                .map(SecretValue::into_inner),
            Some("s3cret".to_owned())
        );
        assert!(delete_own_secret(&kit.ctx, &board, &key("token"))
            .await
            .expect("delete"));
        assert!(!delete_own_secret(&kit.ctx, &board, &key("token"))
            .await
            .expect("again"));
        set_own_secret(
            &kit.ctx,
            &board,
            &key("token"),
            own("s3cret"),
            revision,
            Box::new(|| true),
        )
        .await
        .expect("set again");
        kit.installer
            .uninstall(&crate::harness::extensions::transition::test_kit::id(
                "acme.board",
            ))
            .await
            .expect("uninstall");
        assert!(kit.secrets.is_empty(), "the uninstall deleted it");
    }

    #[tokio::test]
    async fn secrets_index_own_secret_write_needs_a_caller_that_still_stands() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        let current = kit.record("acme.board").content_sha256;
        let installed = |content| Revision::Installed {
            content_sha256: content,
        };
        let refused = |result: Result<(), InstallError>| match result {
            Err(error) => {
                assert!(!error.to_string().contains("s3cret"), "{error}");
                error
            }
            Ok(()) => panic!("the write was refused"),
        };

        // This host revoked the caller.
        let error = refused(
            set_own_secret(
                &kit.ctx,
                &board,
                &key("a"),
                own("s3cret"),
                installed(current.clone()),
                Box::new(|| false),
            )
            .await,
        );
        assert!(matches!(error, InstallError::NotFound { .. }));
        // Another revision is installed now.
        let other = codeg_extension::ids::ContentSha256::new("f".repeat(64)).expect("hex");
        let error = refused(
            set_own_secret(
                &kit.ctx,
                &board,
                &key("a"),
                own("s3cret"),
                installed(other),
                Box::new(|| true),
            )
            .await,
        );
        assert!(matches!(error, InstallError::NotFound { .. }));
        assert!(kit.secrets.is_empty(), "nothing written");
        assert!(read_index(kit.layout())
            .expect("index")
            .instances
            .is_empty());

        // A development link needs no record.
        let dev = instance("dev:acme.other");
        set_own_secret(
            &kit.ctx,
            &dev,
            &key("a"),
            own("v"),
            Revision::Dev {
                link_generation: codeg_extension::ids::LinkGeneration::new(1),
            },
            Box::new(|| true),
        )
        .await
        .expect("a link writes");

        // Pending cleanup: refused.
        {
            let guard = lock_blocking(kit.layout(), Duration::from_secs(5)).expect("lock");
            begin_cleanup(kit.layout(), &guard, &board).expect("pending");
        }
        let error = refused(
            set_own_secret(
                &kit.ctx,
                &board,
                &key("a"),
                own("s3cret"),
                installed(current),
                Box::new(|| true),
            )
            .await,
        );
        assert!(matches!(error, InstallError::PendingCleanup { .. }));
    }
}
