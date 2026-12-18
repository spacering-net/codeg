//! This Host's relay identity and the self-hosted relays' access keys.
//!
//! The identity (an Ed25519 key for relay logins and SpaceRing registration,
//! an X25519 key for Noise) is made the first time relay access is turned on
//! and kept as the secret `relay-identity` of `keyring_store`: the OS keychain
//! on the desktop, the owner-only `tokens.json` of the data directory on
//! codeg-server. The value is the b64u of `HostIdentity::to_secret_bytes`.
//! Resetting it gives the Host a new `hostId` and Noise key, so every paired
//! device has to pair again.
//!
//! A self-hosted relay's access key never goes into the database; it is the
//! secret `relay-key:<endpoint id>` of the same store.
//!
//! The Web Push (VAPID) key is the secret `relay-vapid` of the same store:
//! the b64u of its PKCS#8 document, made the first time a device asks for
//! it. Resetting the identity keeps it: the reset removes every device, and
//! with them every push subscription, so nothing made under the old
//! identity can use it any more.
//!
//! The store's calls block (a keychain may prompt), so they run on the
//! blocking pool. A store that does not answer is an error, never "nothing
//! stored": reading a denied keychain prompt as "no identity" would replace
//! the identity every device paired with.

use std::sync::{Arc, Mutex, OnceLock};

use codeg_relay_proto::{b64u_decode, b64u_encode, HostIdentity};

use crate::relay::push::vapid::VapidKey;

/// `keyring_store` secret name of the Host identity.
pub const IDENTITY_SECRET: &str = "relay-identity";

/// `keyring_store` secret name of the Web Push (VAPID) key.
pub const VAPID_SECRET: &str = "relay-vapid";

/// `keyring_store` secret name of a self-hosted relay's access key, by the
/// `relay_endpoint` row id.
pub fn relay_key_secret(endpoint_id: i32) -> String {
    format!("relay-key:{endpoint_id}")
}

/// Where the secrets live. The process uses `keyring_store`; tests use
/// memory.
pub trait SecretBackend: Send + Sync + 'static {
    /// `Ok(None)`: nothing stored under `name`. `Err`: the store did not answer.
    fn get(&self, name: &str) -> Result<Option<String>, String>;
    fn set(&self, name: &str, value: &str) -> Result<(), String>;
    /// Deleting what is not there succeeds.
    fn delete(&self, name: &str) -> Result<(), String>;
}

/// `keyring_store`'s named secrets: OS keychain on the desktop, `tokens.json`
/// on codeg-server.
pub struct KeyringBackend;

impl SecretBackend for KeyringBackend {
    fn get(&self, name: &str) -> Result<Option<String>, String> {
        crate::keyring_store::get_secret(name)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        crate::keyring_store::set_secret(name, value)
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        crate::keyring_store::delete_secret(name)
    }
}

/// The identity and access keys over one [`SecretBackend`], with the identity
/// cached once read.
pub struct IdentityStore {
    backend: Arc<dyn SecretBackend>,
    cached: Arc<Mutex<Option<Arc<HostIdentity>>>>,
    /// Serializes load-or-create and reset, so two callers never make two
    /// identities.
    op: Arc<tokio::sync::Mutex<()>>,
    vapid: Mutex<Option<Arc<VapidKey>>>,
    /// Serializes the VAPID key's load-or-create.
    vapid_op: tokio::sync::Mutex<()>,
}

impl IdentityStore {
    pub fn new(backend: Arc<dyn SecretBackend>) -> Self {
        IdentityStore {
            backend,
            cached: Arc::new(Mutex::new(None)),
            op: Arc::new(tokio::sync::Mutex::new(())),
            vapid: Mutex::new(None),
            vapid_op: tokio::sync::Mutex::new(()),
        }
    }

    /// The identity read or made earlier in this process, if any.
    pub fn cached(&self) -> Option<Arc<HostIdentity>> {
        self.cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_cached(&self, identity: Option<Arc<HostIdentity>>) {
        store_cached(&self.cached, identity);
    }

    /// The stored identity, without making one (`Ok(None)`: relay access was
    /// never turned on here).
    pub async fn load(&self) -> Result<Option<Arc<HostIdentity>>, String> {
        if let Some(identity) = self.cached() {
            return Ok(Some(identity));
        }
        let _op = self.op.lock().await;
        self.load_locked().await
    }

    async fn load_locked(&self) -> Result<Option<Arc<HostIdentity>>, String> {
        if let Some(identity) = self.cached() {
            return Ok(Some(identity));
        }
        let stored = self.blocking_get(IDENTITY_SECRET.to_string()).await?;
        let Some(text) = stored else {
            return Ok(None);
        };
        let identity = Arc::new(decode_identity(&text)?);
        self.set_cached(Some(identity.clone()));
        Ok(Some(identity))
    }

    /// The stored identity, or a new one stored first.
    pub async fn load_or_create(&self) -> Result<Arc<HostIdentity>, String> {
        if let Some(identity) = self.cached() {
            return Ok(identity);
        }
        let _op = self.op.lock().await;
        if let Some(identity) = self.load_locked().await? {
            return Ok(identity);
        }
        let identity = Arc::new(new_identity()?);
        self.blocking_set(IDENTITY_SECRET.to_string(), encode_identity(&identity))
            .await?;
        tracing::info!(host_id = %identity.host_id(), "[relay] created the relay identity");
        self.set_cached(Some(identity.clone()));
        Ok(identity)
    }

    /// Replaces the identity with a new one (stored before it is used).
    ///
    /// Once the write has started it finishes, and the cache follows it,
    /// even if the caller stops waiting: the store and the cache never hold
    /// two different identities.
    pub async fn reset(&self) -> Result<Arc<HostIdentity>, String> {
        let op = self.op.clone().lock_owned().await;
        let identity = Arc::new(new_identity()?);
        let backend = self.backend.clone();
        let cached = self.cached.clone();
        let write = tokio::task::spawn_blocking(move || -> Result<Arc<HostIdentity>, String> {
            // Held until the cache is updated.
            let _op = op;
            backend.set(IDENTITY_SECRET, &encode_identity(&identity))?;
            tracing::info!(host_id = %identity.host_id(), "[relay] reset the relay identity");
            store_cached(&cached, Some(identity.clone()));
            Ok(identity)
        });
        write
            .await
            .map_err(|error| format!("secret store task failed: {error}"))?
    }

    /// The access key of the self-hosted relay `endpoint_id`.
    pub async fn relay_key(&self, endpoint_id: i32) -> Result<Option<String>, String> {
        self.blocking_get(relay_key_secret(endpoint_id)).await
    }

    pub async fn set_relay_key(&self, endpoint_id: i32, key: &str) -> Result<(), String> {
        self.blocking_set(relay_key_secret(endpoint_id), key.to_string())
            .await
    }

    pub async fn delete_relay_key(&self, endpoint_id: i32) -> Result<(), String> {
        let backend = self.backend.clone();
        let name = relay_key_secret(endpoint_id);
        tokio::task::spawn_blocking(move || backend.delete(&name))
            .await
            .map_err(|error| format!("secret store task failed: {error}"))?
    }

    /// The VAPID key, made and stored the first time. A stored key that
    /// cannot be read is an error, never replaced: the browsers' push
    /// subscriptions are bound to it.
    pub async fn vapid_key(&self) -> Result<Arc<VapidKey>, String> {
        if let Some(key) = self.cached_vapid() {
            return Ok(key);
        }
        let _op = self.vapid_op.lock().await;
        if let Some(key) = self.cached_vapid() {
            return Ok(key);
        }
        let key = match self.blocking_get(VAPID_SECRET.to_string()).await? {
            Some(text) => {
                let pkcs8 = b64u_decode(text.trim())
                    .map_err(|_| "the stored push key is not one Codeg wrote".to_string())?;
                VapidKey::from_pkcs8(&pkcs8)?
            }
            None => {
                let (key, pkcs8) = VapidKey::generate()?;
                self.blocking_set(VAPID_SECRET.to_string(), b64u_encode(pkcs8))
                    .await?;
                tracing::info!("[relay] created the push key");
                key
            }
        };
        let key = Arc::new(key);
        *self
            .vapid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(key.clone());
        Ok(key)
    }

    fn cached_vapid(&self) -> Option<Arc<VapidKey>> {
        self.vapid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn blocking_get(&self, name: String) -> Result<Option<String>, String> {
        let backend = self.backend.clone();
        tokio::task::spawn_blocking(move || backend.get(&name))
            .await
            .map_err(|error| format!("secret store task failed: {error}"))?
    }

    async fn blocking_set(&self, name: String, value: String) -> Result<(), String> {
        let backend = self.backend.clone();
        tokio::task::spawn_blocking(move || backend.set(&name, &value))
            .await
            .map_err(|error| format!("secret store task failed: {error}"))?
    }
}

fn store_cached(cached: &Mutex<Option<Arc<HostIdentity>>>, identity: Option<Arc<HostIdentity>>) {
    *cached
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = identity;
}

fn new_identity() -> Result<HostIdentity, String> {
    HostIdentity::generate().map_err(|error| format!("could not make a relay identity: {error}"))
}

/// Overwrites `bytes` with zeros in a way the compiler keeps: key material
/// copied out for encoding or decoding does not linger in freed memory.
pub(crate) fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, exclusive reference to one `u8`.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn encode_identity(identity: &HostIdentity) -> String {
    let mut bytes = identity.to_secret_bytes();
    let text = b64u_encode(bytes);
    wipe(&mut bytes);
    text
}

fn decode_identity(text: &str) -> Result<HostIdentity, String> {
    let mut bytes = b64u_decode(text.trim())
        .map_err(|_| "the stored relay identity is not one Codeg wrote".to_string())?;
    let identity = HostIdentity::from_secret_bytes(&bytes)
        .map_err(|error| format!("the stored relay identity cannot be used: {error}"));
    wipe(&mut bytes);
    identity
}

/// This process's identity store, over `keyring_store`.
pub fn identity_store() -> &'static IdentityStore {
    static STORE: OnceLock<IdentityStore> = OnceLock::new();
    STORE.get_or_init(|| IdentityStore::new(Arc::new(KeyringBackend)))
}

/// [`IdentityStore::load_or_create`] of [`identity_store`].
pub async fn load_or_create() -> Result<Arc<HostIdentity>, String> {
    identity_store().load_or_create().await
}

/// [`IdentityStore::load`] of [`identity_store`].
pub async fn load_existing() -> Result<Option<Arc<HostIdentity>>, String> {
    identity_store().load().await
}

/// [`IdentityStore::reset`] of [`identity_store`].
pub async fn reset() -> Result<Arc<HostIdentity>, String> {
    identity_store().reset().await
}

/// [`IdentityStore::cached`] of [`identity_store`].
pub fn cached() -> Option<Arc<HostIdentity>> {
    identity_store().cached()
}

/// [`IdentityStore::vapid_key`] of [`identity_store`].
pub async fn vapid_key() -> Result<Arc<VapidKey>, String> {
    identity_store().vapid_key().await
}

/// [`IdentityStore::relay_key`] of [`identity_store`].
pub async fn read_relay_key(endpoint_id: i32) -> Result<Option<String>, String> {
    identity_store().relay_key(endpoint_id).await
}

/// [`IdentityStore::set_relay_key`] of [`identity_store`].
pub async fn write_relay_key(endpoint_id: i32, key: &str) -> Result<(), String> {
    identity_store().set_relay_key(endpoint_id, key).await
}

/// [`IdentityStore::delete_relay_key`] of [`identity_store`].
pub async fn delete_relay_key(endpoint_id: i32) -> Result<(), String> {
    identity_store().delete_relay_key(endpoint_id).await
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// Secrets in memory; `failing` makes every call answer an error, like a
    /// denied keychain prompt.
    #[derive(Default)]
    struct MemoryBackend {
        values: Mutex<HashMap<String, String>>,
        failing: AtomicBool,
    }

    impl MemoryBackend {
        fn value(&self, name: &str) -> Option<String> {
            self.values.lock().unwrap().get(name).cloned()
        }
    }

    impl SecretBackend for MemoryBackend {
        fn get(&self, name: &str) -> Result<Option<String>, String> {
            if self.failing.load(Ordering::SeqCst) {
                return Err("denied".into());
            }
            Ok(self.value(name))
        }

        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            if self.failing.load(Ordering::SeqCst) {
                return Err("denied".into());
            }
            self.values
                .lock()
                .unwrap()
                .insert(name.to_string(), value.to_string());
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            if self.failing.load(Ordering::SeqCst) {
                return Err("denied".into());
            }
            self.values.lock().unwrap().remove(name);
            Ok(())
        }
    }

    #[tokio::test]
    async fn an_identity_is_made_once_and_read_back() {
        let backend = Arc::new(MemoryBackend::default());
        let store = IdentityStore::new(backend.clone());
        assert!(store.load().await.unwrap().is_none());
        assert!(store.cached().is_none());

        let made = store.load_or_create().await.unwrap();
        let again = store.load_or_create().await.unwrap();
        assert_eq!(made.host_id(), again.host_id());
        let stored = backend.value(IDENTITY_SECRET).expect("stored");
        assert_eq!(stored, b64u_encode(made.to_secret_bytes()));

        // A new process (a new store over the same secrets) reads it.
        let other = IdentityStore::new(backend.clone());
        let read = other.load().await.unwrap().expect("stored identity");
        assert_eq!(read.host_id(), made.host_id());
        assert_eq!(read.noise_pk(), made.noise_pk());
    }

    #[tokio::test]
    async fn concurrent_first_use_makes_one_identity() {
        let backend = Arc::new(MemoryBackend::default());
        let store = Arc::new(IdentityStore::new(backend.clone()));
        let a = tokio::spawn({
            let store = store.clone();
            async move { store.load_or_create().await.unwrap() }
        });
        let b = tokio::spawn({
            let store = store.clone();
            async move { store.load_or_create().await.unwrap() }
        });
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        assert_eq!(a.host_id(), b.host_id());
    }

    #[tokio::test]
    async fn reset_replaces_the_identity() {
        let backend = Arc::new(MemoryBackend::default());
        let store = IdentityStore::new(backend.clone());
        let first = store.load_or_create().await.unwrap();
        let second = store.reset().await.unwrap();
        assert_ne!(first.host_id(), second.host_id());
        assert_eq!(store.cached().unwrap().host_id(), second.host_id());
        let reread = IdentityStore::new(backend).load().await.unwrap().unwrap();
        assert_eq!(reread.host_id(), second.host_id());
    }

    /// A [`MemoryBackend`] whose writes wait until the test lets them go.
    struct GatedBackend {
        inner: MemoryBackend,
        entered: Mutex<std::sync::mpsc::Sender<()>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl SecretBackend for GatedBackend {
        fn get(&self, name: &str) -> Result<Option<String>, String> {
            self.inner.get(name)
        }

        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            let _ = self.entered.lock().unwrap().send(());
            let _ = self.release.lock().unwrap().recv();
            self.inner.set(name, value)
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            self.inner.delete(name)
        }
    }

    #[tokio::test]
    async fn a_reset_whose_caller_stops_waiting_still_updates_the_cache() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let backend = Arc::new(GatedBackend {
            inner: MemoryBackend::default(),
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        let first = new_identity().unwrap();
        backend
            .inner
            .set(IDENTITY_SECRET, &encode_identity(&first))
            .unwrap();
        let store = IdentityStore::new(backend.clone());
        let loaded = store.load().await.unwrap().unwrap();
        assert_eq!(loaded.host_id(), first.host_id());

        {
            let mut reset = std::pin::pin!(store.reset());
            let entered = tokio::task::spawn_blocking(move || entered_rx.recv());
            tokio::select! {
                _ = &mut reset => panic!("the reset finished before its write was let go"),
                _ = entered => {}
            }
            // The caller gives up while the write is pending.
        }
        release_tx.send(()).unwrap();

        // The write finishes and the cache follows it.
        let _op = store.op.lock().await;
        let cached = store.cached().unwrap();
        assert_ne!(cached.host_id(), first.host_id());
        assert_eq!(
            backend.inner.value(IDENTITY_SECRET),
            Some(encode_identity(&cached))
        );
    }

    #[tokio::test]
    async fn an_unanswering_store_is_an_error_and_nothing_is_overwritten() {
        let backend = Arc::new(MemoryBackend::default());
        let first = IdentityStore::new(backend.clone())
            .load_or_create()
            .await
            .unwrap();
        backend.failing.store(true, Ordering::SeqCst);
        let store = IdentityStore::new(backend.clone());
        assert!(store.load_or_create().await.is_err());
        assert!(store.load().await.is_err());
        backend.failing.store(false, Ordering::SeqCst);
        let kept = store.load_or_create().await.unwrap();
        assert_eq!(kept.host_id(), first.host_id());
    }

    #[tokio::test]
    async fn a_corrupt_identity_is_an_error_and_kept() {
        let backend = Arc::new(MemoryBackend::default());
        backend.set(IDENTITY_SECRET, "not-an-identity!").unwrap();
        let store = IdentityStore::new(backend.clone());
        assert!(store.load_or_create().await.is_err());
        assert_eq!(
            backend.value(IDENTITY_SECRET).as_deref(),
            Some("not-an-identity!")
        );
        // Resetting is how the person gets out of it.
        let fresh = store.reset().await.unwrap();
        assert_eq!(
            store.load().await.unwrap().unwrap().host_id(),
            fresh.host_id()
        );
    }

    #[tokio::test]
    async fn the_push_key_is_made_once_and_survives_a_reset() {
        let backend = Arc::new(MemoryBackend::default());
        let store = IdentityStore::new(backend.clone());
        let made = store.vapid_key().await.unwrap();
        let again = store.vapid_key().await.unwrap();
        assert_eq!(made.public_key(), again.public_key());
        assert!(backend.value(VAPID_SECRET).is_some());

        store.load_or_create().await.unwrap();
        store.reset().await.unwrap();
        let other = IdentityStore::new(backend.clone());
        assert_eq!(
            other.vapid_key().await.unwrap().public_key(),
            made.public_key()
        );
    }

    #[tokio::test]
    async fn an_unreadable_push_key_is_an_error_and_kept() {
        let backend = Arc::new(MemoryBackend::default());
        backend.set(VAPID_SECRET, "not-a-key!").unwrap();
        let store = IdentityStore::new(backend.clone());
        assert!(store.vapid_key().await.is_err());
        assert_eq!(backend.value(VAPID_SECRET).as_deref(), Some("not-a-key!"));

        backend.values.lock().unwrap().clear();
        backend.failing.store(true, Ordering::SeqCst);
        assert!(store.vapid_key().await.is_err());
        assert!(backend.value(VAPID_SECRET).is_none());
    }

    #[test]
    fn wipe_zeroes_and_the_encoding_still_round_trips() {
        let mut bytes = [7u8; 65];
        wipe(&mut bytes);
        assert!(bytes.iter().all(|byte| *byte == 0));
        let identity = new_identity().unwrap();
        let back = decode_identity(&encode_identity(&identity)).unwrap();
        assert_eq!(back.host_id(), identity.host_id());
    }

    #[tokio::test]
    async fn access_keys_round_trip_per_endpoint() {
        let backend = Arc::new(MemoryBackend::default());
        let store = IdentityStore::new(backend.clone());
        assert_eq!(store.relay_key(3).await.unwrap(), None);
        store.set_relay_key(3, "crk_three").await.unwrap();
        store.set_relay_key(4, "crk_four").await.unwrap();
        assert_eq!(backend.value("relay-key:3").as_deref(), Some("crk_three"));
        assert_eq!(
            store.relay_key(4).await.unwrap().as_deref(),
            Some("crk_four")
        );
        store.delete_relay_key(3).await.unwrap();
        store.delete_relay_key(3).await.unwrap();
        assert_eq!(store.relay_key(3).await.unwrap(), None);
        assert_eq!(
            store.relay_key(4).await.unwrap().as_deref(),
            Some("crk_four")
        );
    }
}
