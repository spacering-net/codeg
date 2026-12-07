//! Test-only source address overrides (plan §11.4.1 "测试用的来源地址覆盖",
//! `plan/deltas.md` D29).
//!
//! FX and the end-to-end runs point a real codeg-server at local fake
//! services. Like `CODEG_SRN_ORIGIN` (the SRN override, read by
//! `codeg-harness`), these variables are honored only in debug builds and in
//! builds with this crate's `test-utils` feature; a release build ignores
//! them.
//!
//! | Variable | Replaces |
//! |---|---|
//! | `CODEG_EXT_GITHUB_API_BASE` | `https://api.github.com` |
//! | `CODEG_EXT_GITHUB_CODELOAD_BASE` | `https://codeload.github.com` |
//! | `CODEG_EXT_NPM_REGISTRY` | the configured npm registry |
//! | `CODEG_SRN_ORIGIN` (existing) | `https://spacering.net` |

/// Overrides the GitHub REST API base.
pub const GITHUB_API_BASE_ENV: &str = "CODEG_EXT_GITHUB_API_BASE";

/// Overrides the GitHub source tarball host.
pub const GITHUB_CODELOAD_BASE_ENV: &str = "CODEG_EXT_GITHUB_CODELOAD_BASE";

/// Overrides the npm registry.
pub const NPM_REGISTRY_ENV: &str = "CODEG_EXT_NPM_REGISTRY";

/// SRN's origin override, honored by `codeg-harness` itself.
pub const SRN_ORIGIN_ENV: &str = "CODEG_SRN_ORIGIN";

/// GitHub's REST API.
pub const GITHUB_API_BASE: &str = "https://api.github.com";

/// GitHub's source tarball host.
pub const GITHUB_CODELOAD_BASE: &str = "https://codeload.github.com";

/// Whether this build honors the override variables.
pub const OVERRIDES_HONORED: bool = cfg!(any(debug_assertions, feature = "test-utils"));

/// Source addresses replaced for tests. Values have no trailing `/`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceOverrides {
    /// Replaces [`GITHUB_API_BASE`].
    pub github_api_base: Option<String>,
    /// Replaces [`GITHUB_CODELOAD_BASE`].
    pub github_codeload_base: Option<String>,
    /// Replaces the npm registry.
    pub npm_registry: Option<String>,
}

impl SourceOverrides {
    /// The overrides from the environment, or none in a release build.
    pub fn from_env() -> Self {
        if !OVERRIDES_HONORED {
            return Self::default();
        }
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// The overrides `lookup` gives for the variable names, whatever the
    /// build (tests pass a map instead of touching the environment). A value
    /// that is not an `http(s)://` URL is ignored.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let read = |name: &str| {
            let value = lookup(name)?;
            let value = value.trim().trim_end_matches('/');
            let lower = value.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                Some(value.to_owned())
            } else {
                if !value.is_empty() {
                    tracing::warn!(
                        target: "codeg_lib::extensions::install",
                        variable = name,
                        "ignoring a source override that is not an http(s) URL"
                    );
                }
                None
            }
        };
        Self {
            github_api_base: read(GITHUB_API_BASE_ENV),
            github_codeload_base: read(GITHUB_CODELOAD_BASE_ENV),
            npm_registry: read(NPM_REGISTRY_ENV),
        }
    }

    /// The source tarball host to use for github.com.
    pub fn codeload_base(&self) -> String {
        self.github_codeload_base
            .clone()
            .unwrap_or_else(|| GITHUB_CODELOAD_BASE.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn overrides_read_from_a_lookup() {
        let vars: BTreeMap<&str, &str> = [
            (GITHUB_API_BASE_ENV, "http://127.0.0.1:9000/"),
            (GITHUB_CODELOAD_BASE_ENV, "not a url"),
            (NPM_REGISTRY_ENV, " https://127.0.0.1:9001 "),
        ]
        .into_iter()
        .collect();
        let overrides =
            SourceOverrides::from_lookup(|name| vars.get(name).map(|v| (*v).to_owned()));
        assert_eq!(
            overrides.github_api_base.as_deref(),
            Some("http://127.0.0.1:9000")
        );
        assert_eq!(overrides.github_codeload_base, None);
        assert_eq!(overrides.codeload_base(), GITHUB_CODELOAD_BASE);
        assert_eq!(
            overrides.npm_registry.as_deref(),
            Some("https://127.0.0.1:9001")
        );
        const { assert!(OVERRIDES_HONORED, "test builds honor overrides") };
    }
}
