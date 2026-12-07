//! Unix: owner-only files (`0600`) and directories (`0700`), created with
//! those modes (`OpenOptionsExt::mode`, `DirBuilderExt::mode`) so they never
//! exist with wider permissions, whatever the umask. Platform module: stream
//! PF implements it.
//!
//! The umask can only take bits away from the creation mode, so a new entry
//! is at most `0600`/`0700` from its first moment. Right after creation the
//! mode is set to exactly that value through the open descriptor (`fchmod`),
//! which only matters under a umask stricter than `077` (it can then add
//! owner bits back, never group or other bits).
//!
//! Not covered: macOS ACL entries (`acl_get_fd`). A new file or directory
//! gets no explicit entries, but one inherited from a parent directory that
//! carries inheritable entries is not looked at by [`verify_private`].

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use super::PlatformError;

const FILE_MODE: u32 = 0o600;
const DIR_MODE: u32 = 0o700;

pub(super) fn create_private_dir(path: &Path) -> Result<(), PlatformError> {
    DirBuilder::new().mode(DIR_MODE).create(path)?;
    if let Err(error) = set_exact_dir_mode(path) {
        // Nothing was put inside yet: take the half-made directory back.
        let _ = fs::remove_dir(path);
        return Err(error.into());
    }
    Ok(())
}

/// Sets the directory just created at `path` to exactly `0700` through a
/// descriptor that does not follow a link swapped in at `path`.
fn set_exact_dir_mode(path: &Path) -> io::Result<()> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)?;
    dir.set_permissions(Permissions::from_mode(DIR_MODE))
}

pub(super) fn create_private_dir_all(path: &Path) -> Result<(), PlatformError> {
    super::create_missing_levels(path, create_private_dir)
}

pub(super) fn create_private_file(path: &Path) -> Result<File, PlatformError> {
    // `create_new` is O_CREAT | O_EXCL: an existing file (or a link at
    // `path`) is never reopened or truncated.
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    if let Err(error) = file.set_permissions(Permissions::from_mode(FILE_MODE)) {
        drop(file);
        // Still empty: no byte was written through it.
        let _ = fs::remove_file(path);
        return Err(error.into());
    }
    Ok(file)
}

pub(super) fn volume_supports_persistent_acls(path: &Path) -> Result<bool, PlatformError> {
    // Unix permission bits always persist; there is nothing to ask.
    let _ = path;
    Ok(true)
}

pub(super) fn verify_private(path: &Path) -> Result<(), PlatformError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(not_private(path, "it is a symbolic link".to_owned()));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return Err(not_private(
            path,
            format!(
                "it is owned by uid {}, not by the current user (uid {euid})",
                meta.uid()
            ),
        ));
    }
    let mode = meta.mode() & 0o7777;
    if mode & 0o077 != 0 {
        return Err(not_private(
            path,
            format!("its mode {mode:o} lets the group or others in"),
        ));
    }
    Ok(())
}

fn not_private(path: &Path, reason: String) -> PlatformError {
    PlatformError::NotPrivate {
        path: path.to_path_buf(),
        reason,
    }
}
