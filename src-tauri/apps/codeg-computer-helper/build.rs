fn main() {
    // `helper::SOURCE_FINGERPRINT`, which a development codeg compares with
    // the value its own build script computes over the same sources (see
    // `build_support/helper_fingerprint.rs`). The workspace root is two levels
    // up from this package.
    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default(),
    );
    let workspace_root = manifest_dir
        .ancestors()
        .nth(2)
        .unwrap_or(&manifest_dir)
        .to_path_buf();
    fingerprint_helper_sources(&workspace_root);
}

include!("../../build_support/helper_fingerprint.rs");
