//! What plain-HTTP routes keep: in memory only, for this run of the app.

use std::collections::HashMap;

use bytes::Bytes;

/// All computers together.
const MEMORY_BUDGET: usize = 64 * 1024 * 1024;

/// Files of plain-HTTP routes, least recently used out first.
#[derive(Default)]
pub(super) struct MemoryStore {
    files: HashMap<(String, String), MemoryFile>,
    total: usize,
    clock: u64,
}

struct MemoryFile {
    body: Bytes,
    content_type: String,
    used: u64,
}

impl MemoryStore {
    pub(super) fn get(&mut self, host: &str, path: &str) -> Option<(Bytes, String)> {
        self.clock += 1;
        let file = self.files.get_mut(&(host.to_string(), path.to_string()))?;
        file.used = self.clock;
        Some((file.body.clone(), file.content_type.clone()))
    }

    pub(super) fn contains(&self, host: &str, path: &str) -> bool {
        self.files
            .contains_key(&(host.to_string(), path.to_string()))
    }

    pub(super) fn insert(&mut self, host: String, path: String, body: Bytes, content_type: String) {
        self.clock += 1;
        self.total += body.len();
        let file = MemoryFile {
            body,
            content_type,
            used: self.clock,
        };
        if let Some(old) = self.files.insert((host, path), file) {
            self.total -= old.body.len();
        }
        while self.total > MEMORY_BUDGET {
            let Some(oldest) = self
                .files
                .iter()
                .min_by_key(|(_, file)| file.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(file) = self.files.remove(&oldest) {
                self.total -= file.body.len();
            }
        }
    }

    pub(super) fn remove_host(&mut self, host: &str) {
        self.files.retain(|(owner, _), _| owner != host);
        self.total = self.files.values().map(|file| file.body.len()).sum();
    }
}
