//! `codeg-cli extension pack` (extensions plan §9.2, §3.1): validates the
//! package (as `validate`), then either writes the zip SRN takes (every
//! file of the package, paths `/`-separated, execute bits kept, no
//! `.git/`), or with `--npm TARBALL` checks that an `npm pack` result
//! holds, under `package/`, every file the manifest needs to run (`files`
//! or `bundleDependencies` forgotten is the usual mistake). Prints the
//! contentSha256 either way. Offline. Stream C1.

use std::path::{Path, PathBuf};

use codeg_extension::ids::ContentSha256;
use serde::Serialize;

use crate::args::GlobalArgs;
use crate::Failure;

use super::{not_implemented, PackArgs};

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
pub fn run(global: &GlobalArgs, args: &PackArgs) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C1)
    let _ = (global, args);
    Err(not_implemented("C1"))
}

/// Writes the zip of the package in `dir` to `out`. Blocking.
pub fn write_zip(dir: &Path, out: &Path) -> Result<PackSummary, Failure> {
    // NOT_IMPLEMENTED(C1)
    let _ = (dir, out);
    Err(not_implemented("C1"))
}

/// Checks an `npm pack` tarball against the package in `dir`. Blocking.
pub fn check_npm_tarball(dir: &Path, tarball: &Path) -> Result<PackSummary, Failure> {
    // NOT_IMPLEMENTED(C1)
    let _ = (dir, tarball);
    Err(not_implemented("C1"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "C1: pending"]
    fn pack_zip_hashes_like_the_folder() {
        // Unpacking the written zip with codeg_extension::unpack gives the
        // same contentSha256 as the folder, execute bits included.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn pack_refuses_an_invalid_package() {
        // A manifest error: no zip written, exit 1.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn pack_npm_tarball_missing_runtime_file_is_reported() {
        // A tarball without dist/index.js: `missing` lists it, exit 1.
    }
}
