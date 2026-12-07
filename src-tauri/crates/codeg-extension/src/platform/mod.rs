//! Platform primitives: files and directories only the current user can
//! access (plan §10.3 "备份与恢复", §11.4.1 "平台原语").
//!
//! Secrets on disk (server mode's `secrets.json` and `settings-secrets.json`,
//! and the directories holding them) must be owner-only **from the moment
//! they exist**, never created with default permissions and tightened later:
//!
//! - Unix: files `0600`, directories `0700`;
//! - Windows: a protected DACL whose owner and only grantee is the SID of the
//!   user Codeg runs as (not `OW`, the owner-rights SID: the owner may be the
//!   Administrators group), on a volume that keeps ACLs
//!   (`FILE_PERSISTENT_ACLS`); the DACL is read back before secret bytes are
//!   written. Any failure fails before a secret is written.
//!
//! This is a platform module (`ownership.tsv`): stream PF implements it and
//! may use `unsafe` here, each block with a `// SAFETY:` comment. Everyone
//! else calls only these safe functions; [`crate::atomic::write_private_file`]
//! builds on them.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::ExtError;

/// Why a private file or directory could not be made or confirmed.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// The file system call failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The path exists but others can access it (or its DACL is not the
    /// expected one).
    #[error("{path} is not private to the current user: {reason}")]
    NotPrivate {
        /// The path.
        path: PathBuf,
        /// What was found.
        reason: String,
    },
    /// Windows: the volume does not keep ACLs, so the file cannot be made
    /// private.
    #[error("the volume of {path} does not keep access control lists")]
    NoPersistentAcls {
        /// The path.
        path: PathBuf,
    },
    /// An extension-boundary error (the skeleton returns `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<ExtError> for PlatformError {
    fn from(error: ExtError) -> Self {
        PlatformError::Ext(Box::new(error))
    }
}

/// Creates the directory `path` (its parent must exist), accessible by the
/// current user only from creation. Fails if `path` exists.
pub fn create_private_dir(path: &Path) -> Result<(), PlatformError> {
    imp::create_private_dir(path)
}

/// Creates `path` and every missing parent, each new directory accessible by
/// the current user only from creation. Existing directories are left as
/// they are; use [`verify_private`] to check the last one.
pub fn create_private_dir_all(path: &Path) -> Result<(), PlatformError> {
    imp::create_private_dir_all(path)
}

/// Creates the file `path` for writing (it must not exist), readable and
/// writable by the current user only from creation. On Windows it first
/// checks [`volume_supports_persistent_acls`] and reads the DACL back.
pub fn create_private_file(path: &Path) -> Result<File, PlatformError> {
    imp::create_private_file(path)
}

/// Whether the volume holding `path` keeps ACLs (Windows'
/// `FILE_PERSISTENT_ACLS`); always `true` on Unix.
pub fn volume_supports_persistent_acls(path: &Path) -> Result<bool, PlatformError> {
    imp::volume_supports_persistent_acls(path)
}

/// Confirms `path` (a file or directory) is accessible by the current user
/// only: Unix mode bits for group and others are clear and the owner is the
/// current user; Windows the DACL is protected with the current user's SID as
/// its only grantee.
pub fn verify_private(path: &Path) -> Result<(), PlatformError> {
    imp::verify_private(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "PF: pending"]
    fn platform_private_file_is_owner_only_from_creation() {
        // create_private_file makes a new file the current user alone can read
        // and write (Unix: mode 0600 whatever the umask; Windows: protected
        // DACL, current user's SID as owner and only grantee) and returns it
        // open for writing; verify_private accepts it.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        let file = create_private_file(&path).expect("create");
        drop(file);
        verify_private(&path).expect("private");
    }

    #[test]
    #[ignore = "PF: pending"]
    fn platform_create_private_file_refuses_an_existing_file() {
        // An existing file (even a private one) is never reopened or
        // truncated: the call fails with AlreadyExists and the content stays.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        std::fs::write(&path, b"keep").expect("write");
        assert!(create_private_file(&path).is_err());
        assert_eq!(std::fs::read(&path).expect("read"), b"keep");
    }

    #[test]
    #[ignore = "PF: pending"]
    fn platform_private_dir_all_creates_each_missing_level_private() {
        // create_private_dir_all creates every missing directory owner-only
        // (Unix 0700, Windows protected DACL) and leaves existing ones alone;
        // create_private_dir fails on an existing path.
        let dir = tempfile::tempdir().expect("tempdir");
        let deep = dir.path().join("data/acme.board/nested");
        create_private_dir_all(&deep).expect("create");
        verify_private(&deep).expect("private");
        verify_private(&dir.path().join("data/acme.board")).expect("private");
        assert!(create_private_dir(&deep).is_err());
    }

    #[test]
    #[ignore = "PF: pending"]
    fn platform_verify_private_rejects_a_shared_file() {
        // A file others can read (Unix 0644; Windows inherited DACL) is
        // reported NotPrivate.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shared.json");
        std::fs::write(&path, b"{}").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        }
        assert!(matches!(
            verify_private(&path),
            Err(PlatformError::NotPrivate { .. })
        ));
    }

    #[test]
    #[ignore = "PF: pending"]
    fn platform_volume_acl_check_answers() {
        // Unix always answers true; Windows asks GetVolumeInformationW for
        // FILE_PERSISTENT_ACLS of the path's volume (true on NTFS).
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(volume_supports_persistent_acls(dir.path()).expect("answer"));
    }
}
