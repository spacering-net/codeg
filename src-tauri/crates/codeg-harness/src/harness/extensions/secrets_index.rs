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
use std::sync::{Arc, Mutex};

use codeg_extension::ids::InstanceId;
use codeg_extension::install::CleanupReplay;
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::settings::{SecretKeyIndex, SecretStore, SecretValue, SettingKey};
use codeg_extension::ExtError;

use super::store::StoreGuard;
use super::InstallError;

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
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, store, key);
        Err(ExtError::not_implemented("I0").into())
    }

    fn set(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
        value: &SecretValue,
    ) -> Result<(), SecretBackendError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, store, key, value);
        Err(ExtError::not_implemented("I0").into())
    }

    fn delete(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<(), SecretBackendError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, store, key);
        Err(ExtError::not_implemented("I0").into())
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

impl SecretBackend for FileSecrets {
    fn get(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<Option<SecretValue>, SecretBackendError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, store, key);
        Err(ExtError::not_implemented("I0").into())
    }

    fn set(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
        value: &SecretValue,
    ) -> Result<(), SecretBackendError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, store, key, value);
        Err(ExtError::not_implemented("I0").into())
    }

    fn delete(
        &self,
        instance: &InstanceId,
        store: SecretStore,
        key: &SettingKey,
    ) -> Result<(), SecretBackendError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, store, key);
        Err(ExtError::not_implemented("I0").into())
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
    use std::sync::atomic::{AtomicBool, Ordering};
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
    // NOT_IMPLEMENTED(I0)
    let _ = layout;
    Err(ExtError::not_implemented("I0").into())
}

/// Writes the index atomically (it holds no secret values), under the lock.
pub fn write_index(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    index: &SecretKeyIndex,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, index);
    Err(ExtError::not_implemented("I0").into())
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
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, instance, store, key);
    Err(ExtError::not_implemented("I0").into())
}

/// Whether `instance` (or, for the barrier, any instance of the same
/// extension id) waits for its cleanup.
pub fn is_pending_cleanup(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
) -> Result<bool, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, instance);
    Err(ExtError::not_implemented("I0").into())
}

/// The keys of `store` the index lists for `instance` (the "which secret
/// keys are set" candidates; the backend says which really have a value).
pub fn recorded_keys(
    index: &SecretKeyIndex,
    instance: &InstanceId,
    store: SecretStore,
) -> Vec<String> {
    // NOT_IMPLEMENTED(I0)
    let _ = (index, instance, store);
    Vec::new()
}

/// Uninstall, step 1: marks `instance` pending cleanup (the cleanup log
/// entry), durably, under the lock.
pub fn begin_cleanup(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, instance);
    Err(ExtError::not_implemented("I0").into())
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
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, secrets, instance);
    Err(ExtError::not_implemented("I0").into())
}

/// Replays every pending cleanup (startup, before any activation; the
/// backup interface's `replay_cleanup`), under the lock the caller holds.
pub fn replay_all(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    secrets: &dyn SecretBackend,
) -> Result<CleanupReplay, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, guard, secrets);
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_records_the_key_before_the_value() {
        // A backend that fails `set`: after write_secret fails, the index
        // already lists the key (so an uninstall still deletes a value that
        // may have been written).
    }

    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_concurrent_appends_lose_nothing() {
        // §11.10 状态切换 "并发写密钥不丢数据": two threads record keys of
        // two extensions 50 times each under the lock: the index lists all
        // 100.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_cleanup_drops_the_entry_only_when_every_key_is_gone() {
        // MemorySecrets made unreadable during run_cleanup: Ok(false), the
        // entry stays pending; readable again: replay_all cleans it.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_pending_cleanup_blocks_secret_writes() {
        // record_key for a pending instance is `PendingCleanup`.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_replay_does_not_delete_values_written_after_reinstall() {
        // Uninstall leaves a pending entry; reinstall replays it first; a key
        // written after the reinstall survives a later replay.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_lives_outside_the_extensions_root() {
        // layout.secret_key_index_file() is not under layout.root(); a
        // restore that replaces the root keeps the pending entries.
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_file_backend_creates_owner_only_files() {
        // FileSecrets.set creates data/<id>/settings-secrets.json 0600 and
        // its directory 0700 from the start; an unreadable file refuses the
        // write instead of overwriting it.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn secrets_index_keyring_and_secrets_stores_are_separate() {
        // The same key in SecretStore::Settings and SecretStore::Secrets are
        // two values; deleting one leaves the other.
    }
}
