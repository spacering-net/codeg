//! Which runtimes are alive, when several share a data directory (the desktop
//! app and a `codeg-server`, say).
//!
//! Each takes an id at its start and holds an exclusive lock on
//! `<data dir>/runtimes/<id>.lock` until it exits. The OS lets go of it when the
//! runtime dies, however it dies, so nothing has to beat, and nobody has to
//! guess how long silence means gone.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::runtime_lock::locking_unsupported;

/// This runtime, among those that share its data directory.
#[derive(Debug)]
pub struct Runtime {
    id: String,
    dir: PathBuf,
    /// `None` where the filesystem can't lock: then there is no telling who
    /// else is there, and this one goes on as if alone.
    _lock: Option<File>,
}

impl Runtime {
    /// Take an id and hold it. Lock files of runtimes that are gone go.
    pub fn start(data_dir: &Path) -> io::Result<Self> {
        let dir = data_dir.join("runtimes");
        std::fs::create_dir_all(&dir)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(&dir, &id))?;
        let lock = match file.try_lock() {
            Ok(()) => Some(file),
            Err(TryLockError::Error(e)) if locking_unsupported(&e) => None,
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::other("a new runtime's lock is already held"));
            }
        };
        let runtime = Self {
            id,
            dir,
            _lock: lock,
        };
        runtime.clear_gone();
        Ok(runtime)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether the runtime `id` still runs. Not one whose file is gone, or
    /// where nothing can be locked.
    pub fn is_alive(&self, id: &str) -> bool {
        if id == self.id {
            return true;
        }
        if self._lock.is_none() {
            return false;
        }
        let file = match OpenOptions::new()
            .write(true)
            .open(lock_path(&self.dir, id))
        {
            Ok(file) => file,
            // Not to be told from one that runs: its work isn't taken.
            Err(error) => return error.kind() != io::ErrorKind::NotFound,
        };
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Error(error)) => !locking_unsupported(&error),
        }
    }

    fn clear_gone(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let id = path
                .extension()
                .filter(|ext| *ext == "lock")
                .and_then(|_| path.file_stem())
                .and_then(|stem| stem.to_str());
            // One still being made has its file before its lock: a young file
            // is left alone.
            let young = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_none_or(|age| age.as_secs() < 60);
            if id.is_some_and(|id| !young && !self.is_alive(id)) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn lock_path(dir: &Path, id: &str) -> PathBuf {
    // An id read from the database names a file here, and nothing else.
    let id: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
    dir.join(format!("{id}.lock"))
}

static CURRENT: OnceLock<Runtime> = OnceLock::new();
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Start this process's runtime on `data_dir`. The first call counts.
pub fn start(data_dir: &Path) -> io::Result<&'static Runtime> {
    if let Some(runtime) = CURRENT.get() {
        return Ok(runtime);
    }
    let runtime =
        Runtime::start(data_dir).inspect_err(|_| REFUSED.store(true, Ordering::Release))?;
    Ok(CURRENT.get_or_init(|| runtime))
}

pub fn current() -> Option<&'static Runtime> {
    CURRENT.get()
}

/// Whether this process tried to start its runtime and couldn't: it can't tell
/// who else is there.
pub fn was_refused() -> bool {
    CURRENT.get().is_none() && REFUSED.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runtime_is_alive_until_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let me = Runtime::start(dir.path()).unwrap();
        let other = Runtime::start(dir.path()).unwrap();
        let other_id = other.id().to_owned();
        assert_ne!(me.id(), other_id);
        assert!(me.is_alive(me.id()));
        assert!(me.is_alive(&other_id));
        drop(other);
        // A child another test forks meanwhile may hold the file a moment.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while me.is_alive(&other_id) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!me.is_alive(&other_id));
        assert!(!me.is_alive("never-was"));
        assert!(!me.is_alive("../../etc/passwd"));
    }
}
