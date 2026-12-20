//! Keeping every computer's push subscription what it should be ([`Goal`]):
//! subscribed with this phone's current handle and the computer's own key
//! while its switch is on and the phone allows notifications; unsubscribed
//! when the switch is off or notifications are not allowed.
//!
//! The phone notes what each computer was given (`HostPush::synced`, by
//! fingerprints), so a computer needs a call only when something changed:
//! a new push address or a handle registered again (every computer then
//! gets the new handle), a new key, notifications turned off or on in the
//! system's settings. The computer on screen is also asked each time the
//! app comes back ([`PushSync::sync_all`]'s `first`), which catches a
//! subscription the computer dropped (the gateway reported the handle dead,
//! a restored database).
//!
//! What the phone means to do is noted before a computer is asked, and what
//! it did once the computer answered: a computer that may hold a
//! subscription keeps a `synced` mark (an unconfirmed one, which is never
//! current, when there was none) until it says it holds none. A save that
//! fails, or an app stopped halfway, so leaves the next sync something to
//! finish: it never leaves a computer sending to a phone that thinks it is
//! not, nor makes a new key for a computer that was turned off.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use url::Url;

use super::computer::{self, Link, NativeSubscription, Status};
use super::keys::{HostKey, KeyRing};
use super::registration::Registration;
use super::{gateway, DeviceState, Permission, PushError, PushToken};
use crate::hosts::{HostPush, HostRecord, HostStoreError, PushSynced};
use crate::secrets::{SecretError, SecretStore};

/// Computers synced at once in the background.
const CONCURRENT_SYNCS: usize = 2;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the sync needs of the app: its computers, and a way to each.
pub trait PushHosts: Send + Sync {
    /// The computers as listed now.
    fn records(&self) -> Vec<HostRecord>;

    fn record(&self, id: &str) -> Option<HostRecord> {
        self.records().into_iter().find(|record| record.id == id)
    }

    /// Keeps `push` as the computer's push state (a computer removed
    /// meanwhile is not an error).
    fn save_push(&self, id: &str, push: HostPush) -> Result<(), HostStoreError>;

    /// A way to the computer now, by the route it is reached by.
    fn link<'a>(&'a self, record: &'a HostRecord) -> BoxFuture<'a, Result<Link, PushError>>;

    /// Done with `record`'s link: a relay tunnel opened for the sync alone
    /// may close.
    fn release(&self, _record: &HostRecord) {}
}

/// What a computer's subscription should be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Goal {
    /// Subscribed with the handle registered for this address.
    Subscribed(PushToken),
    Unsubscribed,
    /// Left as it is: push is on and allowed, but the system has not given
    /// the app its address yet (iOS asks APNs at every launch). Taking that
    /// for "off" would unsubscribe every computer at each cold start.
    AsItIs,
}

impl Goal {
    pub fn of(push: &HostPush, device: &DeviceState) -> Self {
        if !push.enabled {
            return Self::Unsubscribed;
        }
        match (device.permission, &device.token) {
            (Permission::Granted, Some(token)) => Self::Subscribed(token.clone()),
            (Permission::Granted, None) => Self::AsItIs,
            // Not allowed (or never asked, as after the permission was
            // reset), or no push service: nothing could be shown.
            _ => Self::Unsubscribed,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct PushSync {
    secrets: Arc<dyn SecretStore>,
    client: reqwest::Client,
    gateway: Url,
    /// Held while the key ring is read and written back.
    keys: Mutex<()>,
    /// One registration with the gateway at a time: computers synced at
    /// once after a new address share the one handle.
    registering: tokio::sync::Mutex<()>,
    /// One sync at a time per computer (the page's switch and the
    /// background sync may meet).
    busy: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl PushSync {
    /// `client` reaches the gateway at `gateway` (its base URL,
    /// [`super::gateway_url`]).
    pub fn new(secrets: Arc<dyn SecretStore>, client: reqwest::Client, gateway: Url) -> Self {
        Self {
            secrets,
            client,
            gateway,
            keys: Mutex::new(()),
            registering: tokio::sync::Mutex::new(()),
            busy: Mutex::new(HashMap::new()),
        }
    }

    // ---- Keys ------------------------------------------------------------

    /// The computer's key, made when it has none (or a damaged one). Named
    /// `name`, the title its notifications show.
    pub fn key_for(&self, id: &str, name: &str) -> Result<HostKey, SecretError> {
        let _guard = lock(&self.keys);
        let mut ring = KeyRing::load(self.secrets.as_ref())?;
        if let Some(key) = ring.hosts.get_mut(id).filter(|key| key.is_valid()) {
            if key.name == name {
                return Ok(key.clone());
            }
            key.name = name.to_string();
            let key = key.clone();
            ring.save(self.secrets.as_ref())?;
            return Ok(key);
        }
        let key = HostKey::generate(name);
        ring.hosts.insert(id.to_string(), key.clone());
        ring.save(self.secrets.as_ref())?;
        Ok(key)
    }

    /// The computer's key, if it has a whole one.
    pub fn stored_key(&self, id: &str) -> Option<HostKey> {
        let _guard = lock(&self.keys);
        KeyRing::load(self.secrets.as_ref())
            .ok()?
            .hosts
            .remove(id)
            .filter(HostKey::is_valid)
    }

    /// Forgets the computer's key: its pushes can no longer be read here.
    pub fn remove_key(&self, id: &str) -> Result<(), SecretError> {
        self.edit_ring(|ring| ring.hosts.remove(id).is_some())
    }

    /// The computer was renamed: its notifications take the new name.
    pub fn rename_key(&self, id: &str, name: &str) -> Result<(), SecretError> {
        self.edit_ring(|ring| match ring.hosts.get_mut(id) {
            Some(key) if key.name != name => {
                key.name = name.to_string();
                true
            }
            _ => false,
        })
    }

    /// Forgets the keys of computers no longer listed (a removal cut short).
    pub fn retain_keys(&self, ids: &[String]) -> Result<(), SecretError> {
        self.edit_ring(|ring| {
            let before = ring.hosts.len();
            ring.hosts.retain(|id, _| ids.contains(id));
            ring.hosts.len() != before
        })
    }

    /// Runs `edit` on the ring and saves it when `edit` says it changed.
    fn edit_ring(&self, edit: impl FnOnce(&mut KeyRing) -> bool) -> Result<(), SecretError> {
        let _guard = lock(&self.keys);
        let mut ring = KeyRing::load(self.secrets.as_ref())?;
        if edit(&mut ring) {
            ring.save(self.secrets.as_ref())?;
        }
        Ok(())
    }

    // ---- The gateway -----------------------------------------------------

    /// This phone's registration for `token`: the one kept while it is
    /// current, else a new one from the gateway.
    pub async fn registration(&self, token: &PushToken) -> Result<Registration, PushError> {
        let _guard = self.registering.lock().await;
        let now = crate::now_ms();
        if let Some(kept) = Registration::load(self.secrets.as_ref())? {
            if kept.is_current(token, now) {
                return Ok(kept);
            }
        }
        let handle = gateway::register(&self.client, &self.gateway, token).await?;
        let registration = Registration {
            token: token.clone(),
            handle,
            registered_at: now,
        };
        registration.save(self.secrets.as_ref())?;
        tracing::info!(
            target: "codeg_mobile::push",
            "registered this phone's {} address with the push gateway",
            token.platform()
        );
        Ok(registration)
    }

    // ---- One computer ----------------------------------------------------

    /// Whether the computer's subscription is not what it should be, as far
    /// as the phone can tell without asking the computer.
    pub fn needs_sync(&self, record: &HostRecord, device: &DeviceState) -> bool {
        match Goal::of(&record.push, device) {
            Goal::AsItIs => false,
            Goal::Unsubscribed => record.push.synced.is_some(),
            Goal::Subscribed(token) => {
                let Some(synced) = &record.push.synced else {
                    return true;
                };
                let registration = Registration::load(self.secrets.as_ref())
                    .ok()
                    .flatten()
                    .filter(|r| r.is_current(&token, crate::now_ms()));
                match (registration, self.stored_key(&record.id)) {
                    (Some(registration), Some(key)) => {
                        synced.handle != registration.handle_fingerprint()
                            || synced.key != key.fingerprint()
                    }
                    _ => true,
                }
            }
        }
    }

    fn host_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut busy = lock(&self.busy);
        // Locks no one holds or waits for are dropped as others are taken.
        busy.retain(|_, held| Arc::strong_count(held) > 1);
        busy.entry(id.to_string()).or_default().clone()
    }

    /// Brings the computer `id` in line with its [`Goal`]. `verify` asks
    /// the computer even when the phone thinks it holds the right
    /// subscription. The computer's `PushStatus` when it was asked.
    pub async fn sync(
        &self,
        hosts: &dyn PushHosts,
        id: &str,
        device: &DeviceState,
        verify: bool,
    ) -> Result<Option<Status>, PushError> {
        let held = self.host_lock(id);
        let _held = held.lock().await;
        let Some(record) = hosts.record(id) else {
            return Ok(None);
        };
        let goal = Goal::of(&record.push, device);
        let worth_a_call = match goal {
            Goal::AsItIs => false,
            Goal::Unsubscribed => record.push.synced.is_some(),
            Goal::Subscribed(_) => verify || self.needs_sync(&record, device),
        };
        if !worth_a_call {
            return Ok(None);
        }
        let link = hosts.link(&record).await?;
        let outcome = self.bring_in_line(hosts, &record, &goal, &link).await;
        hosts.release(&record);
        let (push, status) = outcome?;
        hosts.save_push(id, push)?;
        Ok(status)
    }

    /// Asks the computer for `goal`; the push state to keep once it said
    /// yes (the caller keeps it).
    async fn bring_in_line(
        &self,
        hosts: &dyn PushHosts,
        record: &HostRecord,
        goal: &Goal,
        link: &Link,
    ) -> Result<(HostPush, Option<Status>), PushError> {
        match goal {
            Goal::Subscribed(token) => {
                let registration = self.registration(token).await?;
                let key = self.key_for(&record.id, &record.name)?;
                let synced = PushSynced {
                    handle: registration.handle_fingerprint(),
                    key: key.fingerprint(),
                    events: Vec::new(),
                    hide_content: false,
                };
                // The settings the person chose on the computer stay.
                let status = computer::status(link).await?;
                let current = record
                    .push
                    .synced
                    .as_ref()
                    .is_some_and(|s| s.handle == synced.handle && s.key == synced.key);
                let status = if current && status.is_live_native() {
                    status
                } else {
                    if record.push.synced.is_none() {
                        // Noted before the computer holds anything: should
                        // its answer not be kept, the next sync still knows
                        // to ask it.
                        hosts.save_push(
                            &record.id,
                            HostPush {
                                enabled: record.push.enabled,
                                synced: Some(PushSynced::default()),
                            },
                        )?;
                    }
                    let subscription = NativeSubscription {
                        handle: &registration.handle,
                        platform: token.platform(),
                        p256dh: &key.p,
                        auth: &key.auth,
                        events: &status.events,
                        hide_content: status.hide_content,
                    };
                    computer::subscribe(link, &subscription).await?
                };
                let push = HostPush {
                    enabled: true,
                    synced: Some(PushSynced {
                        events: status.events.clone(),
                        hide_content: status.hide_content,
                        ..synced
                    }),
                };
                Ok((push, Some(status)))
            }
            Goal::Unsubscribed => {
                let status = computer::unsubscribe(link).await?;
                // The key goes before the mark: a mark left behind only
                // asks the computer again.
                if !record.push.enabled {
                    self.remove_key(&record.id)?;
                }
                let push = HostPush {
                    enabled: record.push.enabled,
                    synced: None,
                };
                Ok((push, Some(status)))
            }
            Goal::AsItIs => Ok((record.push.clone(), None)),
        }
    }

    /// The page's switch: turns the computer's push notifications on
    /// (subscribing it now) or off (unsubscribing it, then forgetting its
    /// key). The computer's `PushStatus`.
    ///
    /// Turning on needs notifications allowed and the phone's address
    /// (the caller asks for the permission first); when it fails, push
    /// stays off (a subscription the computer may have taken meanwhile is
    /// removed at a later sync). Turning off stays off even when the
    /// computer cannot be told: it is told at a later sync.
    pub async fn set_enabled(
        &self,
        hosts: &dyn PushHosts,
        id: &str,
        enabled: bool,
        device: &DeviceState,
    ) -> Result<Status, PushError> {
        let held = self.host_lock(id);
        let _held = held.lock().await;
        let record = hosts
            .record(id)
            .ok_or_else(|| HostStoreError::NotFound(id.to_string()))?;
        // Until the computer says otherwise, it may hold a subscription.
        let mark = Some(record.push.synced.clone().unwrap_or_default());
        if enabled {
            let token = match (device.permission, &device.token) {
                (Permission::Granted, Some(token)) => token.clone(),
                (Permission::Granted, None) => return Err(PushError::NoToken),
                (Permission::Unsupported, _) => return Err(PushError::Unsupported),
                (Permission::Denied | Permission::Prompt, _) => {
                    return Err(PushError::PermissionDenied)
                }
            };
            let on = HostPush {
                enabled: true,
                synced: mark.clone(),
            };
            hosts.save_push(id, on.clone())?;
            let on = HostRecord {
                push: on,
                ..record.clone()
            };
            let outcome = match hosts.link(&record).await {
                Ok(link) => {
                    let outcome = self
                        .bring_in_line(hosts, &on, &Goal::Subscribed(token), &link)
                        .await;
                    hosts.release(&record);
                    outcome
                }
                Err(err) => Err(err),
            };
            let saved = match outcome {
                Ok((push, status)) => hosts
                    .save_push(id, push)
                    .map_err(PushError::from)
                    .and_then(|()| status.ok_or_else(|| PushError::Gateway("no answer".into()))),
                Err(err) => Err(err),
            };
            if saved.is_err() {
                // Back to what it was, the mark kept.
                let back = HostPush {
                    enabled: record.push.enabled,
                    synced: mark,
                };
                if let Err(err) = hosts.save_push(id, back) {
                    tracing::warn!(
                        target: "codeg_mobile::push",
                        "could not note that push for {id} stays off: {err}"
                    );
                }
            }
            return saved;
        }
        // Off here first; the mark stays until the computer has let go.
        hosts.save_push(
            id,
            HostPush {
                enabled: false,
                synced: mark,
            },
        )?;
        let link = hosts.link(&record).await?;
        let outcome = computer::unsubscribe(&link).await;
        hosts.release(&record);
        let status = outcome?;
        self.remove_key(id)?;
        hosts.save_push(id, HostPush::default())?;
        Ok(status)
    }

    /// The record `id` is about to go (two records of one computer become
    /// one): its subscription is removed while its route still works, and
    /// its key forgotten. Its switch is left as it is (the merge hands it on).
    pub async fn retire(&self, hosts: &dyn PushHosts, id: &str) -> Result<(), PushError> {
        let held = self.host_lock(id);
        let _held = held.lock().await;
        let Some(record) = hosts.record(id) else {
            return Ok(());
        };
        if record.push.synced.is_some() {
            let link = hosts.link(&record).await?;
            let outcome = computer::unsubscribe(&link).await;
            hosts.release(&record);
            outcome?;
            hosts.save_push(
                id,
                HostPush {
                    enabled: record.push.enabled,
                    synced: None,
                },
            )?;
        }
        self.remove_key(id)?;
        Ok(())
    }

    // ---- Every computer --------------------------------------------------

    /// Syncs every computer whose subscription is not what it should be,
    /// two at a time; `first` (the computer on screen) before the others,
    /// and asked even when it looks right. One that cannot be reached is
    /// left for the next time.
    pub async fn sync_all(&self, hosts: &dyn PushHosts, device: &DeviceState, first: Option<&str>) {
        if let Some(id) = first {
            if let Err(err) = self.sync(hosts, id, device, true).await {
                tracing::warn!(target: "codeg_mobile::push", "could not sync push for {id}: {err}");
            }
        }
        let due: Vec<String> = hosts
            .records()
            .into_iter()
            .filter(|record| Some(record.id.as_str()) != first)
            .filter(|record| self.needs_sync(record, device))
            .map(|record| record.id)
            .collect();
        futures_util::stream::iter(due)
            .for_each_concurrent(CONCURRENT_SYNCS, |id| async move {
                if let Err(err) = self.sync(hosts, &id, device, false).await {
                    tracing::warn!(
                        target: "codeg_mobile::push",
                        "could not sync push for {id}: {err}"
                    );
                }
            })
            .await;
    }
}

#[cfg(test)]
mod tests;
