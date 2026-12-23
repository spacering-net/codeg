//! A computer's index of the static files cached for it, and which of all
//! the cached files go when the cache is over its budget.
//!
//! An index maps a path to the SHA-256 of its content (the file itself is in
//! the shared content store, one copy per hash), with the builds that
//! referenced it and when it was last used. Each computer has an index of
//! its own: what one computer sends can only ever be served to its own page.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::html::is_asset_path;

/// Builds an entry remembers; the oldest is forgotten first.
const MAX_BUILDS_PER_ENTRY: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HostIndex {
    /// The build of the computer's `/mobile` document seen last.
    #[serde(default)]
    pub current_build: Option<String>,
    /// The static files that document references: the only paths that
    /// belong to the current build.
    #[serde(default)]
    pub current_assets: BTreeSet<String>,
    #[serde(default)]
    pub entries: BTreeMap<String, Entry>,
    /// The document of `current_build`, kept beside the index to open the
    /// computer with before it answers.
    #[serde(default)]
    pub page: Option<KeptPage>,
}

/// A computer's `/mobile` document as the phone keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct KeptPage {
    /// Lowercase hex of the document, decoded.
    pub sha256: String,
    /// The [`crate::NATIVE_CONTRACT`] of the app that kept it: an app
    /// updated to another asks the computer first.
    pub contract: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    /// Lowercase hex: the file's name in the content store.
    pub sha256: String,
    pub size: u64,
    pub content_type: String,
    /// The builds that referenced the file, oldest first.
    #[serde(default)]
    pub builds: Vec<String>,
    /// Unix ms.
    pub last_used: i64,
}

impl Entry {
    /// Notes that `build` references the file. Returns whether that is new.
    pub fn add_build(&mut self, build: &str) -> bool {
        if self.builds.iter().any(|b| b == build) {
            return false;
        }
        self.builds.push(build.to_string());
        if self.builds.len() > MAX_BUILDS_PER_ENTRY {
            self.builds.remove(0);
        }
        true
    }
}

impl HostIndex {
    /// Whether the computer's current build references the entry (its
    /// document names the path): such an entry is never evicted.
    pub fn is_current(&self, entry: &Entry) -> bool {
        self.current_build
            .as_ref()
            .is_some_and(|build| entry.builds.contains(build))
    }

    /// Keeps only entries a damaged or older file can be trusted for: their
    /// hash names a file in the store, so it must be one.
    fn sanitize(&mut self) {
        self.entries
            .retain(|path, entry| is_asset_path(path) && is_sha256_hex(&entry.sha256));
    }

    /// The files of the current build the phone lacks.
    pub fn missing_assets(&self) -> Vec<String> {
        self.current_assets
            .iter()
            .filter(|path| !self.entries.contains_key(*path))
            .cloned()
            .collect()
    }
}

pub(super) fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads an index. A missing file is an empty index; an unreadable one is
/// deleted and an empty index started (the files are fetched again).
pub(super) fn load(path: &Path) -> HostIndex {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    target: "codeg_mobile::proxy::cache",
                    "could not read {}: {err}",
                    path.display()
                );
            }
            return HostIndex::default();
        }
    };
    match serde_json::from_slice::<HostIndex>(&bytes) {
        Ok(mut index) => {
            index.sanitize();
            index
        }
        Err(err) => {
            tracing::warn!(
                target: "codeg_mobile::proxy::cache",
                "{} is unreadable, starting it empty: {err}",
                path.display()
            );
            let _ = std::fs::remove_file(path);
            HostIndex::default()
        }
    }
}

pub(super) fn save(path: &Path, index: &HostIndex) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(index).map_err(std::io::Error::other)?;
    crate::secrets::write_private_atomically(path, &bytes)
}

/// What evicting takes away.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Eviction {
    /// `(computer, path)`, least recently used first.
    pub entries: Vec<(String, String)>,
    /// Content no entry references any more.
    pub blobs: Vec<String>,
    pub freed: u64,
    /// The store's size afterwards, when it is still over the budget: what
    /// is left is referenced by the computers' current builds.
    pub over_budget: Option<u64>,
}

/// The store's size: each content counts once, however many entries
/// reference it.
#[cfg(test)]
fn stored_bytes(hosts: &HashMap<String, HostIndex>) -> u64 {
    blob_refs(hosts).values().map(|(_, size)| size).sum()
}

fn blob_refs(hosts: &HashMap<String, HostIndex>) -> HashMap<&str, (usize, u64)> {
    let mut blobs: HashMap<&str, (usize, u64)> = HashMap::new();
    for index in hosts.values() {
        for entry in index.entries.values() {
            blobs
                .entry(entry.sha256.as_str())
                .or_insert((0, entry.size))
                .0 += 1;
        }
    }
    blobs
}

/// Which entries to drop to bring the store under `budget`: those no
/// computer's current build references, least recently used first.
pub(super) fn plan_eviction(hosts: &HashMap<String, HostIndex>, budget: u64) -> Eviction {
    let mut blobs = blob_refs(hosts);
    let mut total: u64 = blobs.values().map(|(_, size)| size).sum();
    if total <= budget {
        return Eviction::default();
    }
    let mut candidates: Vec<(&str, &str, &Entry)> = hosts
        .iter()
        .flat_map(|(host, index)| {
            index
                .entries
                .iter()
                .filter(|(_, entry)| !index.is_current(entry))
                .map(move |(path, entry)| (host.as_str(), path.as_str(), entry))
        })
        .collect();
    candidates.sort_by(|a, b| {
        a.2.last_used
            .cmp(&b.2.last_used)
            .then_with(|| a.0.cmp(b.0))
            .then_with(|| a.1.cmp(b.1))
    });
    let mut eviction = Eviction::default();
    for (host, path, entry) in candidates {
        if total <= budget {
            break;
        }
        eviction.entries.push((host.to_string(), path.to_string()));
        let Some(blob) = blobs.get_mut(entry.sha256.as_str()) else {
            continue;
        };
        blob.0 -= 1;
        if blob.0 == 0 {
            total -= blob.1;
            eviction.freed += blob.1;
            eviction.blobs.push(entry.sha256.clone());
        }
    }
    if total > budget {
        eviction.over_budget = Some(total);
    }
    eviction
}

/// Of `hashes`, those no index references.
pub(super) fn unreferenced(hosts: &HashMap<String, HostIndex>, hashes: Vec<String>) -> Vec<String> {
    let refs = blob_refs(hosts);
    let mut out: Vec<String> = hashes
        .into_iter()
        .filter(|hash| !refs.contains_key(hash.as_str()))
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(n: u8) -> String {
        format!("{n:02x}").repeat(32)
    }

    fn entry(n: u8, size: u64, builds: &[&str], last_used: i64) -> Entry {
        Entry {
            sha256: hash(n),
            size,
            content_type: "text/javascript".into(),
            builds: builds.iter().map(|b| b.to_string()).collect(),
            last_used,
        }
    }

    fn index(current: &str, entries: Vec<(&str, Entry)>) -> HostIndex {
        HostIndex {
            current_build: Some(current.into()),
            entries: entries
                .into_iter()
                .map(|(path, entry)| (format!("/_next/static/chunks/{path}"), entry))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn under_the_budget_nothing_goes() {
        let hosts = HashMap::from([(
            "a".to_string(),
            index("b1", vec![("x.js", entry(1, 10, &[], 1))]),
        )]);
        assert_eq!(plan_eviction(&hosts, 10), Eviction::default());
    }

    #[test]
    fn current_builds_stay_and_the_rest_go_least_recently_used_first() {
        let hosts = HashMap::from([
            (
                "a".to_string(),
                index(
                    "b2",
                    vec![
                        ("cur.js", entry(1, 100, &["b1", "b2"], 1)),
                        ("old.js", entry(2, 100, &["b1"], 5)),
                        ("older.js", entry(3, 100, &["b1"], 2)),
                    ],
                ),
            ),
            (
                "b".to_string(),
                index("c1", vec![("cur.js", entry(4, 100, &["c1"], 0))]),
            ),
        ]);
        let eviction = plan_eviction(&hosts, 250);
        assert_eq!(
            eviction.entries,
            [
                ("a".to_string(), "/_next/static/chunks/older.js".to_string()),
                ("a".to_string(), "/_next/static/chunks/old.js".to_string()),
            ]
        );
        assert_eq!(eviction.blobs, [hash(3), hash(2)]);
        assert_eq!(eviction.freed, 200);
        // Both current builds together are over the budget: kept.
        assert_eq!(eviction.over_budget, None);
        let tight = plan_eviction(&hosts, 150);
        assert_eq!(tight.over_budget, Some(200));
        assert_eq!(tight.entries.len(), 2);
    }

    #[test]
    fn shared_content_is_freed_with_its_last_entry() {
        let hosts = HashMap::from([
            (
                "a".to_string(),
                index("b1", vec![("s.js", entry(1, 100, &[], 1))]),
            ),
            (
                "b".to_string(),
                index("c1", vec![("s.js", entry(1, 100, &[], 2))]),
            ),
        ]);
        assert_eq!(stored_bytes(&hosts), 100);
        let eviction = plan_eviction(&hosts, 0);
        assert_eq!(eviction.entries.len(), 2);
        assert_eq!(eviction.blobs, [hash(1)]);
        assert_eq!(eviction.freed, 100);
        assert_eq!(unreferenced(&hosts, vec![hash(1), hash(9)]), [hash(9)]);
    }

    #[test]
    fn an_entry_remembers_a_few_builds() {
        let mut e = entry(1, 1, &[], 0);
        assert!(e.add_build("b0"));
        assert!(!e.add_build("b0"));
        for n in 1..=MAX_BUILDS_PER_ENTRY {
            e.add_build(&format!("b{n}"));
        }
        assert_eq!(e.builds.len(), MAX_BUILDS_PER_ENTRY);
        assert_eq!(e.builds[0], "b1");
    }

    #[test]
    fn a_damaged_index_starts_empty_and_bad_entries_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(load(&path), HostIndex::default());
        assert!(!path.exists());

        let mut good = index("b1", vec![("x.js", entry(1, 1, &["b1"], 0))]);
        good.entries.insert(
            "/_next/static/chunks/bad.js".into(),
            Entry {
                sha256: "../../secrets".into(),
                ..entry(2, 1, &[], 0)
            },
        );
        good.entries.insert("/api/x".into(), entry(3, 1, &[], 0));
        save(&path, &good).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.entries.len(), 1);
        assert!(loaded.entries.contains_key("/_next/static/chunks/x.js"));
    }
}
