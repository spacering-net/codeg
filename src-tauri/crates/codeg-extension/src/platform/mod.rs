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

use std::fs::{self, File};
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

/// Creates every missing level of `path`, top-down, each with `create_one`.
/// Levels that exist are left alone; one that appears in the meantime
/// (another process made it) is accepted when it is a directory, as
/// `fs::create_dir_all` does.
fn create_missing_levels(
    path: &Path,
    create_one: impl Fn(&Path) -> Result<(), PlatformError>,
) -> Result<(), PlatformError> {
    let mut missing = Vec::new();
    for level in path.ancestors() {
        if level.as_os_str().is_empty() || fs::symlink_metadata(level).is_ok() {
            break;
        }
        missing.push(level);
    }
    if missing.is_empty() {
        if path.as_os_str().is_empty() || path.is_dir() {
            return Ok(());
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists and is not a directory", path.display()),
        )
        .into());
    }
    for level in missing.into_iter().rev() {
        match create_one(level) {
            Ok(()) => {}
            Err(PlatformError::Io(error))
                if error.kind() == io::ErrorKind::AlreadyExists && level.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_private_file_is_owner_only_from_creation() {
        // create_private_file makes a new file the current user alone can read
        // and write (Unix: mode 0600 whatever the umask; Windows: protected
        // DACL, current user's SID as owner and only grantee) and returns it
        // open for writing; verify_private accepts it.
        use std::io::Write;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        let mut file = create_private_file(&path).expect("create");
        // Already private before a single byte goes in.
        verify_private(&path).expect("private while still empty");
        file.write_all(b"{\"token\":\"s3cret\"}").expect("write");
        file.sync_all().expect("sync");
        drop(file);
        verify_private(&path).expect("private");
        assert_eq!(
            std::fs::read(&path).expect("read"),
            b"{\"token\":\"s3cret\"}"
        );
    }

    #[test]
    fn platform_create_private_file_refuses_an_existing_file() {
        // An existing file (even a private one) is never reopened or
        // truncated: the call fails with AlreadyExists and the content stays.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        std::fs::write(&path, b"keep").expect("write");
        assert!(create_private_file(&path).is_err());
        assert_eq!(std::fs::read(&path).expect("read"), b"keep");

        let private = dir.path().join("private.json");
        drop(create_private_file(&private).expect("create"));
        std::fs::write(&private, b"keep too").expect("write");
        match create_private_file(&private) {
            Err(PlatformError::Io(error)) => {
                assert_eq!(error.kind(), io::ErrorKind::AlreadyExists)
            }
            other => panic!("expected AlreadyExists, got {other:?}"),
        }
        assert_eq!(std::fs::read(&private).expect("read"), b"keep too");
    }

    #[test]
    fn platform_private_dir_all_creates_each_missing_level_private() {
        // create_private_dir_all creates every missing directory owner-only
        // (Unix 0700, Windows protected DACL) and leaves existing ones alone;
        // create_private_dir fails on an existing path.
        let dir = tempfile::tempdir().expect("tempdir");
        let deep = dir.path().join("data/acme.board/nested");
        create_private_dir_all(&deep).expect("create");
        verify_private(&deep).expect("private");
        verify_private(&dir.path().join("data/acme.board")).expect("private");
        verify_private(&dir.path().join("data")).expect("private");
        assert!(create_private_dir(&deep).is_err());
        // Running it again over existing levels is fine and changes nothing.
        create_private_dir_all(&deep).expect("again");
        verify_private(&deep).expect("still private");
        // A missing parent is not created by the one-level call.
        assert!(create_private_dir(&dir.path().join("absent/child")).is_err());
        // An existing file where the directory should be is an error.
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x").expect("write");
        assert!(create_private_dir_all(&file).is_err());
    }

    #[test]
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
        // A missing path is an I/O error, not "private".
        assert!(matches!(
            verify_private(&dir.path().join("missing")),
            Err(PlatformError::Io(_))
        ));
    }

    #[test]
    fn platform_volume_acl_check_answers() {
        // Unix always answers true; Windows asks GetVolumeInformationW for
        // FILE_PERSISTENT_ACLS of the path's volume (true on NTFS).
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(volume_supports_persistent_acls(dir.path()).expect("answer"));
        // A path that does not exist yet is answered for its volume.
        assert!(
            volume_supports_persistent_acls(&dir.path().join("not/yet/there"))
                .expect("answer for a missing path")
        );
    }

    #[cfg(unix)]
    #[test]
    fn platform_private_file_ignores_a_permissive_umask() {
        // The umask is per process, and libtest runs tests on parallel
        // threads of one process: setting it here would also widen whatever
        // the other tests create meanwhile. So the umask part runs in a child
        // copy of this test binary that runs this one test only (`--exact`),
        // and the child leaves a marker so a filter that matched nothing
        // cannot pass silently.
        use std::os::unix::fs::PermissionsExt;
        const CHILD_DIR: &str = "CODEG_EXT_PF_UMASK_CHILD_DIR";
        const TEST_PATH: &str = "platform::tests::platform_private_file_ignores_a_permissive_umask";

        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            let dir = PathBuf::from(dir);
            let file_path = dir.join("secrets.json");
            let dir_path = dir.join("private");
            let mode = |path: &Path| {
                std::fs::symlink_metadata(path)
                    .expect("stat")
                    .permissions()
                    .mode()
                    & 0o777
            };
            // SAFETY: umask has no preconditions and cannot fail; this
            // process runs this single test, so nothing else sees the change.
            let previous = unsafe { libc::umask(0) };
            let file = create_private_file(&file_path);
            let made = create_private_dir(&dir_path);
            // A umask stricter than 077 that even takes the owner's read bit
            // (mkdir alone would leave 0300, a file 0200): still exact.
            // SAFETY: as above.
            unsafe { libc::umask(0o477) };
            let strict_file_path = dir.join("strict-secrets.json");
            let strict_dir_path = dir.join("strict-private");
            let strict_file = create_private_file(&strict_file_path);
            let strict_made = create_private_dir(&strict_dir_path);
            // SAFETY: as above; restores the value read back first.
            unsafe { libc::umask(previous) };
            drop(file.expect("create file"));
            made.expect("create dir");
            drop(strict_file.expect("create file under a strict umask"));
            strict_made.expect("create dir under a strict umask");
            assert_eq!(mode(&file_path), 0o600);
            assert_eq!(mode(&dir_path), 0o700);
            assert_eq!(mode(&strict_file_path), 0o600);
            assert_eq!(mode(&strict_dir_path), 0o700);
            std::fs::write(dir.join("child-ran"), b"ok").expect("marker");
            return;
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe().expect("test binary");
        let status = std::process::Command::new(exe)
            .args([TEST_PATH, "--exact", "--test-threads=1"])
            .env(CHILD_DIR, dir.path())
            .status()
            .expect("run the child");
        assert!(status.success(), "the child test failed: {status}");
        assert!(
            dir.path().join("child-ran").is_file(),
            "the child ran no test (filter {TEST_PATH})"
        );
    }

    #[cfg(unix)]
    #[test]
    fn platform_verify_private_rejects_a_symlink() {
        // A link is judged as itself, never followed: one pointing at a
        // private file is still NotPrivate.
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("secrets.json");
        drop(create_private_file(&target).expect("create"));
        verify_private(&target).expect("target is private");
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(matches!(
            verify_private(&link),
            Err(PlatformError::NotPrivate { .. })
        ));
        // Nor through a trailing `/` or `/.`, which make lstat follow a
        // link to a directory; the directory itself so spelled is fine.
        let real = dir.path().join("real");
        create_private_dir(&real).expect("create dir");
        let dir_link = dir.path().join("dir-link");
        std::os::unix::fs::symlink(&real, &dir_link).expect("symlink");
        for suffix in ["/", "/.", "//"] {
            let mut spelled = dir_link.clone().into_os_string();
            spelled.push(suffix);
            assert!(
                matches!(
                    verify_private(Path::new(&spelled)),
                    Err(PlatformError::NotPrivate { .. })
                ),
                "dir-link{suffix}"
            );
            let mut direct = real.clone().into_os_string();
            direct.push(suffix);
            verify_private(Path::new(&direct)).expect("the directory itself");
        }
        // A file spelled as a directory is not one.
        let mut as_dir = target.clone().into_os_string();
        as_dir.push("/");
        assert!(matches!(
            verify_private(Path::new(&as_dir)),
            Err(PlatformError::Io(_))
        ));
        // Nor is a new private file created through a link.
        let dangling = dir.path().join("dangling.json");
        std::os::unix::fs::symlink(dir.path().join("nowhere.json"), &dangling).expect("symlink");
        assert!(create_private_file(&dangling).is_err());
        assert!(!dir.path().join("nowhere.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn platform_unix_modes_are_exact() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("secrets.json");
        drop(create_private_file(&file).expect("create file"));
        let one = dir.path().join("one");
        create_private_dir(&one).expect("create dir");
        let deep = dir.path().join("a/b");
        create_private_dir_all(&deep).expect("create dirs");
        let mode = |path: &Path| {
            std::fs::symlink_metadata(path)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&one), 0o700);
        assert_eq!(mode(&dir.path().join("a")), 0o700);
        assert_eq!(mode(&deep), 0o700);
    }

    #[cfg(windows)]
    #[test]
    fn platform_windows_owner_is_the_current_user() {
        // The descriptor read back from a new file and a new directory:
        // owner is the TokenUser SID, the DACL is protected and holds exactly
        // one entry, an allow entry for that SID.
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("secrets.json");
        drop(create_private_file(&file).expect("create file"));
        let folder = dir.path().join("data");
        create_private_dir(&folder).expect("create dir");
        for path in [&file, &folder] {
            let facts = super::windows::facts(path).expect("read back");
            assert!(facts.owner_is_user, "{}: owner", path.display());
            assert!(facts.dacl_present, "{}: DACL", path.display());
            assert!(facts.dacl_protected, "{}: protected", path.display());
            assert_eq!(facts.ace_count, 1, "{}: entries", path.display());
            assert!(facts.sole_ace_allows_user, "{}: grantee", path.display());
        }
        // A file made the ordinary way inherits its DACL from the temp
        // directory and is not private.
        let shared = dir.path().join("shared.json");
        std::fs::write(&shared, b"{}").expect("write");
        let facts = super::windows::facts(&shared).expect("read back");
        assert!(!facts.dacl_protected || facts.ace_count != 1 || !facts.sole_ace_allows_user);
    }
}
