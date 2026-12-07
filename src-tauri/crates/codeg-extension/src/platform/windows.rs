//! Windows: owner-only files and directories through a protected DACL whose
//! owner and only grantee is the current user's SID, on a volume with
//! `FILE_PERSISTENT_ACLS`, read back after creation (plan §10.3). Platform
//! module: stream PF implements it with `windows-sys` (`Win32_Security`,
//! `Win32_Security_Authorization`, `Win32_Storage_FileSystem`,
//! `Win32_System_Threading`, `Win32_Foundation`), checking every signature
//! against windows-sys 0.59 before writing it.

use std::fs::File;
use std::path::Path;

use crate::error::ExtError;

use super::PlatformError;

pub(super) fn create_private_dir(path: &Path) -> Result<(), PlatformError> {
    let _ = path;
    // NOT_IMPLEMENTED(PF)
    Err(ExtError::not_implemented("PF").into())
}

pub(super) fn create_private_dir_all(path: &Path) -> Result<(), PlatformError> {
    let _ = path;
    // NOT_IMPLEMENTED(PF)
    Err(ExtError::not_implemented("PF").into())
}

pub(super) fn create_private_file(path: &Path) -> Result<File, PlatformError> {
    let _ = path;
    // NOT_IMPLEMENTED(PF)
    Err(ExtError::not_implemented("PF").into())
}

pub(super) fn volume_supports_persistent_acls(path: &Path) -> Result<bool, PlatformError> {
    let _ = path;
    // NOT_IMPLEMENTED(PF)
    Err(ExtError::not_implemented("PF").into())
}

pub(super) fn verify_private(path: &Path) -> Result<(), PlatformError> {
    let _ = path;
    // NOT_IMPLEMENTED(PF)
    Err(ExtError::not_implemented("PF").into())
}
