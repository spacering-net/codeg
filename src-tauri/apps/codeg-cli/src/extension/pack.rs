//! `codeg-cli extension pack` (extensions plan §9.2, §3.1): validates the
//! package (as `validate`), then either writes the zip SRN takes (every
//! file of the package, paths `/`-separated, execute bits kept, no
//! `.git/`), or with `--npm TARBALL` checks that an `npm pack` result
//! holds, under `package/`, every file the manifest needs to run. Prints
//! the contentSha256 either way. Offline. Stream C1.
//!
//! The npm layout is `plan/deltas.md` D87: the template's build writes
//! `dist/package.json` (`files` covering all of `dist/`) and the author
//! publishes `./dist`, so the tarball's `package/` is the package `DIR`
//! (`dist`) holds. Packing the project root instead puts the package under
//! `package/dist/` and leaves the manifest's files missing; the check says
//! so. The tarball's `package.json` must carry the manifest's `version`:
//! npm publishes the one, Codeg installs and shows the other.

use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

use codeg_extension::atomic;
use codeg_extension::ids::ContentSha256;
use codeg_extension::manifest::{
    load_package, validate_package, HostCompat, ManifestProblem, PackageRules, PackageVersion,
    MANIFEST_FILE_NAME,
};
use codeg_extension::tree_hash::{
    digest_entries, digest_tree, is_package_path, walk_tree, ExecutableBits, TreeDigest, TreeEntry,
    TreeHashError,
};
use codeg_extension::unpack::{unpack_archive_file, UnpackOptions};
use codeg_protocol::cli_run::wire::Subtype;
use serde::Serialize;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use crate::args::GlobalArgs;
use crate::Failure;

use super::validate::{inspect, print_json, warn_if_dist_also, ValidationSummary};
use super::PackArgs;

/// What `pack` did (the `--json` output).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackSummary {
    /// The zip written (absent with `--npm`).
    pub archive: Option<PathBuf>,
    /// The package's tree hash.
    pub content_sha256: ContentSha256,
    /// Files in the package.
    pub files: u64,
    /// Total bytes.
    pub bytes: u64,
    /// With `--npm`: files the extension needs that the tarball lacks.
    pub missing: Vec<String>,
}

/// Runs `pack`.
pub fn run(_global: &GlobalArgs, args: &PackArgs) -> Result<i32, Failure> {
    warn_if_dist_also(&args.dir);
    let summary = match &args.npm {
        Some(tarball) => check_npm_tarball(&args.dir, tarball)?,
        None => pack_zip(&args.dir, args.out.as_deref())?,
    };
    if args.json {
        print_json(&summary)?;
    } else {
        print_summary(&summary, args.npm.as_deref());
    }
    Ok(if summary.missing.is_empty() { 0 } else { 1 })
}

fn print_summary(summary: &PackSummary, tarball: Option<&Path>) {
    match (&summary.archive, tarball) {
        (Some(archive), _) => println!("wrote {}", archive.display()),
        (None, Some(tarball)) => println!("checked {}", tarball.display()),
        (None, None) => {}
    }
    println!("  files          {}", summary.files);
    println!("  bytes          {}", summary.bytes);
    println!("  contentSha256  {}", summary.content_sha256);
    if tarball.is_some() {
        if summary.missing.is_empty() {
            println!("  every file the manifest names is in the tarball");
        } else {
            println!("  missing from the tarball:");
            for file in &summary.missing {
                println!("    {file}");
            }
            println!(
                "  pack the built package: `npm run build`, then `npm pack ./dist` \
                 (publish with `npm publish ./dist`)"
            );
        }
    }
}

/// Writes the zip of the package in `dir` to `out`. Blocking.
pub fn write_zip(dir: &Path, out: &Path) -> Result<PackSummary, Failure> {
    pack_zip(dir, Some(out))
}

/// [`write_zip`]; without `out`, `<id>-<version>.zip` in the current
/// directory.
fn pack_zip(dir: &Path, out: Option<&Path>) -> Result<PackSummary, Failure> {
    let inspection = inspect(dir, false)?;
    if !inspection.summary.ok {
        return Err(invalid_package(dir, &inspection.summary));
    }
    let out = match out {
        Some(out) => out.to_path_buf(),
        None => {
            let (Some(id), Some(version)) = (
                inspection.summary.id.as_deref(),
                inspection.summary.version.as_deref(),
            ) else {
                // Unreachable: a valid package has a parsed manifest.
                return Err(Failure::new(
                    Subtype::ErrorDuringExecution,
                    "invalid_package",
                    format!("{} has no readable manifest", dir.display()),
                ));
            };
            PathBuf::from(format!("{id}-{version}.zip"))
        }
    };
    // `atomic::write_file` writes a sibling first, so the path needs a parent.
    let out = if out
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty())
    {
        out
    } else {
        Path::new(".").join(out)
    };
    refuse_output_inside(dir, &out)?;

    let entries: Vec<TreeEntry> = walk_tree(dir, ExecutableBits::FromDisk)
        .map_err(|error| tree_failure(dir, &error))?
        .into_iter()
        .filter(|entry| !in_git_dir(entry.path()))
        .collect();
    // Sorted as the hash sorts them, so the same folder gives the same zip.
    let digest = digest_entries(entries).map_err(|error| tree_failure(dir, &error))?;
    let bytes = zip_bytes(dir, &digest.entries)?;
    // The files are read twice (hashed, then zipped): a rebuild in between
    // would put other bytes in the zip than the hash says. Check the zip
    // itself, as the host will: it unpacks, validates and hashes the same.
    let packed = verify_zip(dir, &bytes)?;
    if packed.content_sha256 != digest.content_sha256 {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "package_changed",
            format!(
                "{} changed while it was being packed; pack it again",
                dir.display()
            ),
        ));
    }
    atomic::write_file(&out, &bytes).map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "io_error",
            format!("cannot write {}: {error}", out.display()),
        )
    })?;
    Ok(PackSummary {
        archive: Some(out),
        content_sha256: digest.content_sha256,
        files: digest.files,
        bytes: digest.bytes,
        missing: Vec::new(),
    })
}

/// `.git` itself or anything below it.
fn in_git_dir(path: &str) -> bool {
    path == ".git" || path.starts_with(".git/")
}

/// The zip of `entries` (read from `dir`): fixed timestamps, `0o755` for
/// executable files and `0o644` for the rest, links stored as links.
fn zip_bytes(dir: &Path, entries: &[TreeEntry]) -> Result<Vec<u8>, Failure> {
    let zip_failure = |error: zip::result::ZipError| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "zip_failed",
            format!("cannot write the zip: {error}"),
        )
    };
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    // A fixed time (1980-01-01): the zip depends on the files only.
    let base = SimpleFileOptions::default().last_modified_time(zip::DateTime::default());
    for entry in entries {
        match entry {
            TreeEntry::File {
                path,
                size,
                executable,
                ..
            } => {
                let options = base
                    .unix_permissions(if *executable { 0o755 } else { 0o644 })
                    .large_file(*size >= u64::from(u32::MAX));
                writer
                    .start_file(path.as_str(), options)
                    .map_err(zip_failure)?;
                let source = package_file(dir, path);
                let mut file =
                    fs::File::open(&source).map_err(|error| read_failure(&source, &error))?;
                io::copy(&mut file, &mut writer).map_err(|error| read_failure(&source, &error))?;
            }
            TreeEntry::Symlink { path, target } => {
                writer
                    .add_symlink(path.as_str(), target.as_str(), base.unix_permissions(0o777))
                    .map_err(zip_failure)?;
            }
        }
    }
    let cursor = writer.finish().map_err(zip_failure)?;
    Ok(cursor.into_inner())
}

/// Checks an `npm pack` tarball against the package in `dir`. Blocking.
pub fn check_npm_tarball(dir: &Path, tarball: &Path) -> Result<PackSummary, Failure> {
    let inspection = inspect(dir, false)?;
    let manifest = match inspection.manifest {
        Some(manifest) if inspection.summary.ok => manifest,
        _ => return Err(invalid_package(dir, &inspection.summary)),
    };

    let staging = temp_dir()?;
    let root = staging.path().join("package");
    // npm puts the package under `package/`; that directory is the root.
    let options = UnpackOptions {
        subdir: Some("package".to_owned()),
        ..UnpackOptions::default()
    };
    let report = unpack_archive_file(tarball, &root, &options).map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "unreadable_tarball",
            format!("cannot unpack {}: {error}", tarball.display()),
        )
    })?;
    let digest = digest_tree(&root, ExecutableBits::Listed(&report.executables))
        .map_err(|error| tree_failure(tarball, &error))?;

    let rules = PackageRules::self_installed();
    let mut missing = Vec::new();
    let mut rejected = Vec::new();
    let mut packed_manifest = None;
    if digest.file_size(MANIFEST_FILE_NAME).is_none() {
        missing.push(MANIFEST_FILE_NAME.to_owned());
    } else {
        // What the host does with the tarball: its own manifest, checked
        // against its own files.
        match load_package(
            &root,
            ExecutableBits::Listed(&report.executables),
            &HostCompat::current(),
            &rules,
        ) {
            Ok(loaded) => packed_manifest = Some(loaded.manifest),
            Err(error) => {
                let Some(checked) = error.report() else {
                    return Err(Failure::new(
                        Subtype::ErrorDuringExecution,
                        "unreadable_tarball",
                        format!("cannot read the unpacked {}: {error}", tarball.display()),
                    ));
                };
                for issue in checked.issues.iter().filter(|issue| issue.is_error()) {
                    match missing_file(&issue.problem) {
                        Some(file) => note_missing(&mut missing, file),
                        None => rejected.push(issue.message.clone()),
                    }
                }
            }
        }
    }
    // `dir`'s manifest against the tarball's files too: a stale manifest in
    // the tarball names other files.
    for issue in validate_package(&manifest, &digest, &rules).issues {
        if let Some(file) = missing_file(&issue.problem) {
            note_missing(&mut missing, file);
        }
    }
    // MCP server scripts: the manifest rules do not check `args` as files,
    // but `node mcp/server.js` cannot start without the file. An argument
    // counts as a package file when `dir` has that file.
    for server in std::iter::once(&manifest)
        .chain(packed_manifest.as_ref())
        .flat_map(|manifest| manifest.contributes.mcp.iter())
    {
        for arg in &server.args {
            if is_package_path(arg)
                && package_file(dir, arg).is_file()
                && digest.file_size(arg).is_none()
            {
                note_missing(&mut missing, arg);
            }
        }
    }
    if !rejected.is_empty() {
        let mut message = format!("{} would not install:", tarball.display());
        for problem in &rejected {
            message.push_str("\n  ");
            message.push_str(problem);
        }
        for file in &missing {
            message.push_str(&format!("\n  {file:?} is not in the tarball"));
        }
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "invalid_tarball",
            message,
        ));
    }
    if let Some(problem) = packed_manifest
        .as_ref()
        .and_then(|packed| npm_version_mismatch(&root, &packed.version))
    {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "version_mismatch",
            format!("{}: {problem}", tarball.display()),
        )
        .with_next_steps([
            "set the same version in package.json and codeg-extension.json, then `npm run build` \
             and `npm pack ./dist` again"
                .to_string(),
        ]));
    }
    if digest.file_size(MANIFEST_FILE_NAME).is_some()
        && fs::read(root.join(MANIFEST_FILE_NAME)).ok()
            != fs::read(dir.join(MANIFEST_FILE_NAME)).ok()
    {
        eprintln!(
            "note: the {MANIFEST_FILE_NAME} in {} differs from the one in {}; rebuild and \
             pack again",
            tarball.display(),
            dir.display()
        );
    }
    if !missing.is_empty() && packed_the_project_root(&digest) {
        eprintln!(
            "note: {} holds the project, not the built package (its manifest is at \
             package/dist/{MANIFEST_FILE_NAME}); publish the package with `npm publish ./dist`",
            tarball.display()
        );
    }
    Ok(PackSummary {
        archive: None,
        content_sha256: digest.content_sha256,
        files: digest.files,
        bytes: digest.bytes,
        missing,
    })
}

/// What is wrong with the `version` of the npm `package.json` in `dir` next
/// to the manifest's `version`; `None` when they are the same, or when
/// `dir` has no regular `package.json` with a `version` (a package for SRN
/// needs none). Only a regular file is read (a pipe there would block), and a
/// UTF-8 byte order mark is skipped as npm skips it.
pub(super) fn npm_version_mismatch(dir: &Path, manifest: &PackageVersion) -> Option<String> {
    let path = dir.join("package.json");
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let package: serde_json::Value = serde_json::from_str(text).ok()?;
    let version = package.get("version")?.as_str()?;
    if PackageVersion::parse(version).ok().as_ref() == Some(manifest) {
        return None;
    }
    Some(format!(
        "package.json has version {version:?} but {MANIFEST_FILE_NAME} has {manifest}: npm \
         publishes the one, Codeg installs and shows the other; make them the same"
    ))
}

/// The file a missing-file problem names (absent, or a directory).
fn missing_file(problem: &ManifestProblem) -> Option<&str> {
    match problem {
        ManifestProblem::FileMissing { file } | ManifestProblem::NotAFile { file } => Some(file),
        _ => None,
    }
}

fn note_missing(missing: &mut Vec<String>, file: &str) {
    if !missing.iter().any(|known| known == file) {
        missing.push(file.to_owned());
    }
}

/// The path of package path `path` under `dir`.
fn package_file(dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(dir.to_path_buf(), |acc, segment| acc.join(segment))
}

/// A usage error when `out` would land inside `dir`: the next `pack` would
/// take the zip into the package.
fn refuse_output_inside(dir: &Path, out: &Path) -> Result<(), Failure> {
    let (Ok(package), Some(parent)) = (fs::canonicalize(dir), out.parent()) else {
        return Ok(());
    };
    // A parent that does not exist fails at the write, with its own error.
    let Ok(parent) = fs::canonicalize(parent) else {
        return Ok(());
    };
    if !parent.starts_with(&package) {
        return Ok(());
    }
    let name = out
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "package.zip".to_owned());
    let outside = package.parent().unwrap_or(&package).join(name);
    Err(Failure::usage(
        "output_inside_package",
        format!(
            "{} is inside the package {}; write the zip outside it",
            out.display(),
            dir.display()
        ),
    )
    .with_next_steps([format!(
        "codeg-cli extension pack {} -o {}",
        dir.display(),
        outside.display()
    )]))
}

/// Unpacks `bytes` (the zip of `dir`) as the host does and checks the
/// result: it must be a valid package. Returns its tree. Blocking.
fn verify_zip(dir: &Path, bytes: &[u8]) -> Result<TreeDigest, Failure> {
    let staging = temp_dir()?;
    let archive = staging.path().join("package.zip");
    fs::write(&archive, bytes).map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "io_error",
            format!("cannot write {}: {error}", archive.display()),
        )
    })?;
    let root = staging.path().join("package");
    let report =
        unpack_archive_file(&archive, &root, &UnpackOptions::default()).map_err(|error| {
            Failure::new(
                Subtype::ErrorDuringExecution,
                "zip_failed",
                format!("cannot unpack the zip just made: {error}"),
            )
        })?;
    match load_package(
        &root,
        ExecutableBits::Listed(&report.executables),
        &HostCompat::current(),
        &PackageRules::self_installed(),
    ) {
        Ok(loaded) => Ok(loaded.digest),
        Err(error) => {
            let mut message = format!(
                "the zip of {} is not a valid package (did it change while being packed?):",
                dir.display()
            );
            match error.report() {
                Some(report) => {
                    for issue in report.issues.iter().filter(|issue| issue.is_error()) {
                        message.push_str("\n  ");
                        message.push_str(&issue.message);
                    }
                }
                None => message.push_str(&format!(" {error}")),
            }
            Err(Failure::new(
                Subtype::ErrorDuringExecution,
                "package_changed",
                message,
            ))
        }
    }
}

fn temp_dir() -> Result<tempfile::TempDir, Failure> {
    tempfile::tempdir().map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "io_error",
            format!("cannot make a temporary directory: {error}"),
        )
    })
}

/// Whether the tarball is the project root of the template's layout (D77,
/// D87): the built package sits under `dist/` with its own manifest.
fn packed_the_project_root(digest: &TreeDigest) -> bool {
    digest
        .file_size(&format!("dist/{MANIFEST_FILE_NAME}"))
        .is_some()
}

/// The failure of packing an invalid package: its errors, one per line.
fn invalid_package(dir: &Path, summary: &ValidationSummary) -> Failure {
    let mut message = format!("{} is not a valid extension package:", dir.display());
    for issue in summary.issues.iter().filter(|issue| issue.is_error()) {
        message.push_str("\n  ");
        message.push_str(&issue.message);
    }
    Failure::new(Subtype::ErrorDuringExecution, "invalid_package", message)
        .with_next_steps([format!("codeg-cli extension validate {}", dir.display())])
}

fn tree_failure(path: &Path, error: &TreeHashError) -> Failure {
    Failure::new(
        Subtype::ErrorDuringExecution,
        "invalid_package",
        format!("cannot hash {}: {error}", path.display()),
    )
}

fn read_failure(path: &Path, error: &io::Error) -> Failure {
    Failure::new(
        Subtype::ErrorDuringExecution,
        "io_error",
        format!("cannot read {}: {error}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use codeg_extension::testing::install::{
        code_manifest_json, minimal_manifest_json, write_code_package, write_package,
    };
    use codeg_extension::tree_hash::hash_tree;

    use super::*;

    fn unpacked_hash(
        zip: &Path,
        into: &Path,
    ) -> (ContentSha256, std::collections::BTreeSet<String>) {
        let report =
            unpack_archive_file(zip, into, &UnpackOptions::default()).expect("the zip unpacks");
        let digest = digest_tree(into, ExecutableBits::Listed(&report.executables)).expect("hash");
        (digest.content_sha256, report.executables)
    }

    #[test]
    fn pack_zip_hashes_like_the_folder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("package");
        write_package(
            &package,
            &code_manifest_json("acme.board"),
            &[
                ("dist/index.js", b"\"use strict\";\n".as_slice()),
                ("bin/tool.sh", b"#!/bin/sh\necho hi\n".as_slice()),
                ("panels/a-b/x.json", b"{}".as_slice()),
                ("panels/a/b.json", b"{}".as_slice()),
            ],
        )
        .expect("package");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                package.join("bin").join("tool.sh"),
                fs::Permissions::from_mode(0o755),
            )
            .expect("chmod");
        }
        let folder_hash = hash_tree(&package).expect("folder hash");

        let out = temp.path().join("out").join("board.zip");
        fs::create_dir_all(out.parent().expect("parent")).expect("out dir");
        let summary = write_zip(&package, &out).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(summary.archive.as_deref(), Some(out.as_path()));
        assert_eq!(summary.content_sha256, folder_hash);
        assert_eq!(summary.files, 5);
        assert!(summary.missing.is_empty());

        let (hash, executables) = unpacked_hash(&out, &temp.path().join("unpacked"));
        assert_eq!(hash, folder_hash);
        #[cfg(unix)]
        assert!(executables.contains("bin/tool.sh"), "{executables:?}");
        #[cfg(not(unix))]
        let _ = executables;

        // The same folder gives the same bytes.
        let again = temp.path().join("out").join("again.zip");
        write_zip(&package, &again).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(
            fs::read(&out).expect("zip"),
            fs::read(&again).expect("zip again")
        );

        // `.git/` stays out of the zip and of its hash.
        fs::create_dir_all(package.join(".git")).expect(".git");
        fs::write(package.join(".git").join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        let with_git = temp.path().join("out").join("with-git.zip");
        let summary = write_zip(&package, &with_git).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(summary.content_sha256, folder_hash);
        let (hash, _) = unpacked_hash(&with_git, &temp.path().join("unpacked-git"));
        assert_eq!(hash, folder_hash);
        assert!(!temp.path().join("unpacked-git").join(".git").exists());
    }

    #[test]
    fn pack_refuses_an_invalid_package() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("package");
        // The runtime's main file is missing.
        write_package(&package, &code_manifest_json("acme.board"), &[]).expect("package");
        let out = temp.path().join("board.zip");

        let failure = write_zip(&package, &out).expect_err("an invalid package is refused");
        assert_eq!(failure.exit_code(), 1);
        assert!(
            failure.message.contains("dist/index.js"),
            "{}",
            failure.message
        );
        assert!(!out.exists());

        let args = PackArgs {
            dir: package,
            out: Some(out.clone()),
            npm: None,
            json: true,
        };
        let failure = run(&GlobalArgs::default(), &args).expect_err("run fails");
        assert_eq!(failure.exit_code(), 1);
        assert!(!out.exists());
    }

    #[test]
    fn pack_npm_tarball_missing_runtime_file_is_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("package");
        write_code_package(&package, "acme.board").expect("package");
        let manifest = fs::read(package.join(MANIFEST_FILE_NAME)).expect("manifest");

        // What `npm pack` makes when `files` leaves `dist/` out: the
        // manifest under `package/` and nothing else. (A zip: codeg-cli has
        // no tar writer, and the unpacker tells formats apart by content.)
        let tarball = temp.path().join("acme-board-1.0.0.tgz");
        let mut writer = ZipWriter::new(fs::File::create(&tarball).expect("tarball"));
        writer
            .start_file("package/codeg-extension.json", SimpleFileOptions::default())
            .expect("entry");
        writer.write_all(&manifest).expect("manifest bytes");
        writer
            .start_file("package/package.json", SimpleFileOptions::default())
            .expect("entry");
        writer
            .write_all(br#"{"name":"@acme/board","version":"1.0.0"}"#)
            .expect("package.json bytes");
        writer.finish().expect("finish");

        let summary =
            check_npm_tarball(&package, &tarball).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(summary.missing, vec!["dist/index.js".to_owned()]);
        assert!(summary.archive.is_none());
        assert_eq!(summary.files, 2);

        let args = PackArgs {
            dir: package,
            out: None,
            npm: Some(tarball),
            json: true,
        };
        assert_eq!(run(&GlobalArgs::default(), &args).expect("run"), 1);
    }

    #[test]
    fn pack_npm_tarball_of_the_built_package_matches_it() {
        // D87: `dist/` holds its own package.json, `npm publish ./dist` puts
        // all of it under `package/`.
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("dist");
        write_package(
            &package,
            &code_manifest_json("acme.board"),
            &[
                ("dist/index.js", b"\"use strict\";\n".as_slice()),
                (
                    "package.json",
                    br#"{"name":"board","version":"1.0.0","files":["codeg-extension.json","dist"]}"#
                        .as_slice(),
                ),
            ],
        )
        .expect("package");
        let folder_hash = hash_tree(&package).expect("folder hash");

        let tarball = temp.path().join("board-1.0.0.tgz");
        let mut writer = ZipWriter::new(fs::File::create(&tarball).expect("tarball"));
        let entries = walk_tree(&package, ExecutableBits::FromDisk).expect("walk");
        for entry in &entries {
            writer
                .start_file(
                    format!("package/{}", entry.path()),
                    SimpleFileOptions::default(),
                )
                .expect("entry");
            let source = entry
                .path()
                .split('/')
                .fold(package.clone(), |acc, segment| acc.join(segment));
            writer
                .write_all(&fs::read(&source).expect("file"))
                .expect("bytes");
        }
        writer.finish().expect("finish");

        let summary =
            check_npm_tarball(&package, &tarball).unwrap_or_else(|f| panic!("{}", f.message));
        assert!(summary.missing.is_empty(), "{:?}", summary.missing);
        assert_eq!(summary.content_sha256, folder_hash);
        assert_eq!(summary.files, 3);
    }

    #[test]
    fn pack_npm_tarball_with_another_version_is_refused() {
        // npm would publish 0.9.0 while Codeg installs and shows 1.0.0.
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("dist");
        write_package(
            &package,
            &code_manifest_json("acme.board"),
            &[
                ("dist/index.js", b"\"use strict\";\n".as_slice()),
                (
                    "package.json",
                    br#"{"name":"board","version":"0.9.0","files":["codeg-extension.json","dist"]}"#
                        .as_slice(),
                ),
            ],
        )
        .expect("package");

        let tarball = temp.path().join("board-0.9.0.tgz");
        let mut writer = ZipWriter::new(fs::File::create(&tarball).expect("tarball"));
        let entries = walk_tree(&package, ExecutableBits::FromDisk).expect("walk");
        for entry in &entries {
            writer
                .start_file(
                    format!("package/{}", entry.path()),
                    SimpleFileOptions::default(),
                )
                .expect("entry");
            let source = entry
                .path()
                .split('/')
                .fold(package.clone(), |acc, segment| acc.join(segment));
            writer
                .write_all(&fs::read(&source).expect("file"))
                .expect("bytes");
        }
        writer.finish().expect("finish");

        let failure = check_npm_tarball(&package, &tarball).expect_err("versions differ");
        assert_eq!(failure.code, "version_mismatch");
        assert_eq!(failure.exit_code(), 1);
        assert!(
            failure.message.contains("\"0.9.0\"") && failure.message.contains("1.0.0"),
            "{}",
            failure.message
        );

        // The same check, on the folder (validate warns with it).
        let manifest_version = PackageVersion::parse("1.0.0").expect("version");
        assert!(npm_version_mismatch(&package, &manifest_version).is_some());
        // npm reads (and packs) a package.json that starts with a BOM.
        fs::write(
            package.join("package.json"),
            "\u{feff}{\"name\":\"board\",\"version\":\"0.9.0\"}",
        )
        .expect("rewrite with a BOM");
        assert!(npm_version_mismatch(&package, &manifest_version).is_some());
        fs::write(
            package.join("package.json"),
            br#"{"name":"board","version":"1.0.0"}"#,
        )
        .expect("rewrite");
        assert!(npm_version_mismatch(&package, &manifest_version).is_none());
        fs::remove_file(package.join("package.json")).expect("remove");
        assert!(npm_version_mismatch(&package, &manifest_version).is_none());
    }

    #[test]
    fn pack_npm_tarball_of_the_project_root_misses_the_runtime() {
        // `npm pack` in the project root: the built package lands under
        // `package/dist/`, so `dist/index.js` (the package path) is absent.
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("dist");
        write_code_package(&package, "acme.board").expect("package");
        let manifest = fs::read(package.join(MANIFEST_FILE_NAME)).expect("manifest");

        let tarball = temp.path().join("board-1.0.0.tgz");
        let mut writer = ZipWriter::new(fs::File::create(&tarball).expect("tarball"));
        for (name, bytes) in [
            ("package/codeg-extension.json", manifest.as_slice()),
            (
                "package/package.json",
                br#"{"name":"board","version":"1.0.0","private":true}"#.as_slice(),
            ),
            ("package/dist/codeg-extension.json", manifest.as_slice()),
            (
                "package/dist/dist/index.js",
                b"\"use strict\";\n".as_slice(),
            ),
        ] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .expect("entry");
            writer.write_all(bytes).expect("bytes");
        }
        writer.finish().expect("finish");

        let unpacked = temp.path().join("unpacked");
        let options = UnpackOptions {
            subdir: Some("package".to_owned()),
            ..UnpackOptions::default()
        };
        unpack_archive_file(&tarball, &unpacked, &options).expect("unpack");
        let digest = digest_tree(&unpacked, ExecutableBits::FromDisk).expect("digest");
        assert!(packed_the_project_root(&digest));

        let summary =
            check_npm_tarball(&package, &tarball).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(summary.missing, vec!["dist/index.js".to_owned()]);
    }

    /// A zip standing in for an `npm pack` tarball (the unpacker tells
    /// formats apart by content): `entries` are archive paths and bytes.
    fn write_tarball(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = ZipWriter::new(fs::File::create(path).expect("tarball"));
        for (name, bytes) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .expect("entry");
            writer.write_all(bytes).expect("bytes");
        }
        writer.finish().expect("finish");
    }

    #[test]
    fn pack_refuses_to_write_the_zip_inside_the_package() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("package");
        write_code_package(&package, "acme.board").expect("package");
        let out = package.join("board.zip");

        let failure = write_zip(&package, &out).expect_err("the zip would join the package");
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(failure.code, "output_inside_package");
        assert!(!out.exists());

        let outside = temp.path().join("board.zip");
        write_zip(&package, &outside).unwrap_or_else(|f| panic!("{}", f.message));
        assert!(outside.is_file());
    }

    #[test]
    fn pack_npm_tarball_missing_mcp_script_is_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("dist");
        let mut manifest = minimal_manifest_json("acme.board");
        manifest["contributes"] = serde_json::json!({
            "mcp": [{ "id": "main", "command": "node", "args": ["mcp/server.js"], "agents": "all" }]
        });
        write_package(
            &package,
            &manifest,
            &[("mcp/server.js", b"\"use strict\";\n".as_slice())],
        )
        .expect("package");
        let manifest_bytes = fs::read(package.join(MANIFEST_FILE_NAME)).expect("manifest");

        let tarball = temp.path().join("board-1.0.0.tgz");
        write_tarball(
            &tarball,
            &[("package/codeg-extension.json", manifest_bytes.as_slice())],
        );
        let summary =
            check_npm_tarball(&package, &tarball).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(summary.missing, vec!["mcp/server.js".to_owned()]);
    }

    #[test]
    fn pack_npm_tarball_directory_for_a_file_is_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("dist");
        write_code_package(&package, "acme.board").expect("package");
        let manifest = fs::read(package.join(MANIFEST_FILE_NAME)).expect("manifest");

        // `dist/index.js` is a directory in the tarball.
        let tarball = temp.path().join("board-1.0.0.tgz");
        write_tarball(
            &tarball,
            &[
                ("package/codeg-extension.json", manifest.as_slice()),
                (
                    "package/dist/index.js/inner.js",
                    b"\"use strict\";\n".as_slice(),
                ),
            ],
        );
        let summary =
            check_npm_tarball(&package, &tarball).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(summary.missing, vec!["dist/index.js".to_owned()]);
    }

    #[test]
    fn pack_npm_tarball_the_host_would_refuse_fails() {
        let temp = tempfile::tempdir().expect("tempdir");
        let package = temp.path().join("dist");
        write_code_package(&package, "acme.board").expect("package");

        // A tarball whose own manifest does not parse.
        let tarball = temp.path().join("board-1.0.0.tgz");
        write_tarball(
            &tarball,
            &[
                ("package/codeg-extension.json", b"{".as_slice()),
                ("package/dist/index.js", b"\"use strict\";\n".as_slice()),
            ],
        );
        let failure = check_npm_tarball(&package, &tarball).expect_err("the host would refuse it");
        assert_eq!(failure.exit_code(), 1);
        assert_eq!(failure.code, "invalid_tarball");
    }
}
