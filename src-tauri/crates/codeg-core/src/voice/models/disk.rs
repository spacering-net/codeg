//! Where the models are, and which of them can be trusted.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::catalog::Artifact;
use crate::voice::types::{VoiceError, VoiceErrorCode};

/// The rule of `acp-binaries` (`acp::binary_cache::cache_dir`):
/// `$CODEG_HOME`, else `$CODEG_DATA_DIR`, else the local app data directory.
pub(super) fn models_dir() -> PathBuf {
    let base = ["CODEG_HOME", "CODEG_DATA_DIR"]
        .into_iter()
        .find_map(|name| std::env::var_os(name).filter(|dir| !dir.is_empty()))
        .map(PathBuf::from)
        .or_else(|| Some(dirs::data_local_dir()?.join("app.codeg")))
        .unwrap_or_else(crate::paths::codeg_home_dir);
    base.join("speech-models")
}

/// One file of the catalog, here.
#[derive(Debug, Clone)]
pub(super) struct Place {
    pub artifact: Artifact,
    pub dir: PathBuf,
    pub file: PathBuf,
    /// What came so far. Named after the checksum: a newer pin must not go on
    /// from an older one's bytes.
    pub part: PathBuf,
    marker: PathBuf,
}

/// Says that `file` had the checksum when it looked like this. Hashing some
/// hundred megabytes for every recording would take seconds.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Marker {
    size: u64,
    mtime_ns: u64,
    sha256: String,
}

impl Place {
    pub fn new(dir: &Path, artifact: Artifact) -> Self {
        let name = artifact.file;
        Self {
            artifact,
            dir: dir.to_path_buf(),
            file: dir.join(name),
            part: dir.join(format!("{name}.{}.part", &artifact.sha256[..8])),
            marker: dir.join(format!("{name}.verified")),
        }
    }

    pub fn is_verified(&self) -> bool {
        let Ok(raw) = fs::read(&self.marker) else {
            return false;
        };
        let Ok(marker) = serde_json::from_slice::<Marker>(&raw) else {
            return false;
        };
        marker.sha256 == self.artifact.sha256
            && marker.size == self.artifact.size
            && self.look().is_ok_and(|now| now == marker)
    }

    /// The caller has just seen that the checksum is right.
    pub fn mark_verified(&self) -> io::Result<()> {
        fs::write(&self.marker, serde_json::to_vec(&self.look()?)?)
    }

    fn look(&self) -> io::Result<Marker> {
        let meta = fs::metadata(&self.file)?;
        let mtime = meta.modified()?.duration_since(UNIX_EPOCH);
        Ok(Marker {
            size: meta.len(),
            mtime_ns: mtime.map_or(0, |t| t.as_nanos() as u64),
            sha256: self.artifact.sha256.to_string(),
        })
    }

    /// The whole file is here, whether or not it was verified.
    pub fn is_whole(&self) -> bool {
        file_len(&self.file) == Some(self.artifact.size)
    }

    pub fn received(&self) -> u64 {
        if self.is_whole() {
            return self.artifact.size;
        }
        file_len(&self.part).unwrap_or(0).min(self.artifact.size)
    }

    /// Delete everything of this file. The file itself goes first: when it is
    /// in use, nothing changes.
    pub fn remove(&self) -> io::Result<()> {
        remove_if_there(&self.file)?;
        let entries = match fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        let prefix = format!("{}.", self.artifact.file);
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                remove_if_there(&entry.path())?;
            }
        }
        Ok(())
    }
}

pub(super) fn file_len(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    meta.is_file().then_some(meta.len())
}

pub(super) fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// Whether the file has the checksum; `None` when cancelled.
pub(super) fn has_checksum(
    path: &Path,
    sha256: &str,
    cancel: &CancellationToken,
) -> io::Result<Option<bool>> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        match file.read(&mut buffer)? {
            0 => break,
            n => hasher.update(&buffer[..n]),
        }
    }
    Ok(Some(format!("{:x}", hasher.finalize()) == sha256))
}

pub(super) fn write_error(e: io::Error) -> VoiceError {
    let code = match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => VoiceErrorCode::DiskFull,
        _ => VoiceErrorCode::Internal,
    };
    VoiceError::new(code, format!("cannot store the model: {e}"))
}

pub(super) fn remove_error(e: io::Error) -> VoiceError {
    // Access denied, sharing violation, lock violation, mapped by a process:
    // what Windows says of a file that is open.
    let in_use = cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224));
    let code = if in_use {
        VoiceErrorCode::ModelInUse
    } else {
        VoiceErrorCode::Internal
    };
    VoiceError::new(code, format!("cannot delete the model: {e}"))
}

/// Bytes this user can still write under `dir`; `None` when the system does
/// not say.
#[cfg(unix)]
pub(super) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` ends in a NUL, and `stat` is only read after success.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    // The fields' widths differ between systems.
    #[allow(clippy::unnecessary_cast)]
    let free = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
    Some(free)
}

#[cfg(windows)]
pub(super) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `path` ends in a NUL, and the outputs not wanted may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}
