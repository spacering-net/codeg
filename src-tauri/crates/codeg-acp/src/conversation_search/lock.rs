//! Which process goes through the conversations that are due.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// `<db>.search.lock`, beside the database: of the processes that share it,
/// the one that holds the lock looks for what is due. The system lets go of it
/// when that process ends, however it does, and the next to try takes over.
pub(super) struct ScanLock {
    path: PathBuf,
    held: Option<File>,
    /// Said once that the file system has no locks.
    warned: bool,
}

impl ScanLock {
    pub(super) fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(format!("{}.search.lock", crate::db::database_file_name())),
            held: None,
            warned: false,
        }
    }

    /// Whether this process is the one; it becomes it when there is none.
    pub(super) fn is_ours(&mut self) -> bool {
        if self.held.is_some() {
            return true;
        }
        let taken = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)
            .map_err(TryLockError::Error)
            .and_then(|file| file.try_lock().map(|()| file));
        match taken {
            Ok(file) => {
                self.held = Some(file);
                true
            }
            Err(TryLockError::WouldBlock) => false,
            // Two processes that read the same conversation keep the same;
            // with none that does, the search would stay empty.
            Err(TryLockError::Error(error)) => {
                if !self.warned {
                    self.warned = true;
                    tracing::warn!(target: "codeg_lib::conversation_search",
                        "no lock on what is due to be read, reading it anyway: {error}"
                    );
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_process_takes_over_when_the_first_ends() {
        let data_dir = tempfile::tempdir().expect("tempdir");
        let mut first = ScanLock::new(data_dir.path());
        let mut second = ScanLock::new(data_dir.path());
        assert!(first.is_ours());
        assert!(!second.is_ours());
        // Asked again, both still say so.
        assert!(first.is_ours());
        assert!(!second.is_ours());

        drop(first);
        assert!(second.is_ours());
        assert!(!ScanLock::new(data_dir.path()).is_ours());
    }

    #[test]
    fn where_nothing_can_be_locked_every_process_reads() {
        let data_dir = tempfile::tempdir().expect("tempdir");
        let gone = data_dir.path().join("gone");
        assert!(ScanLock::new(&gone).is_ours());
        assert!(ScanLock::new(&gone).is_ours());
    }
}
