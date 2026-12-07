//! A directory on the backend's machine (extensions plan §10.1 "本机目录").
//! Stream I4.
//!
//! Installing from a directory copies it as a snapshot
//! (`codeg_extension::unpack::copy_dir_snapshot` into the staging
//! directory; never a link, that is §9.3's local development). The copy is
//! what is hashed and installed; later changes in the directory do not
//! touch the installed copy. Execute bits come from the disk (Unix). No
//! network: allowed even with `CODEG_HARNESS=off` (D39). Update checks:
//! `NotChecked` ("reinstall from directory" compares tree hashes).

use std::path::Path;

use async_trait::async_trait;
use codeg_extension::install::{
    ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceProvenance, SourceSpec,
    StagedPackage, UpdateCheck,
};
use codeg_extension::ExtError;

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
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        // NOT_IMPLEMENTED(I4)
        let _ = (spec, ctx);
        Err(ExtError::not_implemented("I4").into())
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        // NOT_IMPLEMENTED(I4)
        let _ = (spec, resolved, staging, ctx);
        Err(ExtError::not_implemented("I4").into())
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        // NOT_IMPLEMENTED(I4)
        let _ = (provenance, ctx);
        Err(ExtError::not_implemented("I4").into())
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn dir_install_is_a_snapshot_copy() {
        // §11.10 本机目录 "复制的是快照": fetch copies the folder into
        // staging; the staged root is not the folder and holds the same tree
        // hash.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn dir_later_changes_do_not_affect_the_installed_copy() {
        // §11.10 本机目录 "之后改动目录不影响已安装的那份": after staging,
        // edit and delete files in the source folder: the staged tree is
        // unchanged.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn dir_relative_or_missing_path_is_refused() {
        // A relative path or a missing directory: InvalidSpec / NotFound.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn dir_symlink_leaving_the_folder_is_refused() {
        // A symlink pointing outside the folder: Unpack (not copied).
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn dir_update_check_is_not_checked() {
        // check_update is NotChecked without touching the disk.
    }
}
