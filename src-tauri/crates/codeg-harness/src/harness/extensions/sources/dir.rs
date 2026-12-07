//! A directory on the backend's machine (extensions plan §10.1 "本机目录").
//! Stream I4.
//!
//! Installing from a directory copies it as a snapshot
//! (`codeg_extension::unpack::copy_dir_snapshot` into the staging
//! directory; never a link, that is §9.3's local development). The copy is
//! what is hashed and installed; later changes in the directory do not
//! touch the installed copy. Execute bits come from the disk (Unix). No
//! network: allowed even with `CODEG_HARNESS=off` (D39; the switch is
//! checked by the installer, `install::ensure_network_allowed`, never here).
//! Update checks: `NotChecked` ("reinstall from directory" compares tree
//! hashes).
//!
//! [`DirSource::resolve`] records the directory's canonical absolute path
//! (symbolic links resolved, Windows' `\\?\` prefix dropped);
//! [`DirSource::fetch`] copies that path into `<staging>/pkg`, which becomes
//! the package root.

use std::io;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codeg_extension::install::{
    Integrity, ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceProvenance,
    SourceSpec, StagedPackage, UpdateCheck,
};
use codeg_extension::manifest::{HostCompat, PackageRules};
use codeg_extension::tree_hash::ExecutableBits;
use codeg_extension::unpack::{copy_dir_snapshot, UnpackOptions};
use tokio_util::sync::CancellationToken;

use super::fetch::{remove_quietly, run_blocking};

/// The package root inside the staging directory.
const PACKAGE_DIR: &str = "pkg";

/// The directory source.
#[derive(Debug, Clone, Copy, Default)]
pub struct DirSource;

#[async_trait]
impl Source for DirSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Dir
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        _ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        let SourceSpec::Dir { path } = spec else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the directory source cannot resolve a {:?} source",
                    spec.kind()
                ),
            });
        };
        let written = Path::new(path);
        if !written.is_absolute() {
            return Err(SourceError::InvalidSpec {
                message: format!("{path} is not an absolute path"),
            });
        }
        let canonical = match tokio::fs::canonicalize(written).await {
            Ok(canonical) => crate::paths::simplify_verbatim_path(&canonical),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(SourceError::NotFound {
                    message: format!("{path} does not exist"),
                })
            }
            Err(source) => {
                return Err(SourceError::Io {
                    path: written.to_path_buf(),
                    source,
                })
            }
        };
        let meta = tokio::fs::metadata(&canonical)
            .await
            .map_err(|source| SourceError::Io {
                path: canonical.clone(),
                source,
            })?;
        if !meta.is_dir() {
            return Err(SourceError::InvalidSpec {
                message: format!("{path} is not a directory"),
            });
        }
        let path = canonical
            .to_str()
            .ok_or_else(|| SourceError::InvalidSpec {
                message: format!("{} is not a UTF-8 path", canonical.display()),
            })?
            .to_owned();
        tracing::debug!(
            target: "codeg_lib::extensions::sources",
            path = %path,
            "resolved a directory source"
        );
        Ok(ResolvedSource::Dir { path })
    }

    async fn fetch(
        &self,
        _spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        let ResolvedSource::Dir { path } = resolved else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the directory source cannot fetch a {:?} source",
                    resolved.kind()
                ),
            });
        };
        if ctx.cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        let root = staging.join(PACKAGE_DIR);
        let work = {
            let source = PathBuf::from(path);
            let staging = staging.to_path_buf();
            let root = root.clone();
            let resolved = resolved.clone();
            let cancel = ctx.cancel.clone();
            let host = ctx.host.clone();
            let rules = ctx.rules.clone();
            move || snapshot(&source, &staging, &root, resolved, &cancel, &host, &rules)
        };
        let outcome = run_blocking(&root, work).await;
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

/// Copies `source` into `root` (inside `staging`) and inspects the copy.
/// Blocking file I/O.
fn snapshot(
    source: &Path,
    staging: &Path,
    root: &Path,
    resolved: ResolvedSource,
    cancel: &CancellationToken,
    host: &HostCompat,
    rules: &PackageRules,
) -> Result<StagedPackage, SourceError> {
    match std::fs::metadata(source) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(SourceError::InvalidSpec {
                message: format!("{} is not a directory", source.display()),
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(SourceError::NotFound {
                message: format!("{} does not exist", source.display()),
            })
        }
        Err(error) => {
            return Err(SourceError::Io {
                path: source.to_path_buf(),
                source: error,
            })
        }
    }
    // Copying a folder into a staging area inside it would copy its own
    // copy as it grows.
    if let Ok(staging) = std::fs::canonicalize(staging) {
        let staging = crate::paths::simplify_verbatim_path(&staging);
        if staging.starts_with(source) {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "{} contains Codeg's extensions directory and cannot be copied",
                    source.display()
                ),
            });
        }
    }
    let report = copy_dir_snapshot(
        source,
        root,
        &UnpackOptions {
            cancel: Some(cancel.clone()),
            ..UnpackOptions::default()
        },
    )?;
    if cancel.is_cancelled() {
        return Err(SourceError::Cancelled);
    }
    // The copy's execute bits are the source's (Unix; none on Windows), as
    // the copy reported them.
    StagedPackage::inspect(
        root,
        ExecutableBits::Listed(&report.executables),
        resolved,
        Integrity::LocalCopy,
        host,
        rules,
    )
}

#[cfg(test)]
mod tests {
    use codeg_extension::testing::install::write_minimal_package;
    use codeg_extension::tree_hash::hash_tree;

    use super::*;

    fn context() -> SourceContext {
        SourceContext::new(CancellationToken::new())
    }

    fn dir_spec(path: &Path) -> SourceSpec {
        SourceSpec::Dir {
            path: path.to_string_lossy().into_owned(),
        }
    }

    /// `<base>/src` holding a package with a few files, and an empty
    /// `<base>/staging`.
    fn fixture(base: &Path) -> (PathBuf, PathBuf) {
        let src = base.join("src");
        write_minimal_package(&src, "acme.board").expect("package");
        std::fs::create_dir_all(src.join("notes")).expect("notes");
        std::fs::write(src.join("notes/a.txt"), b"first").expect("a.txt");
        std::fs::write(src.join("README.md"), b"# Board\n").expect("readme");
        let staging = base.join("staging");
        std::fs::create_dir_all(&staging).expect("staging");
        (src, staging)
    }

    async fn stage(src: &Path, staging: &Path) -> Result<StagedPackage, SourceError> {
        let ctx = context();
        let spec = dir_spec(src);
        let resolved = DirSource.resolve(&spec, &ctx).await?;
        DirSource.fetch(&spec, &resolved, staging, &ctx).await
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

    #[tokio::test]
    async fn dir_install_is_a_snapshot_copy() {
        let base = tempfile::tempdir().expect("tempdir");
        let (src, staging) = fixture(base.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(src.join("tools")).expect("tools");
            let script = src.join("tools/run.sh");
            std::fs::write(&script, b"#!/bin/sh\n").expect("script");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let ctx = context();
        let resolved = DirSource
            .resolve(&dir_spec(&src), &ctx)
            .await
            .expect("resolve");
        let canonical =
            crate::paths::simplify_verbatim_path(&std::fs::canonicalize(&src).expect("canonical"));
        assert_eq!(
            resolved,
            ResolvedSource::Dir {
                path: canonical.to_string_lossy().into_owned()
            }
        );
        let staged = DirSource
            .fetch(&dir_spec(&src), &resolved, &staging, &ctx)
            .await
            .expect("fetch");
        assert_eq!(staged.root, staging.join(PACKAGE_DIR));
        assert_ne!(staged.root, src);
        assert_eq!(staged.integrity, Integrity::LocalCopy);
        assert_eq!(staged.resolved, resolved);
        assert_eq!(staged.manifest.id.to_string(), "acme.board");
        assert_eq!(
            staged.content_sha256,
            hash_tree(&src).expect("hash of the folder")
        );
        assert_eq!(
            std::fs::read(staged.root.join("notes/a.txt")).expect("copied"),
            b"first"
        );
        // A copy, not a link.
        assert!(!std::fs::symlink_metadata(&staged.root)
            .expect("root")
            .file_type()
            .is_symlink());
        #[cfg(unix)]
        assert!(staged.executables.contains("tools/run.sh"));
    }

    #[tokio::test]
    async fn dir_later_changes_do_not_affect_the_installed_copy() {
        let base = tempfile::tempdir().expect("tempdir");
        let (src, staging) = fixture(base.path());
        let staged = stage(&src, &staging).await.expect("staged");
        std::fs::write(src.join("notes/a.txt"), b"changed").expect("edit");
        std::fs::remove_file(src.join("README.md")).expect("delete");
        std::fs::write(src.join("new.txt"), b"new").expect("add");
        assert_eq!(
            std::fs::read(staged.root.join("notes/a.txt")).expect("copy"),
            b"first"
        );
        assert!(staged.root.join("README.md").exists());
        assert!(!staged.root.join("new.txt").exists());
        assert_eq!(
            hash_tree(&staged.root).expect("hash of the copy"),
            staged.content_sha256
        );
        assert_ne!(
            hash_tree(&src).expect("hash of the folder"),
            staged.content_sha256
        );
    }

    #[tokio::test]
    async fn dir_relative_or_missing_path_is_refused() {
        let base = tempfile::tempdir().expect("tempdir");
        let ctx = context();
        let relative = DirSource
            .resolve(
                &SourceSpec::Dir {
                    path: "relative/dir".to_owned(),
                },
                &ctx,
            )
            .await;
        assert!(
            matches!(relative, Err(SourceError::InvalidSpec { .. })),
            "{relative:?}"
        );
        let missing = DirSource
            .resolve(&dir_spec(&base.path().join("missing")), &ctx)
            .await;
        assert!(
            matches!(missing, Err(SourceError::NotFound { .. })),
            "{missing:?}"
        );
        let file = base.path().join("file.txt");
        std::fs::write(&file, b"x").expect("file");
        let not_a_dir = DirSource.resolve(&dir_spec(&file), &ctx).await;
        assert!(
            matches!(not_a_dir, Err(SourceError::InvalidSpec { .. })),
            "{not_a_dir:?}"
        );
        // A folder removed between preview and fetch.
        let staging = base.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging");
        let gone = DirSource
            .fetch(
                &dir_spec(&base.path().join("gone")),
                &ResolvedSource::Dir {
                    path: base.path().join("gone").to_string_lossy().into_owned(),
                },
                &staging,
                &ctx,
            )
            .await;
        assert!(
            matches!(gone, Err(SourceError::NotFound { .. })),
            "{gone:?}"
        );
        assert!(listing(&staging).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dir_symlink_leaving_the_folder_is_refused() {
        let base = tempfile::tempdir().expect("tempdir");
        let (src, staging) = fixture(base.path());
        std::fs::write(base.path().join("outside.txt"), b"secret").expect("outside");
        std::os::unix::fs::symlink("../outside.txt", src.join("link")).expect("symlink");
        let outcome = stage(&src, &staging).await;
        assert!(
            matches!(outcome, Err(SourceError::Unpack(_))),
            "{outcome:?}"
        );
        assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
    }

    #[tokio::test]
    async fn dir_update_check_is_not_checked() {
        let provenance = SourceProvenance {
            spec: SourceSpec::Dir {
                path: "/nowhere/codeg-ext-missing".to_owned(),
            },
            input: "/nowhere/codeg-ext-missing".to_owned(),
            resolved: ResolvedSource::Dir {
                path: "/nowhere/codeg-ext-missing".to_owned(),
            },
        };
        let check = DirSource
            .check_update(&provenance, &context())
            .await
            .expect("check");
        assert_eq!(check, UpdateCheck::NotChecked);
    }
}
