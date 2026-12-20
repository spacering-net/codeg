//! The computers this phone knows (`hosts.json` in the app's data directory;
//! their credentials are in the [`SecretStore`](crate::secrets::SecretStore)).
//!
//! Each computer gets a loopback port of its own for good: the port is the
//! origin its page runs on, so it keeps the page's local storage apart from
//! every other computer's. A port is never handed to another computer, even
//! after its computer is removed (`retired_ports`): the new one would find
//! the old one's storage there.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::secrets::write_private_atomically;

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
}

#[derive(Debug, thiserror::Error)]
pub enum HostStoreError {
    #[error("no computer {0}")]
    NotFound(String),
    #[error("every loopback port is taken")]
    NoFreePort,
    #[error("could not save the computer list: {0}")]
    Io(#[from] std::io::Error),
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

    /// The computer whose relay identity is `relay_host_id`.
    pub fn find_by_relay(&self, relay_host_id: &str) -> Option<&HostRecord> {
        self.data
            .hosts
            .iter()
            .find(|h| h.relay.as_ref().is_some_and(|r| r.host_id == relay_host_id))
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
        record.relay = relay;
        let record = record.clone();
        self.save()?;
        Ok(record)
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
        })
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
