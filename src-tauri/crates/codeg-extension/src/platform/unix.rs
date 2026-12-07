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

pub(super) fn create_private_dir(path: &Path) -> Result<(), PlatformError> {
    DirBuilder::new().mode(DIR_MODE).create(path)?;
    // Trailing `/` and `/.` make the kernel resolve the last component as a
    // directory, i.e. follow a link swapped in there despite `O_NOFOLLOW`
    // (and let macOS `rmdir` remove the link's target). Every step after
    // `mkdir` uses the path without them.
    let (path, _) = strip_trailing_dir_marks(path);
    if let Err(error) = set_exact_dir_mode(path) {
        // Nothing was put inside yet: take the half-made directory back
        // (`rmdir` removes only an empty directory, never a link's target).
        let _ = fs::remove_dir(path);
        return Err(error.into());
    }
    Ok(())
}

/// Sets the directory just created at `path` (no trailing marks) to exactly
/// `0700` through a descriptor that does not follow a link swapped in at
/// `path`, and that only opens a directory (a file swapped in is refused).
/// Never by path: a path can name something else by the time the mode is
/// applied.
///
/// A umask that takes the owner's own read bit (say `0o477`, which leaves
/// `mkdir` at `0300`) makes the read-only open fail; then
/// [`set_mode_without_read`] opens it with a descriptor that needs no read
/// access.
fn set_exact_dir_mode(path: &Path) -> io::Result<()> {
    match open_dir_nofollow(path, libc::O_RDONLY) {
        Ok(dir) => set_dir_mode(&dir),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            set_mode_without_read(path)
        }
        Err(error) => Err(error),
    }
}

/// Opens `path` with `access | O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` through
/// `open(2)` itself: `OpenOptions::custom_flags` drops the access-mode bits,
/// and musl counts `O_PATH` among them.
fn open_dir_nofollow(path: &Path, access: libc::c_int) -> io::Result<File> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} contains a NUL byte", path.display()),
        )
    })?;
    // SAFETY: `c_path` is NUL-terminated and outlives the call.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            access | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `open` just returned this descriptor; nothing else owns it.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// `fchmod(0700)` on a descriptor just opened with `O_DIRECTORY`, after
/// checking it is one.
fn set_dir_mode(dir: &File) -> io::Result<()> {
    if !dir.metadata()?.is_dir() {
        return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
    }
    dir.set_permissions(Permissions::from_mode(DIR_MODE))
}

/// Linux: an `O_PATH` descriptor needs no permission on the directory itself
/// (only search on its parents). `fchmod` does not take an `O_PATH`
/// descriptor, so the mode goes through `/proc/self/fd/<fd>`, which names
/// exactly the inode the descriptor holds (how glibc implements
/// `fchmodat(AT_SYMLINK_NOFOLLOW)`). Without `/proc` this fails and the
/// caller removes the directory.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_mode_without_read(path: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let dir = open_dir_nofollow(path, libc::O_PATH)?;
    if !dir.metadata()?.is_dir() {
        return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
    }
    fs::set_permissions(
        format!("/proc/self/fd/{}", dir.as_raw_fd()),
        Permissions::from_mode(DIR_MODE),
    )
}

/// macOS: `O_SEARCH` opens a directory for search only, which a `0300`
/// directory (umask `0o477`) still allows its owner; `fchmod` takes that
/// descriptor. Under a umask that also takes the owner's search bit (`0o577`
/// leaves `0200`, `0o777` leaves `0000`) no descriptor can be had at all;
/// then the empty directory is removed and made again by `/bin/mkdir` running
/// with umask `077`, so it is `0700` from its first moment, and its mode is
/// checked through a descriptor as above.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn set_mode_without_read(path: &Path) -> io::Result<()> {
    match open_dir_nofollow(path, libc::O_SEARCH) {
        Ok(dir) => set_dir_mode(&dir),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            remake_with_private_umask(path)?;
            set_dir_mode(&open_dir_nofollow(path, libc::O_RDONLY)?)
        }
        Err(error) => Err(error),
    }
}

/// Removes the empty directory at `path` (`rmdir` refuses a link or a file
/// swapped in there) and creates it again in a child process whose umask is
/// `077`: the umask is per process, and changing Codeg's own would race its
/// other threads. A link or anything else that appears at `path` in between
/// makes `mkdir` fail (it never follows a link).
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn remake_with_private_umask(path: &Path) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    fs::remove_dir(path)?;
    let mut mkdir = Command::new("/bin/mkdir");
    mkdir
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: only `umask`, which is async-signal-safe, runs between `fork`
    // and `exec`.
    unsafe {
        mkdir.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        });
    }
    let output = mkdir.output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "/bin/mkdir {} failed ({}): {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Other Unixes: no descriptor without read access is used here, so a umask
/// that takes the owner's read bit fails the creation (the caller removes the
/// directory) rather than setting the mode through a path.
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
fn set_mode_without_read(path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "{} was created without owner read access (umask) and its mode cannot be set without following links here",
            path.display()
        ),
    ))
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
