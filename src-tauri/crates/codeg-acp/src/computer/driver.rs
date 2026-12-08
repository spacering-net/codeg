//! The pinned cua-driver release: the pins themselves live with the helper
//! (`codeg_computer_helper::driver`, re-exported here); this is codeg's side,
//! which fetches that release into the binary cache, finds it there and
//! throws it away. The helper is told the resulting path and checks the file
//! against the pins itself, before every launch.

pub use codeg_computer_helper::driver::*;

use crate::acp::error::AcpError;

/// Held across every change to the cached driver files — a download for a
/// helper that is starting, one a person asked for from Settings, a removal —
/// so that none of them finds the files half made by another.
static FILES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Download (or find in the cache) the pinned driver for this platform, and
/// return its path.
///
/// The archive digest is checked before anything is unpacked. The executable
/// digest is the helper's to check, before every launch — this function runs
/// in codeg, and a check made here would be a check of a file an agent can
/// replace a moment later.
pub async fn ensure_driver(on_progress: impl Fn(&str)) -> Result<std::path::PathBuf, AcpError> {
    let artifact = artifact_for_current_platform().ok_or_else(|| {
        AcpError::DownloadFailed(format!(
            "cua-driver has no release for {}",
            crate::acp::registry::current_platform()
        ))
    })?;
    let _files = FILES.lock().await;
    crate::acp::binary_cache::ensure_tool_binary_with_progress(
        DRIVER_CACHE_ID,
        DRIVER_VERSION,
        artifact.url,
        DRIVER_COMMAND,
        Some(artifact.archive_sha256),
        on_progress,
    )
    .await
}

/// Throw every cached driver away, so the next [`ensure_driver`] downloads
/// the pinned one again: for a cached file the helper refused (a corrupted
/// download, or one someone replaced), and for a person removing the driver.
pub async fn forget_cached_driver() -> Result<(), AcpError> {
    let _files = FILES.lock().await;
    crate::acp::binary_cache::clear_tool_cache(DRIVER_CACHE_ID)
}

/// The driver releases in the cache, newest first.
pub fn installed_driver_versions() -> Result<Vec<String>, AcpError> {
    crate::acp::binary_cache::tool_installed_versions(DRIVER_CACHE_ID, DRIVER_COMMAND)
}

/// Where the pinned release's executable is, when it is in the cache.
pub fn cached_driver_path() -> Option<std::path::PathBuf> {
    crate::acp::binary_cache::tool_binary_path(DRIVER_CACHE_ID, DRIVER_VERSION, DRIVER_COMMAND)
}

#[cfg(test)]
mod tests {
    /// The helper picks its pin by its own spelling of the platform; codeg
    /// downloads by the registry's. They must be the same spelling, or the
    /// helper would refuse the driver codeg fetched.
    #[test]
    fn the_helper_names_this_platform_as_the_registry_does() {
        assert_eq!(
            super::current_platform(),
            crate::acp::registry::current_platform()
        );
    }
}
