//! ZIP construction / extraction + per-entry integrity, all synchronous.
//!
//! Callers run these under `tokio::task::spawn_blocking`. The archive is built
//! to a temp file and delivered afterwards (desktop writes to the chosen path,
//! the web server streams it via a download ticket), so the sync `zip` crate —
//! already a dependency, with random-access reads for manifest-first
//! validation — is a better fit than streaming `async_zip`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use codeg_extension::platform::PlatformError;

use crate::app_error::AppCommandError;

use super::manifest::{BackupManifest, ManifestEntry, BACKUP_KIND, MANIFEST_ENTRY_NAME};
use super::{cancelled_error, corrupted_error, map_disk_full, unknown_format_error};

const COPY_BUF: usize = 64 * 1024;
/// Hard cap on the decompressed `manifest.json` we'll read from an untrusted
/// archive (manifests are small; this defeats a manifest decompression bomb).
///
/// The entry count grew by an order of magnitude when `skills/` and `pets/`
/// joined the managed sections — tens of entries became thousands. At roughly
/// 120 bytes per entry, 10k entries is ~1.2 MB, so there is still a decade of
/// headroom here; revisit if a section ever contributes six-figure file counts.
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// Progress sink: invoked with the current entry name and the cumulative
/// plaintext bytes processed so far.
pub type ProgressFn<'a> = dyn FnMut(&str, u64) + 'a;

fn noop_progress(_: &str, _: u64) {}

/// Incrementally builds a backup ZIP, recording a [`ManifestEntry`] (size +
/// sha256) for every file added, then writes the manifest as the final entry.
pub struct ArchiveBuilder {
    writer: ZipWriter<BufWriter<File>>,
    entries: Vec<ManifestEntry>,
    processed: u64,
}

impl ArchiveBuilder {
    pub fn create(dest_zip: &Path) -> Result<Self, AppCommandError> {
        let file = File::create(dest_zip).map_err(AppCommandError::io)?;
        Ok(Self {
            writer: ZipWriter::new(BufWriter::new(file)),
            entries: Vec::new(),
            processed: 0,
        })
    }

    /// Stream `src` into the archive under `entry_name`, hashing as we go.
    pub fn add_file(
        &mut self,
        entry_name: &str,
        src: &Path,
        cancel: &CancellationToken,
        progress: &mut ProgressFn<'_>,
    ) -> Result<(), AppCommandError> {
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(true)
            .unix_permissions(entry_mode(src));
        self.writer
            .start_file(entry_name.to_string(), opts)
            .map_err(zip_err)?;

        let f = File::open(src).map_err(AppCommandError::io)?;
        let mut reader = BufReader::new(f);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; COPY_BUF];
        let mut size = 0u64;
        loop {
            if cancel.is_cancelled() {
                return Err(cancelled_error());
            }
            let n = reader.read(&mut buf).map_err(AppCommandError::io)?;
            if n == 0 {
                break;
            }
            self.writer.write_all(&buf[..n]).map_err(map_disk_full)?;
            hasher.update(&buf[..n]);
            size += n as u64;
            self.processed += n as u64;
            progress(entry_name, self.processed);
        }
        self.entries.push(ManifestEntry {
            path: entry_name.to_string(),
            size,
            sha256: to_hex(&hasher.finalize()),
        });
        Ok(())
    }

    /// Recursively add every regular file under `root` as `<prefix>/<rel>`.
    /// Symlinks are skipped (never followed) and `exclude(rel)` short-circuits
    /// a file. A missing `root` is a no-op.
    pub fn add_dir(
        &mut self,
        prefix: &str,
        root: &Path,
        exclude: &dyn Fn(&Path) -> bool,
        cancel: &CancellationToken,
        progress: &mut ProgressFn<'_>,
    ) -> Result<(), AppCommandError> {
        if !root.exists() {
            return Ok(());
        }
        for entry in WalkDir::new(root).follow_links(false) {
            if cancel.is_cancelled() {
                return Err(cancelled_error());
            }
            let entry = entry
                .map_err(|e| AppCommandError::io_error("Failed to walk directory").with_detail(e.to_string()))?;
            let ft = entry.file_type();
            if !ft.is_file() {
                // Skip directories, symlinks, and special files.
                continue;
            }
            let path = entry.path();
            let rel = match path.strip_prefix(root) {
                Ok(r) => r,
                Err(_) => continue,
            };
            if exclude(rel) {
                continue;
            }
            let entry_name = format!("{prefix}/{}", rel_to_slash(rel));
            self.add_file(&entry_name, path, cancel, progress)?;
        }
        Ok(())
    }

    /// Total plaintext bytes added so far (drives `total`-less progress).
    pub fn processed_bytes(&self) -> u64 {
        self.processed
    }

    /// Write `manifest.json` (uncompressed) as the last entry and close the
    /// archive. Returns the manifest with its `entries` populated.
    pub fn finish(mut self, mut manifest: BackupManifest) -> Result<BackupManifest, AppCommandError> {
        manifest.entries = std::mem::take(&mut self.entries);
        let json = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| AppCommandError::task_execution_failed("Serialize manifest").with_detail(e.to_string()))?;
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        self.writer
            .start_file(MANIFEST_ENTRY_NAME, opts)
            .map_err(zip_err)?;
        self.writer.write_all(&json).map_err(AppCommandError::io)?;
        self.writer.finish().map_err(zip_err)?;
        Ok(manifest)
    }
}

/// Read and validate just the manifest from an (already-plaintext) ZIP.
pub fn read_manifest(zip_path: &Path) -> Result<BackupManifest, AppCommandError> {
    let f = File::open(zip_path).map_err(AppCommandError::io)?;
    let mut ar = ZipArchive::new(BufReader::new(f)).map_err(|_| unknown_format_error())?;
    let entry = ar
        .by_name(MANIFEST_ENTRY_NAME)
        .map_err(|_| unknown_format_error())?;
    // Bound the decompressed manifest read so a tiny compressed `manifest.json`
    // can't inflate to exhaust memory before we parse it.
    let mut s = String::new();
    entry
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut s)
        .map_err(AppCommandError::io)?;
    if s.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(unknown_format_error());
    }
    let manifest: BackupManifest = serde_json::from_str(&s).map_err(|_| unknown_format_error())?;
    if manifest.kind != BACKUP_KIND {
        return Err(unknown_format_error());
    }
    Ok(manifest)
}

/// Validate a manifest before trusting it to drive extraction: every entry
/// path must be a safe relative path (no traversal, not absolute, not the
/// manifest itself), paths must be unique, and a codeg backup must carry the
/// database. Rejects crafted manifests up front.
pub fn validate_manifest(manifest: &BackupManifest) -> Result<(), AppCommandError> {
    let mut seen = HashSet::new();
    for e in &manifest.entries {
        // Judged as the archive's own `/`-separated name, not with this host's
        // path rules: whether a structurally sound name can be a file HERE is
        // a per-entry question ([`host_rel_path`]), answered at extraction.
        let safe = e.path != MANIFEST_ENTRY_NAME && is_safe_entry_name(&e.path);
        if !safe {
            return Err(corrupted_error());
        }
        if !seen.insert(e.path.as_str()) {
            return Err(corrupted_error());
        }
    }
    if !seen.contains("db/codeg.db") {
        return Err(corrupted_error());
    }
    // When the archive declares which sections it manages, its declaration and
    // its contents must agree: every entry has to sit under `db/`, `external/`,
    // or a declared section. Otherwise an archive could stage files into a
    // section it never claimed. Matched against the RAW declaration, not this
    // binary's table, so an archive from a newer build with an extra section
    // still validates — its unknown entries are simply never swapped in.
    if let Some(declared) = manifest.managed_sections.as_deref() {
        for e in &manifest.entries {
            let top = e.path.split('/').next().unwrap_or_default();
            let known = top == super::sections::DB_SECTION_PREFIX
                || top == super::sections::EXTERNAL_SECTION_PREFIX
                || declared.iter().any(|d| d == top);
            if !known {
                return Err(corrupted_error());
            }
        }
    }
    Ok(())
}

/// Most entries an archive may carry whose names cannot be files on this
/// host (see [`host_rel_path`]) before restoring it is refused outright. A
/// handful are skipped and listed; past this, so much of the backup would be
/// missing that staging it is more likely to hurt than help.
pub const MAX_UNSUPPORTED_NAMES: usize = 20;

/// Whether `name` is a safe relative archive path: `/`-separated segments,
/// none empty, `.`, `..` or containing NUL. Host-independent on purpose — a
/// backslash or colon is an ordinary character here.
fn is_safe_entry_name(name: &str) -> bool {
    name.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && !seg.contains('\0'))
}

/// The relative path an archive entry name maps to on this host, or `None`
/// when the name is unsafe ([`is_safe_entry_name`]) or one of its segments
/// cannot be a file name here.
///
/// Backups store each file under the name it had (`a/b\c.md` from Linux is
/// the file `b\c.md`), so the name is split on `/` alone — never with the
/// Windows-style rules `zip`'s `enclosed_name` applies on every host, which
/// would read that same file as `b/c.md` and lose it. On Windows a segment
/// carrying `\`, `:` or another reserved character, a reserved device name,
/// or a trailing dot/space is rejected rather than reinterpreted.
pub(crate) fn host_rel_path(name: &str) -> Option<PathBuf> {
    if !is_safe_entry_name(name) {
        return None;
    }
    let mut out = PathBuf::new();
    for seg in name.split('/') {
        #[cfg(windows)]
        if !is_windows_file_name(seg) {
            return None;
        }
        out.push(seg);
    }
    // Belt and braces: whatever the segments were, the result must be a plain
    // relative path, so joining it onto a root can never leave that root.
    out.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(out)
}

/// Whether `seg` can be a single file or directory name on Windows.
#[cfg(any(windows, test))]
fn is_windows_file_name(seg: &str) -> bool {
    if seg
        .chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
    {
        return false;
    }
    if seg.ends_with('.') || seg.ends_with(' ') {
        return false;
    }
    // `CON`, `nul.txt`, `COM1.log`, `lpt¹`: device names whatever the
    // extension, compared case-insensitively on the part before the first dot
    // (trailing spaces there are ignored too). `COM0`/`LPT0` are not devices:
    // Windows opens them as ordinary files.
    let stem = seg.split('.').next().unwrap_or_default().trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    let device = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.chars().count() == 4
            && upper
                .chars()
                .nth(3)
                .is_some_and(|d| matches!(d, '1'..='9' | '¹' | '²' | '³')));
    !device
}

/// Extract entries into `dest_root`, with zip-slip protection
/// ([`host_rel_path`]) AND manifest-bounding: only files listed in `manifest`
/// are extracted, and an archive carrying any *unlisted* file entry is
/// rejected. Combined with [`verify_checksums`], this guarantees the extracted
/// set is exactly the checksum-covered manifest set — a tampered payload cannot
/// smuggle an unverified `tokens.json`, `uploads/*`, or `external/*` file into
/// staging.
///
/// An entry is matched to the manifest by its name exactly as stored. One
/// whose name cannot be a file on this host — by [`host_rel_path`]'s rules (a
/// Linux file named `a\b` or `c:x`, restored on Windows) or because the file
/// system refuses it (a component over its length limit) — is not extracted.
/// The names are returned for the caller to tell the user and to hand to
/// [`verify_checksums`]. More than [`MAX_UNSUPPORTED_NAMES`] of them fails the
/// whole extraction.
pub fn extract_all(
    zip_path: &Path,
    dest_root: &Path,
    manifest: &BackupManifest,
    cancel: &CancellationToken,
    progress: &mut ProgressFn<'_>,
) -> Result<Vec<String>, AppCommandError> {
    // path -> manifest-declared size, used to bound each entry's decompressed
    // output (a decompression bomb stops at the declared size + 1 and is
    // rejected, rather than filling the disk before checksum verification).
    let sizes: HashMap<&str, u64> = manifest.entries.iter().map(|e| (e.path.as_str(), e.size)).collect();
    let f = File::open(zip_path).map_err(AppCommandError::io)?;
    let mut ar = ZipArchive::new(BufReader::new(f)).map_err(|_| unknown_format_error())?;
    let mut processed = 0u64;
    let mut seen: HashSet<String> = HashSet::new();
    let mut unsupported: Vec<String> = Vec::new();
    for i in 0..ar.len() {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let mut entry = ar.by_index(i).map_err(zip_err)?;
        // Neither UTF-8 nor CP437: not something this app wrote.
        let name = entry.name().map_err(|_| corrupted_error())?.into_owned();
        if name == MANIFEST_ENTRY_NAME {
            continue;
        }
        // Only a trailing `/` marks a directory: `entry.is_dir()` also takes a
        // trailing `\`, which on Unix is the last character of a file name.
        if name.ends_with('/') {
            continue;
        }
        // Reject any file not covered by the manifest (and thus not
        // checksummed). The manifest's names are safe ones
        // ([`validate_manifest`]), so this also rejects every unsafe name.
        let Some(&expected) = sizes.get(name.as_str()) else {
            return Err(corrupted_error());
        };
        // Reject duplicate ZIP entries for the same logical path.
        if !seen.insert(name.clone()) {
            return Err(corrupted_error());
        }
        let Some(rel) = host_rel_path(&name) else {
            note_unsupported(&mut unsupported, name)?;
            continue;
        };
        let out = dest_root.join(&rel);
        // An extension's private data is created owner-only from the start
        // (`super::extensions`); every other entry as it always was.
        let created = match super::extensions::create_restored_file(&name, &out) {
            Ok(Some(file)) => Ok(file),
            Ok(None) => match out.parent() {
                Some(parent) => std::fs::create_dir_all(parent),
                None => Ok(()),
            }
            .and_then(|()| File::create(&out)),
            // The file system's own refusal is judged below like any entry's
            // (an unusable name is skipped); one to keep the data private is
            // fatal.
            Err(PlatformError::Io(e)) => Err(e),
            Err(other) => return Err(super::extensions::restored_file_error(other)),
        };
        let file = match created {
            Ok(file) => file,
            // A name the rules let through but this file system refuses (a
            // component past its length limit, a name Windows rejects): the
            // same case, skipped the same way. Nothing was created at `out`.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidFilename => {
                note_unsupported(&mut unsupported, name)?;
                continue;
            }
            Err(e) => return Err(AppCommandError::io(e)),
        };
        let rel_str = name;
        let mut w = BufWriter::new(file);
        // Bound the decompressed output to the declared size (+1 to detect
        // overflow); `verify_checksums` then confirms the exact size + digest.
        let mut limited = entry.by_ref().take(expected + 1);
        let n = std::io::copy(&mut limited, &mut w).map_err(map_disk_full)?;
        w.flush().map_err(map_disk_full)?;
        if n > expected {
            return Err(corrupted_error());
        }
        drop(w);
        // An executable file comes back executable (a plugin's hook is run
        // in place, and its revision is checked with the bit); nothing more
        // of the mode than that is taken from the archive.
        // Only who may read it now may run it: the file's own (umask-given)
        // mode is never widened.
        #[cfg(unix)]
        if entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&out)
                .map_err(AppCommandError::io)?
                .permissions()
                .mode()
                & 0o777;
            std::fs::set_permissions(
                &out,
                std::fs::Permissions::from_mode(mode | ((mode & 0o444) >> 2)),
            )
            .map_err(AppCommandError::io)?;
        }
        processed += n;
        progress(&rel_str, processed);
    }
    Ok(unsupported)
}

/// Add `name` to the entries [`extract_all`] skips, failing once there are
/// more than [`MAX_UNSUPPORTED_NAMES`].
fn note_unsupported(unsupported: &mut Vec<String>, name: String) -> Result<(), AppCommandError> {
    unsupported.push(name);
    if unsupported.len() > MAX_UNSUPPORTED_NAMES {
        return Err(super::too_many_unsupported_names_error(MAX_UNSUPPORTED_NAMES));
    }
    Ok(())
}

/// The mode an entry is stored with: `0o755` for a file someone may run,
/// else `0o644`.
fn entry_mode(src: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(src).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0) {
            return 0o755;
        }
    }
    let _ = src;
    0o644
}

/// Re-hash extracted files against the manifest. Any size or digest mismatch
/// (or missing file) is a corrupted-backup error. `skipped` is what
/// [`extract_all`] returned: entries it found in the archive but could not
/// write here. Only those are passed over — a manifest entry the archive does
/// not carry is still missing, whatever its name.
pub fn verify_checksums(
    dest_root: &Path,
    manifest: &BackupManifest,
    skipped: &[String],
    cancel: &CancellationToken,
) -> Result<(), AppCommandError> {
    let skipped: HashSet<&str> = skipped.iter().map(String::as_str).collect();
    for e in &manifest.entries {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if skipped.contains(e.path.as_str()) {
            continue;
        }
        let Some(rel) = host_rel_path(&e.path) else {
            return Err(corrupted_error());
        };
        let p = dest_root.join(rel);
        let f = File::open(&p).map_err(|_| corrupted_error())?;
        let mut reader = BufReader::new(f);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; COPY_BUF];
        let mut size = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(AppCommandError::io)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            size += n as u64;
        }
        if size != e.size || to_hex(&hasher.finalize()) != e.sha256 {
            return Err(corrupted_error());
        }
    }
    Ok(())
}

/// Convenience for callers that don't track progress.
pub fn null_progress() -> impl FnMut(&str, u64) {
    noop_progress
}

fn rel_to_slash(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn zip_err(e: zip::result::ZipError) -> AppCommandError {
    AppCommandError::io_error("ZIP archive operation failed").with_detail(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::backup::manifest::{BACKUP_FORMAT_VERSION, BACKUP_KIND};

    fn sample_manifest() -> BackupManifest {
        BackupManifest {
            format_version: BACKUP_FORMAT_VERSION,
            kind: BACKUP_KIND.to_string(),
            created_at: "2026-06-06T00:00:00Z".to_string(),
            app_version: "0.15.0".to_string(),
            latest_migration: "m20260522_000001_delegation_columns".to_string(),
            runtime: "server".to_string(),
            includes_external_transcripts: false,
            includes_secrets: true,
            managed_sections: None,
            degraded_sqlite: Vec::new(),
            entries: Vec::new(),
        }
    }

    /// A file someone may run comes back so (a plugin's hook runs in place),
    /// for whoever may read it as extracted; the others, and nothing more of
    /// the mode, do not.
    #[cfg(unix)]
    #[test]
    fn an_executable_file_comes_back_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("db.bin"), b"db").unwrap();
        std::fs::write(src.join("hook"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(src.join("hook"), std::fs::Permissions::from_mode(0o4750))
            .unwrap();
        std::fs::write(src.join("notes.md"), b"x").unwrap();
        std::fs::set_permissions(src.join("notes.md"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        let zip_path = dir.path().join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src.join("db.bin"), &cancel, &mut prog)
            .unwrap();
        b.add_dir("plugins", &src, &|_| false, &cancel, &mut prog)
            .unwrap();
        let manifest = b.finish(sample_manifest()).unwrap();
        let out = dir.path().join("out");
        extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        let mode = |rel: &str| {
            std::fs::metadata(out.join(rel))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        let readable = |rel: &str| mode(rel) & 0o444;
        assert_eq!(mode("plugins/hook") & 0o111, readable("plugins/hook") >> 2);
        assert_ne!(mode("plugins/hook") & 0o100, 0);
        assert_eq!(mode("plugins/hook") & 0o7000, 0);
        assert_eq!(mode("plugins/notes.md") & 0o111, 0);
    }

    #[test]
    fn build_read_extract_verify_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("uploads/sub")).unwrap();
        std::fs::write(src.join("db.bin"), vec![1u8; 100_000]).unwrap();
        std::fs::write(src.join("uploads/a.txt"), b"hello").unwrap();
        std::fs::write(src.join("uploads/sub/b.txt"), b"world").unwrap();
        // An excluded file that must NOT make it into the archive.
        std::fs::create_dir_all(src.join("uploads/.tmp")).unwrap();
        std::fs::write(src.join("uploads/.tmp/skip.txt"), b"nope").unwrap();

        let zip_path = dir.path().join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src.join("db.bin"), &cancel, &mut prog)
            .unwrap();
        b.add_dir(
            "uploads",
            &src.join("uploads"),
            &|rel| rel.starts_with(".tmp"),
            &cancel,
            &mut prog,
        )
        .unwrap();
        let manifest = b.finish(sample_manifest()).unwrap();

        // Manifest captured 3 files, excluded the .tmp one.
        assert_eq!(manifest.entries.len(), 3);
        assert!(manifest
            .entries
            .iter()
            .all(|e| !e.path.contains(".tmp")));

        let reread = read_manifest(&zip_path).unwrap();
        assert_eq!(reread.entries.len(), 3);

        let out = dir.path().join("out");
        extract_all(&zip_path, &out, &reread, &cancel, &mut null_progress()).unwrap();
        assert_eq!(std::fs::read(out.join("uploads/a.txt")).unwrap(), b"hello");
        assert!(!out.join("manifest.json").exists());

        verify_checksums(&out, &reread, &[], &cancel).unwrap();

        // Corrupt a file → verify must fail.
        std::fs::write(out.join("uploads/a.txt"), b"tampered").unwrap();
        assert!(verify_checksums(&out, &reread, &[], &cancel).is_err());
    }

    #[test]
    fn extract_rejects_unmanifested_file() {
        // An archive whose payload carries a file the manifest doesn't list
        // (e.g. an injected tokens.json) must be rejected, not extracted
        // unverified.
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("tampered.zip");
        let cancel = CancellationToken::new();
        let src = dir.path().join("db.bin");
        std::fs::write(&src, b"db").unwrap();

        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src, &cancel, &mut null_progress())
            .unwrap();
        // Build a manifest that omits the smuggled entry, but write the entry
        // into the ZIP anyway (simulating a tampered payload).
        let mut manifest = b.finish(sample_manifest()).unwrap();
        // Re-open and append an unlisted entry.
        {
            use std::io::Write as _;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&zip_path)
                .unwrap();
            let mut w = zip::ZipWriter::new_append(file).unwrap();
            w.start_file("tokens.json", SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"{\"stolen\":true}").unwrap();
            w.finish().unwrap();
        }
        // Manifest still lists only db/codeg.db.
        manifest.entries.retain(|e| e.path == "db/codeg.db");
        let out = dir.path().join("out");
        let err = extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress());
        assert!(err.is_err(), "unmanifested file must be rejected");
        assert!(!out.join("tokens.json").exists());
    }

    #[test]
    fn validate_manifest_rejects_traversal_dup_and_missing_db() {
        let mut m = sample_manifest();
        m.entries = vec![ManifestEntry {
            path: "db/codeg.db".into(),
            size: 1,
            sha256: "x".into(),
        }];
        assert!(validate_manifest(&m).is_ok());

        // Missing db.
        let mut m2 = sample_manifest();
        m2.entries = vec![ManifestEntry {
            path: "uploads/a".into(),
            size: 1,
            sha256: "x".into(),
        }];
        assert!(validate_manifest(&m2).is_err());

        // Traversal.
        let mut m3 = m.clone();
        m3.entries.push(ManifestEntry {
            path: "../escape".into(),
            size: 1,
            sha256: "x".into(),
        });
        assert!(validate_manifest(&m3).is_err());

        // Duplicate.
        let mut m4 = m.clone();
        m4.entries.push(ManifestEntry {
            path: "db/codeg.db".into(),
            size: 1,
            sha256: "y".into(),
        });
        assert!(validate_manifest(&m4).is_err());

        // Absolute, empty segment, `.` segment.
        for bad in ["/etc/passwd", "uploads//a", "uploads/./a"] {
            let mut m5 = m.clone();
            m5.entries.push(ManifestEntry {
                path: bad.into(),
                size: 1,
                sha256: "x".into(),
            });
            assert!(validate_manifest(&m5).is_err(), "{bad}");
        }

        // A backslash or colon is part of a file name, not a separator or a
        // drive: the manifest is sound wherever it is read.
        let mut m6 = m.clone();
        for ok in ["skills/a\\b.md", "skills/c:x"] {
            m6.entries.push(ManifestEntry {
                path: ok.into(),
                size: 1,
                sha256: "x".into(),
            });
        }
        assert!(validate_manifest(&m6).is_ok());
    }

    #[test]
    fn host_rel_path_splits_on_slash_only() {
        for bad in ["", "/abs", "a//b", "a/", "../x", "a/../b", "a/./b", "a\0b"] {
            assert_eq!(host_rel_path(bad), None, "{bad:?}");
        }
        let p = host_rel_path("uploads/sub/b.txt").unwrap();
        assert_eq!(p, Path::new("uploads").join("sub").join("b.txt"));

        #[cfg(unix)]
        {
            let p = host_rel_path("skills/a\\b.md").unwrap();
            assert_eq!(p.components().count(), 2);
            assert_eq!(p.file_name().unwrap(), "a\\b.md");
            assert!(host_rel_path("skills/c:x").is_some());
            assert!(host_rel_path("skills/ends-in\\").is_some());
        }
        #[cfg(windows)]
        {
            assert_eq!(host_rel_path("skills/a\\b.md"), None);
            assert_eq!(host_rel_path("c:x"), None);
            assert_eq!(host_rel_path("skills/aux.json"), None);
        }
    }

    #[test]
    fn windows_file_name_rules() {
        for bad in [
            "a\\b", "c:x", "a|b", "a?b", "a*b", "a\"b", "a<b", "a>b", "a\tb", "x.", "x ", "CON",
            "nul.txt", "Aux.json", "com1.log", "LPT9", "lpt\u{b9}", "con .txt",
        ] {
            assert!(!is_windows_file_name(bad), "{bad:?}");
        }
        for ok in [
            "notes.md", "console.md", "com10", "com0", "lpt0.dat", "lpt", "nul-ish", ".hidden",
            "日本語.md",
        ] {
            assert!(is_windows_file_name(ok), "{ok:?}");
        }
    }

    /// A file named with a backslash on a Unix host comes back under that
    /// same name, rather than as a subdirectory the manifest does not list.
    #[cfg(unix)]
    #[test]
    fn a_backslash_in_a_unix_file_name_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("skills")).unwrap();
        std::fs::write(src.join("db.bin"), b"db").unwrap();
        std::fs::write(src.join("skills/notes\\setup.md"), b"one").unwrap();
        std::fs::write(src.join("skills/ends-in\\"), b"two").unwrap();
        std::fs::write(src.join("skills/c:x"), b"three").unwrap();
        let zip_path = dir.path().join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src.join("db.bin"), &cancel, &mut prog)
            .unwrap();
        b.add_dir("skills", &src.join("skills"), &|_| false, &cancel, &mut prog)
            .unwrap();
        b.finish(sample_manifest()).unwrap();

        let manifest = read_manifest(&zip_path).unwrap();
        validate_manifest(&manifest).unwrap();
        let out = dir.path().join("out");
        let skipped =
            extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        verify_checksums(&out, &manifest, &skipped, &cancel).unwrap();
        assert_eq!(std::fs::read(out.join("skills/notes\\setup.md")).unwrap(), b"one");
        assert_eq!(std::fs::read(out.join("skills/ends-in\\")).unwrap(), b"two");
        assert_eq!(std::fs::read(out.join("skills/c:x")).unwrap(), b"three");
        assert!(!out.join("skills/notes").exists());
    }

    /// A name over this file system's length limit is skipped and listed like
    /// one the rules catch; the rest restores and verifies.
    #[cfg(unix)]
    #[test]
    fn a_name_the_file_system_refuses_is_skipped_and_listed() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("payload.bin");
        std::fs::write(&src, b"payload").unwrap();
        let long = format!("skills/{}.md", "a".repeat(300));
        let zip_path = dir.path().join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src, &cancel, &mut prog).unwrap();
        b.add_file(&long, &src, &cancel, &mut prog).unwrap();
        b.add_file("skills/ok.md", &src, &cancel, &mut prog).unwrap();
        b.finish(sample_manifest()).unwrap();

        let manifest = read_manifest(&zip_path).unwrap();
        validate_manifest(&manifest).unwrap();
        let out = dir.path().join("out");
        let skipped =
            extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        assert_eq!(skipped, [long]);
        verify_checksums(&out, &manifest, &skipped, &cancel).unwrap();
        assert_eq!(std::fs::read(out.join("skills/ok.md")).unwrap(), b"payload");
    }

    /// The same for a file in an extension's private data, which is created
    /// owner-only on its own path: an over-long name there is skipped and
    /// listed too, not a failed restore.
    #[cfg(unix)]
    #[test]
    fn a_private_data_name_the_file_system_refuses_is_skipped_and_listed() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("payload.bin");
        std::fs::write(&src, b"payload").unwrap();
        // Over-long below the private data directory: refused while that
        // tree is created owner-only, before any file is.
        let long = format!("extensions/data/acme.board/{}/notes.json", "a".repeat(300));
        let kept = "extensions/data/acme.board/secrets.json";
        let zip_path = dir.path().join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src, &cancel, &mut prog).unwrap();
        b.add_file(&long, &src, &cancel, &mut prog).unwrap();
        b.add_file(kept, &src, &cancel, &mut prog).unwrap();
        b.finish(sample_manifest()).unwrap();

        let manifest = read_manifest(&zip_path).unwrap();
        validate_manifest(&manifest).unwrap();
        let out = dir.path().join("out");
        let skipped =
            extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        assert_eq!(skipped, [long]);
        verify_checksums(&out, &manifest, &skipped, &cancel).unwrap();
        assert_eq!(std::fs::read(out.join(kept)).unwrap(), b"payload");
    }

    /// Only entries extraction actually met and skipped are passed over: one
    /// the manifest lists but the archive lacks is missing, whether or not its
    /// name could be a file here.
    #[test]
    fn a_listed_entry_the_archive_lacks_fails_verification() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("payload.bin");
        std::fs::write(&src, b"payload").unwrap();
        let zip_path = dir.path().join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src, &cancel, &mut prog).unwrap();
        b.finish(sample_manifest()).unwrap();

        let mut manifest = read_manifest(&zip_path).unwrap();
        // `c:x` cannot be a file on Windows; elsewhere it can.
        manifest.entries.push(ManifestEntry {
            path: "skills/c:x".into(),
            size: 7,
            sha256: "x".into(),
        });
        validate_manifest(&manifest).unwrap();
        let out = dir.path().join("out");
        let skipped =
            extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(verify_checksums(&out, &manifest, &skipped, &cancel).is_err());
    }

    /// Writes an archive holding the database plus one small file under each of
    /// `names`, as a Unix host would have named them.
    #[cfg(windows)]
    fn archive_with_names(dir: &Path, names: &[String]) -> (std::path::PathBuf, BackupManifest) {
        let src = dir.join("payload.bin");
        std::fs::write(&src, b"payload").unwrap();
        let zip_path = dir.join("backup.zip");
        let cancel = CancellationToken::new();
        let mut prog = null_progress();
        let mut b = ArchiveBuilder::create(&zip_path).unwrap();
        b.add_file("db/codeg.db", &src, &cancel, &mut prog).unwrap();
        for name in names {
            b.add_file(name, &src, &cancel, &mut prog).unwrap();
        }
        b.finish(sample_manifest()).unwrap();
        let manifest = read_manifest(&zip_path).unwrap();
        validate_manifest(&manifest).unwrap();
        (zip_path, manifest)
    }

    /// On Windows a name that cannot be a file there is skipped and reported,
    /// and the rest of the archive restores and verifies.
    #[cfg(windows)]
    #[test]
    fn names_this_host_cannot_use_are_skipped_and_listed() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> = ["skills/a\\b.md", "skills/c:x", "skills/aux.json", "skills/ok.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (zip_path, manifest) = archive_with_names(dir.path(), &names);
        let out = dir.path().join("out");
        let cancel = CancellationToken::new();
        let skipped =
            extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        assert_eq!(skipped, ["skills/a\\b.md", "skills/c:x", "skills/aux.json"]);
        verify_checksums(&out, &manifest, &skipped, &cancel).unwrap();
        assert_eq!(std::fs::read(out.join("skills").join("ok.md")).unwrap(), b"payload");
        assert!(out.join("db").join("codeg.db").is_file());
        assert!(!out.join("skills").join("a").exists());
    }

    /// Up to the limit they are skipped; one more and the restore is refused.
    #[cfg(windows)]
    #[test]
    fn too_many_unusable_names_refuse_the_restore() {
        let cancel = CancellationToken::new();

        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> =
            (0..MAX_UNSUPPORTED_NAMES).map(|i| format!("skills/n{i}:x")).collect();
        let (zip_path, manifest) = archive_with_names(dir.path(), &names);
        let out = dir.path().join("out");
        let skipped =
            extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress()).unwrap();
        assert_eq!(skipped.len(), MAX_UNSUPPORTED_NAMES);

        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> =
            (0..=MAX_UNSUPPORTED_NAMES).map(|i| format!("skills/n{i}:x")).collect();
        let (zip_path, manifest) = archive_with_names(dir.path(), &names);
        let out = dir.path().join("out");
        let err = extract_all(&zip_path, &out, &manifest, &cancel, &mut null_progress())
            .unwrap_err();
        assert_eq!(
            err.i18n_key.as_deref(),
            Some(crate::app_error::BACKUP_I18N_KEY_UNSUPPORTED_NAMES)
        );
    }
}
