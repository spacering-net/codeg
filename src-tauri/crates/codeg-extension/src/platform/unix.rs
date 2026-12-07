//! Unix: owner-only files (`0600`) and directories (`0700`), created with
//! those modes (`OpenOptionsExt::mode`, `DirBuilderExt::mode`) so they never
//! exist with wider permissions, whatever the umask. Platform module: stream
//! PF implements it.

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
