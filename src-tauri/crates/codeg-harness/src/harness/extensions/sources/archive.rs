//! An archive URL (extensions plan §10.1 "压缩包 URL", §3.2 "解包安全").
//! Stream I4.
//!
//! `https://…/x.zip` or `.tgz` (`http://` too). Downloaded through
//! `fetch::download`; with `#sha256=` (or an index entry's `sha256`) the
//! download must match (`Integrity::ArchiveSha256 { pinned: true }`),
//! without it the first download's SHA-256 is recorded and pinned. Unpacked
//! through `codeg_extension::unpack` (path traversal, absolute paths,
//! symlinks leaving the package, device files refused; written while
//! counting, a full disk is an ordinary error); a single top directory is
//! the package root when the manifest is inside it. No size limit. Update
//! checks: `NotChecked`.
//!
//! The download goes to `<staging>/download[.zip|.tgz|.tar]` and is removed
//! once unpacked; the package is unpacked into `<staging>/pkg`, the package
//! root. `CODEG_HARNESS=off` does not touch this source (D39 as
//! revised: only SRN is refused, by the installer's
//! `install::ensure_network_allowed`).

use std::path::Path;

use async_trait::async_trait;
use codeg_extension::install::{
    Integrity, ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceProvenance,
    SourceSpec, StagedPackage, UpdateCheck,
};
use codeg_extension::manifest::{HostCompat, PackageRules, MANIFEST_FILE_NAME};
use codeg_extension::tree_hash::ExecutableBits;
use codeg_extension::unpack::{
    common_top_dir, list_archive_entries, unpack_archive_file, ArchiveFormat, UnpackOptions,
};
use tokio_util::sync::CancellationToken;

use super::fetch::{self, remove_quietly, run_blocking, FetchRequest};

/// The package root inside the staging directory.
const PACKAGE_DIR: &str = "pkg";

/// The archive URL source.
#[derive(Debug, Clone, Copy, Default)]
pub struct ArchiveSource;

#[async_trait]
impl Source for ArchiveSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Archive
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        _ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        // Nothing to ask the network: the URL is the source, and the hash,
        // when given, is already in the spec.
        match spec {
            SourceSpec::Archive { url, sha256 } => Ok(ResolvedSource::Archive {
                url: url.clone(),
                sha256: sha256.clone(),
            }),
            other => Err(SourceError::InvalidSpec {
                message: format!(
                    "the archive source cannot resolve a {:?} source",
                    other.kind()
                ),
            }),
        }
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        let ResolvedSource::Archive { url, sha256 } = resolved else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the archive source cannot fetch a {:?} source",
                    resolved.kind()
                ),
            });
        };
        let given = match spec {
            SourceSpec::Archive { sha256, .. } => sha256.clone(),
            _ => None,
        };
        let expected = sha256.clone().or(given);
        let archive = staging.join(download_name(url));
        let root = staging.join(PACKAGE_DIR);
        let outcome = stage(url, expected.as_deref(), &archive, &root, ctx).await;
        // The download is not part of the package: confirm commits the
        // unpacked tree.
        remove_quietly(&archive).await;
        if outcome.is_err() {
            remove_quietly(&root).await;
        }
        outcome
    }

    async fn check_update(
        &self,
        _provenance: &SourceProvenance,
        _ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        Ok(UpdateCheck::NotChecked)
    }
}

/// The download's file name, with the extension the URL's path suggests
/// (the unpacker tells the format from the bytes either way).
fn download_name(url: &str) -> &'static str {
    let path = url::Url::parse(url)
        .map(|parsed| parsed.path().to_owned())
        .unwrap_or_default();
    match ArchiveFormat::from_name(&path) {
        Some(ArchiveFormat::Zip) => "download.zip",
        Some(ArchiveFormat::TarGz) => "download.tgz",
        Some(ArchiveFormat::Tar) => "download.tar",
        None => "download",
    }
}

/// Downloads, checks and unpacks; the caller cleans up.
async fn stage(
    url: &str,
    expected: Option<&str>,
    archive: &Path,
    root: &Path,
    ctx: &SourceContext,
) -> Result<StagedPackage, SourceError> {
    let downloaded = fetch::download(
        FetchRequest {
            url,
            bearer: None,
            accept: None,
            dest: archive,
            max_bytes: None,
            stall_timeout: fetch::STALL_TIMEOUT,
            total_timeout: None,
        },
        &ctx.cancel,
    )
    .await?;
    let pinned = match expected {
        Some(expected) => {
            fetch::check_sha256(expected, &downloaded)?;
            true
        }
        None => false,
    };
    tracing::debug!(
        target: "codeg_lib::extensions::sources",
        bytes = downloaded.bytes,
        sha256 = %downloaded.sha256,
        pinned,
        "downloaded an archive"
    );
    let integrity = Integrity::ArchiveSha256 {
        sha256: downloaded.sha256.clone(),
        pinned,
    };
    // Without a hash in advance, this download's is the one recorded: later
    // installs from the record compare against it.
    let resolved = ResolvedSource::Archive {
        url: url.to_owned(),
        sha256: Some(downloaded.sha256.clone()),
    };
    let work = {
        let archive = archive.to_path_buf();
        let root = root.to_path_buf();
        let cancel = ctx.cancel.clone();
        let host = ctx.host.clone();
        let rules = ctx.rules.clone();
        move || unpack_and_inspect(&archive, &root, resolved, integrity, &cancel, &host, &rules)
    };
    run_blocking(root, work).await
}

/// Unpacks `archive` into `root` (entering a single top directory that holds
/// the manifest) and inspects it. Blocking file I/O.
fn unpack_and_inspect(
    archive: &Path,
    root: &Path,
    resolved: ResolvedSource,
    integrity: Integrity,
    cancel: &CancellationToken,
    host: &HostCompat,
    rules: &PackageRules,
) -> Result<StagedPackage, SourceError> {
    let names = list_archive_entries(archive)?;
    let strip_components = usize::from(wrapped_in_top_dir(&names));
    let report = unpack_archive_file(
        archive,
        root,
        &UnpackOptions {
            strip_components,
            cancel: Some(cancel.clone()),
            ..UnpackOptions::default()
        },
    )?;
    if cancel.is_cancelled() {
        return Err(SourceError::Cancelled);
    }
    StagedPackage::inspect(
        root,
        ExecutableBits::Listed(&report.executables),
        resolved,
        integrity,
        host,
        rules,
    )
}

/// Whether the package root is the archive's one top directory: the
/// manifest is not at the top, every entry is inside one directory, and the
/// manifest is directly in it (an archive made by zipping a folder).
///
/// `list_archive_entries` ends every directory entry with `/` (tar entries
/// written without one, zip entries marked only by their mode), so a
/// one-segment name without `/` is a file and there is no wrapper: a file
/// named like the directory is then refused by the unpacker as a conflict
/// instead of being stripped away.
fn wrapped_in_top_dir(names: &[String]) -> bool {
    let slashed: Vec<String> = names.iter().map(|name| name.replace('\\', "/")).collect();
    let normalized: Vec<String> = slashed
        .iter()
        .map(|name| {
            name.split('/')
                .filter(|segment| !segment.is_empty() && *segment != ".")
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();
    if normalized.iter().any(|name| name == MANIFEST_FILE_NAME) {
        return false;
    }
    match common_top_dir(slashed.iter().map(String::as_str)) {
        Some(top) => {
            let wanted = format!("{top}/{MANIFEST_FILE_NAME}");
            normalized.iter().any(|name| *name == wanted)
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};

    use codeg_extension::testing::install::minimal_manifest_json;
    use codeg_extension::tree_hash::hash_tree;
    use sha2::{Digest, Sha256};

    use super::super::fetch::test_server::{on_loopback, TestServer};
    use super::*;

    fn manifest_bytes(id: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&minimal_manifest_json(id)).expect("manifest")
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// A zip of `entries` (`(name, bytes)`, names written as given).
    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            for (name, bytes) in entries {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .unix_permissions(0o644);
                zip.start_file(*name, options).expect("start file");
                zip.write_all(bytes).expect("write");
            }
            zip.finish().expect("finish zip");
        }
        out.into_inner()
    }

    /// A tar.gz of regular files, plus symbolic links `(name, target)`.
    // assumes the tar dev-dependency (cards-A report)
    fn tgz_of(files: &[(&str, &[u8])], links: &[(&str, &str)]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(&mut header, name, *bytes)
                .expect("append file");
        }
        for (name, target) in links {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder
                .append_link(&mut header, name, target)
                .expect("append link");
        }
        builder
            .into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip")
    }

    /// A tar.gz whose directories are entries without a trailing `/` (as
    /// `tar::Builder::append_dir` writes them), then the files.
    // assumes the tar dev-dependency (cards-A report)
    fn tgz_with_dirs(dirs: &[&str], files: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for dir in dirs {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_mode(0o755);
            builder
                .append_data(&mut header, dir, std::io::empty())
                .expect("append dir");
        }
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(&mut header, name, *bytes)
                .expect("append file");
        }
        builder
            .into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip")
    }

    async fn install(
        url: &str,
        sha256: Option<String>,
        staging: &Path,
    ) -> Result<StagedPackage, SourceError> {
        let ctx = SourceContext::new(CancellationToken::new());
        let spec = SourceSpec::Archive {
            url: url.to_owned(),
            sha256,
        };
        let resolved = ArchiveSource.resolve(&spec, &ctx).await?;
        ArchiveSource.fetch(&spec, &resolved, staging, &ctx).await
    }

    /// `<base>/staging`, empty.
    fn staging_in(base: &Path) -> std::path::PathBuf {
        let staging = base.join("staging");
        std::fs::create_dir_all(&staging).expect("staging");
        staging
    }

    fn listing(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn package_zip() -> Vec<u8> {
        let manifest = manifest_bytes("acme.board");
        let readme: &[u8] = b"# Board\n";
        zip_of(&[
            ("codeg-extension.json", manifest.as_slice()),
            ("README.md", readme),
        ])
    }

    #[tokio::test]
    async fn archive_with_sha256_must_match() {
        on_loopback(async {
            let bytes = package_zip();
            let right = sha256_hex(&bytes);
            let server = TestServer::serving(bytes).await;
            let url = server.url("/x.zip");
            let base = tempfile::tempdir().expect("tempdir");

            let staging = staging_in(&base.path().join("good"));
            let staged = install(&url, Some(right.to_ascii_uppercase()), &staging)
                .await
                .expect("matching hash installs");
            assert_eq!(
                staged.integrity,
                Integrity::ArchiveSha256 {
                    sha256: right.clone(),
                    pinned: true
                }
            );
            assert_eq!(staged.root, staging.join(PACKAGE_DIR));
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            assert_eq!(listing(&staging), vec![PACKAGE_DIR.to_owned()]);

            let staging = staging_in(&base.path().join("bad"));
            let outcome = install(&url, Some("0".repeat(64)), &staging).await;
            match outcome {
                Err(SourceError::Integrity { actual, .. }) => assert_eq!(actual, right),
                other => panic!("expected Integrity, got {other:?}"),
            }
            assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
        })
        .await;
    }

    #[tokio::test]
    async fn archive_without_sha256_pins_the_first_download() {
        on_loopback(async {
            let bytes = package_zip();
            let hash = sha256_hex(&bytes);
            let server = TestServer::serving(bytes).await;
            let url = server.url("/releases/1.0.0.zip");
            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path());
            let ctx = SourceContext::new(CancellationToken::new());
            let spec = SourceSpec::Archive {
                url: url.clone(),
                sha256: None,
            };
            let resolved = ArchiveSource.resolve(&spec, &ctx).await.expect("resolve");
            assert_eq!(
                resolved,
                ResolvedSource::Archive {
                    url: url.clone(),
                    sha256: None
                }
            );
            let staged = ArchiveSource
                .fetch(&spec, &resolved, &staging, &ctx)
                .await
                .expect("fetch");
            assert_eq!(
                staged.resolved,
                ResolvedSource::Archive {
                    url,
                    sha256: Some(hash.clone())
                }
            );
            assert_eq!(
                staged.integrity,
                Integrity::ArchiveSha256 {
                    sha256: hash,
                    pinned: false
                }
            );
            // What confirm commits is the staged tree, and it is these bytes.
            assert_eq!(
                hash_tree(&staged.root).expect("hash of the staged tree"),
                staged.content_sha256
            );
            assert_eq!(
                std::fs::read(staged.root.join("README.md")).expect("readme"),
                b"# Board\n"
            );
            assert_eq!(listing(&staging), vec![PACKAGE_DIR.to_owned()]);
        })
        .await;
    }

    #[tokio::test]
    async fn archive_path_traversal_is_refused() {
        on_loopback(async {
            let manifest = manifest_bytes("acme.board");
            let base = tempfile::tempdir().expect("tempdir");
            for evil in ["../evil", "/abs-evil", "__MACOSX/../../evil"] {
                let pwned: &[u8] = b"pwned";
                let bytes = zip_of(&[("codeg-extension.json", manifest.as_slice()), (evil, pwned)]);
                let server = TestServer::serving(bytes).await;
                let staging = staging_in(base.path());
                let outcome = install(&server.url("/evil.zip"), None, &staging).await;
                assert!(
                    matches!(outcome, Err(SourceError::Unpack(_))),
                    "{evil}: {outcome:?}"
                );
                assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
                assert!(!base.path().join("evil").exists());
                assert!(!staging.join("evil").exists());
            }
        })
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn archive_symlink_out_of_package_is_refused() {
        on_loopback(async {
            let manifest = manifest_bytes("acme.board");
            let base = tempfile::tempdir().expect("tempdir");
            for target in ["/etc/passwd", "../../outside"] {
                let bytes = tgz_of(
                    &[("pkg/codeg-extension.json", manifest.as_slice())],
                    &[("pkg/link", target)],
                );
                let server = TestServer::serving(bytes).await;
                let staging = staging_in(base.path());
                let outcome = install(&server.url("/evil.tgz"), None, &staging).await;
                assert!(
                    matches!(outcome, Err(SourceError::Unpack(_))),
                    "{target}: {outcome:?}"
                );
                assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
            }
        })
        .await;
    }

    #[tokio::test]
    async fn archive_tgz_and_zip_both_unpack() {
        on_loopback(async {
            let manifest = manifest_bytes("acme.board");
            let readme: &[u8] = b"# Board\n";
            let panel: &[u8] = b"{}";
            let files: [(&str, &[u8]); 3] = [
                ("acme-board-1.0.0/codeg-extension.json", manifest.as_slice()),
                ("acme-board-1.0.0/README.md", readme),
                ("acme-board-1.0.0/panels/main.json", panel),
            ];
            let zip_server = TestServer::serving(zip_of(&files)).await;
            let tgz_server = TestServer::serving(tgz_of(&files, &[])).await;
            let flat_server = TestServer::serving(package_zip()).await;
            let base = tempfile::tempdir().expect("tempdir");

            let from_zip = install(
                &zip_server.url("/board.zip"),
                None,
                &staging_in(&base.path().join("zip")),
            )
            .await
            .expect("zip");
            let from_tgz = install(
                &tgz_server.url("/board.tgz"),
                None,
                &staging_in(&base.path().join("tgz")),
            )
            .await
            .expect("tgz");
            assert_eq!(from_zip.content_sha256, from_tgz.content_sha256);
            for staged in [&from_zip, &from_tgz] {
                // The top directory was entered: the manifest is at the root.
                assert!(staged.root.join("codeg-extension.json").is_file());
                assert!(!staged.root.join("acme-board-1.0.0").exists());
                assert!(staged.root.join("panels/main.json").is_file());
            }
            // Directory entries without a trailing `/` still make a wrapper.
            let dirs_server = TestServer::serving(tgz_with_dirs(
                &["acme-board-1.0.0", "acme-board-1.0.0/panels"],
                &files,
            ))
            .await;
            let from_dirs = install(
                &dirs_server.url("/board.tgz"),
                None,
                &staging_in(&base.path().join("dirs")),
            )
            .await
            .expect("tgz with directory entries");
            assert_eq!(from_dirs.content_sha256, from_zip.content_sha256);
            assert!(from_dirs.root.join("codeg-extension.json").is_file());
            // A file named like the wrapper is no wrapper: the unpacker
            // refuses the file and the directory as a conflict.
            let clash: &[u8] = b"clash";
            let clash_server = TestServer::serving(zip_of(&[
                ("acme-board-1.0.0", clash),
                ("acme-board-1.0.0/codeg-extension.json", manifest.as_slice()),
            ]))
            .await;
            let clash_staging = staging_in(&base.path().join("clash"));
            let outcome = install(&clash_server.url("/clash.zip"), None, &clash_staging).await;
            assert!(
                matches!(outcome, Err(SourceError::Unpack(_))),
                "{outcome:?}"
            );
            assert!(listing(&clash_staging).is_empty());
            // An archive without a wrapper directory unpacks as it is.
            let flat = install(
                &flat_server.url("/flat.zip"),
                None,
                &staging_in(&base.path().join("flat")),
            )
            .await
            .expect("flat zip");
            assert!(flat.root.join("codeg-extension.json").is_file());
        })
        .await;
    }

    /// A zip the way macOS "Compress" writes one: directory entries, and the
    /// resource forks under a top-level `__MACOSX/` (D88).
    fn macos_zip(files: &[(&str, &[u8])], dirs: &[&str]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o644);
            for dir in dirs {
                zip.add_directory(*dir, options).expect("add directory");
            }
            for (name, bytes) in files {
                zip.start_file(*name, options).expect("start file");
                zip.write_all(bytes).expect("write");
            }
            zip.finish().expect("finish zip");
        }
        out.into_inner()
    }

    #[tokio::test]
    async fn archive_macos_metadata_folder_is_skipped() {
        on_loopback(async {
            let manifest = manifest_bytes("acme.board");
            let readme: &[u8] = b"# Board\n";
            let fork: &[u8] = b"\0\x05\x16\x07apple double";
            // A compressed folder: the wrapper is entered, `__MACOSX/` is
            // skipped, a `._*` file outside it is kept.
            let wrapped = macos_zip(
                &[
                    ("acme-board/codeg-extension.json", manifest.as_slice()),
                    ("acme-board/README.md", readme),
                    ("acme-board/._kept", fork),
                    ("__MACOSX/acme-board/._README.md", fork),
                    ("__MACOSX/._acme-board", fork),
                ],
                &["acme-board/", "__MACOSX/", "__MACOSX/acme-board/"],
            );
            // Compressed files: no wrapper, `__MACOSX/` still skipped.
            let flat = macos_zip(
                &[
                    ("codeg-extension.json", manifest.as_slice()),
                    ("README.md", readme),
                    ("__MACOSX/._README.md", fork),
                ],
                &["__MACOSX/"],
            );
            // A regular file named `__MACOSX` is package content.
            let file = macos_zip(
                &[
                    ("codeg-extension.json", manifest.as_slice()),
                    ("README.md", readme),
                    ("__MACOSX", fork),
                ],
                &[],
            );
            let base = tempfile::tempdir().expect("tempdir");
            for (label, bytes) in [("wrapped", wrapped), ("flat", flat), ("file", file)] {
                let server = TestServer::serving(bytes).await;
                let staging = staging_in(&base.path().join(label));
                let staged = install(&server.url("/Archive.zip"), None, &staging)
                    .await
                    .unwrap_or_else(|error| panic!("{label}: {error:?}"));
                assert_eq!(staged.manifest.id.to_string(), "acme.board", "{label}");
                assert!(
                    staged.root.join("codeg-extension.json").is_file(),
                    "{label}"
                );
                assert!(staged.root.join("README.md").is_file(), "{label}");
                assert_eq!(
                    staged.root.join("__MACOSX").is_file(),
                    label == "file",
                    "{label}"
                );
                assert!(!staged.root.join("__MACOSX").is_dir(), "{label}");
                assert!(!staged.root.join("acme-board").exists(), "{label}");
                // The tree hash covers what landed, `._kept` included.
                assert_eq!(
                    hash_tree(&staged.root).expect("hash of the staged tree"),
                    staged.content_sha256,
                    "{label}"
                );
                assert_eq!(listing(&staging), vec![PACKAGE_DIR.to_owned()], "{label}");
                if label == "wrapped" {
                    assert_eq!(
                        std::fs::read(staged.root.join("._kept")).expect("._kept"),
                        fork
                    );
                }
            }
        })
        .await;
    }

    #[tokio::test]
    async fn archive_http_urls_are_allowed() {
        on_loopback(async {
            let server = TestServer::serving(package_zip()).await;
            let url = server.url("/plain-http.zip");
            assert!(url.starts_with("http://127.0.0.1:"));
            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path());
            let staged = install(&url, None, &staging).await.expect("http installs");
            assert!(matches!(
                &staged.resolved,
                ResolvedSource::Archive { url: resolved, .. } if *resolved == url
            ));
            let check = ArchiveSource
                .check_update(
                    &SourceProvenance {
                        spec: SourceSpec::Archive {
                            url: url.clone(),
                            sha256: None,
                        },
                        input: url,
                        resolved: staged.resolved.clone(),
                    },
                    &SourceContext::new(CancellationToken::new()),
                )
                .await
                .expect("check");
            assert_eq!(check, UpdateCheck::NotChecked);
        })
        .await;
    }
}
