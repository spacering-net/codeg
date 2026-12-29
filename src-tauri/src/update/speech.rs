//! The speech engine of a server upgraded in place from a version older than
//! voice input. Such a version's updater puts the files it knows in place and
//! leaves the rest of the archive, so the new server comes up without its
//! `codeg-speech/`. It then fetches the directory itself: the archive of the
//! very version that runs, over the same signed path an update takes, and of
//! it only that directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Mutex;

use super::{install, version};
use crate::app_error::AppCommandError;

/// Fetch the engine in the background if an upgrade left it out. For
/// `codeg-server` to call once at startup, with `AppState::system_op_lock`.
///
/// Does nothing where the server was not upgraded in place: a server built
/// here, or an image built without the engine, is meant to be as it is. When
/// it fails, the next start tries again.
pub fn restore_in_background(data_dir: PathBuf, system_op_lock: Arc<Mutex<()>>) {
    let Ok(dir) = install::speech_dir() else {
        return;
    };
    if install::has_speech_engine(&dir) || !install::rollback_available() {
        return;
    }
    tokio::spawn(async move {
        tracing::info!("[update] the upgrade brought no speech engine, fetching it");
        match restore(&dir, &data_dir, &system_op_lock).await {
            Ok(()) => tracing::info!("[update] speech engine at {}", dir.display()),
            Err(e) => tracing::warn!(
                "[update] could not fetch the speech engine: {} {}",
                e.message,
                e.detail.as_deref().unwrap_or("")
            ),
        }
    });
}

async fn restore(dir: &Path, data_dir: &Path, lock: &Mutex<()>) -> Result<(), AppCommandError> {
    let Some(asset) = install::asset_basename() else {
        return Ok(());
    };
    let running = env!("CARGO_PKG_VERSION");
    let (bundle, _cleanup) = install::fetch_bundle(
        &version::release_base(running),
        asset,
        running,
        &data_dir.join(format!(".codeg-speech-{}", std::process::id())),
        &|_, _, _| {},
    )
    .await?;
    // Only now: a download of minutes must not hold up an update, a rollback
    // or a restart. One that came in between has put its own engine there.
    let _guard = lock.lock().await;
    put_in_place(dir, &bundle)
}

/// The engine of the unpacked archive at `bundle` put at `dir`, unless one is
/// there by now.
fn put_in_place(dir: &Path, bundle: &Path) -> Result<(), AppCommandError> {
    if install::has_speech_engine(dir) {
        return Ok(());
    }
    let unpacked = bundle.join("codeg-speech");
    if !install::has_speech_engine(&unpacked) {
        return Err(AppCommandError::not_found(
            "The release archive has no speech engine",
        ));
    }
    // Remains without a program are no version to go back to.
    let _ = std::fs::remove_dir_all(dir);
    install::replace_speech_dir(dir, &unpacked)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: &str = if cfg!(windows) {
        "codeg-speech.exe"
    } else {
        "codeg-speech"
    };

    fn write(dir: &Path, program: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(PROGRAM), program).unwrap();
    }

    #[test]
    fn only_a_missing_engine_is_put_in_place() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("bundle");
        let dir = root.path().join("bin").join("codeg-speech");

        // An archive of a release without it.
        std::fs::create_dir_all(&bundle).unwrap();
        assert!(put_in_place(&dir, &bundle).is_err());
        assert!(!dir.exists());

        write(&bundle.join("codeg-speech"), "fetched");
        // An empty file is none, and nothing to keep a backup of.
        write(&dir, "");
        put_in_place(&dir, &bundle).unwrap();
        assert_eq!(std::fs::read(dir.join(PROGRAM)).unwrap(), b"fetched");
        assert!(!root.path().join("bin").join("codeg-speech.bak").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(PROGRAM)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o111, 0o111);
        }

        // An update put its own there while this one was being fetched.
        write(&dir, "newer");
        put_in_place(&dir, &bundle).unwrap();
        assert_eq!(std::fs::read(dir.join(PROGRAM)).unwrap(), b"newer");
    }
}
