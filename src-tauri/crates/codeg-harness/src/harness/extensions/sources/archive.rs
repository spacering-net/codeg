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

use std::path::Path;

use async_trait::async_trait;
use codeg_extension::install::{
    ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceProvenance, SourceSpec,
    StagedPackage, UpdateCheck,
};
use codeg_extension::ExtError;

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
    async fn archive_with_sha256_must_match() {
        // §11.10 压缩包 "带 sha256": `…/x.zip#sha256=<right>` installs with
        // pinned: true; a wrong hash is Integrity and staging stays empty.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn archive_without_sha256_pins_the_first_download() {
        // §11.10 压缩包 "不带": the resolved source records the download's
        // sha256 (pinned: false in Integrity); confirm commits those bytes.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn archive_path_traversal_is_refused() {
        // §11.10 解包安全 "路径穿越": a zip entry `../evil` (and an absolute
        // path): Unpack; nothing written outside staging.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn archive_symlink_out_of_package_is_refused() {
        // §11.10 解包安全 "符号链接": a tar symlink to /etc/passwd or
        // ../x: Unpack.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn archive_tgz_and_zip_both_unpack() {
        // The same package as .tgz and .zip: the same tree hash; a single
        // top directory is entered.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn archive_http_urls_are_allowed() {
        // A plain http:// URL on 127.0.0.1 installs (no allow-list).
    }
}
