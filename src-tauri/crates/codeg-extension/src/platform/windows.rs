//! Windows: owner-only files and directories through a protected DACL whose
//! owner and only grantee is the current user's SID, on a volume with
//! `FILE_PERSISTENT_ACLS`, read back after creation (plan §10.3). Platform
//! module: stream PF implements it with `windows-sys` (`Win32_Security`,
//! `Win32_Security_Authorization`, `Win32_Storage_FileSystem`,
//! `Win32_System_Threading`, `Win32_Foundation`), checking every signature
//! against windows-sys 0.59 before writing it.
//!
//! The descriptor goes into `CreateFileW` / `CreateDirectoryW` through
//! `SECURITY_ATTRIBUTES`, so the object never exists with an inherited DACL.
//! It is built from SDDL, `O:<sid>D:P(A;<flags>;FA;;;<sid>)`, with the SID of
//! the token's user (`TokenUser`), not `OW` (owner rights): an elevated
//! process makes the Administrators group the default owner, and the plan
//! wants this user to be both owner and only grantee. Setting one's own user
//! SID as owner needs no privilege.
//!
//! Paths go to the API as given (no `\\?\` long-path prefix).

use std::ffi::c_void;
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_INSUFFICIENT_BUFFER, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, MAX_PATH,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION,
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FileDispositionInfo, GetVolumeInformationW, GetVolumePathNameW,
    SetFileInformationByHandle, CREATE_NEW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_INFO,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_NONE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::PlatformError;

/// winnt.h `ACCESS_ALLOWED_ACE_TYPE` (`ACE_HEADER.AceType` of an allow
/// entry). windows-sys 0.59 declares it (as `u32 = 0`) in
/// `Win32::System::SystemServices`, a feature this crate does not enable.
// CCR(PF-1)
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

/// winnt.h `FILE_PERSISTENT_ACLS` (a `GetVolumeInformationW` file system
/// flag). windows-sys 0.59 declares it (`u32 = 8`) in
/// `Win32::System::SystemServices`, a feature this crate does not enable.
// CCR(PF-1)
const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;

pub(super) fn create_private_dir(path: &Path) -> Result<(), PlatformError> {
    let wide = wide_path(path)?;
    require_persistent_acls(path)?;
    let user = CurrentUser::query()?;
    let descriptor = private_descriptor(&user, Target::Dir)?;
    let attributes = security_attributes(&descriptor);
    // SAFETY: `wide` is NUL-terminated and `attributes` points at a valid
    // self-relative descriptor that `descriptor` keeps alive for the call.
    if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let checked = read_by_path(path)
        .and_then(|read| read.facts(&user))
        .map_err(PlatformError::from)
        .and_then(|facts| facts.check(path));
    if let Err(error) = checked {
        // Created empty a moment ago: take it back rather than leave a
        // directory that is not private. RemoveDirectoryW removes only an
        // empty directory, and a link swapped in at `path` itself rather
        // than its target. If even that fails, say so.
        return Err(match fs::remove_dir(path) {
            Ok(()) => error,
            Err(cleanup) => with_cleanup_failure(error, path, cleanup),
        });
    }
    Ok(())
}

pub(super) fn create_private_dir_all(path: &Path) -> Result<(), PlatformError> {
    // Refuse a path with a NUL before creating any of its parents.
    wide_path(path)?;
    super::create_missing_levels(path, create_private_dir)
}

pub(super) fn create_private_file(path: &Path) -> Result<File, PlatformError> {
    let wide = wide_path(path)?;
    require_persistent_acls(path)?;
    let user = CurrentUser::query()?;
    let descriptor = private_descriptor(&user, Target::File)?;
    let attributes = security_attributes(&descriptor);
    // Read access too: GENERIC_READ carries READ_CONTROL for the read-back
    // below, and callers `sync_all` (FlushFileBuffers needs write access).
    // DELETE lets a failed read-back remove the file through this handle,
    // whatever the descriptor turned out to be. No sharing: nobody else
    // opens it while it is being filled. FILE_FLAG_OPEN_REPARSE_POINT: a
    // (dangling) link at `path` makes CREATE_NEW fail instead of creating
    // the link's target, as std does for `create_new`.
    // SAFETY: `wide` is NUL-terminated, `attributes` points at a valid
    // descriptor kept alive by `descriptor`; the returned handle is owned
    // below.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_NONE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: a fresh, valid handle that nothing else owns; `File` closes it.
    let file = unsafe { File::from_raw_handle(handle as _) };
    let checked = read_by_handle(&file)
        .and_then(|read| read.facts(&user))
        .map_err(PlatformError::from)
        .and_then(|facts| facts.check(path));
    if let Err(error) = checked {
        // No byte was written: remove the empty file before failing, through
        // the handle we hold (delete on close), so it is this very file and
        // its descriptor cannot stand in the way.
        let cleanup = delete_on_close(&file);
        drop(file);
        return Err(match cleanup {
            Ok(()) => error,
            Err(cleanup) => with_cleanup_failure(error, path, cleanup),
        });
    }
    Ok(file)
}

/// Marks the file open as `file` (opened with DELETE access) for deletion
/// when its last handle closes.
fn delete_on_close(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: `file` is an open handle with DELETE access; `info` is a valid
    // FILE_DISPOSITION_INFO and the size passed is its size.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileDispositionInfo,
            ptr::addr_of!(info).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `error`, extended with the news that the item just created at `path`
/// could not be removed again.
fn with_cleanup_failure(error: PlatformError, path: &Path, cleanup: io::Error) -> PlatformError {
    let note = format!("removing {} again also failed: {cleanup}", path.display());
    match error {
        PlatformError::NotPrivate { path, reason } => PlatformError::NotPrivate {
            path,
            reason: format!("{reason}; {note}"),
        },
        PlatformError::Io(error) => {
            PlatformError::Io(io::Error::new(error.kind(), format!("{error}; {note}")))
        }
        other => other,
    }
}

pub(super) fn volume_supports_persistent_acls(path: &Path) -> Result<bool, PlatformError> {
    // A path with a NUL is refused, not answered for some valid ancestor.
    wide_path(path)?;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    // The volume is that of the deepest part of the path that exists (the
    // file to be created usually does not yet).
    let existing = absolute
        .ancestors()
        .find(|level| fs::symlink_metadata(level).is_ok())
        .unwrap_or(absolute.as_path());
    let wide = wide_path(existing)?;
    let mut root = vec![0u16; wide.len().max(MAX_PATH as usize) + 1];
    // SAFETY: `wide` is NUL-terminated; `root` is writable for the length
    // passed.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut flags = 0u32;
    // SAFETY: `root` holds the NUL-terminated volume root (with its trailing
    // backslash) written above; every buffer we do not want is null with a
    // zero size, and `flags` is a valid out-pointer.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
            ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

pub(super) fn verify_private(path: &Path) -> Result<(), PlatformError> {
    facts(path)?.check(path)
}

/// What the security descriptor of `path` says, read by name. A symbolic
/// link (or junction) is reported as not private without being followed.
pub(super) fn facts(path: &Path) -> Result<Facts, PlatformError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(PlatformError::NotPrivate {
            path: path.to_path_buf(),
            reason: "it is a symbolic link".to_owned(),
        });
    }
    let user = CurrentUser::query()?;
    Ok(read_by_path(path)?.facts(&user)?)
}

/// The parts of a file's or directory's security descriptor that decide
/// whether it is private.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facts {
    /// The owner SID equals the current user's SID.
    pub(super) owner_is_user: bool,
    /// There is a DACL at all (a missing or NULL DACL grants everyone).
    pub(super) dacl_present: bool,
    /// `SE_DACL_PROTECTED`: the DACL does not inherit from the parent.
    pub(super) dacl_protected: bool,
    /// How many entries the DACL has.
    pub(super) ace_count: u32,
    /// The DACL has exactly one entry, an allow entry for the current
    /// user's SID.
    pub(super) sole_ace_allows_user: bool,
}

impl Facts {
    fn check(&self, path: &Path) -> Result<(), PlatformError> {
        let reason = if !self.owner_is_user {
            "its owner is not the current user".to_owned()
        } else if !self.dacl_present {
            "it has no DACL, so everyone has access".to_owned()
        } else if !self.dacl_protected {
            "its DACL inherits entries from the parent (not protected)".to_owned()
        } else if self.ace_count != 1 {
            format!("its DACL has {} entries instead of one", self.ace_count)
        } else if !self.sole_ace_allows_user {
            "its only DACL entry does not grant the current user".to_owned()
        } else {
            return Ok(());
        };
        Err(PlatformError::NotPrivate {
            path: path.to_path_buf(),
            reason,
        })
    }
}

/// Fails with [`PlatformError::NoPersistentAcls`] unless the volume that
/// will hold `path` keeps ACLs.
fn require_persistent_acls(path: &Path) -> Result<(), PlatformError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(path);
    if volume_supports_persistent_acls(parent)? {
        Ok(())
    } else {
        Err(PlatformError::NoPersistentAcls {
            path: path.to_path_buf(),
        })
    }
}

/// Memory the system allocated with `LocalAlloc` on our behalf, freed with
/// `LocalFree` on drop.
struct LocalBox(*mut c_void);

impl Drop for LocalBox {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from an API documented to return
            // LocalAlloc'd memory for the caller to LocalFree, and is freed
            // only here.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// A process token handle, closed on drop.
struct TokenHandle(HANDLE);

impl Drop for TokenHandle {
    fn drop(&mut self) {
        // SAFETY: opened by OpenProcessToken and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// The `TOKEN_USER` of this process's token, copied into a buffer of `u64`s
/// so the structure (which holds a pointer) is suitably aligned. The SID it
/// points at lives inside the same buffer, so it is valid as long as `self`.
struct CurrentUser {
    buf: Vec<u64>,
}

impl CurrentUser {
    fn query() -> io::Result<Self> {
        let mut raw: HANDLE = ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no
        // closing; `raw` is a valid out-pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = TokenHandle(raw);
        let mut len = 0u32;
        // SAFETY: a size query: null buffer of length 0, `len` receives the
        // size needed.
        let ok = unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut len) };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
                return Err(error);
            }
        }
        if (len as usize) < std::mem::size_of::<TOKEN_USER>() {
            return Err(io::Error::other(
                "the process token reported no user information",
            ));
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` is at least `len` bytes long and 8-aligned, enough
        // for TOKEN_USER and the SID that follows it.
        let ok = unsafe {
            GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { buf })
    }

    fn sid(&self) -> PSID {
        // SAFETY: `buf` was filled by GetTokenInformation(TokenUser), so it
        // starts with a TOKEN_USER whose SID points into `buf`.
        unsafe { (*self.buf.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
}

/// `sid` in its string form (`S-1-5-21-…`).
fn sid_string(sid: PSID) -> io::Result<String> {
    let mut raw: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` is a valid SID (it points into a live TOKEN_USER
    // buffer); `raw` receives a LocalAlloc'd NUL-terminated string, owned by
    // `_owned` below.
    if unsafe { ConvertSidToStringSidW(sid, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _owned = LocalBox(raw.cast());
    // SAFETY: the call succeeded, so `raw` is NUL-terminated, and it stays
    // allocated until `_owned` drops at the end of this function, after the
    // slice is last used.
    let units = unsafe {
        let mut len = 0usize;
        while *raw.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(raw, len)
    };
    String::from_utf16(units).map_err(|_| io::Error::other("the user's SID string is not UTF-16"))
}

/// What the descriptor is for: a directory's entry is also inherited by
/// what is created inside it (`OICI`), a file's has no inheritance flags.
#[derive(Clone, Copy)]
enum Target {
    File,
    Dir,
}

/// A self-relative descriptor: owner = the current user, DACL protected with
/// one entry granting the current user full access.
fn private_descriptor(user: &CurrentUser, target: Target) -> io::Result<LocalBox> {
    let sid = sid_string(user.sid())?;
    let inherit = match target {
        Target::File => "",
        Target::Dir => "OICI",
    };
    let sddl = wide_str(&format!("O:{sid}D:P(A;{inherit};FA;;;{sid})"));
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated; `descriptor` receives a LocalAlloc'd
    // descriptor, owned by the returned LocalBox; the size out-pointer is
    // optional.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalBox(descriptor))
}

/// Attributes carrying `descriptor`; valid while `descriptor` lives.
fn security_attributes(descriptor: &LocalBox) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    }
}

/// An owner and DACL read back from an object. Both point into `descriptor`
/// (or are null) and stay valid as long as `self`.
struct ReadBack {
    owner: PSID,
    dacl: *mut ACL,
    descriptor: LocalBox,
}

const READ_BACK_INFO: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

fn read_by_path(path: &Path) -> io::Result<ReadBack> {
    let wide = wide_path(path)?;
    let mut owner: PSID = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated; the out-pointers are valid locals;
    // the group and SACL are not asked for. `owner` and `dacl` point into
    // `descriptor`, which ReadBack owns and frees.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            READ_BACK_INFO,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(ReadBack {
        owner,
        dacl,
        descriptor: LocalBox(descriptor),
    })
}

fn read_by_handle(file: &File) -> io::Result<ReadBack> {
    let mut owner: PSID = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `file` is an open handle with READ_CONTROL (GENERIC_READ); the
    // out-pointers are valid locals. `owner` and `dacl` point into
    // `descriptor`, which ReadBack owns and frees.
    let rc = unsafe {
        GetSecurityInfo(
            file.as_raw_handle() as HANDLE,
            SE_FILE_OBJECT,
            READ_BACK_INFO,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(ReadBack {
        owner,
        dacl,
        descriptor: LocalBox(descriptor),
    })
}

impl ReadBack {
    fn facts(&self, user: &CurrentUser) -> io::Result<Facts> {
        let user_sid = user.sid();
        let owner_is_user = !self.owner.is_null()
            // SAFETY: both SIDs are valid: the owner points into the live
            // descriptor, the user's into the live token buffer.
            && unsafe { EqualSid(self.owner, user_sid) } != 0;

        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        // SAFETY: the descriptor is the valid one the read returned; both
        // out-pointers are valid locals.
        let ok =
            unsafe { GetSecurityDescriptorControl(self.descriptor.0, &mut control, &mut revision) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let dacl_protected = control & SE_DACL_PROTECTED != 0;

        if self.dacl.is_null() {
            return Ok(Facts {
                owner_is_user,
                dacl_present: false,
                dacl_protected,
                ace_count: 0,
                sole_ace_allows_user: false,
            });
        }

        let mut size = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: the DACL points into the live descriptor; `size` is a valid
        // ACL_SIZE_INFORMATION of the length passed.
        let ok = unsafe {
            GetAclInformation(
                self.dacl,
                ptr::addr_of_mut!(size).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let ace_count = size.AceCount;

        let mut sole_ace_allows_user = false;
        if ace_count == 1 {
            let mut ace: *mut c_void = ptr::null_mut();
            // SAFETY: the DACL is valid and has an entry at index 0; `ace`
            // receives a pointer into the DACL.
            if unsafe { GetAce(self.dacl, 0, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `ace` points at a whole ACE inside the live DACL (ACEs
            // are DWORD-aligned). Its header says which type it is; only for
            // an allow entry is it read as ACCESS_ALLOWED_ACE, whose SID
            // starts at `SidStart` (taken by address, never as a reference).
            sole_ace_allows_user = unsafe {
                let header = ace.cast::<ACE_HEADER>();
                if (*header).AceType == ACCESS_ALLOWED_ACE_TYPE {
                    let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
                    let sid: PSID = ptr::addr_of_mut!((*allowed).SidStart).cast();
                    EqualSid(sid, user_sid) != 0
                } else {
                    false
                }
            };
        }

        Ok(Facts {
            owner_is_user,
            dacl_present: true,
            dacl_protected,
            ace_count,
            sole_ace_allows_user,
        })
    }
}

fn wide_str(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// `path` as a NUL-terminated wide string. A path with a NUL inside is
/// refused (as std does): Win32 would silently use only the part before it.
fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} contains a NUL character", path.display()),
        ));
    }
    wide.push(0);
    Ok(wide)
}
