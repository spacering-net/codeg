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

use std::ffi::{CString, OsStr};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use super::PlatformError;

const FILE_MODE: u32 = 0o600;
const DIR_MODE: u32 = 0o700;
/// `DIR_MODE` as libc's `mode_t` (`u32` on Linux, `u16` on macOS).
const DIR_MODE_T: libc::mode_t = 0o700;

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
///
/// A umask that takes the owner's own read bit (say `0o477`, which leaves
/// `mkdir` at `0300`) makes that read-only open fail. Then the mode is set
/// with `fchmodat(AT_SYMLINK_NOFOLLOW)`, which needs no read access and never
/// follows a link at `path` (macOS natively; glibc 2.32+ and musl through an
/// `O_PATH|O_NOFOLLOW` descriptor). Where the C library cannot do that
/// (older glibc answers `ENOTSUP`), the call fails and the caller removes the
/// directory: it is never chmod'ed through a path that could be a link.
fn set_exact_dir_mode(path: &Path) -> io::Result<()> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path);
    match opened {
        Ok(dir) => dir.set_permissions(Permissions::from_mode(DIR_MODE)),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} contains a NUL byte", path.display()),
                )
            })?;
            // SAFETY: `c_path` is a NUL-terminated string that outlives the
            // call; AT_FDCWD resolves a relative path as the open above did.
            let rc = unsafe {
                libc::fchmodat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    DIR_MODE_T,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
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
    // `lstat("link/")` (or `"link/."`) resolves `link` as a directory, i.e.
    // follows it. Look at the last component itself, and keep what the
    // trailing marks asked for: that it be a directory.
    let (last, wants_dir) = strip_trailing_dir_marks(path);
    let meta = fs::symlink_metadata(last)?;
    if meta.file_type().is_symlink() {
        return Err(not_private(path, "it is a symbolic link".to_owned()));
    }
    if wants_dir && !meta.is_dir() {
        return Err(io::Error::from_raw_os_error(libc::ENOTDIR).into());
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

/// `path` without trailing `/` and `/.`, and whether there were any (which
/// make the kernel resolve what precedes them as a directory). The root
/// (`/`) and `.` stay as they are.
fn strip_trailing_dir_marks(path: &Path) -> (&Path, bool) {
    let bytes = path.as_os_str().as_bytes();
    let mut end = bytes.len();
    loop {
        if end > 1 && bytes[end - 1] == b'/' {
            end -= 1;
        } else if end > 2 && bytes[end - 1] == b'.' && bytes[end - 2] == b'/' {
            end -= 2;
        } else {
            break;
        }
    }
    (
        Path::new(OsStr::from_bytes(&bytes[..end])),
        end < bytes.len(),
    )
}

fn not_private(path: &Path, reason: String) -> PlatformError {
    PlatformError::NotPrivate {
        path: path.to_path_buf(),
        reason,
    }
}
