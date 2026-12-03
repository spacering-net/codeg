use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::acp::cursor_acp_retry_compat;
use crate::acp::error::AcpError;
use crate::acp::registry;
use crate::models::agent::AgentType;

/// Process-local counter appended to rename-aside trash directory names. Guards
/// against the rare case where two `clear_agent_cache` calls land in the same
/// `SystemTime::now()` tick (Windows `GetSystemTimePreciseAsFileTime` has ~100ns
/// resolution) and would otherwise collide on the rename target.
static TRASH_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Root for codeg-managed agent binaries.
///
/// Resolution order mirrors `paths.rs`:
/// 1. `$CODEG_HOME/acp-binaries`
/// 2. `$CODEG_DATA_DIR/acp-binaries` (server mode)
/// 3. `<data-local>/app.codeg/acp-binaries`
///
/// **Not** `dirs::cache_dir()`, which is where this used to live. On Windows
/// the two are the same directory (`%LOCALAPPDATA%`), so nothing moves there.
/// On macOS `cache_dir()` is `~/Library/Caches`, which the platform documents
/// as reclaimable and which storage optimization, APFS purging and third-party
/// cleaners all treat as fair game; on Linux `~/.cache` is XDG-defined as safe
/// to delete. Neither is a defensible home for several hundred megabytes of
/// agent runtime that cannot be regenerated without a network round trip —
/// losing it presents to the user as "the agent I installed is gone".
pub(crate) fn cache_dir() -> Result<PathBuf, AcpError> {
    if let Some(custom) = std::env::var_os("CODEG_HOME").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(custom).join("acp-binaries"));
    }
    if let Some(data) = std::env::var_os("CODEG_DATA_DIR").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(data).join("acp-binaries"));
    }
    let base = dirs::data_local_dir()
        .ok_or_else(|| AcpError::DownloadFailed("cannot determine data directory".into()))?;
    Ok(base.join("app.codeg").join("acp-binaries"))
}

/// The pre-relocation root, when it is a DIFFERENT directory that still exists.
///
/// `None` once migration has finished — and permanently `None` on Windows and
/// under either env override, where old and new resolve to the same path. Every
/// read-through below is therefore a transient state that ends when
/// [`migrate_legacy_root`] succeeds, never a steady-state dual root.
pub(crate) fn legacy_cache_dir() -> Option<PathBuf> {
    let legacy = dirs::cache_dir()?.join("app.codeg").join("acp-binaries");
    let current = cache_dir().ok()?;
    (legacy != current && legacy.is_dir()).then_some(legacy)
}

/// Directory where codeg caches a managed `uv` toolchain (`uv` + `uvx`),
/// downloaded on demand when the user has no system `uv` (used to launch
/// custom Python ACP agents). Layout:
/// `<cache_dir>/uv-tool/<platform>/{uv,uvx}`.
pub(crate) fn uv_tool_dir() -> Result<PathBuf, AcpError> {
    Ok(cache_dir()?
        .join("uv-tool")
        .join(registry::current_platform()))
}

/// Locate a codeg-managed uv tool binary (`uv` or `uvx`) if it has already
/// been downloaded into the cache. Returns `None` when not present, so
/// callers fall back to PATH / common install locations.
pub fn find_cached_uv_tool(tool: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_string()
    };
    let path = uv_tool_dir().ok()?.join(exe);
    path.is_file().then_some(path)
}

/// Pinned `uv` toolchain version codeg downloads on demand when the user has no
/// system `uv` (used to launch custom Python ACP agents).
const UV_TOOL_VERSION: &str = "0.8.10";

/// Build the astral-sh/uv release archive URL for the current platform.
fn uv_archive_url() -> Option<String> {
    let (target, ext) = match registry::current_platform() {
        "darwin-aarch64" => ("aarch64-apple-darwin", "tar.gz"),
        "darwin-x86_64" => ("x86_64-apple-darwin", "tar.gz"),
        "linux-aarch64" => ("aarch64-unknown-linux-gnu", "tar.gz"),
        "linux-x86_64" => ("x86_64-unknown-linux-gnu", "tar.gz"),
        "windows-aarch64" => ("aarch64-pc-windows-msvc", "zip"),
        "windows-x86_64" => ("x86_64-pc-windows-msvc", "zip"),
        _ => return None,
    };
    Some(format!(
        "https://github.com/astral-sh/uv/releases/download/{UV_TOOL_VERSION}/uv-{target}.{ext}"
    ))
}

/// Download + cache the `uv` toolchain (`uv` + `uvx`) into codeg's cache when no
/// system `uv` is available, so Python ACP agents work with zero prerequisites.
/// Idempotent: returns the cached `uvx` path immediately if already present.
pub async fn ensure_uv_tool(on_progress: impl Fn(&str)) -> Result<PathBuf, AcpError> {
    if let Some(uvx) = find_cached_uv_tool("uvx").filter(|_| find_cached_uv_tool("uv").is_some()) {
        on_progress("uv already cached, skipping download");
        return Ok(uvx);
    }

    let url = uv_archive_url().ok_or_else(|| {
        AcpError::PlatformNotSupported(format!(
            "uv is not available for platform {}",
            registry::current_platform()
        ))
    })?;

    let dir = uv_tool_dir()?;
    let install = StagedInstall::new(&cache_dir()?, dir)?;
    let (uv_name, uvx_name) = if cfg!(windows) {
        ("uv.exe", "uvx.exe")
    } else {
        ("uv", "uvx")
    };
    on_progress(&format!("Downloading uv {UV_TOOL_VERSION}..."));
    let mut archive = download_archive(
        &reqwest::Client::new(),
        &url,
        &install.staging.path().join("archive"),
        &on_progress,
    )
    .await?;
    verify_archive_sha256(&mut archive, None)?;
    unpack_download(&url, archive, &install.extracted, uvx_name, &on_progress)?;
    for name in [uv_name, uvx_name] {
        let extracted = find_binary_recursive(&install.extracted, name)
            .ok_or_else(|| AcpError::DownloadFailed(format!("'{name}' not found in uv archive")))?;
        stage_executable(&extracted, &install.ready.join(name))?;
    }
    let (path, _) = tokio::task::spawn_blocking(move || {
        install.publish(Path::new(uvx_name), |dir| {
            Ok(
                (dir.join(uv_name).is_file() && dir.join(uvx_name).is_file())
                    .then(|| dir.join(uvx_name)),
            )
        })
    })
    .await
    .map_err(install_error)??;
    on_progress("uv installed successfully");
    Ok(path)
}

/// Marker recording that a `Uvx` agent's package has been pre-fetched into
/// uvx's cache (written by the prepare step). The file content is the prepared
/// version string. Lets the connect/status paths report readiness without
/// introspecting uvx's internal cache or triggering a download.
fn uvx_prepared_marker(registry_id: &str) -> Result<PathBuf, AcpError> {
    Ok(cache_dir()?.join("uvx-prepared").join(registry_id))
}

/// Return the prepared version for a Uvx agent, or `None` if it has not been
/// prepared yet.
pub fn uvx_prepared_version(agent_type: AgentType) -> Option<String> {
    let path = uvx_prepared_marker(registry::registry_id_for(agent_type)).ok()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let v = raw.trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// Record that a Uvx agent's package (at `version`) has been pre-fetched.
pub fn mark_uvx_agent_prepared(agent_type: AgentType, version: &str) -> Result<(), AcpError> {
    let path = uvx_prepared_marker(registry::registry_id_for(agent_type))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AcpError::DownloadFailed(format!("create uvx marker dir failed: {e}")))?;
    }
    std::fs::write(&path, version.as_bytes())
        .map_err(|e| AcpError::DownloadFailed(format!("write uvx marker failed: {e}")))
}

/// Remove a Uvx agent's prepared marker (used on uninstall). Absent marker is OK.
pub fn clear_uvx_agent_prepared(agent_type: AgentType) -> Result<(), AcpError> {
    let path = uvx_prepared_marker(registry::registry_id_for(agent_type))?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AcpError::DownloadFailed(format!(
            "remove uvx marker failed: {e}"
        ))),
    }
}

fn normalize_version_label(version: &str) -> String {
    let trimmed = version.trim();
    if let Some(stripped) = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
    {
        stripped.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn agent_cache_key(agent_type: AgentType) -> String {
    registry::registry_id_for(agent_type).to_string()
}

pub(crate) fn binary_dir(agent_id: &str, version: &str) -> Result<PathBuf, AcpError> {
    let version = normalize_version_label(version);
    if version.is_empty() {
        return Err(AcpError::DownloadFailed(
            "binary version is empty".to_string(),
        ));
    }

    Ok(cache_dir()?
        .join(agent_id)
        .join(version)
        .join(registry::current_platform()))
}

/// Move a pre-relocation binary root into the persistent one.
///
/// Called at startup from a detached thread. Best effort and idempotent: a
/// failure leaves the legacy root in place, where the read-through paths keep
/// finding it, and the next startup tries again.
///
/// Whole-root, not per agent: it also holds the managed `uv` toolchain
/// (`uv-tool/`), the Uvx prepared-version markers (`uvx-prepared/`) and the
/// `.trash/` aside directory, and leaving any of those behind would strand a
/// working install just as thoroughly as leaving a binary behind.
pub fn migrate_legacy_root() {
    let Some(legacy) = legacy_cache_dir() else {
        return;
    };
    let Ok(current) = cache_dir() else {
        return;
    };
    migrate_root(&legacy, &current);
}

/// [`migrate_legacy_root`] with both roots handed in, so the behaviour that
/// matters — cross-filesystem fallback, merge into an existing destination,
/// and never dropping a source whose copy did not land — is testable without
/// touching process-wide env.
fn migrate_root(legacy: &Path, current: &Path) {
    // Fast path: nothing at the destination yet, so the whole tree can be
    // renamed. Same volume in the normal case, which makes this instant.
    if !current.exists() {
        if let Some(parent) = current.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::rename(legacy, current).is_ok() {
            tracing::info!(
                "[ACP] moved agent binaries {} -> {}",
                legacy.display(),
                current.display()
            );
            return;
        }
    }

    // Either the destination already has content, or the rename failed —
    // typically `EXDEV`, because `~/.cache` and `~/.local/share` need not be on
    // one filesystem. Copy entry by entry, and only drop a source once its copy
    // is verified present. NOT a permanent read-through fallback: leaving the
    // legacy root as a live second root would make `ensure_binary_*` short
    // circuit on the old copy and never populate the new one, while
    // `clear_agent_cache` deleted only the new one — so an uninstall would undo
    // itself on the next read.
    if std::fs::create_dir_all(current).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(legacy) else {
        return;
    };
    let staging_root = current.join(MIGRATION_STAGING);
    let _ = std::fs::create_dir_all(&staging_root);
    sweep_dead_staging(&staging_root);
    let mut all_moved = true;
    for entry in entries {
        // A per-entry error means this child was NOT migrated, so the legacy
        // root has to survive. `.flatten()` here would swallow that and let the
        // final `remove_dir_all` delete something nothing ever copied.
        let Ok(entry) = entry else {
            all_moved = false;
            continue;
        };
        let from = entry.path();
        let to = current.join(entry.file_name());
        if to.exists() {
            // The destination already has this agent/tool. The newer root wins;
            // the stale copy is redundant.
            all_moved &= std::fs::remove_dir_all(&from).is_ok();
            continue;
        }
        if std::fs::rename(&from, &to).is_ok() {
            continue;
        }
        // Cross-filesystem (`EXDEV`): `~/.cache` and `~/.local/share` need not
        // be one volume. Copy into a PRIVATE staging directory and rename that
        // into place, so `to` only ever exists complete. Two failures depend on
        // it. A crash mid-copy would otherwise leave a half-tree that the next
        // startup reads as a finished migration — `to.exists()` — and then
        // deletes the intact source over. And a second codeg running the same
        // migration would otherwise be able to delete the copy this one just
        // landed, because its cleanup would name `to`; now its cleanup can only
        // ever reach its own staging directory.
        let staging = staging_root.join(format!(
            "{}-{}",
            std::process::id(),
            TRASH_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&staging);
        match copy_tree(&from, &staging).and_then(|()| std::fs::rename(&staging, &to)) {
            Ok(()) => {
                all_moved &= std::fs::remove_dir_all(&from).is_ok();
            }
            Err(e) => {
                tracing::warn!(
                    "[ACP] could not migrate {} -> {}: {e}; retrying next startup",
                    from.display(),
                    to.display()
                );
                let _ = std::fs::remove_dir_all(&staging);
                all_moved = false;
            }
        }
    }
    if all_moved {
        let _ = std::fs::remove_dir_all(legacy);
        tracing::info!(
            "[ACP] migrated agent binaries to {} (legacy root removed)",
            current.display()
        );
    }
}

/// Where a cross-volume migration assembles a copy before publishing it, as a
/// child of the destination root.
///
/// Deliberately NOT `.trash/`, which was the first thing to hand and is wrong:
/// [`sweep_trash`] deletes every child of that directory unconditionally, and a
/// peer codeg sweeping while this one is mid-copy would delete the staging tree
/// out from under it. On Unix that is worse than it sounds — `remove_dir_all`
/// walks by descriptor, so a sweep that opened the directory can keep deleting
/// through the rename and gut the copy AFTER it was published, while the legacy
/// source is being removed on the strength of that same rename.
///
/// Nothing enumerates this name: agent and version lookups join a specific
/// agent id, and the trash sweep reads `.trash/`.
const MIGRATION_STAGING: &str = ".migrating";

/// Drop staging directories left behind by a codeg that is no longer running.
///
/// Owner-pid gated for the same reason `acp::scratch_dir`'s foreign sweep is:
/// a peer instance may be using one right now, and only a POSITIVELY confirmed
/// dead owner authorizes a delete. "The probe failed" is not "the owner is
/// gone" — hence the tri-state probe rather than a bool.
fn sweep_dead_staging(staging_root: &Path) {
    let Ok(entries) = std::fs::read_dir(staging_root) else {
        return;
    };
    let ours = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name
            .split('-')
            .next()
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        // Our own pid can only appear here because some EARLIER process held
        // that number: this runs before this process stages anything, and
        // migration runs once per process.
        if pid != ours
            && crate::acp::scratch_dir::probe_pid(pid) != crate::acp::scratch_dir::PidState::Dead
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

/// Recursive copy used by [`migrate_legacy_root`] when a rename cannot cross
/// the filesystem boundary. Returns the first error, leaving the caller to
/// clean up the partial destination.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        // Recreated, never followed and never skipped. Skipping used to be
        // reported as success, after which the SOURCE was deleted — so a `uv`
        // tool venv, whose `bin/` entries are links, would migrate into an
        // install that is missing exactly the files it launches through.
        let target = std::fs::read_link(from)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, to)?;
            return Ok(());
        }
        #[cfg(windows)]
        {
            // Creating a symlink on Windows needs Developer Mode or
            // `SeCreateSymbolicLinkPrivilege`, so this can legitimately fail —
            // and an error is the right answer: the caller keeps the source
            // whenever a copy does not land. (Barely reachable: on Windows the
            // two roots are the same path unless `CODEG_HOME`/`CODEG_DATA_DIR`
            // moves one of them, so there is normally nothing to migrate.)
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                format!(
                    "cannot recreate symlink {} -> {}",
                    from.display(),
                    target.display()
                ),
            ));
        }
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    std::fs::copy(from, to)?;
    // The executable bit is the whole point of a binary cache; `fs::copy`
    // preserves it on Unix, but re-assert it for anything that was marked
    // executable so a copied agent stays launchable.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 != 0 {
            let _ = std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

pub fn clear_agent_cache(agent_type: AgentType) -> Result<(), AcpError> {
    let agent_id = agent_cache_key(agent_type);
    // BOTH roots, and both have to succeed. While a migration is pending the
    // legacy root is still readable, so a legacy copy that survives an
    // "uninstall" is not a harmless leftover: `installed_binary_path` falls
    // back to it and launches the agent the user just removed. Reporting
    // success there would be a lie the next launch tells on — hence a real
    // rename-aside fallback on the legacy root too, and a propagated error
    // rather than `let _ =`.
    let legacy = match legacy_cache_dir() {
        Some(legacy) => clear_agent_dir_in(&legacy, &agent_id),
        None => Ok(()),
    };
    // Attempted regardless of the legacy outcome — a failure on one root is no
    // reason to leave the other populated — then the first error wins.
    let current = clear_agent_dir_in(&cache_dir()?, &agent_id);
    legacy.and(current)
}

/// Remove one agent's directory from ONE cache root.
fn clear_agent_dir_in(root: &Path, agent_id: &str) -> Result<(), AcpError> {
    let dir = root.join(agent_id);
    if !dir.exists() {
        return Ok(());
    }

    if std::fs::remove_dir_all(&dir).is_ok() {
        return Ok(());
    }

    // Windows: a running `<cmd>.exe` (ours or anti-virus scanning it) keeps the
    // file locked, so `remove_dir_all` returns ERROR_ACCESS_DENIED. NTFS allows
    // renaming a directory whose children are locked because rename only
    // updates the parent directory entry; the locked file's FILE_OBJECT keeps
    // working under the new path. The aside is swept on next startup.
    //
    // `.trash/` under THIS root, not the current one: a rename cannot cross a
    // filesystem, and the two roots need not be on one.
    let trash_root = root.join(".trash");
    let _ = std::fs::create_dir_all(&trash_root);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = TRASH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let aside = trash_root.join(format!("{agent_id}-{stamp}-{counter}"));
    std::fs::rename(&dir, &aside)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to clear cache: {e}")))?;

    let _ = std::fs::remove_dir_all(&aside);
    Ok(())
}

/// Best-effort cleanup of trash directories left behind by
/// `clear_agent_cache`'s rename-aside fallback. Designed to be run from a
/// detached OS thread at startup: every error path is silently swallowed,
/// no logs, no panics escape, no subprocesses spawned. Whatever cannot be
/// removed (e.g. a binary still locked by an external process) is left for
/// the next startup.
///
/// Iterates children rather than nuking the parent so that a concurrent
/// `clear_agent_cache` racing to rename a fresh entry into `.trash/` cannot
/// have its target directory yanked out from under it.
pub fn sweep_trash() {
    // Both roots: a migration that has not completed still has a `.trash/`
    // under the old one, and nothing else would ever come back for it.
    let roots = [cache_dir().ok(), legacy_cache_dir()];
    for base in roots.into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(base.join(".trash")) else {
            continue;
        };
        for entry in entries.flatten() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Dir-tree entry for a cache key, when the agent's archive is extracted as a
/// whole directory instead of a single copied-out binary (see
/// `AgentDistribution::Binary::dir_entry`).
fn dir_entry_for_agent_id(agent_id: &str) -> Option<registry::BinaryDirEntry> {
    let agent_type = registry::from_registry_id(agent_id)?;
    match registry::get_agent_meta(agent_type).distribution {
        registry::AgentDistribution::Binary { dir_entry, .. } => dir_entry,
        _ => None,
    }
}

/// Validate the resolved file, including intermediate archive symlinks.
pub(crate) fn path_within(root: &Path, path: &Path) -> bool {
    root.canonicalize()
        .is_ok_and(|root| path.canonicalize().is_ok_and(|path| path.starts_with(root)))
}

/// The launchable entry inside an extracted version directory, or `None` when
/// the tree is INCOMPLETE.
///
/// The entry is probed by existence only — the magic-byte check the single-file
/// path uses would reject a `#!` shell shim. The entry alone is not enough,
/// though: every declared `required_siblings` must be there too. Without that,
/// a version dir holding just the entry file reads as a working install, and
/// the flat-archive case makes that a REAL state rather than a hypothetical —
/// the same ACP-registry entry added as a CUSTOM agent before the built-in
/// existed installs through the single-file copy-out path, under the same
/// `<registry id>/<version>/<platform>` key, leaving exactly the entry behind.
fn complete_dir_tree_install(
    platform_dir: &Path,
    entry: registry::BinaryDirEntry,
) -> Option<PathBuf> {
    let path = platform_dir.join(entry.for_current_platform());
    if !path.is_file() {
        return None;
    }
    let entry_dir = path.parent()?;
    entry
        .required_siblings
        .for_current_platform()
        .iter()
        .all(|name| entry_dir.join(name).is_file())
        .then_some(path)
}

/// The on-disk file name of the executable an agent's (or tool's) `cmd` names.
///
/// `cmd` comes in two spellings. Built-in definitions use the bare command
/// (`opencode`, `cursor-agent`), so Windows has to add `.exe`. A custom agent
/// added from the ACP registry keeps the archive entry's real file name
/// (`custom_registry::build_binary_distribution`), and a Windows build's
/// already ends in `.exe` (`kilo.exe` from `./kilo.exe`). Appending again
/// looked for `kilo.exe.exe`, a file no archive holds, so every single-file
/// install from the registry failed on Windows (issue #905).
///
/// Only `.exe` counts as already there. The single-file cache accepts nothing
/// but a native PE image (see [`is_binary_file_compatible`]), and the `.cmd`
/// shims the registry publishes all sit inside dir-tree archives, which
/// resolve through `dir_entry` rather than through this name.
pub(crate) fn executable_file_name(cmd: &str) -> String {
    executable_file_name_for(cmd, cfg!(windows))
}

/// [`executable_file_name`] with the platform handed in, so both answers are
/// testable on any host.
pub(crate) fn executable_file_name_for(cmd: &str, windows: bool) -> String {
    let has_exe = Path::new(cmd)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if windows && !has_exe {
        format!("{cmd}.exe")
    } else {
        cmd.to_string()
    }
}

/// Read-through across the two roots: current first, then a legacy root that
/// has not finished migrating.
///
/// TRANSIENT by construction — [`legacy_cache_dir`] answers `None` the moment
/// the old directory is gone, so this stops costing anything after the first
/// successful [`migrate_legacy_root`]. It exists so a migration that cannot
/// complete (a cross-filesystem copy that runs out of space, say) degrades to
/// "still works, from the old place" instead of "every agent vanished".
fn installed_binary_path(agent_id: &str, version: &str, cmd_name: &str) -> Option<PathBuf> {
    if let Some(path) = installed_binary_path_in(&cache_dir().ok()?, agent_id, version, cmd_name) {
        return Some(path);
    }
    installed_binary_path_in(&legacy_cache_dir()?, agent_id, version, cmd_name)
}

fn installed_binary_path_in(
    root: &Path,
    agent_id: &str,
    version: &str,
    cmd_name: &str,
) -> Option<PathBuf> {
    let normalized = normalize_version_label(version);
    if normalized.is_empty() {
        return None;
    }

    let platform_dir = root
        .join(agent_id)
        .join(normalized)
        .join(registry::current_platform());

    installed_in_platform(
        &platform_dir,
        dir_entry_for_agent_id(agent_id),
        &executable_file_name(cmd_name),
        crate::models::agent::is_plugin_provider_id(agent_id),
    )
}

fn installed_in_platform(
    platform_dir: &Path,
    entry: Option<registry::BinaryDirEntry>,
    bin_name: &str,
    plugin: bool,
) -> Option<PathBuf> {
    if let Some(entry) = entry {
        return complete_dir_tree_install(platform_dir, entry)
            .filter(|path| !plugin || path_within(platform_dir, path));
    }
    let path = platform_dir.join(bin_name);
    ((!plugin || path_within(platform_dir, &path)) && is_binary_file_compatible(&path))
        .then_some(path)
}

fn installed_version_labels(agent_id: &str, cmd_name: &str) -> Result<Vec<String>, AcpError> {
    let mut versions = Vec::new();
    let mut seen = HashSet::new();
    // Same two-root read-through as `installed_binary_path`, and `seen`
    // already de-duplicates a version present in both.
    let roots = [Some(cache_dir()?), legacy_cache_dir()];
    for base in roots.into_iter().flatten() {
        collect_version_labels(&base.join(agent_id), agent_id, cmd_name, &mut versions, &mut seen)?;
    }
    Ok(versions)
}

fn collect_version_labels(
    root: &Path,
    agent_id: &str,
    cmd_name: &str,
    versions: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> Result<(), AcpError> {
    if !root.exists() {
        return Ok(());
    }

    let entries = std::fs::read_dir(root)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to read cache dir: {e}")))?;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let raw_version = entry.file_name().to_string_lossy().to_string();
        let normalized = normalize_version_label(&raw_version);
        if normalized.is_empty() {
            continue;
        }

        if installed_binary_path(agent_id, &normalized, cmd_name).is_some()
            && seen.insert(normalized.clone())
        {
            versions.push(normalized);
        }
    }

    Ok(())
}

fn installed_version_for_agent(
    agent_type: AgentType,
    cmd_name: &str,
) -> Result<Option<String>, AcpError> {
    let agent_id = agent_cache_key(agent_type);
    let mut versions = installed_version_labels(&agent_id, cmd_name)?;
    if versions.is_empty() {
        return Ok(None);
    }
    versions.sort_by(|a, b| version_cmp(a, b));
    Ok(versions.pop())
}

pub fn detect_installed_version(
    agent_type: AgentType,
    cmd_name: &str,
) -> Result<Option<String>, AcpError> {
    installed_version_for_agent(agent_type, cmd_name)
}

/// Return the best cached binary across all installed versions.
///
/// This returns the path + version label of the highest semver-ish
/// version cached on disk, regardless of what the registry considers
/// the "recommended" version. The session-page connect path uses this
/// to tolerate older-but-still-usable cached binaries (e.g. the user
/// hasn't upgraded yet) — the Settings page will continue to surface
/// an "upgrade available" hint via the separate version-badge path.
///
/// Returns Ok(None) when no usable binary is cached.
pub fn find_best_cached_binary_for_agent(
    agent_type: AgentType,
    cmd_name: &str,
) -> Result<Option<(PathBuf, String)>, AcpError> {
    let agent_id = agent_cache_key(agent_type);
    let mut versions = installed_version_labels(&agent_id, cmd_name)?;
    if versions.is_empty() {
        return Ok(None);
    }
    versions.sort_by(|a, b| version_cmp(a, b));
    while let Some(version) = versions.pop() {
        if let Some(path) = installed_binary_path(&agent_id, &version, cmd_name) {
            apply_cursor_acp_retry_compat(&agent_id, &version);
            return Ok(Some((path, version)));
        }
    }
    Ok(None)
}

fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut a_parts = parse_version_parts(a);
    let mut b_parts = parse_version_parts(b);
    let len = a_parts.len().max(b_parts.len());
    a_parts.resize(len, 0);
    b_parts.resize(len, 0);

    for i in 0..len {
        match a_parts[i].cmp(&b_parts[i]) {
            std::cmp::Ordering::Equal => continue,
            order => return order,
        }
    }
    a.cmp(b)
}

fn parse_version_parts(input: &str) -> Vec<u32> {
    input
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .split('.')
        .map(|part| {
            let numeric: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
            numeric.parse::<u32>().unwrap_or(0)
        })
        .collect()
}

/// Same as `ensure_binary_for_agent` but calls `on_progress` with human-readable
/// status messages during download / extraction.
/// Download (or reuse) an agent's binary.
///
/// `expected_sha256`, when present, is the hex digest the archive must hash to.
/// Most built-in agents pass `None`: their URLs are repository constants
/// reviewed alongside the code. It is passed whenever the registry DECLARES a
/// digest — always for a custom agent (the ACP registry publishes one), and for
/// a built-in that carries the publisher's own digests (Antigravity), because
/// those bytes are a large third-party download nothing else in codeg pins. See
/// [`crate::acp::registry::PlatformBinary::sha256`].
pub async fn ensure_binary_for_agent_with_progress(
    agent_type: AgentType,
    version: &str,
    archive_url: &str,
    cmd_name: &str,
    expected_sha256: Option<&str>,
    on_progress: impl Fn(&str),
) -> Result<PathBuf, AcpError> {
    if let Some(path) = find_cached_binary_for_agent(agent_type, version, cmd_name)? {
        on_progress("Binary already cached, skipping download");
        let agent_id = agent_cache_key(agent_type);
        apply_cursor_acp_retry_compat(&agent_id, version);
        return Ok(path);
    }

    let agent_id = agent_cache_key(agent_type);
    ensure_binary_with_progress(
        &agent_id,
        version,
        archive_url,
        cmd_name,
        expected_sha256,
        on_progress,
    )
    .await
}

/// Whether `tool_id` names a tool's directory: one no agent can have. Agent
/// ids — built-in registry ids and custom ones alike — are ASCII letters,
/// digits, `-`, `_` and `.`, so a tool's name starts with `@`. Checked in
/// release builds too: the cache directory is the key, and a tool sharing one
/// with an agent would reuse that agent's binaries, and clear them.
fn is_tool_cache_id(tool_id: &str) -> bool {
    !crate::models::agent::is_plugin_provider_id(tool_id) && tool_id.strip_prefix('@').is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && !rest.starts_with('.')
    })
}

fn require_tool_cache_id(tool_id: &str) -> Result<(), AcpError> {
    if is_tool_cache_id(tool_id) {
        Ok(())
    } else {
        Err(AcpError::DownloadFailed(format!(
            "{tool_id:?} is not a tool cache name (it must start with `@`)"
        )))
    }
}

/// Download (or find in the cache) a pinned binary that is not an agent — the
/// computer-use driver today. Same cache root, layout and archive check as an
/// agent's binary, under `tool_id` (see [`is_tool_cache_id`]) instead of an
/// agent's registry id.
pub(crate) async fn ensure_tool_binary_with_progress(
    tool_id: &str,
    version: &str,
    archive_url: &str,
    cmd_name: &str,
    expected_sha256: Option<&str>,
    on_progress: impl Fn(&str),
) -> Result<PathBuf, AcpError> {
    require_tool_cache_id(tool_id)?;
    ensure_binary_with_progress(
        tool_id,
        version,
        archive_url,
        cmd_name,
        expected_sha256,
        on_progress,
    )
    .await
}

/// Remove a tool's cached binaries (every version), from both cache roots —
/// the tool counterpart of [`clear_agent_cache`].
pub(crate) fn clear_tool_cache(tool_id: &str) -> Result<(), AcpError> {
    require_tool_cache_id(tool_id)?;
    let legacy = match legacy_cache_dir() {
        Some(legacy) => clear_agent_dir_in(&legacy, tool_id),
        None => Ok(()),
    };
    let current = clear_agent_dir_in(&cache_dir()?, tool_id);
    legacy.and(current)
}

/// The versions of a tool in the cache (either root), newest first — the tool
/// counterpart of the scan behind [`detect_installed_version`].
pub(crate) fn tool_installed_versions(
    tool_id: &str,
    cmd_name: &str,
) -> Result<Vec<String>, AcpError> {
    require_tool_cache_id(tool_id)?;
    let mut versions = installed_version_labels(tool_id, cmd_name)?;
    versions.sort_by(|a, b| version_cmp(b, a));
    Ok(versions)
}

/// Where a tool's executable for `version` is, when that version is cached.
pub(crate) fn tool_binary_path(tool_id: &str, version: &str, cmd_name: &str) -> Option<PathBuf> {
    require_tool_cache_id(tool_id).ok()?;
    installed_binary_path(tool_id, version, cmd_name)
}

/// Hex SHA-256 of a file, streamed so a large archive never lands in memory.
fn file_sha256(file: &mut File) -> Result<String, AcpError> {
    use sha2::{Digest, Sha256};
    file.seek(SeekFrom::Start(0)).map_err(install_error)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| AcpError::DownloadFailed(format!("failed to read archive: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Fail unless the downloaded archive matches `expected`. Comparison is
/// case-insensitive hex; a blank expectation is treated as "not published".
fn verify_archive_sha256(file: &mut File, expected: Option<&str>) -> Result<(), AcpError> {
    if let Some(expected) = expected.map(str::trim).filter(|s| !s.is_empty()) {
        let actual = file_sha256(file)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(AcpError::DownloadFailed(format!(
                "archive checksum mismatch: expected sha256 {expected}, got {actual}"
            )));
        }
    }
    // The decoder consumes this very handle, even if a path is changed after verification.
    file.seek(SeekFrom::Start(0)).map_err(install_error)?;
    Ok(())
}

fn install_error(error: impl std::fmt::Display) -> AcpError {
    AcpError::DownloadFailed(error.to_string())
}

struct StagedInstall {
    destination: PathBuf,
    lock_path: PathBuf,
    staging: tempfile::TempDir,
    extracted: PathBuf,
    ready: PathBuf,
}

impl StagedInstall {
    fn new(root: &Path, destination: PathBuf) -> Result<Self, AcpError> {
        use sha2::{Digest, Sha256};
        let parent = destination
            .parent()
            .expect("binary cache destination has a parent");
        fs::create_dir_all(parent).map_err(install_error)?;
        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(parent)
            .map_err(install_error)?;
        let extracted = staging.path().join("extracted");
        let ready = staging.path().join("ready");
        fs::create_dir(&extracted).map_err(install_error)?;
        fs::create_dir(&ready).map_err(install_error)?;
        // The destination already includes provider recipe, version and platform. Keep the
        // lock outside the removable version/agent directories so it has a stable inode.
        let lock_root = root.join(".install-locks");
        fs::create_dir_all(&lock_root).map_err(install_error)?;
        let key = Sha256::digest(
            destination
                .strip_prefix(root)
                .expect("cache destination is below root")
                .as_os_str()
                .as_encoded_bytes(),
        );
        let lock_path = lock_root.join(format!("{key:x}.lock"));
        Ok(Self {
            destination,
            lock_path,
            staging,
            extracted,
            ready,
        })
    }

    fn publish(
        self,
        entry: &Path,
        cached: impl FnOnce(&Path) -> Result<Option<PathBuf>, AcpError>,
    ) -> Result<(PathBuf, bool), AcpError> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&self.lock_path)
            .map_err(install_error)?;
        lock.lock().map_err(install_error)?;
        if let Some(path) = cached(&self.destination)? {
            return Ok((path, false));
        }
        let old = self.staging.path().join("incomplete");
        let moved_old = match fs::rename(&self.destination, &old) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(install_error(error)),
        };
        if let Err(error) = fs::rename(&self.ready, &self.destination) {
            if moved_old {
                if let Err(restore) = fs::rename(&old, &self.destination) {
                    let preserved = self.staging.keep();
                    tracing::error!(%restore, ?preserved, "Could not restore incomplete ACP binary cache");
                }
            }
            return Err(install_error(error));
        }
        Ok((self.destination.join(entry), true))
    }
}

fn stage_executable(source: &Path, destination: &Path) -> Result<(), AcpError> {
    fs::copy(source, destination).map_err(install_error)?;
    if !is_binary_file_compatible(destination) {
        return Err(install_error(
            "downloaded binary format is invalid for current platform",
        ));
    }
    set_executable_permissions(destination)
}

async fn ensure_binary_with_progress(
    agent_id: &str,
    version: &str,
    archive_url: &str,
    cmd_name: &str,
    expected_sha256: Option<&str>,
    on_progress: impl Fn(&str),
) -> Result<PathBuf, AcpError> {
    if let Some(path) = find_cached_binary(agent_id, version, cmd_name)? {
        apply_cursor_acp_retry_compat(agent_id, version);
        return Ok(path);
    }
    let plugin = crate::models::agent::is_plugin_provider_id(agent_id);
    let dir_entry = dir_entry_for_agent_id(agent_id);
    let install = StagedInstall::new(&cache_dir()?, binary_dir(agent_id, version)?)?;
    let bin_name = executable_file_name(cmd_name);
    let client = if plugin {
        use crate::host_plugins::source::{is_provider_archive_url, provider_archive_client};
        if !is_provider_archive_url(archive_url)
            || expected_sha256.is_none_or(|digest| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            return Err(install_error(
                "ACP provider archives require public HTTPS and SHA-256",
            ));
        }
        provider_archive_client().map_err(install_error)?.clone()
    } else {
        reqwest::Client::new()
    };
    on_progress(&format!("Downloading {archive_url}"));
    let mut archive = download_archive(
        &client,
        archive_url,
        &install.staging.path().join("archive"),
        &on_progress,
    )
    .await?;
    if expected_sha256.is_some() {
        on_progress("Verifying checksum...");
    }
    verify_archive_sha256(&mut archive, expected_sha256)?;
    unpack_download(
        archive_url,
        archive,
        &install.extracted,
        &bin_name,
        &on_progress,
    )?;
    let entry = if let Some(entry) = dir_entry {
        install_extracted_tree(
            &install.extracted,
            &install.ready,
            entry,
            plugin,
            &on_progress,
        )?;
        PathBuf::from(entry.for_current_platform())
    } else {
        on_progress("Locating binary...");
        let extracted = find_binary_recursive(&install.extracted, &bin_name)
            .ok_or_else(|| install_error(format!("binary '{bin_name}' not found in archive")))?;
        stage_executable(&extracted, &install.ready.join(&bin_name))?;
        PathBuf::from(&bin_name)
    };
    let issuer = agent_id.to_owned();
    let (path, fresh) = tokio::task::spawn_blocking(move || {
        install.publish(&entry, |dir| {
            if plugin && registry::from_registry_id(&issuer).is_none() {
                return Err(install_error(
                    "ACP plugin provider was withdrawn during installation",
                ));
            }
            Ok(installed_in_platform(dir, dir_entry, &bin_name, plugin))
        })
    })
    .await
    .map_err(install_error)??;
    if fresh {
        apply_cursor_acp_retry_compat_after_install(agent_id, version);
    } else {
        apply_cursor_acp_retry_compat(agent_id, version);
    }
    on_progress("Binary installed successfully");
    Ok(path)
}

/// Hook for a cache HIT: the install was already on disk, so the compat layer
/// may answer from its per-process memo instead of re-reading the bundle.
fn apply_cursor_acp_retry_compat(agent_id: &str, version: &str) {
    let Ok(platform_dir) = binary_dir(agent_id, version) else {
        return;
    };
    cursor_acp_retry_compat::maybe_apply_for_agent(agent_id, &platform_dir, version);
}

/// Hook for a fresh install: the extraction just replaced the bytes any
/// earlier outcome described, so the memo must not short-circuit this one.
fn apply_cursor_acp_retry_compat_after_install(agent_id: &str, version: &str) {
    let Ok(platform_dir) = binary_dir(agent_id, version) else {
        return;
    };
    cursor_acp_retry_compat::apply_after_install_for_agent(agent_id, &platform_dir, version);
}

/// Move a dir-tree archive's extracted content into the final per-version
/// cache dir and return the launch entry path inside it. The extracted root
/// children are renamed (same filesystem) rather than copied; the entry's
/// existence is validated afterwards so a layout change in the upstream
/// archive fails loudly instead of caching a dead tree.
/// OPTIONAL helper binaries that may live next to a dir-tree agent's entry and
/// be exec'd by it, so they need the executable bit as much as the entry does.
/// Names absent from an archive are skipped, which is why one list can be
/// shared by every dir-tree agent.
///
/// * `node` — Cursor's bundled runtime; its `cursor-agent` shim execs the
///   sibling interpreter.
/// * `localharness` — the retired standalone Antigravity server's fallback
///   harness name (still reachable through a custom agent registered for it).
///   Its PRIMARY name (`localharness_external`) is a hard requirement declared
///   by that entry instead (`BinaryDirEntry::required_siblings`), because a
///   missing harness is not a cosmetic problem: `agy_acp_server` starts anyway
///   and only logs "Localharness not found.".
const ENTRY_SIBLING_EXECUTABLES: &[&str] = &[
    "node",
    "localharness",
    // Windows counterpart, harmless to probe elsewhere.
    "localharness.exe",
];

fn validate_provider_archive_entry(root: &Path, cmd: &str) -> Result<(), AcpError> {
    let entry = root.join(cmd);
    if !entry.is_file() || !path_within(root, &entry) {
        return Err(AcpError::DownloadFailed(format!(
            "ACP plugin entry {cmd:?} must resolve to a file inside its archive"
        )));
    }
    if let Some(parent) = entry.parent() {
        for name in ENTRY_SIBLING_EXECUTABLES {
            let helper = parent.join(name);
            if helper.is_file() && !path_within(root, &helper) {
                return Err(AcpError::DownloadFailed(format!(
                    "ACP plugin helper {name:?} resolves outside its archive"
                )));
            }
        }
    }
    Ok(())
}

fn install_extracted_tree(
    extract_dir: &Path,
    final_dir: &Path,
    entry: registry::BinaryDirEntry,
    plugin: bool,
    on_progress: &impl Fn(&str),
) -> Result<PathBuf, AcpError> {
    on_progress("Installing extracted files...");
    let children = std::fs::read_dir(extract_dir)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to read extracted dir: {e}")))?;
    for child in children.flatten() {
        let target = final_dir.join(child.file_name());
        std::fs::rename(child.path(), &target).map_err(|e| {
            AcpError::DownloadFailed(format!(
                "failed to move {} into cache: {e}",
                child.file_name().to_string_lossy()
            ))
        })?;
    }

    let entry_rel = entry.for_current_platform();
    if plugin {
        validate_provider_archive_entry(final_dir, entry_rel)?;
    }
    let entry_path = final_dir.join(entry_rel);
    if !entry_path.is_file() {
        return Err(AcpError::DownloadFailed(format!(
            "entry '{entry_rel}' not found in archive"
        )));
    }
    // tar/zip preserve the executable bit, but be defensive: the entry and
    // every helper it execs must be executable for the spawn to work.
    set_executable_permissions(&entry_path)?;
    if let Some(parent) = entry_path.parent() {
        // Declared helpers are REQUIRED: an archive that did not carry one
        // must fail here rather than install a tree that starts and then
        // misbehaves (Antigravity logs "Localharness not found." and keeps
        // going). This is also what keeps `installed_binary_path`'s matching
        // check from ever rejecting a tree codeg itself installed.
        for sibling in entry.required_siblings.for_current_platform() {
            let path = parent.join(sibling);
            if !path.is_file() {
                return Err(AcpError::DownloadFailed(format!(
                    "required file '{sibling}' not found beside '{entry_rel}' in archive"
                )));
            }
            set_executable_permissions(&path)?;
        }
        // Opportunistic: helpers some trees ship and others do not.
        for sibling in ENTRY_SIBLING_EXECUTABLES {
            let path = parent.join(sibling);
            if path.is_file() {
                set_executable_permissions(&path)?;
            }
        }
    }
    on_progress("Binary installed successfully");
    Ok(entry_path)
}

pub(crate) fn find_cached_binary(
    agent_id: &str,
    version: &str,
    cmd_name: &str,
) -> Result<Option<PathBuf>, AcpError> {
    Ok(installed_binary_path(agent_id, version, cmd_name))
}

pub(crate) fn find_cached_binary_for_agent(
    agent_type: AgentType,
    version: &str,
    cmd_name: &str,
) -> Result<Option<PathBuf>, AcpError> {
    let agent_id = agent_cache_key(agent_type);
    find_cached_binary(&agent_id, version, cmd_name)
}

pub(crate) fn find_binary_recursive(dir: &PathBuf, name: &str) -> Option<PathBuf> {
    if !dir.exists() {
        return None;
    }
    for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
        if entry.file_type().is_file() && entry.file_name().to_string_lossy() == name {
            return Some(entry.into_path());
        }
    }
    None
}

/// The line a download reports every megabyte. `computer::driver_admin`
/// reads the numbers back out of it.
pub(crate) fn download_progress_message(current_mb: u64, total_bytes: Option<u64>) -> String {
    match total_bytes {
        Some(total) => {
            let total_mb = total as f64 / (1024.0 * 1024.0);
            format!("Downloading... {current_mb:.0} MB / {total_mb:.1} MB")
        }
        None => format!("Downloading... {current_mb:.0} MB"),
    }
}

async fn download_archive(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    on_progress: &impl Fn(&str),
) -> Result<File, AcpError> {
    use futures_util::StreamExt;

    let response = client.get(url)
        .send()
        .await
        .map_err(|e| AcpError::DownloadFailed(format!("HTTP request failed: {e}")))?;

    if !response.status().is_success() {
        return Err(AcpError::DownloadFailed(format!(
            "HTTP {} for {url}",
            response.status()
        )));
    }

    let total_size = response.content_length();
    let mut downloaded: u64 = 0;
    let mut last_reported_mb: u64 = 0;
    let mut stream = response.bytes_stream();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to create archive file: {e}")))?;

    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|e| AcpError::DownloadFailed(format!("failed to read chunk: {e}")))?;
        file.write_all(&chunk)
            .map_err(|e| AcpError::DownloadFailed(format!("failed to write archive: {e}")))?;
        downloaded += chunk.len() as u64;

        // Report progress every 1MB
        let current_mb = downloaded / (1024 * 1024);
        if current_mb > last_reported_mb {
            last_reported_mb = current_mb;
            on_progress(&download_progress_message(current_mb, total_size));
        }
    }

    if let Some(total) = total_size {
        let total_mb = total as f64 / (1024.0 * 1024.0);
        on_progress(&format!("Download complete ({total_mb:.1} MB)"));
    } else {
        let final_mb = downloaded as f64 / (1024.0 * 1024.0);
        on_progress(&format!("Download complete ({final_mb:.1} MB)"));
    }

    Ok(file)
}

/// Unpack a verified download into `extract_dir`.
///
/// A URL naming an archive format is extracted. The ACP registry also allows
/// a raw executable in place of an archive, which is how sigit publishes its
/// Linux and Windows builds. A download whose URL names no archive format but
/// which is a native executable for this platform is therefore staged under
/// `bin_name`, where a one-file archive would have unpacked it, so the locate,
/// format and permission steps that follow apply unchanged. Anything that is
/// not a native executable is refused: other archive formats, the `.dmg`,
/// `.pkg`, `.deb`, `.rpm` and `.msi` installers, builds for another platform.
fn unpack_download(
    archive_url: &str,
    mut archive: File,
    extract_dir: &Path,
    bin_name: &str,
    on_progress: &impl Fn(&str),
) -> Result<(), AcpError> {
    let archive_path_suffix = archive_url.split(['?', '#']).next().unwrap_or(archive_url);
    let extract = if archive_path_suffix.ends_with(".tar.gz")
        || archive_path_suffix.ends_with(".tgz")
    {
        extract_tar_gz
    } else if archive_path_suffix.ends_with(".tar.bz2") || archive_path_suffix.ends_with(".tbz2") {
        extract_tar_bz2
    } else if archive_path_suffix.ends_with(".zip") {
        extract_zip
    } else if compatible_header(&mut archive) {
        archive.seek(SeekFrom::Start(0)).map_err(install_error)?;
        let mut target = File::create_new(extract_dir.join(bin_name)).map_err(install_error)?;
        io::copy(&mut archive, &mut target).map_err(install_error)?;
        return Ok(());
    } else {
        return Err(AcpError::DownloadFailed(format!(
            "unsupported archive format: {archive_url}"
        )));
    };
    on_progress("Extracting archive...");
    extract(archive, extract_dir)
}

fn extract_tar_gz(file: File, dest: &Path) -> Result<(), AcpError> {
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    tar.unpack(dest)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to extract tar.gz: {e}")))?;
    Ok(())
}

fn extract_tar_bz2(file: File, dest: &Path) -> Result<(), AcpError> {
    let bz = bzip2::read::BzDecoder::new(file);
    let mut tar = tar::Archive::new(bz);
    tar.unpack(dest)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to extract tar.bz2: {e}")))?;
    Ok(())
}

fn extract_zip(file: File, dest: &Path) -> Result<(), AcpError> {
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to read zip: {e}")))?;
    zip.extract(dest)
        .map_err(|e| AcpError::DownloadFailed(format!("failed to extract zip: {e}")))?;
    Ok(())
}

fn set_executable_permissions(path: &Path) -> Result<(), AcpError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)
            .map_err(|e| AcpError::DownloadFailed(e.to_string()))?
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).map_err(|e| AcpError::DownloadFailed(e.to_string()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub(crate) fn is_binary_file_compatible(path: &Path) -> bool {
    File::open(path).is_ok_and(|mut file| compatible_header(&mut file))
}

fn compatible_header(file: &mut File) -> bool {
    let mut header = [0_u8; 4];
    if file.read_exact(&mut header).is_err() {
        return false;
    }

    #[cfg(target_os = "macos")]
    {
        matches!(
            header,
            [0xFE, 0xED, 0xFA, 0xCE]
                | [0xCE, 0xFA, 0xED, 0xFE]
                | [0xFE, 0xED, 0xFA, 0xCF]
                | [0xCF, 0xFA, 0xED, 0xFE]
                | [0xCA, 0xFE, 0xBA, 0xBE]
                | [0xBE, 0xBA, 0xFE, 0xCA]
                | [0xCA, 0xFE, 0xBA, 0xBF]
                | [0xBF, 0xBA, 0xFE, 0xCA]
        )
    }

    #[cfg(target_os = "linux")]
    {
        header == [0x7F, b'E', b'L', b'F']
    }

    #[cfg(target_os = "windows")]
    {
        header[0] == b'M' && header[1] == b'Z'
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The common case: nothing at the destination, so the whole tree moves in
    /// one rename and the old root is gone afterwards.
    #[cfg(unix)]
    #[test]
    fn provider_entry_and_helpers_must_resolve_inside_the_archive() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("archive");
        let nested = archive.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let outside = temp.path().join("outside");
        std::fs::write(&outside, "fixture").unwrap();
        let entry = nested.join("adapter");
        symlink(&outside, &entry).unwrap();
        assert!(validate_provider_archive_entry(&archive, "nested/adapter").is_err());
        std::fs::remove_file(&entry).unwrap();
        std::fs::write(&entry, "fixture").unwrap();
        assert!(validate_provider_archive_entry(&archive, "nested/adapter").is_ok());
        symlink(&outside, nested.join("node")).unwrap();
        assert!(validate_provider_archive_entry(&archive, "nested/adapter").is_err());
    }

    #[test]
    fn migrate_root_renames_when_the_destination_is_empty() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let legacy = tmp.path().join("old");
        let current = tmp.path().join("new");
        std::fs::create_dir_all(legacy.join("opencode").join("1.0.0")).expect("mkdir");
        std::fs::write(legacy.join("opencode").join("1.0.0").join("bin"), b"x").expect("write");

        migrate_root(&legacy, &current);

        assert!(!legacy.exists(), "legacy root must be gone");
        assert!(current.join("opencode").join("1.0.0").join("bin").is_file());
    }

    /// A destination that already has content cannot be renamed onto, so the
    /// merge path runs. Everything must still end up under the new root, and
    /// the legacy root must still disappear — leaving it would make it a second
    /// live root, which is how an uninstall gets undone by a read-through.
    #[test]
    fn migrate_root_merges_into_an_existing_destination() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let legacy = tmp.path().join("old");
        let current = tmp.path().join("new");
        std::fs::create_dir_all(legacy.join("cursor")).expect("mkdir");
        std::fs::write(legacy.join("cursor").join("bin"), b"cursor").expect("write");
        std::fs::create_dir_all(legacy.join("uv-tool")).expect("mkdir");
        std::fs::write(legacy.join("uv-tool").join("uvx"), b"uvx").expect("write");
        // Destination already holds a different agent.
        std::fs::create_dir_all(current.join("opencode")).expect("mkdir");
        std::fs::write(current.join("opencode").join("bin"), b"opencode").expect("write");

        migrate_root(&legacy, &current);

        assert!(!legacy.exists(), "legacy root must be gone after a merge");
        assert!(current.join("cursor").join("bin").is_file());
        // The managed uv toolchain travels too: leaving it behind strands
        // every Uvx agent just as thoroughly as leaving a binary behind.
        assert!(current.join("uv-tool").join("uvx").is_file());
        assert!(current.join("opencode").join("bin").is_file());
    }

    /// A symlink used to be "copied" by skipping it and returning `Ok`, after
    /// which the caller deleted the source. A `uv` tool venv is exactly that
    /// shape — `bin/` is links — so the agent it migrated arrived missing the
    /// file it launches through, and the original was already gone.
    #[cfg(unix)]
    #[test]
    fn copy_tree_recreates_a_symlink_instead_of_dropping_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        std::fs::create_dir_all(&from).expect("mkdir");
        std::fs::write(from.join("real"), b"payload").expect("write");
        std::os::unix::fs::symlink("real", from.join("link")).expect("symlink");

        copy_tree(&from, &to).expect("copy");

        let meta = std::fs::symlink_metadata(to.join("link")).expect("link must exist");
        assert!(meta.file_type().is_symlink(), "and must still be a symlink");
        assert_eq!(std::fs::read_link(to.join("link")).expect("read_link"), Path::new("real"));
        assert_eq!(std::fs::read(to.join("real")).expect("read"), b"payload");
    }

    /// A successful merge must leave no staging directory behind, or every
    /// startup would accumulate another.
    #[test]
    fn migrate_root_leaves_no_staging_directory_behind() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let legacy = tmp.path().join("old");
        let current = tmp.path().join("new");
        std::fs::create_dir_all(legacy.join("cursor")).expect("mkdir");
        std::fs::write(legacy.join("cursor").join("bin"), b"cursor").expect("write");
        // Force the merge path.
        std::fs::create_dir_all(&current).expect("mkdir");
        std::fs::write(current.join("marker"), b"x").expect("write");

        migrate_root(&legacy, &current);

        let residue: Vec<_> = std::fs::read_dir(current.join(MIGRATION_STAGING))
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(residue.is_empty(), "staging residue: {residue:?}");
    }

    /// Staging must NOT live under `.trash/`, because `sweep_trash` deletes
    /// every child of that directory unconditionally — including, from a peer
    /// codeg, a copy this one is still assembling.
    #[test]
    fn staging_is_out_of_the_trash_sweep() {
        assert_ne!(MIGRATION_STAGING, ".trash");
    }

    /// A staging directory abandoned by a process that is gone is reclaimed;
    /// one whose owner is still alive is left alone, because a peer codeg may
    /// be copying into it right now.
    #[test]
    fn dead_owners_staging_is_reclaimed_and_a_live_owner_is_not() {
        // A pid the probe cannot answer `Dead` for, standing in for "a peer
        // instance that is still working". Unix pid 1 is `init`/`launchd`.
        // Windows has no pid 1 — `OpenProcess` fails it with
        // ERROR_INVALID_PARAMETER, which the probe correctly reads as `Dead`,
        // so pid 1 there is a stand-in for the opposite case. Pid 4 is the
        // Windows System process: `Alive` when we may open it, `Unknown`
        // (access-denied) when we may not, and both are non-`Dead` owners the
        // gate must refuse to delete.
        #[cfg(windows)]
        const LIVE_PID: u32 = 4;
        #[cfg(not(windows))]
        const LIVE_PID: u32 = 1;

        let tmp = tempfile::tempdir().expect("tempdir");
        let staging_root = tmp.path().join(MIGRATION_STAGING);
        let live = staging_root.join(format!("{LIVE_PID}-0"));
        // No process can hold this: it is above every platform's pid ceiling.
        let dead = staging_root.join("4294967294-0");
        let foreign = staging_root.join("not-a-pid");
        for dir in [&live, &dead, &foreign] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        // Fail on the premise rather than the conclusion if some platform ever
        // stops holding that pid: "the survivor was deleted" reads as a bug in
        // the sweep, which would be the wrong place to look.
        assert_ne!(
            crate::acp::scratch_dir::probe_pid(LIVE_PID),
            crate::acp::scratch_dir::PidState::Dead,
            "pid {LIVE_PID} must not probe as dead, or this test proves nothing"
        );

        sweep_dead_staging(&staging_root);

        assert!(!dead.exists(), "a dead owner's staging must be reclaimed");
        assert!(live.exists(), "a live owner's staging must survive");
        assert!(foreign.exists(), "an unrecognized name must be left alone");
    }

    /// The uninstall fix in one line: removal is parameterized by ROOT, so the
    /// legacy root gets the same treatment — including the rename-aside — as
    /// the current one. Clearing only the current root would let
    /// `installed_binary_path`'s legacy fallback resurrect the agent the user
    /// just removed, while the call still reported success.
    /// A tool's cache name can never be an agent's: the agents' alphabet has
    /// no `@`, and a name outside the tools' is refused, release build or not.
    #[test]
    fn tool_cache_names_are_out_of_the_agents_reach() {
        assert!(is_tool_cache_id("@cua-driver"));
        for agent_like in ["cua-driver", "opencode", "@", "@.hidden", "@a/b", "@..", ""] {
            assert!(!is_tool_cache_id(agent_like), "{agent_like:?}");
        }
        assert!(!crate::models::agent::is_valid_custom_agent_id("@cua-driver"));
        assert!(clear_tool_cache("cua-driver").is_err());
    }

    #[test]
    fn clear_agent_dir_in_clears_whichever_root_it_is_given() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("some-root");
        std::fs::create_dir_all(root.join("opencode").join("1.0.0")).expect("mkdir");
        std::fs::write(root.join("opencode").join("1.0.0").join("bin"), b"x").expect("write");

        clear_agent_dir_in(&root, "opencode").expect("clear");

        assert!(!root.join("opencode").exists());
        // A second pass over an absent directory is a no-op, not an error —
        // `clear_agent_cache` calls this for a legacy root that usually is not
        // there at all.
        clear_agent_dir_in(&root, "opencode").expect("second clear");
    }

    /// When both roots hold the same agent the destination wins and the stale
    /// copy is dropped, rather than the migration silently preferring the old
    /// bytes.
    #[test]
    fn migrate_root_keeps_the_destination_copy_on_a_collision() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let legacy = tmp.path().join("old");
        let current = tmp.path().join("new");
        std::fs::create_dir_all(legacy.join("opencode")).expect("mkdir");
        std::fs::write(legacy.join("opencode").join("bin"), b"stale").expect("write");
        std::fs::create_dir_all(current.join("opencode")).expect("mkdir");
        std::fs::write(current.join("opencode").join("bin"), b"fresh").expect("write");
        // Force the merge path.
        std::fs::write(current.join("marker"), b"x").expect("write");

        migrate_root(&legacy, &current);

        assert_eq!(
            std::fs::read(current.join("opencode").join("bin")).expect("read"),
            b"fresh"
        );
        assert!(!legacy.exists());
    }

    #[test]
    fn migrate_root_is_a_noop_when_the_legacy_root_is_absent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let legacy = tmp.path().join("missing");
        let current = tmp.path().join("new");
        std::fs::create_dir_all(&current).expect("mkdir");
        std::fs::write(current.join("keep"), b"x").expect("write");

        migrate_root(&legacy, &current);

        assert!(current.join("keep").is_file());
    }

    #[test]
    fn copy_tree_preserves_the_executable_bit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        std::fs::create_dir_all(&from).expect("mkdir");
        let bin = from.join("agent");
        std::fs::write(&bin, b"#!/bin/sh\n").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }

        copy_tree(&from, &to).expect("copy");

        assert!(to.join("agent").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(to.join("agent"))
                .expect("meta")
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "a copied agent must stay launchable");
        }
    }

    #[test]
    fn cache_key_uses_registry_id() {
        assert_eq!(agent_cache_key(AgentType::OpenCode), "opencode");
        assert_eq!(agent_cache_key(AgentType::Codex), "codex-acp");
    }

    // Cursor's whole-tree install: the extracted archive root (dist-package/…)
    // is moved intact into the version dir, the entry script is validated and
    // made executable, and a missing entry fails loudly.
    #[test]
    fn install_extracted_tree_moves_root_and_validates_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let extract = tmp.path().join("extracted");
        let package = extract.join("dist-package");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("cursor-agent"), "#!/usr/bin/env bash\n").unwrap();
        std::fs::write(package.join("node"), [0_u8, 1, 2]).unwrap();
        std::fs::write(package.join("index.js"), "// chunk").unwrap();
        let final_dir = tmp.path().join("final");
        std::fs::create_dir_all(&final_dir).unwrap();

        let entry = registry::BinaryDirEntry {
            unix: "dist-package/cursor-agent",
            windows: "dist-package/cursor-agent.cmd",
            required_siblings: registry::PlatformFiles::NONE,
        };
        // On Windows the fixture writes the unix name only; skip there — the
        // path join and rename logic under test is platform-independent.
        if cfg!(windows) {
            return;
        }
        let installed =
            install_extracted_tree(&extract, &final_dir, entry, false, &|_| {}).unwrap();
        assert_eq!(installed, final_dir.join("dist-package/cursor-agent"));
        assert!(final_dir.join("dist-package/index.js").is_file());
        assert!(final_dir.join("dist-package/node").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "entry must be executable");
        }
        // The extracted staging dir was drained by the rename.
        assert!(std::fs::read_dir(&extract).unwrap().next().is_none());
    }

    // Antigravity's archive WAS the other dir-tree shape: FLAT (no wrapping
    // directory) with the entry and its `localharness_external` sibling side by
    // side. Both had to land in the cache and both had to come out executable —
    // a harness without the executable bit is not a spawn failure, it is a
    // server that starts and then logs "Localharness not found.".
    //
    // The built-in no longer runs that server (Google's CLI ships one
    // self-contained executable per release target — see the registry entry),
    // but a CUSTOM agent still can, so the fixture and the code path stay.
    #[cfg(unix)]
    #[test]
    fn install_extracted_tree_marks_localharness_sibling_executable() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let extract = tmp.path().join("extracted");
        std::fs::create_dir_all(&extract).unwrap();
        std::fs::write(extract.join("agy_acp_server.par"), [0_u8, 1, 2]).unwrap();
        std::fs::write(extract.join("localharness_external"), [0_u8, 1, 2]).unwrap();
        // Simulate an archive/extractor that dropped the executable bit.
        for name in ["agy_acp_server.par", "localharness_external"] {
            std::fs::set_permissions(extract.join(name), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        let final_dir = tmp.path().join("final");
        std::fs::create_dir_all(&final_dir).unwrap();

        let entry = registry::BinaryDirEntry {
            unix: "agy_acp_server.par",
            windows: "agy_acp_server.exe",
            required_siblings: registry::PlatformFiles {
                unix: &["localharness_external"],
                windows: &["localharness_external.exe"],
            },
        };
        let installed =
            install_extracted_tree(&extract, &final_dir, entry, false, &|_| {}).unwrap();
        assert_eq!(installed, final_dir.join("agy_acp_server.par"));

        let harness = final_dir.join("localharness_external");
        assert!(harness.is_file(), "harness sibling must be installed");
        for path in [&installed, &harness] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "{} must be executable", path.display());
        }
    }

    // The shape this guards: an id that can be registered as a CUSTOM agent
    // before it becomes a built-in, whose archive is FLAT (`cmd:
    // "./agy_acp_server.par"`, no `/`), so that install went through the
    // single-file copy-out path — writing ONLY the entry file, under the same
    // cache key the built-in then uses. Adopting that cache would skip the
    // download and launch a server whose harness is missing, which does not
    // fail: it starts and logs "Localharness not found.".
    #[test]
    fn stale_single_file_cache_is_not_adopted_as_a_dir_tree_install() {
        let tmp = tempfile::tempdir().unwrap();
        let platform_dir = tmp.path().join("darwin-aarch64");
        std::fs::create_dir_all(&platform_dir).unwrap();
        let entry = registry::BinaryDirEntry {
            unix: "agy_acp_server.par",
            windows: "agy_acp_server.exe",
            required_siblings: registry::PlatformFiles {
                unix: &["localharness_external"],
                windows: &["localharness_external.exe"],
            },
        };
        let entry_name = entry.for_current_platform();
        let sibling = entry.required_siblings.for_current_platform()[0];

        // Entry only — the legacy single-file cache.
        std::fs::write(platform_dir.join(entry_name), [0_u8, 1, 2]).unwrap();
        assert_eq!(
            complete_dir_tree_install(&platform_dir, entry),
            None,
            "a tree missing its required helper must not read as installed"
        );

        // Complete tree.
        std::fs::write(platform_dir.join(sibling), [0_u8, 1, 2]).unwrap();
        assert_eq!(
            complete_dir_tree_install(&platform_dir, entry),
            Some(platform_dir.join(entry_name))
        );

        // An entry declaring no required siblings (Cursor, and every custom
        // agent) keeps the old entry-only behaviour.
        let bare = registry::BinaryDirEntry {
            unix: "agy_acp_server.par",
            windows: "agy_acp_server.exe",
            required_siblings: registry::PlatformFiles::NONE,
        };
        std::fs::remove_file(platform_dir.join(sibling)).unwrap();
        assert_eq!(
            complete_dir_tree_install(&platform_dir, bare),
            Some(platform_dir.join(entry_name))
        );
    }

    // An archive that did not carry a REQUIRED helper must fail the install
    // rather than leave a tree that starts and then misbehaves. This is also
    // the write-side twin of the cache check: what installs successfully is
    // exactly what `installed_binary_path` will later accept.
    #[test]
    fn install_extracted_tree_missing_required_sibling_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let extract = tmp.path().join("extracted");
        std::fs::create_dir_all(&extract).unwrap();
        let entry_name = if cfg!(windows) {
            "agy_acp_server.exe"
        } else {
            "agy_acp_server.par"
        };
        std::fs::write(extract.join(entry_name), [0_u8, 1, 2]).unwrap();
        let final_dir = tmp.path().join("final");
        std::fs::create_dir_all(&final_dir).unwrap();

        let entry = registry::BinaryDirEntry {
            unix: "agy_acp_server.par",
            windows: "agy_acp_server.exe",
            required_siblings: registry::PlatformFiles {
                unix: &["localharness_external"],
                windows: &["localharness_external.exe"],
            },
        };
        let err = install_extracted_tree(&extract, &final_dir, entry, false, &|_| {}).unwrap_err();
        assert!(
            err.to_string().contains("localharness_external"),
            "the error must name the missing helper: {err}"
        );
    }

    #[test]
    fn install_extracted_tree_missing_entry_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let extract = tmp.path().join("extracted");
        std::fs::create_dir_all(extract.join("wrong-root")).unwrap();
        let final_dir = tmp.path().join("final");
        std::fs::create_dir_all(&final_dir).unwrap();
        let entry = registry::BinaryDirEntry {
            unix: "dist-package/cursor-agent",
            windows: "dist-package/cursor-agent.cmd",
            required_siblings: registry::PlatformFiles::NONE,
        };
        let err = install_extracted_tree(&extract, &final_dir, entry, false, &|_| {}).unwrap_err();
        assert!(err.to_string().contains("not found in archive"), "{err}");
    }

    #[test]
    fn version_normalization_is_consistent() {
        assert_eq!(normalize_version_label("v1.2.15"), "1.2.15");
        assert_eq!(normalize_version_label("V0.9.4 "), "0.9.4");
        assert_eq!(normalize_version_label("1.25.1"), "1.25.1");
    }

    // Custom agents download from URLs codeg did not vet, so a published
    // digest must be enforced — and a mismatch must fail BEFORE extraction.
    #[test]
    fn archive_checksum_is_enforced_when_published() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("archive");
        std::fs::write(&archive, b"hello").unwrap();
        // sha256("hello")
        let good = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

        let mut archive = File::open(&archive).unwrap();
        assert_eq!(file_sha256(&mut archive).unwrap(), good);
        verify_archive_sha256(&mut archive, Some(good)).expect("matching digest passes");
        // Registries publish lowercase hex, but accept either case.
        verify_archive_sha256(&mut archive, Some(&good.to_uppercase())).expect("case-insensitive");
        // No published digest → nothing to enforce (built-in agents).
        verify_archive_sha256(&mut archive, None).expect("absent digest is not an error");
        verify_archive_sha256(&mut archive, Some("   ")).expect("blank digest is not an error");

        let err = verify_archive_sha256(&mut archive, Some("deadbeef")).unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
    }

    #[test]
    fn verified_download_survives_a_concurrent_invalid_install() {
        fn archive(install: &StagedInstall, body: &[u8]) -> File {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(install.staging.path().join("archive"))
                .unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("adapter", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body).unwrap();
            zip.finish().unwrap()
        }

        let cache = tempfile::tempdir().unwrap();
        let dest = cache.path().join("fixture-provider/1.0.0/fixture-platform");
        let good = StagedInstall::new(cache.path(), dest.clone()).unwrap();
        let bad = StagedInstall::new(cache.path(), dest.clone()).unwrap();
        assert_ne!(good.staging.path(), bad.staging.path());
        assert_eq!(good.lock_path, bad.lock_path);
        let mut verified = archive(&good, b"reviewed sample");
        let mut invalid = archive(&bad, b"different sample");
        let digest = file_sha256(&mut verified).unwrap();
        let (checked, wait_for_check) = std::sync::mpsc::channel();
        let (resume, wait_for_resume) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let expected = &digest;
            let good_install = scope.spawn(move || {
                verify_archive_sha256(&mut verified, Some(expected)).unwrap();
                checked.send(()).unwrap();
                wait_for_resume
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                unpack_download(
                    "https://example.com/fixture.zip",
                    verified,
                    &good.ready,
                    "adapter",
                    &|_| {},
                )
                .unwrap();
                good.publish(Path::new("adapter"), |_| Ok(None)).unwrap();
            });
            wait_for_check
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let error = verify_archive_sha256(&mut invalid, Some(&digest)).unwrap_err();
            assert!(error.to_string().contains("checksum mismatch"));
            assert!(!dest.exists());
            resume.send(()).unwrap();
            good_install.join().unwrap();
        });
        drop(invalid);
        drop(bad);
        assert_eq!(fs::read(dest.join("adapter")).unwrap(), b"reviewed sample");
    }

    /// The `cmd` of every single-file `windows-x86_64` entry the public ACP
    /// registry published when issue #905 was filed, as `custom_registry`
    /// keeps it (leading `./` stripped): the archive member's real file name.
    const REGISTRY_WINDOWS_SINGLE_FILE_CMDS: &[&str] = &[
        "amp-acp.exe",
        "agy_acp_server.exe",
        "corust-agent-acp.exe",
        "crow-cli.exe",
        "harn.exe",
        "kilo.exe",
        "kimi.exe",
        "vibe-acp.exe",
        "opencode.exe",
        "pool-windows-amd64.exe",
        "sigit-win-amd64.exe",
        "stakpak.exe",
        "vtcode.exe",
    ];

    // Issue #905: a custom agent added from the ACP registry carries the
    // archive entry's real file name, which on Windows already ends in `.exe`.
    // Appending another looked for `kilo.exe.exe`, so every single-file install
    // failed at "Locating binary...".
    #[test]
    fn a_windows_cmd_that_already_names_its_exe_is_not_suffixed_again() {
        for cmd in REGISTRY_WINDOWS_SINGLE_FILE_CMDS {
            assert_eq!(executable_file_name_for(cmd, true), *cmd);
        }
        // Windows matches the extension case-insensitively, and so does this.
        assert_eq!(executable_file_name_for("amp-acp.EXE", true), "amp-acp.EXE");
        // Built-in definitions spell the bare command; those still need it.
        for bare in [
            "opencode",
            "cursor-agent",
            "agy_acp_server",
            "agent",
            "qoder",
            "cua-driver",
            // Antigravity's release archive member, spelled bare in the
            // registry entry — the cache file is `antigravity.exe` on Windows.
            "antigravity",
        ] {
            assert_eq!(executable_file_name_for(bare, true), format!("{bare}.exe"));
        }
        // A dot inside a bare name is not an extension.
        assert_eq!(executable_file_name_for("agent.v2", true), "agent.v2.exe");
        // Nothing is ever appended off Windows.
        for cmd in ["kilo", "kilo.exe", "opencode"] {
            assert_eq!(executable_file_name_for(cmd, false), cmd);
        }
    }

    /// Leading bytes `is_binary_file_compatible` accepts on this host.
    fn host_executable_header() -> &'static [u8] {
        if cfg!(target_os = "macos") {
            &[0xCF, 0xFA, 0xED, 0xFE]
        } else if cfg!(target_os = "linux") {
            &[0x7F, b'E', b'L', b'F']
        } else {
            b"MZ\0\0"
        }
    }

    // The read side of #905. A single-file install is cached under the name
    // its archive held, and the lookup that connect, preflight and the
    // installed-version scan all go through has to find it there: under the
    // registry's `kilo.exe` spelling and the built-ins' bare `opencode` alike.
    #[test]
    fn the_cache_lookup_finds_a_single_file_install_under_its_archive_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // An id nothing registers, so the lookup takes the single-file path.
        let agent_id = "issue905-single-file";
        let platform_dir = root
            .join(agent_id)
            .join("7.8.8")
            .join(registry::current_platform());
        std::fs::create_dir_all(&platform_dir).unwrap();

        std::fs::write(platform_dir.join("kilo.exe"), host_executable_header()).unwrap();
        assert_eq!(
            installed_binary_path_in(root, agent_id, "7.8.8", "kilo.exe"),
            Some(platform_dir.join("kilo.exe"))
        );

        let bare_file = if cfg!(windows) {
            "opencode.exe"
        } else {
            "opencode"
        };
        std::fs::write(platform_dir.join(bare_file), host_executable_header()).unwrap();
        assert_eq!(
            installed_binary_path_in(root, agent_id, "7.8.8", "opencode"),
            Some(platform_dir.join(bare_file))
        );
    }

    // The ACP registry allows a raw executable in place of an archive, and
    // sigit's Linux and Windows builds are published that way. They used to be
    // refused as an unsupported archive format on every platform.
    #[test]
    fn a_raw_binary_download_is_staged_like_a_one_file_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let extract_dir = tmp.path().join("extracted");
        std::fs::create_dir_all(&extract_dir).unwrap();
        let download = tmp.path().join("archive");

        for (url, bin_name) in [
            (
                "https://example.com/v1.6.5/sigit-win-amd64.exe",
                "sigit-win-amd64.exe",
            ),
            (
                "https://example.com/v1.6.5/sigit-linux-amd64",
                "sigit-linux-amd64",
            ),
        ] {
            std::fs::write(&download, host_executable_header()).unwrap();
            unpack_download(
                url,
                File::open(&download).unwrap(),
                &extract_dir,
                bin_name,
                &|_| {},
            )
            .unwrap();
            assert_eq!(
                find_binary_recursive(&extract_dir, bin_name),
                Some(extract_dir.join(bin_name)),
                "{url}"
            );
        }

        // Not an executable for this platform: still refused.
        std::fs::write(&download, b"\xFD7zXZ\0 not an executable").unwrap();
        let err = unpack_download(
            "https://example.com/agent.tar.xz",
            File::open(&download).unwrap(),
            &extract_dir,
            "agent",
            &|_| {},
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unsupported archive format"),
            "{err}"
        );

        // A URL naming an archive format is extracted, never sniffed.
        std::fs::write(&download, host_executable_header()).unwrap();
        let err = unpack_download(
            "https://example.com/agent.zip",
            File::open(&download).unwrap(),
            &extract_dir,
            "agent",
            &|_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("zip"), "{err}");
        assert!(!extract_dir.join("agent").exists());
    }
}
