//! HTTPS index files (plan §10.1 "索引格式").
//!
//! An index lists extensions and, per version, where to get the package:
//!
//! ```json
//! {
//!   "format": 1,
//!   "name": "ACME internal extensions",
//!   "extensions": [{
//!     "id": "acme.linear-board",
//!     "title": { "en": "Linear board" },
//!     "description": { "en": "…" },
//!     "icon": "https://…/icon.png",
//!     "versions": [
//!       { "version": "1.2.0", "source": { "npm": "@acme/linear-board@1.2.0" } },
//!       { "version": "1.1.0", "source": { "github": "acme/linear-board#v1.1.0" } },
//!       { "version": "1.0.0", "source": { "archive": "https://…/1.0.0.zip", "sha256": "…" } }
//!     ]
//!   }]
//! }
//! ```
//!
//! The package an entry points at must have the entry's `id` and `version`,
//! or the install is refused (that guards against a mistaken index, not an
//! untrusted one). Unknown fields are ignored; a `format` other than 1 is
//! refused. The list of indexes a backend uses ([`IndexSubscription`]) is
//! kept in its system settings (`plan/deltas.md` D41).

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::ExtensionId;
use crate::manifest::PackageVersion;
use crate::text::LocalizedText;

use super::source::{parse_source_input, IndexExpectation, SourceSpec};

/// The index format this Codeg reads.
pub const INDEX_FORMAT: u32 = 1;

/// Why an index cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    /// Not JSON, or not the index shape.
    #[error("not an extension index: {message}")]
    Invalid {
        /// The parser's message.
        message: String,
    },
    /// A newer index format.
    #[error("index format {format} needs a newer Codeg")]
    NewerFormat {
        /// The format found.
        format: u32,
    },
    /// Two entries with the same id.
    #[error("the index lists {id} twice")]
    DuplicateEntry {
        /// The id.
        id: String,
    },
    /// An entry's source is not exactly one of `npm`, `github`, `archive`, or
    /// cannot be parsed.
    #[error("{id} {version}: {message}")]
    InvalidSource {
        /// The entry's id.
        id: String,
        /// The version.
        version: String,
        /// What is wrong.
        message: String,
    },
}

/// An index file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexFile {
    /// [`INDEX_FORMAT`].
    pub format: u32,
    /// The index's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its extensions.
    #[serde(default)]
    pub extensions: Vec<IndexEntry>,
}

impl IndexFile {
    /// The entry for `id`.
    pub fn entry(&self, id: &ExtensionId) -> Option<&IndexEntry> {
        self.extensions.iter().find(|entry| &entry.id == id)
    }
}

/// One extension in an index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexEntry {
    /// The manifest id its packages have.
    pub id: ExtensionId,
    /// Display name.
    pub title: LocalizedText,
    /// Description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// An icon URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Its versions, any order.
    #[serde(default)]
    pub versions: Vec<IndexVersion>,
}

impl IndexEntry {
    /// The highest version (SemVer precedence).
    pub fn latest(&self) -> Option<&IndexVersion> {
        self.versions
            .iter()
            .max_by(|a, b| a.version.cmp_precedence(&b.version))
    }

    /// The given version.
    pub fn version(&self, version: &PackageVersion) -> Option<&IndexVersion> {
        self.versions
            .iter()
            .find(|candidate| &candidate.version == version)
    }
}

/// One version of an indexed extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexVersion {
    /// The manifest version the package has.
    pub version: PackageVersion,
    /// Where to get it.
    pub source: IndexSource,
}

/// Where an indexed version's package comes from: exactly one of `npm`,
/// `github` and `archive` (with an optional `sha256`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexSource {
    /// `@scope/pkg@1.2.0` (an exact version is expected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    /// `owner/repo[/subdir][#ref]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    /// An archive URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<String>,
    /// The archive's SHA-256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl IndexSource {
    /// The spec to fetch, or why it is not one.
    pub fn to_spec(&self) -> Result<SourceSpec, String> {
        match (&self.npm, &self.github, &self.archive) {
            (Some(npm), None, None) if self.sha256.is_none() => {
                parse_source_input(&format!("npm:{npm}")).map_err(|error| error.to_string())
            }
            (None, Some(github), None) if self.sha256.is_none() => {
                parse_source_input(&format!("github:{github}")).map_err(|error| error.to_string())
            }
            (None, None, Some(archive)) => {
                let spec = parse_source_input(archive).map_err(|error| error.to_string())?;
                match spec {
                    SourceSpec::Archive { url, sha256 } => {
                        let pinned = match (&self.sha256, sha256) {
                            (Some(given), _) => {
                                let ok = given.len() == 64
                                    && given.bytes().all(|b| b.is_ascii_hexdigit());
                                if !ok {
                                    return Err("`sha256` needs 64 hex digits".to_owned());
                                }
                                Some(given.to_ascii_lowercase())
                            }
                            (None, from_url) => from_url,
                        };
                        Ok(SourceSpec::Archive {
                            url,
                            sha256: pinned,
                        })
                    }
                    _ => Err("`archive` must be an http(s) URL of an archive".to_owned()),
                }
            }
            _ => Err(
                "a source is exactly one of `npm`, `github` and `archive` (`sha256` only with `archive`)"
                    .to_owned(),
            ),
        }
    }
}

/// Parses and checks an index: JSON, format 1, no repeated entry. Whether a
/// version's source is usable is decided per version where it is used
/// ([`entry_spec`], [`IndexSource::to_spec`]), so one badly written version
/// does not hide the rest of the index.
pub fn parse_index(bytes: &[u8]) -> Result<IndexFile, IndexError> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| IndexError::Invalid {
            message: error.to_string(),
        })?;
    if let Some(format) = value.get("format").and_then(serde_json::Value::as_u64) {
        if format > u64::from(INDEX_FORMAT) {
            return Err(IndexError::NewerFormat {
                format: u32::try_from(format).unwrap_or(u32::MAX),
            });
        }
    }
    let index: IndexFile = serde_json::from_value(value).map_err(|error| IndexError::Invalid {
        message: error.to_string(),
    })?;
    if index.format != INDEX_FORMAT {
        return Err(IndexError::Invalid {
            message: format!("format must be {INDEX_FORMAT}"),
        });
    }
    let mut seen = BTreeSet::new();
    for entry in &index.extensions {
        if !seen.insert(entry.id.as_str()) {
            return Err(IndexError::DuplicateEntry {
                id: entry.id.to_string(),
            });
        }
    }
    Ok(index)
}

/// The spec that installs `version` of `entry` from the index at
/// `index_url`: an index delegation whose package must match the entry.
pub fn entry_spec(
    index_url: &str,
    entry: &IndexEntry,
    version: &IndexVersion,
) -> Result<SourceSpec, IndexError> {
    let inner = version
        .source
        .to_spec()
        .map_err(|message| IndexError::InvalidSource {
            id: entry.id.to_string(),
            version: version.version.to_string(),
            message,
        })?;
    Ok(SourceSpec::Index {
        index_url: index_url.to_owned(),
        inner: Box::new(inner),
        expect: IndexExpectation {
            id: entry.id.clone(),
            version: version.version.clone(),
        },
    })
}

/// An index URL as the interface and messages show it: scheme, host, port
/// and path only, never its user, password, query or fragment (any may carry
/// a credential, e.g. GitLab's `?private_token=`). Read with the same URL
/// parser the backend fetches with, so the host shown is the one fetched.
pub fn shown_index_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or_default();
            match parsed.port() {
                Some(port) => format!("{}://{host}:{port}{}", parsed.scheme(), parsed.path()),
                None => format!("{}://{host}{}", parsed.scheme(), parsed.path()),
            }
        }
        Err(_) => "an index URL that does not parse".to_owned(),
    }
}

/// An index a backend follows (kept in its system settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexSubscription {
    /// The index's URL (`http://` allowed; the interface marks it
    /// "unencrypted").
    pub url: String,
    /// The name to show, when the user gave one (else the index's own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The index's own `name` as of its last successful fetch, kept so the
    /// index is named before this run fetched it (the fetches themselves are
    /// only kept in memory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_name: Option<String>,
    /// When it was added (ms since the epoch).
    pub added_at_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::source::NpmSelector;
    use serde_json::json;

    #[test]
    fn index_url_is_shown_without_credentials() {
        for (url, shown) in [
            (
                "https://me:pw@gitlab.acme.dev/codeg/index/-/raw/main/index.json?private_token=s3cret#x",
                "https://gitlab.acme.dev/codeg/index/-/raw/main/index.json",
            ),
            (
                "https://ext.acme.dev/index.json",
                "https://ext.acme.dev/index.json",
            ),
            ("http://a@b@10.0.4.7:8080?t=1", "http://10.0.4.7:8080/"),
            // The path may hold an `@`; only the authority's is dropped.
            (
                "https://ext.acme.dev/@acme/index.json",
                "https://ext.acme.dev/@acme/index.json",
            ),
            // Spellings the fetch reads differently from the text: the
            // host shown is the one fetched, without the credentials.
            (
                "https:///me:pw@example.com/index.json",
                "https://example.com/index.json",
            ),
            (
                "https://one.example\\@two.example/index.json",
                "https://one.example/@two.example/index.json",
            ),
            ("not a url?token=1", "an index URL that does not parse"),
        ] {
            assert_eq!(shown_index_url(url), shown, "{url}");
        }
    }

    fn sample() -> serde_json::Value {
        json!({
            "format": 1,
            "name": "ACME",
            "extensions": [{
                "id": "acme.linear-board",
                "title": { "en": "Linear board" },
                "icon": "https://example.com/icon.png",
                "versions": [
                    { "version": "1.2.0", "source": { "npm": "@acme/linear-board@1.2.0" } },
                    { "version": "1.1.0", "source": { "github": "acme/linear-board#v1.1.0" } },
                    { "version": "1.0.0", "source": { "archive": "https://example.com/1.0.0.zip", "sha256": "A".repeat(64) } }
                ],
                "unknownField": true
            }]
        })
    }

    #[test]
    fn index_parses_the_plan_example() {
        let index = parse_index(sample().to_string().as_bytes()).expect("index");
        let entry = index
            .entry(&"acme.linear-board".parse().expect("id"))
            .expect("entry");
        assert_eq!(
            entry.latest().map(|v| v.version.to_string()).as_deref(),
            Some("1.2.0")
        );
        let spec =
            entry_spec("https://example.com/index.json", entry, &entry.versions[0]).expect("spec");
        let SourceSpec::Index { inner, expect, .. } = spec else {
            panic!("index spec");
        };
        assert_eq!(expect.version.to_string(), "1.2.0");
        assert!(matches!(
            *inner,
            SourceSpec::Npm {
                selector: NpmSelector::Exact { .. },
                ..
            }
        ));
        assert_eq!(
            entry.versions[2].source.to_spec().expect("archive"),
            SourceSpec::Archive {
                url: "https://example.com/1.0.0.zip".to_owned(),
                sha256: Some("a".repeat(64))
            }
        );
    }

    #[test]
    fn index_rejects_bad_files() {
        assert!(matches!(
            parse_index(b"nope"),
            Err(IndexError::Invalid { .. })
        ));
        let mut newer = sample();
        newer["format"] = json!(2);
        assert_eq!(
            parse_index(newer.to_string().as_bytes()),
            Err(IndexError::NewerFormat { format: 2 })
        );
        let mut duplicate = sample();
        let entry = duplicate["extensions"][0].clone();
        duplicate["extensions"]
            .as_array_mut()
            .expect("array")
            .push(entry);
        assert!(matches!(
            parse_index(duplicate.to_string().as_bytes()),
            Err(IndexError::DuplicateEntry { .. })
        ));
        // One version with an unusable source does not hide the index: the
        // version is refused where it is used.
        let mut two_sources = sample();
        two_sources["extensions"][0]["versions"][0]["source"]["github"] = json!("acme/x");
        let index = parse_index(two_sources.to_string().as_bytes()).expect("index");
        let entry = &index.extensions[0];
        assert!(matches!(
            entry_spec("https://example.com/index.json", entry, &entry.versions[0]),
            Err(IndexError::InvalidSource { .. })
        ));
        assert!(entry_spec("https://example.com/index.json", entry, &entry.versions[1]).is_ok());
    }
}
