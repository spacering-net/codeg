//! Unpacking packages safely (plan §3.2 "大小限制", §10.1 "解包").
//!
//! Every self-installed package is unpacked here (npm and GitHub tarballs,
//! archive URLs, release assets), and local directories are copied here, so
//! one set of rules applies (plan §10.3); SRN packages may use it too. The
//! rules:
//!
//! - every path becomes a portable package path
//!   ([`crate::tree_hash::check_package_path`]); absolute paths, drive
//!   letters, `..` segments and names some platform cannot store are refused
//!   (`\` in an archive name is read as a separator, as tar does);
//! - two entries with the same path, or paths differing only in letter case,
//!   or a file where a directory is needed, are refused;
//! - device files, FIFOs and other special entries are refused;
//! - a symbolic link must stay inside the package (the tree hash's rule:
//!   relative, never above the root, not through another link under any
//!   spelling the file system may match it by); links are
//!   created **after** every file is written, so no entry is ever written
//!   through one;
//! - a hard link must point at a file of the same archive already unpacked;
//!   it becomes a copy;
//! - at most [`MAX_PACKAGE_SYMLINKS`] symbolic links, each target at most
//!   [`MAX_SYMLINK_TARGET_BYTES`] long, whatever the source; links count
//!   toward [`UnpackLimits::max_files`] with the files; links too complex to
//!   check against each other within
//!   [`crate::tree_hash::MAX_LINK_CHECK_WORK`] steps are refused;
//! - bytes are counted while they are written: the official channel's limits
//!   ([`UnpackLimits`]) stop at the first byte over; self-installed packages
//!   have none, and a full disk is an ordinary I/O error;
//! - in a zip, everything under the top-level `__MACOSX/` folder (the
//!   resource forks macOS "Compress" adds) is skipped, by
//!   [`unpack_zip`] and [`list_archive_entries`] alike; every other entry,
//!   `._*` files included, is unpacked as usual (deltas D88).
//!
//! [`UnpackOptions::strip_components`] drops leading directories (npm's
//! `package/`, GitHub's `<owner>-<repo>-<sha>/`); [`UnpackOptions::subdir`]
//! then keeps only that subdirectory as the new root (a package in a
//! repository's subdirectory).
//!
//! The destination is a fresh directory inside the extensions root's staging
//! area; on any error it may hold part of the package, and the caller deletes
//! it. Executable bits of the archive are applied on Unix and reported in
//! [`UnpackReport::executables`] on every platform (the tree hash and the
//! install record take them from there). Blocking I/O: call from
//! `spawn_blocking`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use crate::tree_hash::{check_package_path, PackageLinks, PackagePathError, MAX_LINK_CHECK_WORK};

/// An archive format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    /// A zip file.
    Zip,
    /// A gzip-compressed tar file (`.tgz`, `.tar.gz`).
    TarGz,
    /// An uncompressed tar file.
    Tar,
}

impl ArchiveFormat {
    /// The format from the first bytes of a file (at least 262 for a plain
    /// tar).
    pub fn sniff(head: &[u8]) -> Option<Self> {
        if head.starts_with(b"PK\x03\x04")
            || head.starts_with(b"PK\x05\x06")
            || head.starts_with(b"PK\x07\x08")
        {
            Some(ArchiveFormat::Zip)
        } else if head.starts_with(&[0x1f, 0x8b]) {
            Some(ArchiveFormat::TarGz)
        } else if head.get(257..262) == Some(b"ustar".as_slice()) {
            Some(ArchiveFormat::Tar)
        } else {
            None
        }
    }

    /// The format a file name suggests.
    pub fn from_name(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".zip") {
            Some(ArchiveFormat::Zip)
        } else if lower.ends_with(".tgz") || lower.ends_with(".tar.gz") {
            Some(ArchiveFormat::TarGz)
        } else if lower.ends_with(".tar") {
            Some(ArchiveFormat::Tar)
        } else {
            None
        }
    }
}

/// The official channel's limits while unpacking (`None`: no limit).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnpackLimits {
    /// Total bytes written.
    pub max_total_bytes: Option<u64>,
    /// Number of files and symbolic links together.
    pub max_files: Option<u64>,
    /// Bytes of one file.
    pub max_file_bytes: Option<u64>,
}

/// How to unpack.
#[derive(Debug, Clone, Default)]
pub struct UnpackOptions {
    /// Leading path segments to drop (entries with no more segments are
    /// skipped).
    pub strip_components: usize,
    /// After stripping: keep only this `/`-separated subdirectory, as the new
    /// root. Entries outside it are skipped; none inside it is an error.
    pub subdir: Option<String>,
    /// Limits (none for self-installed packages).
    pub limits: UnpackLimits,
    /// Stops the work between entries and between chunks of a file.
    pub cancel: Option<CancellationToken>,
}

/// What was unpacked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnpackReport {
    /// Regular files written (hard links count as files).
    pub files: u64,
    /// Their total size.
    pub bytes: u64,
    /// Symbolic links created.
    pub symlinks: u64,
    /// Entries outside the kept part (stripped, outside `subdir`, or under a
    /// zip's top-level `__MACOSX/`).
    pub skipped: u64,
    /// Package paths of the files with an execute bit in the archive.
    pub executables: BTreeSet<String>,
}

/// Which limit was hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnpackLimitKind {
    /// [`UnpackLimits::max_total_bytes`].
    TotalBytes,
    /// [`UnpackLimits::max_files`].
    Files,
    /// [`UnpackLimits::max_file_bytes`].
    FileBytes,
    /// [`MAX_PACKAGE_SYMLINKS`], which applies to every package.
    Symlinks,
    /// [`crate::tree_hash::MAX_LINK_CHECK_WORK`]: the links are too complex
    /// to check against each other. Applies to every package.
    SymlinkComplexity,
}

/// The most symbolic links one package may have, whatever its source (a
/// self-installed package has no other limit). Every link is checked against
/// the others before any is created; this bounds that work.
pub const MAX_PACKAGE_SYMLINKS: u64 = 4096;

/// The longest symbolic link target accepted, in bytes: Linux's `PATH_MAX`,
/// beyond which no file system there stores one. Bounds the work of
/// resolving a target.
pub const MAX_SYMLINK_TARGET_BYTES: usize = 4096;

/// Why a package could not be unpacked.
#[derive(Debug, thiserror::Error)]
pub enum UnpackError {
    /// Writing the destination failed (a full disk included).
    #[error("cannot write {path}: {source}")]
    Io {
        /// What was being written.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The archive is corrupt or not an archive.
    #[error("unreadable archive: {message}")]
    Archive {
        /// The reader's message.
        message: String,
    },
    /// An entry's path is not a safe, portable package path.
    #[error("unsafe path {path:?} in the package: {reason}")]
    UnsafePath {
        /// The path as written.
        path: String,
        /// Which rule it breaks.
        reason: PackagePathError,
    },
    /// An entry's name, or a link target, is not UTF-8.
    #[error("a name in the package is not valid UTF-8")]
    NonUtf8Path,
    /// Two entries with the same path.
    #[error("{path:?} appears twice in the package")]
    DuplicatePath {
        /// The path.
        path: String,
    },
    /// Two paths that differ only in letter case.
    #[error("{first:?} and {second:?} differ only in letter case")]
    CaseCollision {
        /// The first spelling.
        first: String,
        /// The second spelling.
        second: String,
    },
    /// A path used as a file and as a directory.
    #[error("{path:?} is both a file and a directory in the package")]
    PathConflict {
        /// The path.
        path: String,
    },
    /// A device, FIFO or other special entry.
    #[error("{path:?} is not a file, directory or link")]
    SpecialFile {
        /// The path.
        path: String,
    },
    /// A symbolic link that leaves the package (absolute, above the root, or
    /// through another link).
    #[error("symbolic link {path:?} points outside the package ({target:?})")]
    SymlinkEscapes {
        /// The link.
        path: String,
        /// Its target.
        target: String,
    },
    /// A symbolic link could not be created (on Windows this needs Developer
    /// Mode or the right privilege).
    #[error("cannot create symbolic link {path:?}: {source}")]
    SymlinkCreate {
        /// The link.
        path: String,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// A hard link to something that is not an unpacked file of the package.
    #[error("hard link {path:?} points at {target:?}, which is not a file of the package")]
    HardLinkTarget {
        /// The link.
        path: String,
        /// Its target as written.
        target: String,
    },
    /// An official channel limit was exceeded.
    #[error("the package exceeds a size limit ({limit:?}: {actual} > {max})")]
    LimitExceeded {
        /// Which.
        limit: UnpackLimitKind,
        /// The value reached.
        actual: u64,
        /// The limit.
        max: u64,
    },
    /// No entry inside the requested subdirectory.
    #[error("the archive has no directory {subdir:?}")]
    SubdirMissing {
        /// The subdirectory asked for.
        subdir: String,
    },
    /// The destination already has files.
    #[error("{path} is not empty")]
    DestinationNotEmpty {
        /// The destination.
        path: PathBuf,
    },
    /// Cancelled through [`UnpackOptions::cancel`].
    #[error("cancelled")]
    Cancelled,
}

impl UnpackError {
    /// A stable camelCase code for the interface.
    pub fn code(&self) -> &'static str {
        match self {
            UnpackError::Io { .. } => "io",
            UnpackError::Archive { .. } => "archive",
            UnpackError::UnsafePath { .. } => "unsafePath",
            UnpackError::NonUtf8Path => "nonUtf8Path",
            UnpackError::DuplicatePath { .. } => "duplicatePath",
            UnpackError::CaseCollision { .. } => "caseCollision",
            UnpackError::PathConflict { .. } => "pathConflict",
            UnpackError::SpecialFile { .. } => "specialFile",
            UnpackError::SymlinkEscapes { .. } => "symlinkEscapes",
            UnpackError::SymlinkCreate { .. } => "symlinkCreate",
            UnpackError::HardLinkTarget { .. } => "hardLinkTarget",
            UnpackError::LimitExceeded { .. } => "limitExceeded",
            UnpackError::SubdirMissing { .. } => "subdirMissing",
            UnpackError::DestinationNotEmpty { .. } => "destinationNotEmpty",
            UnpackError::Cancelled => "cancelled",
        }
    }
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> UnpackError + '_ {
    move |source| UnpackError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn archive_error(error: impl std::fmt::Display) -> UnpackError {
    UnpackError::Archive {
        message: error.to_string(),
    }
}

/// The folder macOS "Compress" adds at the top of a zip for resource forks
/// and extended attributes; not part of any package (deltas D88).
const MACOS_ZIP_METADATA_DIR: &str = "__MACOSX";

/// Whether a zip entry is the top-level `__MACOSX/` directory or inside it
/// (`\` read as a separator, empty and `.` segments ignored, as
/// `Extractor::map` does). A regular file named `__MACOSX` is not; an
/// absolute name or one with a `..` segment is left to `map` to refuse.
fn is_macos_zip_metadata(raw: &str, is_dir: bool) -> bool {
    let raw = raw.replace('\\', "/");
    if raw.starts_with('/') {
        return false;
    }
    let segments: Vec<&str> = raw
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    if segments.contains(&"..") {
        return false;
    }
    match segments.as_slice() {
        [first] => is_dir && *first == MACOS_ZIP_METADATA_DIR,
        [first, ..] => *first == MACOS_ZIP_METADATA_DIR,
        [] => false,
    }
}

/// Whether a zip entry is a directory: its name ends with a separator, or
/// its Unix mode says so. Listing, the `__MACOSX/` check and unpacking all
/// use this one rule.
fn zip_entry_is_dir<R: io::Read + ?Sized>(file: &zip::read::ZipFile<'_, R>) -> bool {
    file.is_dir()
        || file
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o040000)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link,
}

/// The state of one unpack: what exists, under which spelling, and the links
/// still to create.
struct Extractor<'a> {
    dest: &'a Path,
    opts: &'a UnpackOptions,
    report: UnpackReport,
    kinds: BTreeMap<String, Kind>,
    spellings: BTreeMap<String, String>,
    links: Vec<(String, String)>,
    subdir_seen: bool,
}

impl<'a> Extractor<'a> {
    fn new(dest: &'a Path, opts: &'a UnpackOptions) -> Result<Self, UnpackError> {
        match fs::read_dir(dest) {
            Ok(mut listing) => {
                if listing.next().is_some() {
                    return Err(UnpackError::DestinationNotEmpty {
                        path: dest.to_path_buf(),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(dest).map_err(io_at(dest))?;
            }
            Err(error) => {
                return Err(UnpackError::Io {
                    path: dest.to_path_buf(),
                    source: error,
                })
            }
        }
        Ok(Self {
            dest,
            opts,
            report: UnpackReport::default(),
            kinds: BTreeMap::new(),
            spellings: BTreeMap::new(),
            links: Vec::new(),
            subdir_seen: false,
        })
    }

    fn check_cancel(&self) -> Result<(), UnpackError> {
        match &self.opts.cancel {
            Some(cancel) if cancel.is_cancelled() => Err(UnpackError::Cancelled),
            _ => Ok(()),
        }
    }

    /// The package path of an archive name, or `None` when the entry is
    /// stripped or outside `subdir`.
    fn map(&mut self, raw: &str) -> Result<Option<String>, UnpackError> {
        let raw = raw.replace('\\', "/");
        if raw.starts_with('/') {
            return Err(UnpackError::UnsafePath {
                path: raw,
                reason: PackagePathError::Absolute,
            });
        }
        let mut parts: Vec<&str> = Vec::new();
        for segment in raw.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    return Err(UnpackError::UnsafePath {
                        path: raw.clone(),
                        reason: PackagePathError::DotSegment,
                    })
                }
                other => parts.push(other),
            }
        }
        if parts.len() <= self.opts.strip_components {
            return Ok(None);
        }
        let mut kept = &parts[self.opts.strip_components..];
        if let Some(subdir) = &self.opts.subdir {
            let wanted: Vec<&str> = subdir.split('/').filter(|s| !s.is_empty()).collect();
            if kept.len() < wanted.len() || kept[..wanted.len()] != wanted[..] {
                return Ok(None);
            }
            self.subdir_seen = true;
            if kept.len() == wanted.len() {
                return Ok(None);
            }
            kept = &kept[wanted.len()..];
        }
        let path = kept.join("/");
        check_package_path(&path).map_err(|reason| UnpackError::UnsafePath {
            path: path.clone(),
            reason,
        })?;
        Ok(Some(path))
    }

    fn note_spelling(&mut self, path: &str) -> Result<(), UnpackError> {
        let folded = path.to_lowercase();
        match self.spellings.get(&folded) {
            Some(seen) if seen != path => Err(UnpackError::CaseCollision {
                first: seen.clone(),
                second: path.to_owned(),
            }),
            Some(_) => Ok(()),
            None => {
                self.spellings.insert(folded, path.to_owned());
                Ok(())
            }
        }
    }

    /// Registers `path` as `kind`; `false` when it is a directory seen
    /// before.
    fn claim(&mut self, path: &str, kind: Kind) -> Result<bool, UnpackError> {
        let segments: Vec<&str> = path.split('/').collect();
        let mut prefix = String::new();
        for segment in &segments[..segments.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            let existing = self.kinds.get(&prefix).copied();
            match existing {
                Some(Kind::File) | Some(Kind::Link) => {
                    return Err(UnpackError::PathConflict { path: prefix })
                }
                Some(Kind::Dir) => {}
                None => {
                    self.note_spelling(&prefix)?;
                    self.kinds.insert(prefix.clone(), Kind::Dir);
                }
            }
        }
        let existing = self.kinds.get(path).copied();
        match (existing, kind) {
            (None, _) => {
                self.note_spelling(path)?;
                self.kinds.insert(path.to_owned(), kind);
                Ok(true)
            }
            (Some(Kind::Dir), Kind::Dir) => Ok(false),
            (Some(Kind::Dir), _) | (Some(_), Kind::Dir) => Err(UnpackError::PathConflict {
                path: path.to_owned(),
            }),
            (Some(_), _) => Err(UnpackError::DuplicatePath {
                path: path.to_owned(),
            }),
        }
    }

    fn dest_path(&self, path: &str) -> PathBuf {
        let mut out = self.dest.to_path_buf();
        for segment in path.split('/') {
            out.push(segment);
        }
        out
    }

    fn add_dir(&mut self, path: &str) -> Result<(), UnpackError> {
        self.claim(path, Kind::Dir)?;
        let target = self.dest_path(path);
        fs::create_dir_all(&target).map_err(io_at(&target))
    }

    fn add_file(
        &mut self,
        path: &str,
        reader: &mut dyn Read,
        executable: bool,
    ) -> Result<(), UnpackError> {
        self.claim(path, Kind::File)?;
        let limits = self.opts.limits;
        if let Some(max) = limits.max_files {
            let entries = self.report.files + self.links.len() as u64 + 1;
            if entries > max {
                return Err(UnpackError::LimitExceeded {
                    limit: UnpackLimitKind::Files,
                    actual: entries,
                    max,
                });
            }
        }
        let target = self.dest_path(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_at(parent))?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if executable { 0o755 } else { 0o644 });
        }
        let mut file = options.open(&target).map_err(io_at(&target))?;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            self.check_cancel()?;
            let read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(archive_error(error)),
            };
            written = written.saturating_add(read as u64);
            if let Some(max) = limits.max_file_bytes {
                if written > max {
                    return Err(UnpackError::LimitExceeded {
                        limit: UnpackLimitKind::FileBytes,
                        actual: written,
                        max,
                    });
                }
            }
            if let Some(max) = limits.max_total_bytes {
                let total = self.report.bytes.saturating_add(written);
                if total > max {
                    return Err(UnpackError::LimitExceeded {
                        limit: UnpackLimitKind::TotalBytes,
                        actual: total,
                        max,
                    });
                }
            }
            file.write_all(&buffer[..read]).map_err(io_at(&target))?;
        }
        // Not synced, nor are the directories (see `finish`): the tree is
        // unpacked into a staging directory, a crash leaves only that
        // behind, and the tree hash recorded at install catches a torn
        // file later. A sync per file (a full flush on macOS) made a large
        // package's preview take seconds.
        self.report.files += 1;
        self.report.bytes = self.report.bytes.saturating_add(written);
        if executable {
            self.report.executables.insert(path.to_owned());
        }
        Ok(())
    }

    fn add_hard_link(&mut self, path: &str, target_raw: &str) -> Result<(), UnpackError> {
        let bad = || UnpackError::HardLinkTarget {
            path: path.to_owned(),
            target: target_raw.to_owned(),
        };
        let target = self.map(target_raw)?.ok_or_else(bad)?;
        if self.kinds.get(&target).copied() != Some(Kind::File) {
            return Err(bad());
        }
        let executable = self.report.executables.contains(&target);
        let source_path = self.dest_path(&target);
        let mut source = fs::File::open(&source_path).map_err(io_at(&source_path))?;
        self.add_file(path, &mut source, executable)
    }

    fn add_symlink(&mut self, path: &str, target: &str) -> Result<(), UnpackError> {
        self.claim(path, Kind::Link)?;
        let links = self.links.len() as u64 + 1;
        if links > MAX_PACKAGE_SYMLINKS {
            return Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::Symlinks,
                actual: links,
                max: MAX_PACKAGE_SYMLINKS,
            });
        }
        if let Some(max) = self.opts.limits.max_files {
            let entries = self.report.files + links;
            if entries > max {
                return Err(UnpackError::LimitExceeded {
                    limit: UnpackLimitKind::Files,
                    actual: entries,
                    max,
                });
            }
        }
        if target.len() > MAX_SYMLINK_TARGET_BYTES {
            return Err(UnpackError::SymlinkEscapes {
                path: path.to_owned(),
                target: target.to_owned(),
            });
        }
        self.links
            .push((path.to_owned(), target.replace('\\', "/")));
        Ok(())
    }

    /// What a link finally points at, following the package's own links
    /// (`targets`: each link's target, by path).
    fn final_kind(
        &self,
        link: &str,
        target: &str,
        links: &PackageLinks,
        targets: &HashMap<&str, &str>,
    ) -> Option<Kind> {
        let mut current = links.resolve(link, target)?;
        for _ in 0..40 {
            if current.is_empty() {
                return Some(Kind::Dir);
            }
            match self.kinds.get(&current).copied() {
                Some(Kind::Link) => {
                    let next = targets.get(current.as_str())?;
                    current = links.resolve(&current, next)?;
                }
                other => return other,
            }
        }
        None
    }

    fn finish(mut self) -> Result<UnpackReport, UnpackError> {
        if let Some(subdir) = &self.opts.subdir {
            if !self.subdir_seen {
                return Err(UnpackError::SubdirMissing {
                    subdir: subdir.clone(),
                });
            }
        }
        // Matched the way the file system may match them: `dir/x` goes
        // through the link `Dir` on a case-insensitive volume. Indexed, so
        // checking every link costs about its target's length, not the
        // number of links.
        let links = PackageLinks::new(self.links.iter().map(|(path, _)| path.as_str()));
        let targets: HashMap<&str, &str> = self
            .links
            .iter()
            .map(|(path, target)| (path.as_str(), target.as_str()))
            .collect();
        let too_complex = || UnpackError::LimitExceeded {
            limit: UnpackLimitKind::SymlinkComplexity,
            actual: MAX_LINK_CHECK_WORK.saturating_add(1),
            max: MAX_LINK_CHECK_WORK,
        };
        for (path, target) in &self.links {
            self.check_cancel()?;
            let resolved = links.resolve(path, target);
            if links.exhausted() {
                return Err(too_complex());
            }
            if resolved.is_none() {
                return Err(UnpackError::SymlinkEscapes {
                    path: path.clone(),
                    target: target.clone(),
                });
            }
        }
        let mut created = 0u64;
        for (path, target) in &self.links {
            self.check_cancel()?;
            let is_dir = self.final_kind(path, target, &links, &targets) == Some(Kind::Dir);
            if links.exhausted() {
                return Err(too_complex());
            }
            let link = self.dest_path(path);
            create_symlink(&link, target, is_dir).map_err(|source| UnpackError::SymlinkCreate {
                path: path.clone(),
                source,
            })?;
            created += 1;
        }
        self.report.symlinks = created;
        Ok(self.report)
    }
}

#[cfg(unix)]
fn create_symlink(link: &Path, target: &str, _is_dir: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_symlink(link: &Path, target: &str, is_dir: bool) -> io::Result<()> {
    let target = target.replace('/', "\\");
    if is_dir {
        std::os::windows::fs::symlink_dir(&target, link)
    } else {
        std::os::windows::fs::symlink_file(&target, link)
    }
}

fn utf8(bytes: Vec<u8>) -> Result<String, UnpackError> {
    String::from_utf8(bytes).map_err(|_| UnpackError::NonUtf8Path)
}

/// Unpacks a tar stream (gzip-compressed when `gzip`) into `dest`.
pub fn unpack_tar<R: Read>(
    reader: R,
    gzip: bool,
    dest: &Path,
    opts: &UnpackOptions,
) -> Result<UnpackReport, UnpackError> {
    if gzip {
        unpack_tar_stream(flate2::read::GzDecoder::new(reader), dest, opts)
    } else {
        unpack_tar_stream(reader, dest, opts)
    }
}

fn unpack_tar_stream<R: Read>(
    reader: R,
    dest: &Path,
    opts: &UnpackOptions,
) -> Result<UnpackReport, UnpackError> {
    let mut extractor = Extractor::new(dest, opts)?;
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(archive_error)?;
    for entry in entries {
        extractor.check_cancel()?;
        let mut entry = entry.map_err(archive_error)?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions()
            || entry_type.is_pax_local_extensions()
            || entry_type.is_gnu_longname()
            || entry_type.is_gnu_longlink()
        {
            continue;
        }
        let raw = utf8(entry.path_bytes().into_owned())?;
        let Some(path) = extractor.map(&raw)? else {
            if !entry_type.is_dir() {
                extractor.report.skipped += 1;
            }
            continue;
        };
        let regular =
            entry_type.is_file() || entry_type.is_contiguous() || entry_type.is_gnu_sparse();
        if entry_type.is_dir() || (regular && raw.ends_with('/')) {
            extractor.add_dir(&path)?;
        } else if regular {
            let executable = entry
                .header()
                .mode()
                .map(|mode| mode & 0o111 != 0)
                .unwrap_or(false);
            extractor.add_file(&path, &mut entry, executable)?;
        } else if entry_type.is_symlink() || entry_type.is_hard_link() {
            let target = match entry.link_name_bytes() {
                Some(bytes) => utf8(bytes.into_owned())?,
                None => String::new(),
            };
            if entry_type.is_symlink() {
                extractor.add_symlink(&path, &target)?;
            } else {
                extractor.add_hard_link(&path, &target)?;
            }
        } else {
            return Err(UnpackError::SpecialFile { path });
        }
    }
    extractor.finish()
}

/// Unpacks a zip archive into `dest`.
pub fn unpack_zip<R: Read + Seek>(
    reader: R,
    dest: &Path,
    opts: &UnpackOptions,
) -> Result<UnpackReport, UnpackError> {
    let mut extractor = Extractor::new(dest, opts)?;
    let mut archive = zip::ZipArchive::new(reader).map_err(archive_error)?;
    for index in 0..archive.len() {
        extractor.check_cancel()?;
        let mut file = archive.by_index(index).map_err(archive_error)?;
        // A name that is neither UTF-8 nor CP437 is no archive we can read.
        let raw = file.name().map_err(archive_error)?.into_owned();
        let is_dir = zip_entry_is_dir(&file);
        if is_macos_zip_metadata(&raw, is_dir) {
            if !is_dir {
                extractor.report.skipped += 1;
            }
            continue;
        }
        let Some(path) = extractor.map(&raw)? else {
            if !is_dir {
                extractor.report.skipped += 1;
            }
            continue;
        };
        let mode = file.unix_mode();
        if is_dir {
            extractor.add_dir(&path)?;
            continue;
        }
        match mode.map(|mode| mode & 0o170000) {
            Some(0o120000) => {
                let mut target = Vec::new();
                // One byte past the limit, so an overlong target reaches
                // `add_symlink` too long and is refused, as from a tar.
                file.by_ref()
                    .take(MAX_SYMLINK_TARGET_BYTES as u64 + 1)
                    .read_to_end(&mut target)
                    .map_err(archive_error)?;
                let target = utf8(target)?;
                extractor.add_symlink(&path, &target)?;
            }
            None | Some(0) | Some(0o100000) => {
                let executable = mode.is_some_and(|mode| mode & 0o111 != 0);
                extractor.add_file(&path, &mut file, executable)?;
            }
            Some(0o040000) => extractor.add_dir(&path)?,
            Some(_) => return Err(UnpackError::SpecialFile { path }),
        }
    }
    extractor.finish()
}

/// Unpacks the archive file at `archive`, telling zip, tar.gz and tar apart
/// by their first bytes.
pub fn unpack_archive_file(
    archive: &Path,
    dest: &Path,
    opts: &UnpackOptions,
) -> Result<UnpackReport, UnpackError> {
    let mut file = fs::File::open(archive).map_err(io_at(archive))?;
    let mut head = [0u8; 512];
    let mut filled = 0;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io_at(archive)(error)),
        }
    }
    file.seek(io::SeekFrom::Start(0)).map_err(io_at(archive))?;
    let reader = io::BufReader::new(file);
    match ArchiveFormat::sniff(&head[..filled]) {
        Some(ArchiveFormat::Zip) => unpack_zip(reader, dest, opts),
        Some(ArchiveFormat::TarGz) => unpack_tar(reader, true, dest, opts),
        Some(ArchiveFormat::Tar) => unpack_tar(reader, false, dest, opts),
        None => Err(UnpackError::Archive {
            message: "not a zip, tar or tar.gz archive".to_owned(),
        }),
    }
}

/// The entry names of an archive file (`/`-separated, unchecked), to decide
/// [`UnpackOptions::strip_components`] (see [`common_top_dir`]) before
/// unpacking. A directory entry's name always ends with `/` (a tar may
/// write one without it; a zip may mark one only by its mode), so a
/// one-segment name without `/` is a file. A zip's top-level `__MACOSX/`
/// entries are left out, as [`unpack_zip`] skips them.
pub fn list_archive_entries(archive: &Path) -> Result<Vec<String>, UnpackError> {
    let mut file = fs::File::open(archive).map_err(io_at(archive))?;
    let mut head = [0u8; 512];
    let mut filled = 0;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io_at(archive)(error)),
        }
    }
    file.seek(io::SeekFrom::Start(0)).map_err(io_at(archive))?;
    let reader = io::BufReader::new(file);
    let mut names = Vec::new();
    match ArchiveFormat::sniff(&head[..filled]) {
        Some(ArchiveFormat::Zip) => {
            let mut zip = zip::ZipArchive::new(reader).map_err(archive_error)?;
            for index in 0..zip.len() {
                let entry = zip.by_index(index).map_err(archive_error)?;
                let is_dir = zip_entry_is_dir(&entry);
                let raw = entry.name().map_err(archive_error)?;
                if is_macos_zip_metadata(&raw, is_dir) {
                    continue;
                }
                let mut name = raw.replace('\\', "/");
                if is_dir && !name.ends_with('/') {
                    name.push('/');
                }
                names.push(name);
            }
        }
        Some(format) => {
            let gzip = format == ArchiveFormat::TarGz;
            let boxed: Box<dyn Read> = if gzip {
                Box::new(flate2::read::GzDecoder::new(reader))
            } else {
                Box::new(reader)
            };
            let mut tar = tar::Archive::new(boxed);
            for entry in tar.entries().map_err(archive_error)? {
                let entry = entry.map_err(archive_error)?;
                let entry_type = entry.header().entry_type();
                if entry_type.is_pax_global_extensions() || entry_type.is_pax_local_extensions() {
                    continue;
                }
                let mut name = utf8(entry.path_bytes().into_owned())?;
                if entry_type.is_dir() && !name.ends_with('/') {
                    name.push('/');
                }
                names.push(name);
            }
        }
        None => {
            return Err(UnpackError::Archive {
                message: "not a zip, tar or tar.gz archive".to_owned(),
            })
        }
    }
    Ok(names)
}

/// The one top-level directory every name is inside, if there is one (an
/// archive made by zipping a folder): then `strip_components = 1` makes it
/// the root.
pub fn common_top_dir<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut top: Option<String> = None;
    let mut has_content = false;
    for name in names {
        let mut segments = name.split('/').filter(|s| !s.is_empty() && *s != ".");
        let Some(first) = segments.next() else {
            continue;
        };
        if segments.next().is_some() {
            has_content = true;
        } else if !name.ends_with('/') {
            // A file at the top level: no wrapper directory.
            return None;
        }
        match &top {
            Some(seen) if seen != first => return None,
            Some(_) => {}
            None => top = Some(first.to_owned()),
        }
    }
    top.filter(|_| has_content)
}

/// Copies the directory `src` into `dest` as a snapshot (plan §10.1
/// "本机目录"), with the same rules as an archive: links must stay inside,
/// special files are refused, names must be portable. Executable bits come
/// from the source on Unix.
pub fn copy_dir_snapshot(
    src: &Path,
    dest: &Path,
    opts: &UnpackOptions,
) -> Result<UnpackReport, UnpackError> {
    let meta = fs::metadata(src).map_err(io_at(src))?;
    if !meta.is_dir() {
        return Err(UnpackError::Io {
            path: src.to_path_buf(),
            source: io::Error::new(io::ErrorKind::NotADirectory, "not a directory"),
        });
    }
    let mut extractor = Extractor::new(dest, opts)?;
    let mut pending: Vec<(PathBuf, String)> = vec![(src.to_path_buf(), String::new())];
    while let Some((dir, rel)) = pending.pop() {
        let listing = fs::read_dir(&dir).map_err(io_at(&dir))?;
        for item in listing {
            extractor.check_cancel()?;
            let item = item.map_err(io_at(&dir))?;
            let full = item.path();
            let name_os = item.file_name();
            let name = name_os.to_str().ok_or(UnpackError::NonUtf8Path)?;
            let raw = if rel.is_empty() {
                name.to_owned()
            } else {
                format!("{rel}/{name}")
            };
            let file_type = item.file_type().map_err(io_at(&full))?;
            if file_type.is_dir() {
                if let Some(path) = extractor.map(&raw)? {
                    extractor.add_dir(&path)?;
                }
                pending.push((full, raw));
                continue;
            }
            let Some(path) = extractor.map(&raw)? else {
                extractor.report.skipped += 1;
                continue;
            };
            if file_type.is_symlink() {
                let target = fs::read_link(&full).map_err(io_at(&full))?;
                let target = target.to_str().ok_or(UnpackError::NonUtf8Path)?;
                extractor.add_symlink(&path, target)?;
            } else if file_type.is_file() {
                let meta = item.metadata().map_err(io_at(&full))?;
                let mut source = fs::File::open(&full).map_err(io_at(&full))?;
                extractor.add_file(&path, &mut source, is_executable(&meta))?;
            } else {
                return Err(UnpackError::SpecialFile { path });
            }
        }
    }
    extractor.finish()
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// Makes `path` executable by its owner, group and others where they can
/// read it (Unix); a no-op on Windows. For a runtime or agent binary whose
/// archive lacked the bit: the tree hash takes executable flags from the
/// install record, so this does not change a revision's identity.
pub fn ensure_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)?.permissions().mode();
        let wanted = mode | ((mode & 0o444) >> 2);
        if wanted != mode {
            fs::set_permissions(path, fs::Permissions::from_mode(wanted))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A tar archive of `(path, entry type, content or link target, mode)`.
    fn tar_of(entries: &[(&str, tar::EntryType, &[u8], u32)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, kind, data, mode) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_mode(*mode);
            if kind.is_symlink() || kind.is_hard_link() {
                header.set_size(0);
                header
                    .set_link_name(std::str::from_utf8(data).expect("utf8"))
                    .expect("link name");
                header.set_path(path).expect("path");
                header.set_cksum();
                builder.append(&header, io::empty()).expect("append");
            } else {
                header.set_size(data.len() as u64);
                header.set_path(path).expect("path");
                header.set_cksum();
                builder.append(&header, *data).expect("append");
            }
        }
        builder.into_inner().expect("finish")
    }

    fn zip_of(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, data, mode) in entries {
            let options = zip::write::SimpleFileOptions::default().unix_permissions(*mode);
            writer.start_file(*path, options).expect("start");
            writer.write_all(data).expect("write");
        }
        writer.finish().expect("finish").into_inner()
    }

    fn files_under(root: &Path) -> Vec<String> {
        let mut out: Vec<String> =
            crate::tree_hash::walk_tree(root, crate::tree_hash::ExecutableBits::FromDisk)
                .expect("walk")
                .iter()
                .map(|entry| entry.path().to_owned())
                .collect();
        out.sort();
        out
    }

    #[test]
    fn unpack_npm_tarball_strips_package_dir() {
        let tar = tar_of(&[
            (
                "package/codeg-extension.json",
                tar::EntryType::Regular,
                b"{}",
                0o644,
            ),
            ("package/bin/tool", tar::EntryType::Regular, b"#!", 0o755),
            ("package/dist/", tar::EntryType::Directory, b"", 0o755),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let opts = UnpackOptions {
            strip_components: 1,
            ..UnpackOptions::default()
        };
        let report = unpack_tar(Cursor::new(tar), false, dest.path(), &opts).expect("unpack");
        assert_eq!(report.files, 2);
        assert_eq!(report.bytes, 4);
        assert!(report.executables.contains("bin/tool"));
        assert_eq!(
            files_under(dest.path()),
            ["bin/tool", "codeg-extension.json"]
        );
        assert!(dest.path().join("dist").is_dir());
    }

    #[test]
    fn unpack_github_tarball_keeps_a_subdirectory() {
        let tar = tar_of(&[
            (
                "acme-exts-abc123/README.md",
                tar::EntryType::Regular,
                b"top",
                0o644,
            ),
            (
                "acme-exts-abc123/board/codeg-extension.json",
                tar::EntryType::Regular,
                b"{}",
                0o644,
            ),
            (
                "acme-exts-abc123/board/panels/p.json",
                tar::EntryType::Regular,
                b"[]",
                0o644,
            ),
        ]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar).expect("gzip");
        let bytes = gz.finish().expect("gzip");
        let dest = tempfile::tempdir().expect("tempdir");
        let opts = UnpackOptions {
            strip_components: 1,
            subdir: Some("board".to_owned()),
            ..UnpackOptions::default()
        };
        let report = unpack_tar(Cursor::new(bytes), true, dest.path(), &opts).expect("unpack");
        assert_eq!(report.skipped, 1);
        assert_eq!(
            files_under(dest.path()),
            ["codeg-extension.json", "panels/p.json"]
        );

        let missing = tempfile::tempdir().expect("tempdir");
        let opts = UnpackOptions {
            strip_components: 1,
            subdir: Some("nope".to_owned()),
            ..UnpackOptions::default()
        };
        let error =
            unpack_tar(Cursor::new(tar), false, missing.path(), &opts).expect_err("missing");
        assert_eq!(error.code(), "subdirMissing");
    }

    #[test]
    fn unpack_rejects_traversal_and_absolute_paths() {
        for name in ["../evil", "a/../../evil", "/etc/passwd", "C:/x"] {
            let zip = zip_of(&[(name, b"x", 0o644)]);
            let dest = tempfile::tempdir().expect("tempdir");
            let error = unpack_zip(Cursor::new(zip), dest.path(), &UnpackOptions::default())
                .expect_err(name);
            assert_eq!(error.code(), "unsafePath", "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn unpack_symlinks_inside_are_kept_and_outside_refused() {
        let inside = tar_of(&[
            ("dist/real.js", tar::EntryType::Regular, b"x", 0o644),
            ("dist/index.js", tar::EntryType::Symlink, b"real.js", 0o777),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let report = unpack_tar(
            Cursor::new(inside),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect("unpack");
        assert_eq!(report.symlinks, 1);
        assert_eq!(
            fs::read_link(dest.path().join("dist/index.js")).expect("link"),
            Path::new("real.js")
        );

        let outside = tar_of(&[
            ("evil", tar::EntryType::Symlink, b"/etc", 0o777),
            ("evil/passwd", tar::EntryType::Regular, b"x", 0o644),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let error = unpack_tar(
            Cursor::new(outside),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect_err("conflict");
        assert_eq!(error.code(), "pathConflict");

        let escaping = tar_of(&[("up", tar::EntryType::Symlink, b"../..", 0o777)]);
        let dest = tempfile::tempdir().expect("tempdir");
        let error = unpack_tar(
            Cursor::new(escaping),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect_err("escape");
        assert_eq!(error.code(), "symlinkEscapes");
        assert!(fs::symlink_metadata(dest.path().join("up")).is_err());
    }

    #[test]
    fn unpack_refuses_a_link_reached_under_another_spelling() {
        // On a case-insensitive volume `dir/x` goes through the link `Dir`.
        let through = tar_of(&[
            ("sub/Dir", tar::EntryType::Symlink, b"../outside", 0o777),
            ("sub/l", tar::EntryType::Symlink, b"dir/x", 0o777),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let error = unpack_tar(
            Cursor::new(through),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect_err("through a link in another case");
        assert_eq!(error.code(), "symlinkEscapes");
        assert!(fs::symlink_metadata(dest.path().join("sub/Dir")).is_err());
        assert!(fs::symlink_metadata(dest.path().join("sub/l")).is_err());

        // Lexically `x`; on such a volume `dir/..` is the root's parent.
        let up = tar_of(&[
            ("Dir", tar::EntryType::Symlink, b".", 0o777),
            ("l", tar::EntryType::Symlink, b"dir/../x", 0o777),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let error = unpack_tar(
            Cursor::new(up),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect_err("up through a link in another case");
        assert_eq!(error.code(), "symlinkEscapes");
    }

    /// Creates a real link, so Unix only (Windows needs a privilege or
    /// developer mode for that); the refusals above need none.
    #[cfg(unix)]
    #[test]
    fn unpack_keeps_a_link_through_a_directory_in_another_case() {
        // A directory reached in another case is no link: kept.
        let plain = tar_of(&[
            ("sub/f", tar::EntryType::Regular, b"x", 0o644),
            ("l", tar::EntryType::Symlink, b"SUB/f", 0o777),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let report = unpack_tar(
            Cursor::new(plain),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect("unpack");
        assert_eq!(report.symlinks, 1);
    }

    #[test]
    fn unpack_counts_symlinks_against_the_limits() {
        // Against `max_files`, together with the files.
        let archive = tar_of(&[
            ("a", tar::EntryType::Regular, b"x", 0o644),
            ("l1", tar::EntryType::Symlink, b"a", 0o777),
            ("l2", tar::EntryType::Symlink, b"a", 0o777),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let options = UnpackOptions {
            limits: UnpackLimits {
                max_files: Some(2),
                ..UnpackLimits::default()
            },
            ..UnpackOptions::default()
        };
        match unpack_tar(Cursor::new(archive), false, dest.path(), &options) {
            Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::Files,
                actual: 3,
                max: 2,
            }) => {}
            other => panic!("expected the file limit, got {other:?}"),
        }

        // Against the fixed cap, with no other limit; refused before any
        // link is created.
        let names: Vec<String> = (0..=MAX_PACKAGE_SYMLINKS)
            .map(|i| format!("l{i}"))
            .collect();
        let entries: Vec<(&str, tar::EntryType, &[u8], u32)> = names
            .iter()
            .map(|name| {
                (
                    name.as_str(),
                    tar::EntryType::Symlink,
                    b"x".as_slice(),
                    0o777,
                )
            })
            .collect();
        let dest = tempfile::tempdir().expect("tempdir");
        match unpack_tar(
            Cursor::new(tar_of(&entries)),
            false,
            dest.path(),
            &UnpackOptions::default(),
        ) {
            Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::Symlinks,
                ..
            }) => {}
            other => panic!("expected the link limit, got {other:?}"),
        }
        assert!(fs::symlink_metadata(dest.path().join("l0")).is_err());

        // An overlong target is refused (added directly: a plain tar
        // header cannot carry it).
        let long = "a/".repeat(MAX_SYMLINK_TARGET_BYTES / 2) + "x";
        let dest = tempfile::tempdir().expect("tempdir");
        let options = UnpackOptions::default();
        let mut extractor = Extractor::new(dest.path(), &options).expect("extractor");
        let error = extractor
            .add_symlink("l", &long)
            .expect_err("overlong target");
        assert_eq!(error.code(), "symlinkEscapes");

        // From a zip too: the target is read one byte past the limit, not
        // cut to it (which made it pass).
        let zip_link = |target: &str| {
            let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
            writer
                .add_symlink("l", target, zip::write::SimpleFileOptions::default())
                .expect("add link");
            writer.finish().expect("finish").into_inner()
        };
        let over = "a/".repeat(MAX_SYMLINK_TARGET_BYTES / 2) + "x";
        assert_eq!(over.len(), MAX_SYMLINK_TARGET_BYTES + 1);
        let dest = tempfile::tempdir().expect("tempdir");
        let error = unpack_zip(
            Cursor::new(zip_link(&over)),
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect_err("overlong zip target");
        assert_eq!(error.code(), "symlinkEscapes");
        assert!(fs::symlink_metadata(dest.path().join("l")).is_err());
    }

    #[test]
    fn unpack_checks_many_links_and_honors_cancel_while_checking() {
        let names: Vec<String> = (0..MAX_PACKAGE_SYMLINKS)
            .map(|i| format!("d/l{i}"))
            .collect();

        // The link check stops when cancelled. The links are added directly:
        // the archive loop would already stop at the first entry.
        let dest = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let options = UnpackOptions {
            cancel: Some(cancel.clone()),
            ..UnpackOptions::default()
        };
        let mut extractor = Extractor::new(dest.path(), &options).expect("extractor");
        for name in &names {
            extractor.add_symlink(name, "sub/f").expect("add link");
        }
        cancel.cancel();
        match extractor.finish() {
            Err(UnpackError::Cancelled) => {}
            other => panic!("expected cancellation, got {other:?}"),
        }
        assert!(fs::symlink_metadata(dest.path().join("d/l0")).is_err());

        // Indexed: each lookup follows the target, whatever the number of
        // links, and still finds a link under another spelling.
        let links = PackageLinks::new(names.iter().map(String::as_str));
        for name in &names {
            assert_eq!(links.resolve(name, "sub/f"), Some("d/sub/f".to_owned()));
        }
        assert_eq!(links.resolve("x", "d/L1/../y"), None);
        assert_eq!(links.resolve("x", "D/sub/../y"), Some("D/y".to_owned()));
    }

    #[test]
    fn unpack_refuses_links_too_complex_to_check() {
        let dest = tempfile::tempdir().expect("tempdir");
        let options = UnpackOptions::default();
        let mut extractor = Extractor::new(dest.path(), &options).expect("extractor");
        for i in 0..3000 {
            extractor
                .add_symlink(&format!("p{i}/x"), ".")
                .expect("add link");
        }
        // A wildcard segment at a level with 3001 entries (`p0`…`p2999`,
        // `q`), 400 times. The link sits in `q/`, not at the root, so no
        // wildcard step reaches a link (which would refuse it as escaping)
        // before the budget runs out.
        let target = "../".to_owned() + &"\u{fc}/../".repeat(400) + "y";
        extractor.add_symlink("q/l", &target).expect("add link");
        match extractor.finish() {
            Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::SymlinkComplexity,
                ..
            }) => {}
            other => panic!("expected the complexity limit, got {other:?}"),
        }
        assert!(fs::symlink_metadata(dest.path().join("q/l")).is_err());
    }

    #[test]
    fn unpack_rejects_duplicates_case_collisions_and_specials() {
        let duplicate = tar_of(&[
            ("a.txt", tar::EntryType::Regular, b"1", 0o644),
            ("a.txt", tar::EntryType::Regular, b"2", 0o644),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            unpack_tar(
                Cursor::new(duplicate),
                false,
                dest.path(),
                &UnpackOptions::default()
            )
            .expect_err("duplicate")
            .code(),
            "duplicatePath"
        );
        let case = tar_of(&[
            ("Readme.md", tar::EntryType::Regular, b"1", 0o644),
            ("README.md", tar::EntryType::Regular, b"2", 0o644),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            unpack_tar(
                Cursor::new(case),
                false,
                dest.path(),
                &UnpackOptions::default()
            )
            .expect_err("case")
            .code(),
            "caseCollision"
        );
        let fifo = tar_of(&[("pipe", tar::EntryType::Fifo, b"", 0o644)]);
        let dest = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            unpack_tar(
                Cursor::new(fifo),
                false,
                dest.path(),
                &UnpackOptions::default()
            )
            .expect_err("fifo")
            .code(),
            "specialFile"
        );
    }

    #[test]
    fn unpack_hard_links_become_copies() {
        let tar = tar_of(&[
            ("a.txt", tar::EntryType::Regular, b"same", 0o644),
            ("b.txt", tar::EntryType::Link, b"a.txt", 0o644),
        ]);
        let dest = tempfile::tempdir().expect("tempdir");
        let report = unpack_tar(
            Cursor::new(tar),
            false,
            dest.path(),
            &UnpackOptions::default(),
        )
        .expect("unpack");
        assert_eq!(report.files, 2);
        assert_eq!(fs::read(dest.path().join("b.txt")).expect("read"), b"same");
        let dangling = tar_of(&[("b.txt", tar::EntryType::Link, b"missing.txt", 0o644)]);
        let dest = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            unpack_tar(
                Cursor::new(dangling),
                false,
                dest.path(),
                &UnpackOptions::default()
            )
            .expect_err("dangling")
            .code(),
            "hardLinkTarget"
        );
    }

    #[test]
    fn unpack_counts_against_limits_and_honors_cancel() {
        let zip = zip_of(&[("a.bin", &[0u8; 100], 0o644), ("b.bin", &[0u8; 100], 0o644)]);
        let limited = |limits: UnpackLimits| {
            let dest = tempfile::tempdir().expect("tempdir");
            unpack_zip(
                Cursor::new(zip.clone()),
                dest.path(),
                &UnpackOptions {
                    limits,
                    ..UnpackOptions::default()
                },
            )
        };
        assert!(matches!(
            limited(UnpackLimits {
                max_total_bytes: Some(150),
                ..UnpackLimits::default()
            }),
            Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::TotalBytes,
                ..
            })
        ));
        assert!(matches!(
            limited(UnpackLimits {
                max_files: Some(1),
                ..UnpackLimits::default()
            }),
            Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::Files,
                ..
            })
        ));
        assert!(matches!(
            limited(UnpackLimits {
                max_file_bytes: Some(99),
                ..UnpackLimits::default()
            }),
            Err(UnpackError::LimitExceeded {
                limit: UnpackLimitKind::FileBytes,
                ..
            })
        ));
        assert!(limited(UnpackLimits::default()).is_ok());

        let cancel = CancellationToken::new();
        cancel.cancel();
        let dest = tempfile::tempdir().expect("tempdir");
        let error = unpack_zip(
            Cursor::new(zip),
            dest.path(),
            &UnpackOptions {
                cancel: Some(cancel),
                ..UnpackOptions::default()
            },
        )
        .expect_err("cancelled");
        assert_eq!(error.code(), "cancelled");
    }

    #[test]
    fn unpack_refuses_a_non_empty_destination() {
        let dest = tempfile::tempdir().expect("tempdir");
        fs::write(dest.path().join("x"), b"x").expect("write");
        let zip = zip_of(&[("a", b"a", 0o644)]);
        assert_eq!(
            unpack_zip(Cursor::new(zip), dest.path(), &UnpackOptions::default())
                .expect_err("not empty")
                .code(),
            "destinationNotEmpty"
        );
    }

    #[test]
    fn unpack_archive_file_sniffs_the_format_and_lists_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("download");
        fs::write(
            &path,
            zip_of(&[
                ("ext/codeg-extension.json", b"{}", 0o644),
                ("ext/a", b"a", 0o644),
            ]),
        )
        .expect("write");
        let names = list_archive_entries(&path).expect("list");
        assert_eq!(
            common_top_dir(names.iter().map(String::as_str)).as_deref(),
            Some("ext")
        );
        let dest = dir.path().join("staging");
        let report = unpack_archive_file(
            &path,
            &dest,
            &UnpackOptions {
                strip_components: 1,
                ..UnpackOptions::default()
            },
        )
        .expect("unpack");
        assert_eq!(report.files, 2);
        assert!(dest.join("codeg-extension.json").is_file());
        assert_eq!(common_top_dir(["a.txt", "dir/b"]), None);
        assert_eq!(common_top_dir(["x/", "x/y"]).as_deref(), Some("x"));
        assert_eq!(
            ArchiveFormat::from_name("pkg-1.0.0.TGZ"),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(ArchiveFormat::sniff(b"nope"), None);
    }

    #[test]
    fn unpack_copy_dir_snapshot_is_independent_of_the_source() {
        let src = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(src.path().join("dist")).expect("mkdir");
        fs::write(src.path().join("codeg-extension.json"), b"{}").expect("write");
        fs::write(src.path().join("dist/index.js"), b"1").expect("write");
        let dest = tempfile::tempdir().expect("tempdir");
        let staging = dest.path().join("pkg");
        let report =
            copy_dir_snapshot(src.path(), &staging, &UnpackOptions::default()).expect("copy");
        assert_eq!(report.files, 2);
        fs::write(src.path().join("dist/index.js"), b"2").expect("change source");
        assert_eq!(fs::read(staging.join("dist/index.js")).expect("read"), b"1");
    }

    #[cfg(unix)]
    #[test]
    fn unpack_copy_dir_snapshot_refuses_links_out_of_the_folder() {
        let src = tempfile::tempdir().expect("tempdir");
        fs::write(src.path().join("codeg-extension.json"), b"{}").expect("write");
        std::os::unix::fs::symlink("/etc/hosts", src.path().join("hosts")).expect("symlink");
        let dest = tempfile::tempdir().expect("tempdir");
        let error = copy_dir_snapshot(
            src.path(),
            &dest.path().join("pkg"),
            &UnpackOptions::default(),
        )
        .expect_err("escaping link");
        assert_eq!(error.code(), "symlinkEscapes");
    }

    #[cfg(unix)]
    #[test]
    fn unpack_ensure_executable_adds_execute_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tool");
        fs::write(&path, b"#!").expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        ensure_executable(&path).expect("chmod");
        assert_eq!(
            fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o755
        );
    }
}
