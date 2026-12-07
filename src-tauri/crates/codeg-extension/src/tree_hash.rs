//! `contentSha256`: the tree hash of an extension package (plan §3.3).
//!
//! Every package gets one, whatever its source. It names the revision
//! directory (`installs/<ext_id>/<contentSha256>/`), is what preview and
//! confirm compare, what activation and restore re-check, and, for a code
//! extension, part of the consent fingerprint ([`crate::grants`]). Every file
//! counts: the extension process can read any of them, so nothing is exempt.
//!
//! The algorithm is SRN's existing `treeHash` (`official-website`
//! `api/harness/files.ts`), which the Harness approval table is already bound
//! to (`plan/deltas.md` D23), extended with one line kind for symbolic links.
//! SRN never stores links, so for every package SRN serves the two agree.
//! `schema/tree-hash-vectors.json` holds test vectors computed by the
//! independent reference implementation `schema/tools/tree_hash.py`; this
//! module's tests check every vector.
//!
//! # Specification: `codeg-tree-v1`
//!
//! **Input**: the package's entries, below its root (the directory that
//! directly contains `codeg-extension.json`). Read from a directory, the
//! contents are walked recursively without following symbolic links (the root
//! itself may be reached through one). Each item is one of:
//!
//! - a *regular file*: an entry `(path, bytes, executable)`;
//! - a *symbolic link*: an entry `(path, target)`, where `target` is the link's
//!   text exactly as stored, except that on Windows each `\` is read as `/`.
//!   The link is never followed;
//! - a *directory*: no entry of its own; its contents are walked. An empty
//!   directory therefore contributes nothing;
//! - anything else (FIFO, socket, device): the package is invalid.
//!
//! **Executable**: a file is executable when any of the execute bits (`0o111`)
//! of its mode is set: the mode stored in the archive it came from, or on Unix
//! the file's mode on disk. Windows has no execute bits, so a tree read from a
//! Windows disk takes the flags from a list kept when the archive was unpacked
//! ([`ExecutableBits::Listed`]); the install record keeps that list, and
//! re-checks use it on every platform. Nothing else is recorded: no other
//! permission, no owner, time or extended attribute.
//!
//! **Paths**: relative to the root, segments joined with `/`, no leading or
//! trailing `/`, no `.`, `..` or empty segment. Names are taken exactly as
//! stored: no Unicode normalization, no case folding (SRN normalizes names to
//! NFC when it imports a package, so its archives already carry NFC names).
//! Every path must be a *portable* path ([`check_package_path`]): at most 1024
//! bytes, each segment at most 255 bytes, none of `\ : * ? " < > |` or a
//! control character (U+0000–U+001F, U+007F–U+009F), no segment ending in `.`
//! or a space, and no segment whose part before the first `.` is a Windows
//! device name (`CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`, any
//! letter case). A name that is not valid UTF-8 makes the package invalid.
//!
//! **Consistency** (any violation makes the package invalid; none of these
//! can occur in a package SRN serves):
//!
//! - no two entries have the same path;
//! - no entry's path, and no directory on the way to it, equals another's when
//!   both are lowercased (Unicode default lowercase mapping, as Rust's
//!   `str::to_lowercase` and Python's `str.lower`): such a package cannot be
//!   unpacked on a case-insensitive file system;
//! - no entry lies below a file or a symbolic link;
//! - every symbolic link stays inside the package: its target is relative
//!   (does not start with `/` and contains no `\`, `:` or NUL) and not empty;
//!   resolving it lexically from the link's directory (`.` and empty segments
//!   are skipped, `..` goes up one directory) never goes above the root; every
//!   other segment of the target is a portable segment (the rules above for
//!   one segment); no segment of the target other than the last may be a
//!   symbolic link of the package (see below); and the resolved path, unless
//!   it is the root itself, is a portable path. The target need not exist.
//!
//! **May be a link**: a file system that ignores letter case or Unicode
//! normalization follows a link under a spelling other than the one stored
//! (`dir/x` goes through the link `Dir`), and Windows also answers to a
//! short name (`LONGNA~1`). So the path a target has reached after a segment
//! counts as a link when it has as many segments as one of the package's
//! links and each pair of segments is equal ignoring ASCII letter case, or
//! either segment contains a character outside ASCII or a `~`
//! ([`paths_may_alias`]). The rule errs toward refusing: it needs no Unicode
//! tables, and it is the same on every platform, so the hash never depends on
//! where it is computed.
//!
//! **Digest**: sort the entries by path in UTF-16 code unit order (what
//! JavaScript's `<` on strings does; it equals byte order for paths without
//! characters above U+FFFF). One sort over whole paths: `a-b/x` comes before
//! `a/b`, because `-` is U+002D and `/` is U+002F. Make one line per entry:
//!
//! ```text
//! regular file:   <"x" if executable, else "-"> SP <hex SHA-256 of the bytes> SP <path>
//! symbolic link:  "l" SP <hex SHA-256 of the UTF-8 target> SP <path>
//! ```
//!
//! where SP is one space and hex is lowercase. Join the lines with `\n`
//! (none after the last). `contentSha256` is the lowercase hex SHA-256 of the
//! UTF-8 bytes of the result. A package with no entries hashes the empty
//! string.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::ids::ContentSha256;

/// The name of the algorithm this module implements.
pub const TREE_HASH_ALGORITHM: &str = "codeg-tree-v1";

/// Longest portable package path, in bytes.
pub const MAX_PACKAGE_PATH_BYTES: usize = 1024;

/// Longest segment of a portable package path, in bytes.
pub const MAX_PATH_SEGMENT_BYTES: usize = 255;

/// Device names Windows reserves in every directory, uppercase.
const WINDOWS_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
    "COM8", "COM9", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

// ---------------------------------------------------------------------------
// Portable paths
// ---------------------------------------------------------------------------

/// Why a string is not a portable package path ([`check_package_path`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PackagePathError {
    /// The path is empty.
    #[error("the path is empty")]
    Empty,
    /// The path is longer than [`MAX_PACKAGE_PATH_BYTES`].
    #[error("the path is longer than 1024 bytes")]
    TooLong,
    /// The path starts with `/`.
    #[error("the path is absolute")]
    Absolute,
    /// The path contains `\`. Package paths separate segments with `/` only.
    #[error("the path contains a backslash")]
    Backslash,
    /// Two separators in a row, or a trailing separator.
    #[error("the path has an empty segment")]
    EmptySegment,
    /// A `.` or `..` segment.
    #[error("the path has a `.` or `..` segment")]
    DotSegment,
    /// A segment is longer than [`MAX_PATH_SEGMENT_BYTES`].
    #[error("a path segment is longer than 255 bytes")]
    SegmentTooLong,
    /// One of `: * ? " < > |` or a control character.
    #[error("the path contains a character some platforms do not allow in file names")]
    ForbiddenCharacter,
    /// A segment ends with `.` or a space, which Windows drops.
    #[error("a path segment ends with a dot or a space")]
    TrailingDotOrSpace,
    /// A segment is a Windows device name (`CON`, `nul.txt`, `COM1`, …).
    #[error("a path segment is a reserved device name on Windows")]
    ReservedName,
}

impl PackagePathError {
    /// A stable camelCase code, for test vectors and structured errors.
    pub const fn code(self) -> &'static str {
        match self {
            PackagePathError::Empty => "empty",
            PackagePathError::TooLong => "tooLong",
            PackagePathError::Absolute => "absolute",
            PackagePathError::Backslash => "backslash",
            PackagePathError::EmptySegment => "emptySegment",
            PackagePathError::DotSegment => "dotSegment",
            PackagePathError::SegmentTooLong => "segmentTooLong",
            PackagePathError::ForbiddenCharacter => "forbiddenCharacter",
            PackagePathError::TrailingDotOrSpace => "trailingDotOrSpace",
            PackagePathError::ReservedName => "reservedName",
        }
    }
}

/// Checks that `path` is a portable package path: relative, `/`-separated,
/// without `.`, `..` or empty segments, and usable as a file name on macOS,
/// Linux and Windows alike (see the module documentation for the exact
/// rules). Unpacking, the tree hash and the manifest's file references all use
/// this one rule.
pub fn check_package_path(path: &str) -> Result<(), PackagePathError> {
    if path.is_empty() {
        return Err(PackagePathError::Empty);
    }
    if path.len() > MAX_PACKAGE_PATH_BYTES {
        return Err(PackagePathError::TooLong);
    }
    if path.starts_with('/') {
        return Err(PackagePathError::Absolute);
    }
    if path.contains('\\') {
        return Err(PackagePathError::Backslash);
    }
    for segment in path.split('/') {
        check_segment(segment)?;
    }
    Ok(())
}

/// Whether `path` passes [`check_package_path`].
pub fn is_package_path(path: &str) -> bool {
    check_package_path(path).is_ok()
}

fn check_segment(segment: &str) -> Result<(), PackagePathError> {
    if segment.is_empty() {
        return Err(PackagePathError::EmptySegment);
    }
    if segment == "." || segment == ".." {
        return Err(PackagePathError::DotSegment);
    }
    if segment.len() > MAX_PATH_SEGMENT_BYTES {
        return Err(PackagePathError::SegmentTooLong);
    }
    if segment
        .chars()
        .any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err(PackagePathError::ForbiddenCharacter);
    }
    if segment.ends_with('.') || segment.ends_with(' ') {
        return Err(PackagePathError::TrailingDotOrSpace);
    }
    let stem = segment.split('.').next().unwrap_or(segment);
    if WINDOWS_DEVICE_NAMES
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return Err(PackagePathError::ReservedName);
    }
    Ok(())
}

/// Compares two paths in UTF-16 code unit order, the specification's sort.
pub fn cmp_paths(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

// ---------------------------------------------------------------------------
// Entries and errors
// ---------------------------------------------------------------------------

/// One hashed item of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeEntry {
    /// A regular file.
    File {
        /// Portable path relative to the package root.
        path: String,
        /// SHA-256 of the file's bytes.
        sha256: [u8; 32],
        /// Length in bytes. Not hashed; reported for size limits.
        size: u64,
        /// Whether any execute bit is set.
        executable: bool,
    },
    /// A symbolic link, not followed.
    Symlink {
        /// Portable path relative to the package root.
        path: String,
        /// The link's text, with `/` as the separator.
        target: String,
    },
}

impl TreeEntry {
    /// A non-executable file entry for `content` at `path`.
    pub fn file(path: impl Into<String>, content: &[u8]) -> Self {
        TreeEntry::File {
            path: path.into(),
            sha256: Sha256::digest(content).into(),
            size: content.len() as u64,
            executable: false,
        }
    }

    /// An executable file entry for `content` at `path`.
    pub fn executable_file(path: impl Into<String>, content: &[u8]) -> Self {
        TreeEntry::File {
            path: path.into(),
            sha256: Sha256::digest(content).into(),
            size: content.len() as u64,
            executable: true,
        }
    }

    /// A symbolic link entry.
    pub fn symlink(path: impl Into<String>, target: impl Into<String>) -> Self {
        TreeEntry::Symlink {
            path: path.into(),
            target: target.into(),
        }
    }

    /// The entry's path relative to the package root.
    pub fn path(&self) -> &str {
        match self {
            TreeEntry::File { path, .. } | TreeEntry::Symlink { path, .. } => path,
        }
    }

    /// The entry's line in the hashed text (see the specification).
    pub fn line(&self) -> String {
        match self {
            TreeEntry::File {
                path,
                sha256,
                executable,
                ..
            } => format!(
                "{} {} {}",
                if *executable { "x" } else { "-" },
                hex_lower(sha256),
                path
            ),
            TreeEntry::Symlink { path, target } => {
                format!("l {} {}", sha256_hex(target.as_bytes()), path)
            }
        }
    }
}

/// Where a walk of a directory takes the files' executable flags from.
#[derive(Debug, Clone, Copy)]
pub enum ExecutableBits<'a> {
    /// The file system: the execute bits of each file's mode on Unix. Windows
    /// has none, so there every file reads as not executable.
    FromDisk,
    /// Exactly the listed paths are executable, whatever the disk says: the
    /// list an archive's modes gave when it was unpacked, as the install
    /// record keeps it.
    Listed(&'a BTreeSet<String>),
}

/// Why a tree could not be hashed. Every variant except [`TreeHashError::Io`]
/// and [`TreeHashError::NotADirectory`] means the package itself is invalid.
#[derive(Debug, thiserror::Error)]
pub enum TreeHashError {
    /// Reading the file system failed.
    #[error("cannot read {path}: {source}")]
    Io {
        /// What was being read.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
    /// The root is not a directory.
    #[error("{path} is not a directory")]
    NotADirectory {
        /// The root that was given.
        path: PathBuf,
    },
    /// A path breaks the portable path rule.
    #[error("{path:?} is not a portable package path: {reason}")]
    NonPortablePath {
        /// The offending path, relative to the root.
        path: String,
        /// Which rule it breaks.
        reason: PackagePathError,
    },
    /// A name, or a link's target, is not valid UTF-8.
    #[error("{path} has a name or link target that is not valid UTF-8")]
    NonUtf8Name {
        /// Where it is on disk.
        path: PathBuf,
    },
    /// Two entries have the same path.
    #[error("{path:?} appears twice")]
    DuplicatePath {
        /// The repeated path.
        path: String,
    },
    /// Two paths differ only in letter case.
    #[error("{first:?} and {second:?} differ only in letter case")]
    CaseCollision {
        /// The spelling seen first.
        first: String,
        /// The spelling seen second.
        second: String,
    },
    /// A path is used both as a file (or link) and as a directory.
    #[error("{path:?} is both a file and a directory")]
    PathConflict {
        /// The contested path.
        path: String,
    },
    /// A symbolic link points outside the package, absolutely, or through
    /// another link.
    #[error("symbolic link {path:?} points outside the package ({target:?})")]
    SymlinkEscapes {
        /// The link's path.
        path: String,
        /// Its target.
        target: String,
    },
    /// Something other than a file, a directory or a symbolic link.
    #[error("{path:?} is not a regular file, directory or symbolic link")]
    SpecialFile {
        /// Its path relative to the root.
        path: String,
    },
    /// Checking the symbolic links against each other took more than
    /// [`MAX_LINK_CHECK_WORK`] steps: the package's links are too complex.
    /// Not part of the specification (no vector has it): an implementation
    /// limit that only refuses more.
    #[error("the package's symbolic links are too complex to check")]
    SymlinksTooComplex,
}

impl TreeHashError {
    /// A stable camelCase code, as used in `schema/tree-hash-vectors.json`.
    pub fn code(&self) -> &'static str {
        match self {
            TreeHashError::Io { .. } => "io",
            TreeHashError::NotADirectory { .. } => "notADirectory",
            TreeHashError::NonPortablePath { .. } => "nonPortablePath",
            TreeHashError::NonUtf8Name { .. } => "nonUtf8Name",
            TreeHashError::DuplicatePath { .. } => "duplicatePath",
            TreeHashError::CaseCollision { .. } => "caseCollision",
            TreeHashError::PathConflict { .. } => "pathConflict",
            TreeHashError::SymlinkEscapes { .. } => "symlinkEscapes",
            TreeHashError::SpecialFile { .. } => "specialFile",
            TreeHashError::SymlinksTooComplex => "symlinksTooComplex",
        }
    }

    /// Whether the package itself is at fault (as opposed to reading it).
    pub fn is_invalid_package(&self) -> bool {
        !matches!(
            self,
            TreeHashError::Io { .. } | TreeHashError::NotADirectory { .. }
        )
    }
}

/// A hashed tree with its entries and totals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDigest {
    /// The tree hash.
    pub content_sha256: ContentSha256,
    /// Every entry, in the specification's order.
    pub entries: Vec<TreeEntry>,
    /// How many regular files.
    pub files: u64,
    /// Their total size in bytes.
    pub bytes: u64,
    /// How many symbolic links.
    pub symlinks: u64,
}

impl TreeDigest {
    /// The size of the regular file at `path`, if the tree has one there.
    pub fn file_size(&self, path: &str) -> Option<u64> {
        self.entries.iter().find_map(|entry| match entry {
            TreeEntry::File { path: p, size, .. } if p == path => Some(*size),
            _ => None,
        })
    }

    /// The paths of the executable files, as an install record keeps them.
    pub fn executables(&self) -> BTreeSet<String> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                TreeEntry::File {
                    path,
                    executable: true,
                    ..
                } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

/// Hashes a list of entries (in any order): checks them against the rules of
/// the specification, sorts them and digests them. This is the whole
/// algorithm minus the file system walk, so a caller can hash an archive's
/// listing without unpacking it.
pub fn hash_entries(entries: Vec<TreeEntry>) -> Result<ContentSha256, TreeHashError> {
    digest_entries(entries).map(|digest| digest.content_sha256)
}

/// [`hash_entries`], keeping the sorted entries and the totals.
pub fn digest_entries(mut entries: Vec<TreeEntry>) -> Result<TreeDigest, TreeHashError> {
    check_entries(&entries)?;
    entries.sort_by(|a, b| cmp_paths(a.path(), b.path()));

    let mut hasher = Sha256::new();
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut symlinks = 0u64;
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            hasher.update(b"\n");
        }
        hasher.update(entry.line().as_bytes());
        match entry {
            TreeEntry::File { size, .. } => {
                files += 1;
                bytes = bytes.saturating_add(*size);
            }
            TreeEntry::Symlink { .. } => symlinks += 1,
        }
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(TreeDigest {
        content_sha256: ContentSha256::from_bytes(digest),
        entries,
        files,
        bytes,
        symlinks,
    })
}

/// The tree hash of the directory `root`, with executable flags from the
/// disk. Blocking file I/O; call it from `spawn_blocking` in async code.
pub fn hash_tree(root: &Path) -> Result<ContentSha256, TreeHashError> {
    digest_tree(root, ExecutableBits::FromDisk).map(|digest| digest.content_sha256)
}

/// The tree hash of `root` with its entries and totals (for size limits and
/// file checks without a second walk). Blocking file I/O.
pub fn digest_tree(
    root: &Path,
    executables: ExecutableBits<'_>,
) -> Result<TreeDigest, TreeHashError> {
    digest_entries(walk_tree(root, executables)?)
}

/// Reads every entry below `root` without following symbolic links and
/// without checking the consistency rules (see [`check_entries`]). Unsorted.
/// Blocking file I/O.
pub fn walk_tree(
    root: &Path,
    executables: ExecutableBits<'_>,
) -> Result<Vec<TreeEntry>, TreeHashError> {
    let meta = fs::metadata(root).map_err(io_at(root))?;
    if !meta.is_dir() {
        return Err(TreeHashError::NotADirectory {
            path: root.to_path_buf(),
        });
    }
    let mut out = Vec::new();
    let mut pending: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = pending.pop() {
        let listing = fs::read_dir(&dir).map_err(io_at(&dir))?;
        for item in listing {
            let item = item.map_err(io_at(&dir))?;
            let full = item.path();
            let name_os = item.file_name();
            let Some(name) = name_os.to_str() else {
                return Err(TreeHashError::NonUtf8Name { path: full });
            };
            let rel_path = if rel.is_empty() {
                name.to_owned()
            } else {
                format!("{rel}/{name}")
            };
            let file_type = item.file_type().map_err(io_at(&full))?;
            if file_type.is_symlink() {
                let target = fs::read_link(&full).map_err(io_at(&full))?;
                let Some(target) = target.to_str() else {
                    return Err(TreeHashError::NonUtf8Name { path: full });
                };
                out.push(TreeEntry::Symlink {
                    path: rel_path,
                    target: link_text_from_os(target),
                });
            } else if file_type.is_dir() {
                pending.push((full, rel_path));
            } else if file_type.is_file() {
                let (sha256, size) = file_sha256(&full).map_err(io_at(&full))?;
                let executable = match executables {
                    ExecutableBits::Listed(list) => list.contains(&rel_path),
                    ExecutableBits::FromDisk => {
                        let meta = item.metadata().map_err(io_at(&full))?;
                        mode_is_executable(&meta)
                    }
                };
                out.push(TreeEntry::File {
                    path: rel_path,
                    sha256,
                    size,
                    executable,
                });
            } else {
                return Err(TreeHashError::SpecialFile { path: rel_path });
            }
        }
    }
    Ok(out)
}

#[cfg(unix)]
fn mode_is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn mode_is_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// A link target as read from the OS, in the hashed form: on Windows `\`
/// separators become `/`; elsewhere the text is kept as is.
fn link_text_from_os(target: &str) -> String {
    if cfg!(windows) {
        target.replace('\\', "/")
    } else {
        target.to_owned()
    }
}

/// Checks a list of entries against the specification's consistency rules:
/// portable paths, no duplicates or case collisions, nothing below a file or
/// a link, every link inside the package.
pub fn check_entries(entries: &[TreeEntry]) -> Result<(), TreeHashError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Dir,
        File,
        Link,
    }

    fn note_spelling(
        spellings: &mut BTreeMap<String, String>,
        path: &str,
    ) -> Result<(), TreeHashError> {
        let folded = path.to_lowercase();
        match spellings.get(&folded) {
            Some(seen) if seen != path => Err(TreeHashError::CaseCollision {
                first: seen.clone(),
                second: path.to_owned(),
            }),
            Some(_) => Ok(()),
            None => {
                spellings.insert(folded, path.to_owned());
                Ok(())
            }
        }
    }

    let mut kinds: BTreeMap<String, Kind> = BTreeMap::new();
    let mut spellings: BTreeMap<String, String> = BTreeMap::new();

    for entry in entries {
        let path = entry.path();
        check_package_path(path).map_err(|reason| TreeHashError::NonPortablePath {
            path: path.to_owned(),
            reason,
        })?;
        // Every directory on the way.
        let segments: Vec<&str> = path.split('/').collect();
        let mut prefix = String::new();
        for segment in &segments[..segments.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            match kinds.get(&prefix) {
                Some(Kind::File) | Some(Kind::Link) => {
                    return Err(TreeHashError::PathConflict {
                        path: prefix.clone(),
                    })
                }
                Some(Kind::Dir) => {}
                None => {
                    kinds.insert(prefix.clone(), Kind::Dir);
                }
            }
            note_spelling(&mut spellings, &prefix)?;
        }
        let kind = match entry {
            TreeEntry::File { .. } => Kind::File,
            TreeEntry::Symlink { .. } => Kind::Link,
        };
        match kinds.get(path) {
            Some(Kind::Dir) => {
                return Err(TreeHashError::PathConflict {
                    path: path.to_owned(),
                })
            }
            Some(_) => {
                return Err(TreeHashError::DuplicatePath {
                    path: path.to_owned(),
                })
            }
            None => {
                kinds.insert(path.to_owned(), kind);
            }
        }
        note_spelling(&mut spellings, path)?;
    }

    let links = PackageLinks::new(
        kinds
            .iter()
            .filter(|(_, kind)| **kind == Kind::Link)
            .map(|(path, _)| path.as_str()),
    );
    for entry in entries {
        if let TreeEntry::Symlink { path, target } = entry {
            let resolved = links.resolve(path, target);
            if links.exhausted() {
                return Err(TreeHashError::SymlinksTooComplex);
            }
            if resolved.is_none() {
                return Err(TreeHashError::SymlinkEscapes {
                    path: path.clone(),
                    target: target.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Whether two package paths may name the same item on some file system
/// (the specification's "may be a link" rule): the same number of segments,
/// and each pair of segments equal ignoring ASCII letter case, or either one
/// containing a character outside ASCII or a `~`. A superset of what any
/// case-insensitive, normalization-insensitive or short-name-aware file
/// system treats as the same name.
pub fn paths_may_alias(a: &str, b: &str) -> bool {
    let mut left = a.split('/');
    let mut right = b.split('/');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if segments_may_alias(x, y) => {}
            _ => return false,
        }
    }
}

fn segments_may_alias(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || !a.is_ascii()
        || !b.is_ascii()
        || a.contains('~')
        || b.contains('~')
}

/// The most trie nodes one [`PackageLinks`] visits over all its lookups.
/// Past it every lookup answers "may be a link", so the package is refused
/// ([`PackageLinks::exhausted`]). With plain names a lookup visits about one
/// node per segment, so real packages stay far below it.
pub const MAX_LINK_CHECK_WORK: u64 = 1_000_000;

/// A package's symbolic links, indexed for the specification's "may be a
/// link" rule ([`paths_may_alias`]): a trie by segment, where a plain segment
/// (ASCII without `~`) is keyed ASCII-lowercased and every other segment
/// shares one wildcard child. A plain query segment follows at most two
/// children per node; segments outside ASCII (on either side) widen a lookup.
/// What all lookups of one value may visit together is capped at
/// [`MAX_LINK_CHECK_WORK`]; past it the answer is "may be a link" (stricter,
/// never looser).
///
/// The tree hash and unpacking both check links through it
/// ([`PackageLinks::resolve`]).
#[derive(Debug, Clone)]
pub struct PackageLinks {
    /// `nodes[0]` is the root.
    nodes: Vec<LinkNode>,
    /// Nodes visited so far, over every lookup.
    work: Cell<u64>,
}

#[derive(Debug, Clone, Default)]
struct LinkNode {
    /// Children by plain segment, ASCII-lowercased.
    plain: HashMap<String, usize>,
    /// The child for the segments that are not plain: each may name the
    /// same item as any other segment.
    wild: Option<usize>,
    /// A link's path ends here.
    link: bool,
}

/// What a lookup knows about a prefix: the trie nodes it may have reached,
/// or `None` once the work budget ran out (then it may be anything).
type Frontier = Option<Vec<usize>>;

/// A segment's trie key: ASCII-lowercased when it is plain (ASCII, no `~`),
/// `None` when it may alias any segment.
fn plain_key(segment: &str) -> Option<String> {
    (segment.is_ascii() && !segment.contains('~')).then(|| segment.to_ascii_lowercase())
}

impl Default for PackageLinks {
    fn default() -> Self {
        Self {
            nodes: vec![LinkNode::default()],
            work: Cell::new(0),
        }
    }
}

impl PackageLinks {
    /// The links at `paths` (package paths).
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut links = Self::default();
        for path in paths {
            links.insert(path);
        }
        links
    }

    fn insert(&mut self, path: &str) {
        let mut node = 0;
        for segment in path.split('/') {
            let fresh = self.nodes.len();
            let child = match plain_key(segment) {
                Some(key) => *self.nodes[node].plain.entry(key).or_insert(fresh),
                None => *self.nodes[node].wild.get_or_insert(fresh),
            };
            if child == fresh {
                self.nodes.push(LinkNode::default());
            }
            node = child;
        }
        self.nodes[node].link = true;
    }

    /// Whether the work budget ran out: some lookup then answered "may be a
    /// link" without looking, and the package must be refused as too
    /// complex rather than as escaping.
    pub fn exhausted(&self) -> bool {
        self.work.get() > MAX_LINK_CHECK_WORK
    }

    /// Charges `nodes` visits; `false` once the budget is spent.
    fn charge(&self, nodes: usize) -> bool {
        let work = self.work.get().saturating_add(nodes as u64);
        self.work.set(work);
        work <= MAX_LINK_CHECK_WORK
    }

    /// The nodes one more `segment` may reach from `frontier` (distinct: the
    /// trie gives each node one parent).
    fn step(&self, frontier: &Frontier, segment: &str) -> Frontier {
        let frontier = frontier.as_ref()?;
        let key = plain_key(segment);
        let mut out = Vec::new();
        for &id in frontier {
            let node = &self.nodes[id];
            let reached = match &key {
                Some(_) => 2,
                None => node.plain.len() + 1,
            };
            if !self.charge(reached) {
                return None;
            }
            match &key {
                Some(key) => out.extend(node.plain.get(key).copied()),
                None => out.extend(node.plain.values().copied()),
            }
            out.extend(node.wild);
        }
        Some(out)
    }

    fn reaches_link(&self, frontier: &Frontier) -> bool {
        match frontier {
            Some(nodes) => nodes.iter().any(|&id| self.nodes[id].link),
            None => true,
        }
    }

    /// Whether `path` may name one of the links ([`paths_may_alias`]).
    /// `true` without looking once the budget is spent.
    pub fn may_be_link(&self, path: &str) -> bool {
        let mut frontier: Frontier = Some(vec![0]);
        for segment in path.split('/') {
            frontier = self.step(&frontier, segment);
            if matches!(&frontier, Some(nodes) if nodes.is_empty()) {
                return false;
            }
        }
        self.reaches_link(&frontier)
    }

    /// [`resolve_link_target`] with these links as `is_link`
    /// ([`PackageLinks::may_be_link`]), walking the trie along with the
    /// target instead of looking each prefix up again, and only as far as a
    /// named segment of the target before its last needs it (a target `.`
    /// or `real.js` looks nothing up). `None` also when the budget ran out
    /// ([`PackageLinks::exhausted`]).
    pub fn resolve(&self, link_path: &str, target: &str) -> Option<String> {
        resolve_with(
            link_path,
            target,
            Some(vec![0]),
            |frontier: &Frontier, name| self.step(frontier, name),
            |frontier| self.reaches_link(frontier),
        )
    }
}

/// Resolves a symbolic link's `target` lexically from the directory of the
/// link at `link_path` (both relative to the package root), following the
/// specification's rule. `is_link(path)` says whether a package path is itself
/// a symbolic link; the target may not pass through one before its last
/// segment. When checking a package use [`PackageLinks::resolve`] instead,
/// so a differently spelled path to a link counts too.
///
/// Returns the resolved path relative to the root (`""` for the root itself),
/// or `None` when the link is absolute, leaves the package, has a segment
/// that is not portable, passes through another link or resolves to a path
/// that is not portable.
pub fn resolve_link_target(
    link_path: &str,
    target: &str,
    is_link: impl Fn(&str) -> bool,
) -> Option<String> {
    resolve_with(
        link_path,
        target,
        String::new(),
        |prefix: &String, name| {
            if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            }
        },
        |prefix: &String| is_link(prefix.as_str()),
    )
}

/// The resolution shared by [`resolve_link_target`] and
/// [`PackageLinks::resolve`]. `S` is what is known about a prefix of the
/// path: `root` for the root, `step(parent, name)` for a name below a
/// parent; `is_link(state)` says whether that prefix is (or may be) a link.
/// States are computed only when a named segment before the target's last
/// is checked, and then only down from the deepest one already known; a
/// `..` drops the last name and its state.
fn resolve_with<S>(
    link_path: &str,
    target: &str,
    root: S,
    step: impl Fn(&S, &str) -> S,
    is_link: impl Fn(&S) -> bool,
) -> Option<String> {
    if target.is_empty()
        || target.starts_with('/')
        || target.contains('\\')
        || target.contains(':')
        || target.contains('\0')
    {
        return None;
    }
    // Each name on the way, with the state of the prefix it ends once
    // computed. States are known for a bottom run of the stack only.
    let mut stack: Vec<(&str, Option<S>)> = link_path.split('/').map(|name| (name, None)).collect();
    stack.pop();
    let parts: Vec<&str> = target.split('/').collect();
    let last = parts.len().saturating_sub(1);
    for (index, part) in parts.iter().enumerate() {
        match *part {
            "" | "." => continue,
            ".." => {
                stack.pop()?;
            }
            name => {
                // A segment `..` later removes must still be portable: a
                // file system that drops a trailing dot (`a.`, `...`) would
                // otherwise walk a different number of levels than this.
                if check_segment(name).is_err() {
                    return None;
                }
                if index < last {
                    fill_states(&mut stack, &root, &step);
                    let parent = match stack.last() {
                        Some((_, Some(state))) => state,
                        _ => &root,
                    };
                    let state = step(parent, name);
                    if is_link(&state) {
                        return None;
                    }
                    stack.push((name, Some(state)));
                } else {
                    stack.push((name, None));
                }
            }
        }
    }
    let resolved = stack
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join("/");
    if resolved.is_empty() || is_package_path(&resolved) {
        Some(resolved)
    } else {
        None
    }
}

/// Computes the missing states of `stack`, from just above the deepest
/// known one (or the root) to the top.
fn fill_states<S>(stack: &mut [(&str, Option<S>)], root: &S, step: &impl Fn(&S, &str) -> S) {
    let start = stack
        .iter()
        .rposition(|(_, state)| state.is_some())
        .map_or(0, |index| index + 1);
    for index in start..stack.len() {
        let (below, rest) = stack.split_at_mut(index);
        let parent = match below.last() {
            Some((_, Some(state))) => state,
            _ => root,
        };
        let (name, state) = &mut rest[0];
        *state = Some(step(parent, name));
    }
}

/// SHA-256 of a file's bytes and its length, read in chunks. Blocking.
pub fn file_sha256(path: &Path) -> io::Result<([u8; 32], u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..read]);
        size = size.saturating_add(read as u64);
    }
    Ok((hasher.finalize().into(), size))
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    hex_lower(&digest)
}

/// Lowercase hex of `bytes`.
pub fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> TreeHashError + '_ {
    move |source| TreeHashError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_hash_package_path_accepts_portable_paths() {
        for ok in [
            "codeg-extension.json",
            "dist/index.js",
            "bin/windows-x86_64/ext.exe",
            "media/图标.png",
            ".hidden/file",
            "a-b/c_d.e",
            "console.txt",
        ] {
            assert_eq!(check_package_path(ok), Ok(()), "{ok}");
        }
    }

    #[test]
    fn tree_hash_package_path_rejects_unportable_paths() {
        let cases = [
            ("", PackagePathError::Empty),
            ("/etc/passwd", PackagePathError::Absolute),
            ("a\\b", PackagePathError::Backslash),
            ("a//b", PackagePathError::EmptySegment),
            ("a/", PackagePathError::EmptySegment),
            ("./a", PackagePathError::DotSegment),
            ("a/../b", PackagePathError::DotSegment),
            ("C:/x", PackagePathError::ForbiddenCharacter),
            ("a?b", PackagePathError::ForbiddenCharacter),
            ("tab\there", PackagePathError::ForbiddenCharacter),
            ("trailing.", PackagePathError::TrailingDotOrSpace),
            ("trailing ", PackagePathError::TrailingDotOrSpace),
            ("con", PackagePathError::ReservedName),
            ("dir/NUL.txt", PackagePathError::ReservedName),
            ("Com1", PackagePathError::ReservedName),
        ];
        for (path, expected) in cases {
            assert_eq!(check_package_path(path), Err(expected), "{path:?}");
        }
        let long_segment = "a".repeat(MAX_PATH_SEGMENT_BYTES + 1);
        assert_eq!(
            check_package_path(&long_segment),
            Err(PackagePathError::SegmentTooLong)
        );
        let long = vec!["a"; 600].join("/");
        assert_eq!(check_package_path(&long), Err(PackagePathError::TooLong));
    }

    #[test]
    fn tree_hash_is_srn_tree_hash_for_files() {
        // SRN: sort by path, one line `<x|-> <sha256> <path>` per file, joined
        // with "\n", SHA-256 of the whole.
        let text = format!(
            "- {} a.txt\nx {} bin/tool",
            sha256_hex(b"hello"),
            sha256_hex(b"#!/bin/sh\n")
        );
        let expected = sha256_hex(text.as_bytes());
        let actual = hash_entries(vec![
            TreeEntry::executable_file("bin/tool", b"#!/bin/sh\n"),
            TreeEntry::file("a.txt", b"hello"),
        ])
        .expect("hash");
        assert_eq!(actual.as_str(), expected);
    }

    #[test]
    fn tree_hash_symlink_lines_hash_the_target() {
        let text = format!(
            "- {} a.txt\nl {} b",
            sha256_hex(b"hello"),
            sha256_hex(b"a.txt")
        );
        let actual = hash_entries(vec![
            TreeEntry::symlink("b", "a.txt"),
            TreeEntry::file("a.txt", b"hello"),
        ])
        .expect("hash");
        assert_eq!(actual.as_str(), sha256_hex(text.as_bytes()));
    }

    #[test]
    fn tree_hash_sorts_whole_paths() {
        let digest = digest_entries(vec![
            TreeEntry::file("a/b", b"1"),
            TreeEntry::file("a-b/x", b"2"),
        ])
        .expect("digest");
        let order: Vec<&str> = digest.entries.iter().map(TreeEntry::path).collect();
        assert_eq!(order, ["a-b/x", "a/b"]);
        assert_eq!(digest.files, 2);
        assert_eq!(digest.bytes, 2);
        assert_eq!(
            cmp_paths("\u{ffff}", "\u{10000}"),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn tree_hash_empty_tree_hashes_the_empty_string() {
        let empty = hash_entries(Vec::new()).expect("hash");
        assert_eq!(empty.as_str(), sha256_hex(b""));
    }

    #[test]
    fn tree_hash_executable_flag_changes_the_hash() {
        let plain = hash_entries(vec![TreeEntry::file("bin/x", b"x")]).expect("hash");
        let exec = hash_entries(vec![TreeEntry::executable_file("bin/x", b"x")]).expect("hash");
        assert_ne!(plain, exec);
    }

    #[test]
    fn tree_hash_rejects_inconsistent_entries() {
        let duplicate = hash_entries(vec![TreeEntry::file("a", b"1"), TreeEntry::file("a", b"2")])
            .expect_err("duplicate");
        assert_eq!(duplicate.code(), "duplicatePath");

        let case = hash_entries(vec![
            TreeEntry::file("Readme.md", b"1"),
            TreeEntry::file("README.md", b"2"),
        ])
        .expect_err("case");
        assert_eq!(case.code(), "caseCollision");

        let dir_case = hash_entries(vec![
            TreeEntry::file("Docs/a", b"1"),
            TreeEntry::file("docs/b", b"2"),
        ])
        .expect_err("directory case");
        assert_eq!(dir_case.code(), "caseCollision");

        let conflict = hash_entries(vec![
            TreeEntry::file("a", b"1"),
            TreeEntry::file("a/b", b"2"),
        ])
        .expect_err("conflict");
        assert_eq!(conflict.code(), "pathConflict");

        let conflict_reverse = hash_entries(vec![
            TreeEntry::file("a/b", b"1"),
            TreeEntry::file("a", b"2"),
        ])
        .expect_err("conflict");
        assert_eq!(conflict_reverse.code(), "pathConflict");

        let unportable = hash_entries(vec![TreeEntry::file("a:b", b"1")]).expect_err("colon");
        assert_eq!(unportable.code(), "nonPortablePath");
        assert!(unportable.is_invalid_package());
    }

    #[test]
    fn tree_hash_link_rules() {
        let inside = |link: &str, target: &str| resolve_link_target(link, target, |_| false);
        assert_eq!(inside("a/b", "c"), Some("a/c".to_owned()));
        assert_eq!(inside("a/b", "../c"), Some("c".to_owned()));
        assert_eq!(inside("a/b", ".."), Some(String::new()));
        assert_eq!(inside("a/b", "./c/"), Some("a/c".to_owned()));
        assert_eq!(inside("b", "../c"), None);
        assert_eq!(inside("a/b", "../../c"), None);
        assert_eq!(inside("a/b", "/etc/passwd"), None);
        assert_eq!(inside("a/b", "C:/x"), None);
        assert_eq!(inside("a/b", "x\\y"), None);
        assert_eq!(inside("a/b", ""), None);

        // `d` is a link: going through it (here: up out of it) is refused.
        let through = resolve_link_target("x/y", "../d/../e", |path| path == "d");
        assert_eq!(through, None);
        // A link to a link (as its last segment) is fine.
        let chain = resolve_link_target("x/y", "../d", |path| path == "d");
        assert_eq!(chain, Some("d".to_owned()));

        let escape =
            hash_entries(vec![TreeEntry::symlink("a", "../outside")]).expect_err("escaping link");
        assert_eq!(escape.code(), "symlinkEscapes");
        let through_link = hash_entries(vec![
            TreeEntry::symlink("d", "sub/deeper"),
            TreeEntry::symlink("e", "d/../../etc"),
            TreeEntry::file("sub/deeper/f", b"x"),
        ])
        .expect_err("through a link");
        assert_eq!(through_link.code(), "symlinkEscapes");
        let dangling = hash_entries(vec![TreeEntry::symlink("a", "missing")]);
        assert!(dangling.is_ok());

        // A segment `..` removes again must still be portable.
        assert_eq!(inside("a/b", "c./../d"), None);
        assert_eq!(inside("a/b", ".../../d"), None);
    }

    #[test]
    fn tree_hash_links_match_under_any_spelling_a_file_system_may_use() {
        assert!(paths_may_alias("sub/Dir", "sub/dir"));
        assert!(paths_may_alias("SUB/DIR", "sub/dir"));
        assert!(paths_may_alias("caf\u{e9}", "cafe\u{301}"));
        assert!(paths_may_alias("\u{212a}", "k"));
        assert!(paths_may_alias("LONGNA~1", "LongName"));
        assert!(!paths_may_alias("sub/dir", "sub/dir2"));
        assert!(!paths_may_alias("sub/dir", "sub"));
        assert!(!paths_may_alias("a/b", "a/b/c"));

        let links = PackageLinks::new(["sub/Dir"]);
        assert!(links.may_be_link("sub/dir"));
        assert!(!links.may_be_link("dir"));

        // The index answers what comparing with every link would.
        let paths = ["\u{c4}/x", "a/b", "a/LONGNA~1/c", "q", "s/t/u"];
        let links = PackageLinks::new(paths);
        for query in [
            "\u{e4}/X",
            "A/B",
            "\u{fc}/b",
            "q/b",
            "a",
            "a/b/c",
            "a/longname/c",
            "a/x~1/C",
            "Q",
            "\u{212a}",
            "s/T/u",
            "s/t",
            "s/\u{e9}/u",
            "s/t/v",
        ] {
            let expected = paths.iter().any(|link| paths_may_alias(link, query));
            assert_eq!(links.may_be_link(query), expected, "{query}");
        }
        for (link, target) in [
            ("l", "a/b/../c"),
            ("l", "A/b2/../c"),
            ("s/l", "../S/T/../v"),
            ("s/l", "../s/\u{e9}/../v"),
            ("l", "q/../r"),
            ("l", "\u{c4}/y"),
        ] {
            let expected = resolve_link_target(link, target, |candidate| {
                paths.iter().any(|path| paths_may_alias(path, candidate))
            });
            assert_eq!(links.resolve(link, target), expected, "{link} -> {target}");
        }

        // `Dir -> ../outside` from `sub/`, then `dir/x`: through the link on a
        // case-insensitive volume.
        let other_case = hash_entries(vec![
            TreeEntry::symlink("sub/Dir", "../outside"),
            TreeEntry::symlink("sub/l", "dir/x"),
        ])
        .expect_err("through a link in another case");
        assert_eq!(other_case.code(), "symlinkEscapes");
        // Lexically `x`; there `dir/..` is the root's parent.
        let up = hash_entries(vec![
            TreeEntry::symlink("Dir", "."),
            TreeEntry::symlink("l", "dir/../x"),
        ])
        .expect_err("up through a link in another case");
        assert_eq!(up.code(), "symlinkEscapes");
        let non_ascii = hash_entries(vec![
            TreeEntry::symlink("\u{c4}", "."),
            TreeEntry::symlink("l", "\u{e4}/../x"),
        ])
        .expect_err("up through a link in another case, outside ASCII");
        assert_eq!(non_ascii.code(), "symlinkEscapes");
        // A directory reached in another case is no link.
        let plain = hash_entries(vec![
            TreeEntry::file("sub/f", b"x"),
            TreeEntry::symlink("l", "SUB/f"),
        ]);
        assert!(plain.is_ok());
    }

    #[test]
    fn tree_hash_link_check_is_lazy_and_bounded() {
        let mut paths: Vec<String> = (0..3000).map(|i| format!("p{i}/x")).collect();
        paths.push("\u{e4}/b/c/l".to_owned());
        let links = PackageLinks::new(paths.iter().map(String::as_str));
        // No named segment before the target's last: nothing looked up, not
        // even the link's own (wildcard) directory.
        assert_eq!(
            links.resolve("\u{e4}/b/c/l", "."),
            Some("\u{e4}/b/c".to_owned())
        );
        assert_eq!(
            links.resolve("\u{e4}/b/c/l", "real.js"),
            Some("\u{e4}/b/c/real.js".to_owned())
        );
        assert_eq!(links.work.get(), 0);
        assert!(!links.exhausted());

        // A wildcard segment at a wide level, again and again, spends the
        // budget; then every lookup answers "may be a link".
        let target = "\u{fc}/../".repeat(400) + "y";
        assert_eq!(links.resolve("l", &target), None);
        assert!(links.exhausted());
        assert!(links.may_be_link("zzz"));

        // The same in a package. The long link sits in `q/`, not at the
        // root, so no wildcard step reaches a link (which would refuse it as
        // escaping): each `\u{fc}` visits the root's 3001 children (`p0`…
        // `p2999`, `q`) and is no link, until the budget runs out.
        let mut entries: Vec<TreeEntry> = (0..3000)
            .map(|i| TreeEntry::symlink(format!("p{i}/x"), "."))
            .collect();
        entries.push(TreeEntry::symlink("q/l", format!("../{target}")));
        let error = hash_entries(entries).expect_err("too complex");
        assert_eq!(error.code(), "symlinksTooComplex");
        assert!(error.is_invalid_package());
    }

    /// Standard base64 with padding, for the vectors' `contentBase64` (this
    /// crate has no base64 dependency).
    fn decode_base64(text: &str) -> Vec<u8> {
        fn value(byte: u8) -> u32 {
            match byte {
                b'A'..=b'Z' => u32::from(byte - b'A'),
                b'a'..=b'z' => u32::from(byte - b'a') + 26,
                b'0'..=b'9' => u32::from(byte - b'0') + 52,
                b'+' => 62,
                b'/' => 63,
                other => panic!("not base64: {other:?}"),
            }
        }
        let bytes: Vec<u8> = text.bytes().filter(|b| *b != b'=').collect();
        let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
        for chunk in bytes.chunks(4) {
            let mut acc = 0u32;
            for (index, byte) in chunk.iter().enumerate() {
                acc |= value(*byte) << (18 - 6 * index);
            }
            let produced = chunk.len().saturating_sub(1);
            for index in 0..produced {
                out.push(((acc >> (16 - 8 * index)) & 0xff) as u8);
            }
        }
        out
    }

    /// One vector entry: `(type, path, bytes or target, executable)`.
    fn vector_entries(case: &serde_json::Value) -> Vec<(String, String, Vec<u8>, bool)> {
        let name = case["name"].as_str().unwrap_or("?");
        case["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: entries"))
            .iter()
            .map(|entry| {
                let kind = entry["type"].as_str().expect("type").to_owned();
                let path = entry["path"].as_str().expect("path").to_owned();
                let data = match kind.as_str() {
                    "file" => match entry.get("contentBase64").and_then(|v| v.as_str()) {
                        Some(encoded) => decode_base64(encoded),
                        None => entry["content"].as_str().unwrap_or("").as_bytes().to_vec(),
                    },
                    "symlink" => entry["target"]
                        .as_str()
                        .expect("target")
                        .as_bytes()
                        .to_vec(),
                    _ => Vec::new(),
                };
                let executable = entry["executable"] == serde_json::json!(true);
                (kind, path, data, executable)
            })
            .collect()
    }

    /// The expected outcome of a case: `Ok(hash)` or `Err(error code)`.
    fn expected_outcome(case: &serde_json::Value) -> Result<String, String> {
        match case.get("contentSha256").and_then(|v| v.as_str()) {
            Some(hash) => Ok(hash.to_owned()),
            None => Err(case["error"].as_str().expect("error code").to_owned()),
        }
    }

    fn tree_vectors() -> serde_json::Value {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema/tree-hash-vectors.json");
        let text = fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"));
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    #[test]
    fn tree_hash_base64_decoder_reads_padding() {
        assert_eq!(decode_base64("aGVsbG8="), b"hello");
        assert_eq!(decode_base64("aGk="), b"hi");
        assert_eq!(decode_base64("YWJj"), b"abc");
        assert_eq!(decode_base64(""), b"");
    }

    #[test]
    fn tree_hash_vectors_match_from_entries() {
        let vectors = tree_vectors();
        assert_eq!(vectors["algorithm"], serde_json::json!(TREE_HASH_ALGORITHM));
        let cases = vectors["cases"].as_array().expect("cases");
        assert!(!cases.is_empty());
        for case in cases {
            let name = case["name"].as_str().expect("name");
            let entries: Vec<TreeEntry> = vector_entries(case)
                .into_iter()
                .filter_map(|(kind, path, data, executable)| match kind.as_str() {
                    "file" if executable => Some(TreeEntry::executable_file(path, &data)),
                    "file" => Some(TreeEntry::file(path, &data)),
                    "symlink" => Some(TreeEntry::symlink(
                        path,
                        String::from_utf8(data).expect("utf8 target"),
                    )),
                    _ => None,
                })
                .collect();
            let actual = hash_entries(entries)
                .map(|hash| hash.as_str().to_owned())
                .map_err(|error| error.code().to_owned());
            assert_eq!(actual, expected_outcome(case), "{name}");
        }
    }

    /// The vectors that have a hash, written to disk and walked: the walk
    /// and the entry form agree. Cases marked `unixOnly` (execute bits,
    /// symbolic links) run on Unix only; `diskless` cases never.
    #[test]
    fn tree_hash_vectors_match_from_disk() {
        let vectors = tree_vectors();
        for case in vectors["cases"].as_array().expect("cases") {
            let name = case["name"].as_str().expect("name");
            let Ok(expected) = expected_outcome(case) else {
                continue;
            };
            if case["diskless"] == serde_json::json!(true)
                || (case["unixOnly"] == serde_json::json!(true) && !cfg!(unix))
            {
                continue;
            }
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path().join("pkg");
            fs::create_dir_all(&root).expect("mkdir");
            for (kind, path, data, executable) in vector_entries(case) {
                let target = path
                    .split('/')
                    .fold(root.clone(), |acc, part| acc.join(part));
                match kind.as_str() {
                    "dir" => fs::create_dir_all(&target).expect("mkdir"),
                    "file" => {
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent).expect("mkdir");
                        }
                        fs::write(&target, &data).expect("write");
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let mode = if executable { 0o755 } else { 0o644 };
                            fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                                .expect("chmod");
                        }
                        #[cfg(not(unix))]
                        let _ = executable;
                    }
                    "symlink" => {
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent).expect("mkdir");
                        }
                        #[cfg(unix)]
                        std::os::unix::fs::symlink(
                            String::from_utf8(data).expect("utf8 target"),
                            &target,
                        )
                        .expect("symlink");
                        #[cfg(not(unix))]
                        panic!("{name}: symbolic link case not marked unixOnly");
                    }
                    other => panic!("{name}: unknown entry type {other}"),
                }
            }
            let actual = hash_tree(&root).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(actual.as_str(), expected, "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn tree_hash_walk_reads_modes_links_and_skips_empty_dirs() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("bin")).expect("mkdir");
        fs::create_dir_all(root.join("empty/nested")).expect("mkdir");
        fs::write(root.join("codeg-extension.json"), b"{}").expect("write");
        fs::write(root.join("bin/tool"), b"#!/bin/sh\n").expect("write");
        fs::set_permissions(root.join("bin/tool"), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        fs::set_permissions(
            root.join("codeg-extension.json"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        std::os::unix::fs::symlink("codeg-extension.json", root.join("alias.json"))
            .expect("symlink");

        let expected = hash_entries(vec![
            TreeEntry::file("codeg-extension.json", b"{}"),
            TreeEntry::executable_file("bin/tool", b"#!/bin/sh\n"),
            TreeEntry::symlink("alias.json", "codeg-extension.json"),
        ])
        .expect("hash");
        assert_eq!(hash_tree(root).expect("hash"), expected);

        // The listed flags win over the disk.
        let listed: BTreeSet<String> = BTreeSet::new();
        let without_exec = digest_tree(root, ExecutableBits::Listed(&listed)).expect("digest");
        assert_ne!(without_exec.content_sha256, expected);
        let with_exec: BTreeSet<String> = ["bin/tool".to_owned()].into_iter().collect();
        let digest = digest_tree(root, ExecutableBits::Listed(&with_exec)).expect("digest");
        assert_eq!(digest.content_sha256, expected);
        assert_eq!(digest.executables(), with_exec);
        assert_eq!(digest.symlinks, 1);
    }

    #[cfg(unix)]
    #[test]
    fn tree_hash_walk_rejects_escaping_links_and_non_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("hosts")).expect("symlink");
        let error = hash_tree(dir.path()).expect_err("absolute link");
        assert_eq!(error.code(), "symlinkEscapes");

        let not_dir = dir.path().join("file");
        fs::write(&not_dir, b"x").expect("write");
        let error = hash_tree(&not_dir).expect_err("not a directory");
        assert_eq!(error.code(), "notADirectory");
        assert!(!error.is_invalid_package());
    }
}
