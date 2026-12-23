//! The computers this phone knows (`hosts.json` in the app's data directory;
//! their credentials are in the [`SecretStore`](crate::secrets::SecretStore)).
//!
//! Each computer gets a loopback port of its own for good: the port is the
//! origin its page runs on, so it keeps the page's local storage apart from
//! every other computer's. A port is never handed to another computer, even
//! after its computer is removed (`retired_ports`): the new one would find
//! the old one's storage there.
//!
//! One computer can be reached two ways: directly and through a relay. Its
//! record then holds both routes; which one an open uses is
//! [`HostRecord::route_plan`]. Two records found to be the same computer
//! (its relay identity, `hostId`, tells) are merged into one
//! ([`HostStore::merge`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::secrets::{
    direct_token_key, relay_credentials_key, write_private_atomically, SecretError, SecretStore,
};

/// The loopback ports handed to computers: `PORT_FIRST ..
/// PORT_FIRST + PORT_COUNT`.
pub const PORT_FIRST: u16 = 41000;
pub const PORT_COUNT: u16 = 1000;
/// Names are cut to this many characters.
const MAX_NAME_CHARS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRecord {
    /// Random and never reused. Names the computer's credentials and the
    /// prefix its cookies are kept under in the WebView (`codeg_h<id>_`).
    pub id: String,
    pub name: String,
    pub port: u16,
    #[serde(default)]
    pub direct: Option<DirectRoute>,
    /// Reaching the computer through a relay; the credentials are in the
    /// secret store ([`crate::secrets::relay_credentials_key`]).
    #[serde(default)]
    pub relay: Option<RelayRoute>,
    /// Unix ms.
    pub created_at: i64,
    /// Unix ms.
    #[serde(default)]
    pub last_opened_at: Option<i64>,
    /// The Codeg version the computer last reported.
    #[serde(default)]
    pub host_version: Option<String>,
    /// Which route to open it by when it has both.
    #[serde(default)]
    pub route_pref: RoutePref,
    /// The relay identity this phone last asked the computer for a relay
    /// route under (`/api/native/relay-route`), so it asks once, not on
    /// every open.
    #[serde(default)]
    pub relay_fill_tried: Option<String>,
    /// The computer knows its direct device and its relay device here are
    /// one phone (one device group): it lists them once and revokes them
    /// together. Cleared whenever a route's device changes; until it is set
    /// again the phone asks the computer to group them
    /// (`/api/native/group`).
    #[serde(default)]
    pub routes_grouped: bool,
    /// Its push notifications (`crate::push`).
    #[serde(default)]
    pub push: HostPush,
}

/// A computer's push notifications as this phone keeps track of them (the
/// key and the handle themselves are in the secret store).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPush {
    /// The person turned them on (the switch on the computer's page). Stays
    /// on while the phone does not allow notifications: the computer is
    /// unsubscribed meanwhile, and subscribed again once they are allowed.
    #[serde(default)]
    pub enabled: bool,
    /// What the computer was last given; None when it holds no subscription
    /// of this phone (as far as the phone knows).
    #[serde(default)]
    pub synced: Option<PushSynced>,
}

/// The subscription a computer holds, by fingerprints
/// (`crate::push::fingerprint`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSynced {
    /// The handle's fingerprint; empty when the computer may hold a
    /// subscription the phone could not confirm (an unsubscribe that did
    /// not go through): it is never current.
    pub handle: String,
    /// The key's fingerprint (`HostKey::fingerprint`).
    pub key: String,
    /// The events and the content setting the computer reported.
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub hide_content: bool,
}

/// One of a computer's routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteKind {
    Direct,
    Relay,
}

impl RouteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relay => "relay",
        }
    }
}

/// The user's choice of route for a computer with both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutePref {
    /// Directly when the computer answers there at once, else the relay.
    #[default]
    Auto,
    Direct,
    Relay,
}

impl RoutePref {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::Relay => "relay",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "direct" => Some(Self::Direct),
            "relay" => Some(Self::Relay),
            _ => None,
        }
    }
}

/// How an open goes about a computer ([`HostRecord::route_plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoutePlan {
    /// This route only.
    Only(RouteKind),
    /// Directly if the computer answers there at once, else the relay.
    DirectThenRelay,
    /// The direct route is plain `http://` the user has not agreed to yet,
    /// and there is no other.
    NeedsConsent,
    /// No route at all.
    None,
}

impl HostRecord {
    /// The direct route, when the user may be taken over it: not a plain
    /// `http://` one the app filled in that the user has not agreed to.
    pub fn usable_direct(&self) -> Option<&DirectRoute> {
        self.direct.as_ref().filter(|d| !d.consent_pending)
    }

    /// Which routes an open tries, and in what order.
    pub fn route_plan(&self) -> RoutePlan {
        let direct = self.usable_direct().is_some();
        let relay = self.relay.is_some();
        match (self.route_pref, direct, relay) {
            (RoutePref::Direct, true, _) => RoutePlan::Only(RouteKind::Direct),
            (RoutePref::Relay, _, true) => RoutePlan::Only(RouteKind::Relay),
            (_, true, true) => RoutePlan::DirectThenRelay,
            (_, true, false) => RoutePlan::Only(RouteKind::Direct),
            (_, false, true) => RoutePlan::Only(RouteKind::Relay),
            (_, false, false) if self.direct.is_some() => RoutePlan::NeedsConsent,
            (_, false, false) => RoutePlan::None,
        }
    }

    /// Whether the computer is this one: its relay identity is
    /// `relay_host_id`, on either route.
    pub fn is_computer(&self, relay_host_id: &str) -> bool {
        self.relay
            .as_ref()
            .is_some_and(|r| r.host_id == relay_host_id)
            || self
                .direct
                .as_ref()
                .and_then(|d| d.relay_host_id.as_deref())
                == Some(relay_host_id)
    }
}

/// Reaching the computer's web service directly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectRoute {
    /// `http(s)://host[:port][/path]`, without a trailing slash
    /// ([`crate::direct::normalize_base_url`]).
    pub base_url: String,
    /// This phone's entry in the computer's direct-access devices, so
    /// removing the computer here removes the phone there too.
    #[serde(default)]
    pub device_id: Option<i32>,
    /// The computer's relay identity (`hostId`), when it has one: what tells
    /// that a computer reached here is one reached through a relay too.
    #[serde(default)]
    pub relay_host_id: Option<String>,
    /// A plain `http://` route the app added by itself (the computer handed
    /// it over the relay): not used until the user agrees to it.
    #[serde(default)]
    pub consent_pending: bool,
}

/// Reaching the computer through a relay (end-to-end encrypted tunnel).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayRoute {
    /// The computer's relay identity (`hostId`): scanning a pairing link of
    /// a computer already in the list updates that entry.
    pub host_id: String,
}

impl DirectRoute {
    /// Plain `http://`: anyone on the network path can read and change it.
    /// Kept only after the user chose to.
    pub fn is_plaintext(&self) -> bool {
        self.base_url.starts_with("http://")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostsFile {
    #[serde(default)]
    hosts: Vec<HostRecord>,
    /// Ports of removed computers, or ones a computer moved away from.
    #[serde(default)]
    retired_ports: Vec<u16>,
    /// The computer opened last, which a cold start opens again.
    #[serde(default)]
    last_opened: Option<String>,
    /// Its page has not shown it loaded since it was opened (it failed,
    /// hung, or the app was closed while it loaded): a cold start shows the
    /// list instead, so a computer that breaks the app is not opened again
    /// and again.
    #[serde(default)]
    last_opened_unconfirmed: bool,
}

/// What [`HostStore::merge`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    /// The record that stays, with both routes.
    pub kept: HostRecord,
    /// The record removed, as it was.
    pub gone: HostRecord,
    /// `kept` took `gone`'s direct route (its token moves with it).
    pub took_direct: bool,
    /// `kept` took `gone`'s relay route (its credentials move with it).
    pub took_relay: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum HostStoreError {
    #[error("no computer {0}")]
    NotFound(String),
    #[error("every loopback port is taken")]
    NoFreePort,
    #[error("computer {0} changed meanwhile")]
    Changed(String),
    #[error("could not save the computer list: {0}")]
    Io(#[from] std::io::Error),
}

/// Why [`HostStore::merge_with_secrets`] left two records apart.
#[derive(Debug, thiserror::Error)]
pub enum MergeError {
    #[error(transparent)]
    Hosts(#[from] HostStoreError),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error("a route of computer {0} has no credential")]
    Missing(String),
}

pub struct HostStore {
    path: PathBuf,
    data: HostsFile,
}

impl HostStore {
    /// Reads the list at `path`. A missing file is an empty list; an
    /// unreadable one is moved aside (`hosts.json.corrupt-<ms>`) and an empty
    /// list started, so a damaged file cannot keep the app from starting.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let data = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<HostsFile>(&bytes) {
                Ok(data) => data,
                Err(err) => {
                    tracing::error!(
                        target: "codeg_mobile::hosts",
                        "{} is unreadable, starting an empty list: {err}",
                        path.display()
                    );
                    let aside = path.with_extension(format!("json.corrupt-{}", crate::now_ms()));
                    let _ = std::fs::rename(&path, aside);
                    HostsFile::default()
                }
            },
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    tracing::error!(
                        target: "codeg_mobile::hosts",
                        "could not read {}: {err}",
                        path.display()
                    );
                }
                HostsFile::default()
            }
        };
        Self { path, data }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn save(&self) -> Result<(), HostStoreError> {
        let bytes = serde_json::to_vec_pretty(&self.data)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        write_private_atomically(&self.path, &bytes)?;
        Ok(())
    }

    pub fn hosts(&self) -> &[HostRecord] {
        &self.data.hosts
    }

    pub fn get(&self, id: &str) -> Option<&HostRecord> {
        self.data.hosts.iter().find(|h| h.id == id)
    }

    pub fn last_opened(&self) -> Option<&HostRecord> {
        self.data.last_opened.as_deref().and_then(|id| self.get(id))
    }

    /// The computer a cold start opens on its own: the last one opened, if
    /// its page loaded then ([`Self::confirm_opened`]).
    pub fn auto_open(&self) -> Option<&HostRecord> {
        if self.data.last_opened_unconfirmed {
            return None;
        }
        self.last_opened()
    }

    /// The computer opened last while its page has not loaded yet.
    pub fn awaiting_confirmation(&self) -> Option<&str> {
        self.data
            .last_opened
            .as_deref()
            .filter(|_| self.data.last_opened_unconfirmed)
    }

    /// `id`'s page loaded after it was opened. `Ok(false)` when there was
    /// nothing to note (it is not the one opened last, or noted already).
    /// Noted here even when it cannot be saved: only a later cold start
    /// would think otherwise.
    pub fn confirm_opened(&mut self, id: &str) -> Result<bool, HostStoreError> {
        if self.awaiting_confirmation() != Some(id) {
            return Ok(false);
        }
        self.data.last_opened_unconfirmed = false;
        self.save()?;
        Ok(true)
    }

    /// The computer whose relay identity is `relay_host_id`.
    pub fn find_by_relay(&self, relay_host_id: &str) -> Option<&HostRecord> {
        self.data
            .hosts
            .iter()
            .find(|h| h.relay.as_ref().is_some_and(|r| r.host_id == relay_host_id))
    }

    /// The computer whose relay identity is `relay_host_id`, on either of
    /// its routes; the oldest such record when there are two (not merged
    /// yet).
    pub fn find_by_computer(&self, relay_host_id: &str) -> Option<&HostRecord> {
        self.data
            .hosts
            .iter()
            .filter(|h| h.is_computer(relay_host_id))
            .min_by_key(|h| h.created_at)
    }

    /// The computer reached directly at `base_url`.
    pub fn find_by_direct(&self, base_url: &str) -> Option<&HostRecord> {
        self.data
            .hosts
            .iter()
            .find(|h| h.direct.as_ref().is_some_and(|d| d.base_url == base_url))
    }

    /// Adds a computer with a new id and a port of its own.
    pub fn add(
        &mut self,
        name: &str,
        direct: Option<DirectRoute>,
        relay: Option<RelayRoute>,
        host_version: Option<String>,
    ) -> Result<HostRecord, HostStoreError> {
        let id = new_host_id(|id| self.get(id).is_some());
        let port = self.free_port(&id, &[]).ok_or(HostStoreError::NoFreePort)?;
        let record = HostRecord {
            id,
            name: clean_name(name),
            port,
            direct,
            relay,
            created_at: crate::now_ms(),
            last_opened_at: None,
            host_version,
            route_pref: RoutePref::Auto,
            relay_fill_tried: None,
            routes_grouped: false,
            push: HostPush::default(),
        };
        self.data.hosts.push(record.clone());
        if let Err(err) = self.save() {
            // Not kept on disk: not kept at all.
            self.data.hosts.pop();
            return Err(err);
        }
        Ok(record)
    }

    pub fn remove(&mut self, id: &str) -> Result<HostRecord, HostStoreError> {
        let index = self
            .data
            .hosts
            .iter()
            .position(|h| h.id == id)
            .ok_or_else(|| HostStoreError::NotFound(id.to_string()))?;
        let record = self.data.hosts.remove(index);
        self.retire(record.port);
        if self.data.last_opened.as_deref() == Some(id) {
            self.data.last_opened = None;
            self.data.last_opened_unconfirmed = false;
        }
        self.save()?;
        Ok(record)
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<HostRecord, HostStoreError> {
        let record = self.get_mut(id)?;
        record.name = clean_name(name);
        let record = record.clone();
        self.save()?;
        Ok(record)
    }

    pub fn set_direct(
        &mut self,
        id: &str,
        direct: Option<DirectRoute>,
    ) -> Result<HostRecord, HostStoreError> {
        let record = self.get_mut(id)?;
        // Another device on the computer (or none): not known to be in the
        // relay device's group.
        let same_device = matches!(
            (record.direct.as_ref(), direct.as_ref()),
            (Some(old), Some(new)) if old.device_id.is_some() && old.device_id == new.device_id
        );
        if !same_device {
            record.routes_grouped = false;
        }
        record.direct = direct;
        let record = record.clone();
        self.save()?;
        Ok(record)
    }

    pub fn set_relay(
        &mut self,
        id: &str,
        relay: Option<RelayRoute>,
    ) -> Result<HostRecord, HostStoreError> {
        let record = self.get_mut(id)?;
        // Set only with credentials just made (or none): a device the
        // computer has not grouped with the direct one yet.
        record.routes_grouped = false;
        record.relay = relay;
        let record = record.clone();
        self.save()?;
        Ok(record)
    }

    pub fn set_route_pref(
        &mut self,
        id: &str,
        pref: RoutePref,
    ) -> Result<HostRecord, HostStoreError> {
        let record = self.get_mut(id)?;
        record.route_pref = pref;
        let record = record.clone();
        self.save()?;
        Ok(record)
    }

    /// Sets the computer's push state; `Ok(None)` when the computer is gone
    /// (removed while its push was being synced).
    pub fn set_push(
        &mut self,
        id: &str,
        push: HostPush,
    ) -> Result<Option<HostRecord>, HostStoreError> {
        let Some(record) = self.data.hosts.iter_mut().find(|h| h.id == id) else {
            return Ok(None);
        };
        if record.push == push {
            return Ok(Some(record.clone()));
        }
        let before = std::mem::replace(&mut record.push, push);
        let record = record.clone();
        if let Err(err) = self.save() {
            if let Ok(again) = self.get_mut(id) {
                again.push = before;
            }
            return Err(err);
        }
        Ok(Some(record))
    }

    /// Notes that the computer was asked for a relay route under
    /// `relay_host_id`.
    pub fn set_routes_grouped(
        &mut self,
        id: &str,
        grouped: bool,
    ) -> Result<HostRecord, HostStoreError> {
        let record = self.get_mut(id)?;
        record.routes_grouped = grouped;
        let record = record.clone();
        self.save()?;
        Ok(record)
    }

    pub fn set_relay_fill_tried(
        &mut self,
        id: &str,
        relay_host_id: &str,
    ) -> Result<HostRecord, HostStoreError> {
        let record = self.get_mut(id)?;
        record.relay_fill_tried = Some(relay_host_id.to_string());
        let record = record.clone();
        self.save()?;
        Ok(record)
    }

    /// Makes two records of one computer one. The older stays (its id, port,
    /// name: the page storage the user has is there); it takes the other's
    /// routes it lacks. The other is removed and its port retired. When both
    /// had a route of a kind, the older's is kept, and the other's is in
    /// [`Merged::gone`] for the caller to tidy up on the computer.
    pub fn merge(&mut self, a: &str, b: &str) -> Result<Merged, HostStoreError> {
        let merged = self.plan_merge(a, b)?;
        self.commit_merge(&merged)?;
        Ok(merged)
    }

    /// [`HostStore::merge`] with the credentials of the routes the kept
    /// record takes copied to it first, from the other record's keys
    /// ([`crate::secrets::host_keys`]). The list changes only when every
    /// copy went through: otherwise both records stay as they were (what was
    /// copied is removed again), for a later try. The other record's keys
    /// stay for the caller to remove once nothing reads them.
    pub fn merge_with_secrets(
        &mut self,
        secrets: &dyn SecretStore,
        a: &str,
        b: &str,
    ) -> Result<Merged, MergeError> {
        let merged = self.plan_merge(a, b)?;
        let mut copied = Vec::new();
        let result = copy_credentials(secrets, &merged, &mut copied)
            .and_then(|()| self.commit_merge(&merged).map_err(MergeError::from));
        if let Err(err) = result {
            // The kept record had no such route: nothing reads these.
            for key in &copied {
                let _ = secrets.remove(key);
            }
            return Err(err);
        }
        Ok(merged)
    }

    /// What [`HostStore::merge`] would make of `a` and `b`, changing
    /// nothing: the caller can move the credentials first and commit only
    /// when they all moved.
    pub fn plan_merge(&self, a: &str, b: &str) -> Result<Merged, HostStoreError> {
        let first = self
            .get(a)
            .cloned()
            .ok_or_else(|| HostStoreError::NotFound(a.into()))?;
        let second = self
            .get(b)
            .cloned()
            .ok_or_else(|| HostStoreError::NotFound(b.into()))?;
        let (mut kept, gone) = if (first.created_at, &first.id) <= (second.created_at, &second.id) {
            (first, second)
        } else {
            (second, first)
        };
        let took_direct = kept.direct.is_none() && gone.direct.is_some();
        let took_relay = kept.relay.is_none() && gone.relay.is_some();
        if took_direct {
            kept.direct = gone.direct.clone();
        }
        if took_relay {
            kept.relay = gone.relay.clone();
        }
        if took_direct || took_relay {
            // Its two devices come from two records: the computer has not
            // been told they are one phone.
            kept.routes_grouped = false;
        }
        // What the other knew of the computer's identity stays known.
        if let (Some(direct), Some(relay)) = (kept.direct.as_mut(), kept.relay.as_ref()) {
            if direct.relay_host_id.is_none() {
                direct.relay_host_id = Some(relay.host_id.clone());
            }
        }
        if kept.route_pref == RoutePref::Auto {
            kept.route_pref = gone.route_pref;
        }
        kept.last_opened_at = kept.last_opened_at.max(gone.last_opened_at);
        if kept.host_version.is_none() {
            kept.host_version = gone.host_version.clone();
        }
        if kept.relay_fill_tried.is_none() {
            kept.relay_fill_tried = gone.relay_fill_tried.clone();
        }
        // Push on for either is on for the computer: the kept record is
        // subscribed with its own key at the next sync (the other's key goes
        // with the other's credentials).
        if gone.push.enabled && !kept.push.enabled {
            kept.push.enabled = true;
        }
        Ok(Merged {
            kept,
            gone,
            took_direct,
            took_relay,
        })
    }

    /// Carries out a merge [`HostStore::plan_merge`] planned, unless either
    /// record changed since ([`HostStoreError::Changed`]: plan again).
    pub fn commit_merge(&mut self, merged: &Merged) -> Result<(), HostStoreError> {
        let now = self.plan_merge(&merged.kept.id, &merged.gone.id)?;
        if now != *merged {
            return Err(HostStoreError::Changed(merged.kept.id.clone()));
        }
        let Merged { kept, gone, .. } = merged;
        let before = self.data.clone();
        *self.get_mut(&kept.id)? = kept.clone();
        self.data.hosts.retain(|h| h.id != gone.id);
        self.retire(gone.port);
        if self.data.last_opened.as_deref() == Some(gone.id.as_str()) {
            self.data.last_opened = Some(kept.id.clone());
        }
        if let Err(err) = self.save() {
            self.data = before;
            return Err(err);
        }
        Ok(())
    }

    pub fn mark_opened(
        &mut self,
        id: &str,
        host_version: Option<String>,
    ) -> Result<(), HostStoreError> {
        let record = self.get_mut(id)?;
        record.last_opened_at = Some(crate::now_ms());
        if host_version.is_some() {
            record.host_version = host_version;
        }
        self.data.last_opened = Some(id.to_string());
        self.data.last_opened_unconfirmed = true;
        self.save()
    }

    /// The Codeg version a computer reported after it was opened
    /// ([`Self::mark_opened`], when its page was shown before it answered).
    pub fn note_version(&mut self, id: &str, version: &str) -> Result<(), HostStoreError> {
        let record = self.get_mut(id)?;
        if record.host_version.as_deref() == Some(version) {
            return Ok(());
        }
        record.host_version = Some(version.to_string());
        self.save()
    }

    /// Moves a computer off a port something else on the phone holds. The
    /// old port is retired: the computer's page storage stays behind there,
    /// and no other computer may find it. `unavailable` are ports already
    /// found taken this time round.
    pub fn move_port(&mut self, id: &str, unavailable: &[u16]) -> Result<u16, HostStoreError> {
        let old = self.get_mut(id)?.port;
        self.retire(old);
        let mut skip = unavailable.to_vec();
        skip.push(old);
        let port = self
            .free_port(id, &skip)
            .ok_or(HostStoreError::NoFreePort)?;
        self.get_mut(id)?.port = port;
        self.save()?;
        Ok(port)
    }

    fn get_mut(&mut self, id: &str) -> Result<&mut HostRecord, HostStoreError> {
        self.data
            .hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or_else(|| HostStoreError::NotFound(id.to_string()))
    }

    fn retire(&mut self, port: u16) {
        if !self.data.retired_ports.contains(&port) {
            self.data.retired_ports.push(port);
        }
    }

    /// The first port from the id's own place in the range on that is
    /// neither in use, retired nor in `skip`.
    fn free_port(&self, id: &str, skip: &[u16]) -> Option<u16> {
        let start = preferred_offset(id);
        (0..PORT_COUNT)
            .map(|step| PORT_FIRST + (start + step) % PORT_COUNT)
            .find(|port| {
                !skip.contains(port)
                    && !self.data.retired_ports.contains(port)
                    && !self.data.hosts.iter().any(|h| h.port == *port)
            })
    }
}

/// Where in the port range a computer's search starts: from its id, so
/// adding computers in another order still mostly gives each the same port.
/// Copies the credentials of the routes `merged.kept` takes from
/// `merged.gone`, noting each key written in `copied`.
fn copy_credentials(
    secrets: &dyn SecretStore,
    merged: &Merged,
    copied: &mut Vec<String>,
) -> Result<(), MergeError> {
    let moves = [
        (merged.took_direct, direct_token_key as fn(&str) -> String),
        (merged.took_relay, relay_credentials_key),
    ];
    for (took, key) in moves {
        if !took {
            continue;
        }
        let value = secrets
            .get(&key(&merged.gone.id))?
            .ok_or_else(|| MergeError::Missing(merged.gone.id.clone()))?;
        let to = key(&merged.kept.id);
        secrets.set(&to, &value)?;
        copied.push(to);
    }
    Ok(())
}

fn preferred_offset(id: &str) -> u16 {
    let digest = Sha256::digest(id.as_bytes());
    u16::from_be_bytes([digest[0], digest[1]]) % PORT_COUNT
}

/// 16 lowercase hex digits: fits in a cookie name and is never reused in
/// practice (64 random bits); `taken` guards against the impossible.
fn new_host_id(taken: impl Fn(&str) -> bool) -> String {
    loop {
        let id = format!("{:016x}", rand::random::<u64>());
        if !taken(&id) {
            return id;
        }
    }
}

/// Control characters dropped, trimmed, cut; "Codeg" when nothing is left.
pub fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "Codeg".to_string()
    } else {
        cleaned.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &tempfile::TempDir) -> HostStore {
        HostStore::load(dir.path().join("hosts.json"))
    }

    fn direct(url: &str) -> Option<DirectRoute> {
        Some(DirectRoute {
            base_url: url.to_string(),
            device_id: Some(1),
            relay_host_id: None,
            consent_pending: false,
        })
    }

    fn relay(host_id: &str) -> Option<RelayRoute> {
        Some(RelayRoute {
            host_id: host_id.to_string(),
        })
    }

    fn record(direct_route: Option<DirectRoute>, relay_route: Option<RelayRoute>) -> HostRecord {
        HostRecord {
            id: "h".into(),
            name: "Mac".into(),
            port: PORT_FIRST,
            direct: direct_route,
            relay: relay_route,
            created_at: 1,
            last_opened_at: None,
            host_version: None,
            route_pref: RoutePref::Auto,
            relay_fill_tried: None,
            routes_grouped: false,
            push: HostPush::default(),
        }
    }

    #[test]
    fn an_open_tries_the_lan_first_unless_told_otherwise() {
        let both = record(direct("https://mac.example"), relay("hid"));
        assert_eq!(both.route_plan(), RoutePlan::DirectThenRelay);
        let pinned = HostRecord {
            route_pref: RoutePref::Relay,
            ..both.clone()
        };
        assert_eq!(pinned.route_plan(), RoutePlan::Only(RouteKind::Relay));
        let pinned = HostRecord {
            route_pref: RoutePref::Direct,
            ..both.clone()
        };
        assert_eq!(pinned.route_plan(), RoutePlan::Only(RouteKind::Direct));
        // Pinned to a route it lacks: the one it has.
        let relay_only = HostRecord {
            route_pref: RoutePref::Direct,
            ..record(None, relay("hid"))
        };
        assert_eq!(relay_only.route_plan(), RoutePlan::Only(RouteKind::Relay));
        assert_eq!(
            record(direct("http://10.0.0.2:3080"), None).route_plan(),
            RoutePlan::Only(RouteKind::Direct)
        );
        assert_eq!(record(None, None).route_plan(), RoutePlan::None);
    }

    #[test]
    fn plain_http_the_app_added_waits_for_the_user() {
        let mut route = direct("http://10.0.0.2:3080").unwrap();
        route.consent_pending = true;
        let both = record(Some(route.clone()), relay("hid"));
        assert_eq!(both.route_plan(), RoutePlan::Only(RouteKind::Relay));
        assert!(both.usable_direct().is_none());
        let pinned = HostRecord {
            route_pref: RoutePref::Direct,
            ..both
        };
        assert_eq!(pinned.route_plan(), RoutePlan::Only(RouteKind::Relay));
        assert_eq!(
            record(Some(route), None).route_plan(),
            RoutePlan::NeedsConsent
        );
    }

    #[test]
    fn a_computer_is_known_by_its_relay_identity_on_either_route() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let mut route = direct("http://10.0.0.2:3080").unwrap();
        route.relay_host_id = Some("hid".into());
        let lan = hosts.add("Mac", Some(route), None, None).unwrap();
        let other = hosts.add("Linux", None, relay("other"), None).unwrap();
        assert_eq!(hosts.find_by_computer("hid").unwrap().id, lan.id);
        assert_eq!(hosts.find_by_computer("other").unwrap().id, other.id);
        assert!(hosts.find_by_computer("nobody").is_none());
    }

    /// A secret store whose writes fail for keys starting with `failing`.
    struct Flaky {
        inner: crate::secrets::FileSecretStore,
        failing: std::sync::Mutex<Option<String>>,
    }

    impl SecretStore for Flaky {
        fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
            self.inner.get(key)
        }
        fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
            let failing = self.failing.lock().unwrap().clone();
            if failing.is_some_and(|prefix| key.starts_with(&prefix)) {
                return Err(SecretError::Storage("full".into()));
            }
            self.inner.set(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), SecretError> {
            self.inner.remove(key)
        }
    }

    #[test]
    fn a_merge_moves_every_credential_or_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let secrets = Flaky {
            inner: crate::secrets::FileSecretStore::new(dir.path().join("secrets.json")),
            failing: std::sync::Mutex::new(None),
        };
        let lan = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let relayed = hosts.add("Mac", None, relay("hid"), None).unwrap();
        secrets.set(&direct_token_key(&lan.id), "cdt_lan").unwrap();

        // The relay credentials are missing: both records stay.
        assert!(matches!(
            hosts.merge_with_secrets(&secrets, &lan.id, &relayed.id),
            Err(MergeError::Missing(_))
        ));
        assert_eq!(hosts.hosts().len(), 2);

        // They cannot be written to the kept record: both stay, and nothing
        // copied is left behind.
        secrets
            .set(&relay_credentials_key(&relayed.id), "{relay}")
            .unwrap();
        *secrets.failing.lock().unwrap() = Some(relay_credentials_key(&lan.id));
        assert!(matches!(
            hosts.merge_with_secrets(&secrets, &lan.id, &relayed.id),
            Err(MergeError::Secret(_))
        ));
        assert_eq!(hosts.hosts().len(), 2);
        assert_eq!(store(&dir).hosts().len(), 2);
        assert_eq!(secrets.get(&relay_credentials_key(&lan.id)).unwrap(), None);
        assert_eq!(
            secrets
                .get(&relay_credentials_key(&relayed.id))
                .unwrap()
                .as_deref(),
            Some("{relay}")
        );

        // Then it works: the kept record has both credentials.
        *secrets.failing.lock().unwrap() = None;
        let merged = hosts
            .merge_with_secrets(&secrets, &lan.id, &relayed.id)
            .unwrap();
        assert_eq!(merged.kept.id, lan.id);
        assert_eq!(hosts.hosts().len(), 1);
        assert_eq!(
            secrets
                .get(&relay_credentials_key(&lan.id))
                .unwrap()
                .as_deref(),
            Some("{relay}")
        );
        assert_eq!(
            secrets.get(&direct_token_key(&lan.id)).unwrap().as_deref(),
            Some("cdt_lan")
        );
    }

    #[test]
    fn a_planned_merge_changes_nothing_until_committed() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let lan = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        let relayed = hosts.add("Mac (relay)", None, relay("hid"), None).unwrap();

        let plan = hosts.plan_merge(&lan.id, &relayed.id).unwrap();
        assert_eq!(hosts.hosts().len(), 2);
        assert_eq!(store(&dir).hosts().len(), 2);

        // A record changed since the plan: committing it would undo that.
        hosts.set_route_pref(&relayed.id, RoutePref::Relay).unwrap();
        assert!(matches!(
            hosts.commit_merge(&plan),
            Err(HostStoreError::Changed(_))
        ));
        assert_eq!(hosts.hosts().len(), 2);

        let plan = hosts.plan_merge(&lan.id, &relayed.id).unwrap();
        hosts.commit_merge(&plan).unwrap();
        assert_eq!(hosts.hosts().len(), 1);
        assert_eq!(store(&dir).hosts().len(), 1);
    }

    #[test]
    fn routes_are_grouped_until_a_device_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let host = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), relay("hid"), None)
            .unwrap();
        assert!(!host.routes_grouped);
        let host = hosts.set_routes_grouped(&host.id, true).unwrap();
        assert!(host.routes_grouped);

        // The same device under a newly learned identity stays grouped.
        let mut route = host.direct.clone().unwrap();
        route.relay_host_id = Some("hid".into());
        let host = hosts.set_direct(&host.id, Some(route.clone())).unwrap();
        assert!(host.routes_grouped);
        assert!(store(&dir).get(&host.id).unwrap().routes_grouped);

        // Another direct device is not.
        route.device_id = Some(2);
        let host = hosts.set_direct(&host.id, Some(route)).unwrap();
        assert!(!host.routes_grouped);

        // Nor are new relay credentials.
        hosts.set_routes_grouped(&host.id, true).unwrap();
        let host = hosts.set_relay(&host.id, relay("hid")).unwrap();
        assert!(!host.routes_grouped);

        // Routes from two records were never grouped by the computer.
        hosts.set_direct(&host.id, None).unwrap();
        hosts.set_routes_grouped(&host.id, true).unwrap();
        let other = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        let merged = hosts.merge(&host.id, &other.id).unwrap();
        assert!(merged.took_direct);
        assert!(!merged.kept.routes_grouped);
    }

    #[test]
    fn two_records_of_one_computer_merge_into_the_older() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let lan = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        hosts.mark_opened(&lan.id, Some("0.57.0".into())).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let relayed = hosts.add("Mac (relay)", None, relay("hid"), None).unwrap();
        hosts.set_route_pref(&relayed.id, RoutePref::Relay).unwrap();
        hosts.mark_opened(&relayed.id, None).unwrap();

        let merged = hosts.merge(&relayed.id, &lan.id).unwrap();
        assert_eq!(merged.kept.id, lan.id);
        assert_eq!(merged.kept.port, lan.port);
        assert_eq!(merged.kept.name, "Mac");
        assert_eq!(merged.gone.id, relayed.id);
        assert!(merged.took_relay && !merged.took_direct);
        assert_eq!(merged.kept.relay, relay("hid"));
        assert_eq!(
            merged
                .kept
                .direct
                .as_ref()
                .unwrap()
                .relay_host_id
                .as_deref(),
            Some("hid")
        );
        assert_eq!(merged.kept.route_pref, RoutePref::Relay);
        assert_eq!(merged.kept.host_version.as_deref(), Some("0.57.0"));

        let again = store(&dir);
        assert_eq!(again.hosts(), std::slice::from_ref(&merged.kept));
        assert_eq!(again.last_opened().unwrap().id, lan.id);
        // The other's port is never handed out again.
        assert!(again.data.retired_ports.contains(&relayed.port));
    }

    #[test]
    fn merging_keeps_the_older_route_of_a_kind_both_have() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts
            .add("A", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = hosts
            .add("B", direct("http://10.0.0.9:3080"), relay("hid"), None)
            .unwrap();
        let merged = hosts.merge(&a.id, &b.id).unwrap();
        assert_eq!(merged.kept.id, a.id);
        assert!(!merged.took_direct && merged.took_relay);
        assert_eq!(merged.kept.direct.unwrap().base_url, "http://10.0.0.2:3080");
        assert_eq!(merged.gone.direct.unwrap().base_url, "http://10.0.0.9:3080");
    }

    #[test]
    fn keeps_each_computers_push_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts.add("A", None, relay("hid"), None).unwrap();
        assert_eq!(a.push, HostPush::default());
        let push = HostPush {
            enabled: true,
            synced: Some(PushSynced {
                handle: "h".into(),
                key: "k".into(),
                events: vec!["error".into()],
                hide_content: true,
            }),
        };
        let record = hosts.set_push(&a.id, push.clone()).unwrap().unwrap();
        assert_eq!(record.push, push);
        assert_eq!(store(&dir).get(&a.id).unwrap().push, push);
        // A computer removed meanwhile is no error.
        assert_eq!(hosts.set_push("gone", push).unwrap(), None);
        // A list from before push reads with push off.
        let old = r#"{"hosts":[{"id":"x","name":"Mac","port":41001,"createdAt":1}]}"#;
        std::fs::write(dir.path().join("old.json"), old).unwrap();
        let old = HostStore::load(dir.path().join("old.json"));
        assert_eq!(old.get("x").unwrap().push, HostPush::default());
    }

    #[test]
    fn a_merged_computer_has_push_on_when_either_had() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let lan = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let relayed = hosts.add("Mac", None, relay("hid"), None).unwrap();
        let on = HostPush {
            enabled: true,
            synced: None,
        };
        hosts.set_push(&relayed.id, on).unwrap();
        let merged = hosts.merge(&lan.id, &relayed.id).unwrap();
        assert_eq!(merged.kept.id, lan.id);
        assert!(merged.kept.push.enabled);
        assert_eq!(merged.kept.push.synced, None);
    }

    #[test]
    fn route_preferences_have_stable_names() {
        for pref in [RoutePref::Auto, RoutePref::Direct, RoutePref::Relay] {
            assert_eq!(RoutePref::parse(pref.as_str()), Some(pref));
            assert_eq!(
                serde_json::to_value(pref).unwrap(),
                serde_json::json!(pref.as_str())
            );
        }
        assert_eq!(RoutePref::parse("lan"), None);
    }

    #[test]
    fn adds_computers_with_distinct_ids_and_ports_and_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts
            .add("Mac", direct("http://10.0.0.2:3080"), None, None)
            .unwrap();
        let b = hosts.add("Linux", None, None, None).unwrap();
        assert_ne!(a.id, b.id);
        assert_ne!(a.port, b.port);
        for record in [&a, &b] {
            assert_eq!(record.id.len(), 16);
            assert!((PORT_FIRST..PORT_FIRST + PORT_COUNT).contains(&record.port));
        }
        let again = store(&dir);
        assert_eq!(again.hosts(), &[a, b]);
    }

    #[test]
    fn a_computer_that_could_not_be_written_is_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        // The store's path is inside a regular file: every save fails.
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, b"").unwrap();
        let mut hosts = HostStore::load(blocker.join("hosts.json"));
        assert!(hosts.add("Mac", None, None, None).is_err());
        assert!(hosts.hosts().is_empty());
    }

    #[test]
    fn a_removed_computers_port_is_never_handed_out_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts.add("A", None, None, None).unwrap();
        hosts.remove(&a.id).unwrap();
        // Every later computer, whatever its id, avoids the port.
        for _ in 0..50 {
            let next = hosts.add("B", None, None, None).unwrap();
            assert_ne!(next.port, a.port);
        }
        assert!(store(&dir).data.retired_ports.contains(&a.port));
    }

    #[test]
    fn moving_off_a_taken_port_retires_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts.add("A", None, None, None).unwrap();
        let moved = hosts.move_port(&a.id, &[]).unwrap();
        assert_ne!(moved, a.port);
        assert_eq!(hosts.get(&a.id).unwrap().port, moved);
        let b = hosts.add("B", None, None, None).unwrap();
        assert_ne!(b.port, a.port);
    }

    #[test]
    fn a_cold_start_opens_the_last_computer_only_once_its_page_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts.add("A", None, None, None).unwrap();
        let b = hosts.add("B", None, None, None).unwrap();
        hosts.mark_opened(&a.id, None).unwrap();
        // Opened, its page not loaded yet (or never: it hung, the app was
        // closed meanwhile).
        assert!(store(&dir).auto_open().is_none());
        assert_eq!(hosts.awaiting_confirmation(), Some(a.id.as_str()));
        // Another computer's page says nothing of this one.
        assert!(!hosts.confirm_opened(&b.id).unwrap());
        assert!(hosts.confirm_opened(&a.id).unwrap());
        assert!(!hosts.confirm_opened(&a.id).unwrap());
        assert_eq!(hosts.awaiting_confirmation(), None);
        assert_eq!(store(&dir).auto_open().unwrap().id, a.id);
        // A version learned after the opening leaves the opening's mark.
        let opened_at = hosts.get(&a.id).unwrap().last_opened_at;
        hosts.note_version(&a.id, "0.59.0").unwrap();
        let noted = hosts.get(&a.id).unwrap();
        assert_eq!(noted.host_version.as_deref(), Some("0.59.0"));
        assert_eq!(noted.last_opened_at, opened_at);
        // Opening another starts over.
        hosts.mark_opened(&b.id, None).unwrap();
        assert!(store(&dir).auto_open().is_none());
        assert_eq!(store(&dir).last_opened().unwrap().id, b.id);
    }

    #[test]
    fn the_last_opened_computer_is_remembered_until_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosts = store(&dir);
        let a = hosts.add("A", None, None, None).unwrap();
        hosts.mark_opened(&a.id, Some("0.57.0".into())).unwrap();
        let again = store(&dir);
        let last = again.last_opened().unwrap();
        assert_eq!(last.id, a.id);
        assert_eq!(last.host_version.as_deref(), Some("0.57.0"));
        assert!(last.last_opened_at.is_some());
        hosts.remove(&a.id).unwrap();
        assert!(store(&dir).last_opened().is_none());
    }

    #[test]
    fn an_unreadable_list_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.json");
        std::fs::write(&path, b"{not json").unwrap();
        let hosts = HostStore::load(&path);
        assert!(hosts.hosts().is_empty());
        let aside = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("hosts.json.corrupt-")
            });
        assert!(aside);
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  My\u{7}Mac \n"), "MyMac");
        assert_eq!(clean_name("   "), "Codeg");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn plaintext_is_plain_http() {
        assert!(direct("http://10.0.0.2:3080").unwrap().is_plaintext());
        assert!(!direct("https://codeg.example.com").unwrap().is_plaintext());
    }
}
