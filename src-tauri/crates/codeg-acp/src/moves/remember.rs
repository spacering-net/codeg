//! What reading a large file gave, kept for the next plan: a menu plans a move
//! to every account at once, each from the same files.

use std::collections::HashMap;
use std::fs;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

/// A file younger than this may be written again without its time changing.
const SETTLED: Duration = Duration::from_secs(2);

/// How many answers are kept before they are all dropped.
const KEPT: usize = 20_000;

/// A file by its path, length and time: written to, it is another one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Stamp {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

impl Stamp {
    /// `None` for a file whose next version couldn't be told from this one.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?;
        let age = SystemTime::now().duration_since(modified).ok()?;
        (age >= SETTLED).then(|| Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified,
        })
    }
}

/// Answers by what they were read from.
pub(super) struct Remembered<K, V> {
    known: Mutex<HashMap<K, V>>,
}

impl<K, V> Default for Remembered<K, V> {
    fn default() -> Self {
        Self {
            known: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash, V: Clone> Remembered<K, V> {
    /// The answer for `key`, read when it isn't known; always read for a
    /// file that is too young ([`Stamp::of`]).
    pub fn or_read(&self, key: Option<K>, read: impl FnOnce() -> V) -> V {
        if let Some(known) = key.as_ref().and_then(|key| self.get(key)) {
            return known;
        }
        // Read without the lock: two plans at once read it twice at worst.
        let value = read();
        if let Some(key) = key {
            self.keep(key, value.clone());
        }
        value
    }

    pub fn get(&self, key: &K) -> Option<V> {
        self.lock().get(key).cloned()
    }

    pub fn keep(&self, key: K, value: V) {
        let mut known = self.lock();
        if known.len() >= KEPT {
            known.clear();
        }
        known.insert(key, value);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<K, V>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Make `path` look written long ago.
    pub(in crate::moves) fn settle(path: &Path) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3_600))
            .unwrap();
    }

    #[test]
    fn a_settled_file_is_read_once_until_it_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("x");
        let known: Remembered<Stamp, String> = Remembered::default();
        let mut reads = 0;
        let mut read = |path: &Path| {
            known.or_read(Stamp::of(path), || {
                reads += 1;
                fs::read_to_string(path).unwrap()
            })
        };

        // Just written: the same length may still become something else.
        fs::write(&path, "one").unwrap();
        assert_eq!(read(&path), "one");
        fs::write(&path, "two").unwrap();
        assert_eq!(read(&path), "two");

        settle(&path);
        assert_eq!(read(&path), "two");
        assert_eq!(read(&path), "two");
        fs::write(&path, "three").unwrap();
        assert_eq!(read(&path), "three");
        assert_eq!(reads, 4);
    }
}
