//! Where packages come from (plan §10.1): what the user typed
//! ([`parse_source_input`] → [`SourceSpec`]), what it resolved to
//! ([`ResolvedSource`]), what was downloaded ([`StagedPackage`]), and the
//! [`Source`] / [`SourceRegistry`] traits the sources (streams I1–I5)
//! implement.
//!
//! The flow (plan §10.3): preview resolves the spec and fetches the package
//! into a staging directory; confirm commits exactly those staged bytes
//! (never downloads again) after re-resolving a *movable* spec and refusing
//! when it moved ([`ResolvedSource::is_movable`]).

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::ExtError;
use crate::grants::{consent_sha256, GrantSet};
use crate::ids::{ConsentSha256, ContentSha256, ExtensionId};
use crate::manifest::{
    load_package, HostCompat, Manifest, ManifestError, ManifestIssue, PackageRules, PackageVersion,
};
use crate::tree_hash::{check_package_path, ExecutableBits};
use crate::unpack::UnpackError;

use super::credentials::CredentialError;
use super::record::InstallChannel;

/// The default host of a GitHub source.
pub const GITHUB_HOST: &str = "github.com";

/// The kinds of source.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    /// SRN, the official extension center.
    Srn,
    /// An npm package.
    Npm,
    /// A GitHub (or GitHub Enterprise) repository.
    Github,
    /// A directory on the backend's machine, copied as a snapshot.
    Dir,
    /// An archive URL (`.zip`, `.tgz`).
    Archive,
    /// An entry of an HTTPS index, pointing at one of the others.
    Index,
}

impl SourceKind {
    /// Official (SRN) or self-installed.
    pub const fn channel(self) -> InstallChannel {
        match self {
            SourceKind::Srn => InstallChannel::Official,
            _ => InstallChannel::SelfInstalled,
        }
    }

    /// Whether installing from it needs the network. (`CODEG_HARNESS=off`
    /// refuses only `Srn`, `plan/deltas.md` D39 as revised; the installer
    /// decides that, not this.)
    pub const fn uses_network(self) -> bool {
        !matches!(self, SourceKind::Dir)
    }
}

/// An npm version selector.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NpmSelector {
    /// An exact version: never moves, never offered updates.
    Exact {
        /// The version.
        version: PackageVersion,
    },
    /// A dist-tag (`latest` when the user wrote none): moves; updates follow
    /// it.
    Tag {
        /// The tag.
        tag: String,
    },
}

impl Default for NpmSelector {
    fn default() -> Self {
        NpmSelector::Tag {
            tag: "latest".to_owned(),
        }
    }
}

/// What an index entry promises about the package it points at; the package
/// must match or the install is refused ("索引与包不一致").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexExpectation {
    /// The manifest `id` the package must have.
    pub id: ExtensionId,
    /// The manifest `version` it must have.
    pub version: PackageVersion,
}

impl IndexExpectation {
    /// Whether `manifest` is the promised package.
    pub fn matches(&self, manifest: &Manifest) -> bool {
        manifest.id == self.id && manifest.version == self.version
    }
}

/// Where a package comes from, normalized.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SourceSpec {
    /// SRN: an item picked in the discovery page.
    Srn {
        /// `publisher/name`.
        item_ref: String,
        /// A revision, or `None` for the latest.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
    },
    /// An npm package.
    Npm {
        /// `name` or `@scope/name`.
        package: String,
        /// Which version.
        #[serde(default)]
        selector: NpmSelector,
    },
    /// A GitHub repository, optionally a subdirectory of it.
    Github {
        /// `github.com` or a GitHub Enterprise host.
        host: String,
        /// The owner.
        owner: String,
        /// The repository (without `.git`).
        repo: String,
        /// The package's directory inside the repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subdir: Option<String>,
        /// A branch, tag or commit; `None` for the default branch or, when it
        /// has a `codeg-extension.zip` asset, the latest release.
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        git_ref: Option<String>,
    },
    /// A directory on the backend's machine (absolute path).
    Dir {
        /// The path as written.
        path: String,
    },
    /// An archive URL.
    Archive {
        /// The URL without the `#sha256=` fragment.
        url: String,
        /// Expected SHA-256 of the download (from `#sha256=` or an index).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
    },
    /// An index entry: resolve and fetch `inner`, then require the package
    /// to be `expect`.
    Index {
        /// The index's URL.
        index_url: String,
        /// Where the entry's package comes from.
        inner: Box<SourceSpec>,
        /// What the entry promises.
        expect: IndexExpectation,
    },
}

impl SourceSpec {
    /// The kind of source.
    pub fn kind(&self) -> SourceKind {
        match self {
            SourceSpec::Srn { .. } => SourceKind::Srn,
            SourceSpec::Npm { .. } => SourceKind::Npm,
            SourceSpec::Github { .. } => SourceKind::Github,
            SourceSpec::Dir { .. } => SourceKind::Dir,
            SourceSpec::Archive { .. } => SourceKind::Archive,
            SourceSpec::Index { .. } => SourceKind::Index,
        }
    }

    /// Official or self-installed.
    pub fn channel(&self) -> InstallChannel {
        self.kind().channel()
    }
}

impl fmt::Display for SourceSpec {
    /// The spec in the form a user types it (`npm:`, `github:`, a URL or a
    /// path; SRN and index entries get a descriptive form that
    /// [`parse_source_input`] does not read, an index's URL without its
    /// credentials: [`super::index::shown_index_url`]).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SourceSpec::Srn { item_ref, revision } => match revision {
                Some(revision) => write!(f, "srn:{item_ref}@{revision}"),
                None => write!(f, "srn:{item_ref}"),
            },
            SourceSpec::Npm { package, selector } => match selector {
                NpmSelector::Exact { version } => write!(f, "npm:{package}@{version}"),
                NpmSelector::Tag { tag } if tag == "latest" => write!(f, "npm:{package}"),
                NpmSelector::Tag { tag } => write!(f, "npm:{package}@{tag}"),
            },
            SourceSpec::Github {
                host,
                owner,
                repo,
                subdir,
                git_ref,
            } => {
                if host == GITHUB_HOST {
                    write!(f, "github:{owner}/{repo}")?;
                    if let Some(subdir) = subdir {
                        write!(f, "/{subdir}")?;
                    }
                    if let Some(git_ref) = git_ref {
                        write!(f, "#{git_ref}")?;
                    }
                    Ok(())
                } else {
                    write!(f, "https://{host}/{owner}/{repo}")?;
                    match (git_ref, subdir) {
                        (Some(git_ref), Some(subdir)) => write!(f, "/tree/{git_ref}/{subdir}"),
                        (Some(git_ref), None) => write!(f, "/tree/{git_ref}"),
                        _ => Ok(()),
                    }
                }
            }
            SourceSpec::Dir { path } => f.write_str(path),
            SourceSpec::Archive { url, sha256 } => match sha256 {
                Some(sha256) => write!(f, "{url}#sha256={sha256}"),
                None => f.write_str(url),
            },
            SourceSpec::Index {
                index_url, expect, ..
            } => write!(
                f,
                "index:{}#{}@{}",
                super::index::shown_index_url(index_url),
                expect.id,
                expect.version
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Parsing what the user typed
// ---------------------------------------------------------------------------

/// Input that is not a recognizable source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot use {input:?} as an extension source: {reason}")]
pub struct SourceParseError {
    /// The input, cut to 256 characters.
    pub input: String,
    /// Why.
    pub reason: &'static str,
}

/// Why an `index:` input is refused, and what works instead.
const INDEX_INPUT_REASON: &str = "index entries are not installed by typing them: pick the entry \
     in the discovery page (Extensions → Discover, the index as the source), or install the \
     source the entry lists (its npm:, github: or archive URL) directly";

/// Longest npm package name (npm's own limit).
const MAX_NPM_NAME_LEN: usize = 214;

fn is_npm_name_part(part: &str) -> bool {
    let bytes = part.as_bytes();
    !bytes.is_empty()
        && !matches!(bytes[0], b'.' | b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Whether `name` is an npm package name: `name` or `@scope/name`, made of
/// letters, digits, `-`, `.`, `_`, `~`, not starting with `.` or `_`, at most
/// 214 characters.
pub fn is_npm_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NPM_NAME_LEN {
        return false;
    }
    match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, bare)) => is_npm_name_part(scope) && is_npm_name_part(bare),
            None => false,
        },
        None => is_npm_name_part(name),
    }
}

/// Whether `tag` can be an npm dist-tag: npm refuses tags that read as a
/// version range, so one starting with a digit (or `v` and a digit) is a
/// range written by mistake.
fn is_dist_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let looks_like_version = match bytes {
        [first, ..] if first.is_ascii_digit() => true,
        [b'v', second, ..] if second.is_ascii_digit() => true,
        _ => false,
    };
    !tag.is_empty()
        && tag.len() <= 128
        && !looks_like_version
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

/// Splits `name[@selector]` (a scope's leading `@` is not a separator).
fn parse_npm(spec: &str) -> Result<(String, NpmSelector), &'static str> {
    let (name, selector) = match spec.rfind('@') {
        Some(at) if at > 0 => (&spec[..at], Some(&spec[at + 1..])),
        _ => (spec, None),
    };
    if !is_npm_package_name(name) {
        return Err("not an npm package name");
    }
    let selector = match selector {
        None => NpmSelector::default(),
        Some("") => return Err("nothing after `@`"),
        Some(text) => match PackageVersion::parse(text) {
            Ok(version) => NpmSelector::Exact { version },
            Err(_) if is_dist_tag(text) => NpmSelector::Tag {
                tag: text.to_owned(),
            },
            Err(_) => return Err(
                "use an exact version (`@1.2.3`) or a dist-tag (`@next`); ranges are not supported",
            ),
        },
    };
    Ok((name.to_owned(), selector))
}

fn is_github_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner.len() <= 100
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

fn github_repo(repo: &str) -> Option<String> {
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let ok = !repo.is_empty()
        && repo != "."
        && repo != ".."
        && repo.len() <= 100
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then(|| repo.to_owned())
}

fn check_git_ref(git_ref: &str) -> bool {
    !git_ref.is_empty()
        && git_ref.len() <= 255
        && !git_ref.starts_with('-')
        && !git_ref.contains("..")
        && git_ref.chars().all(|c| {
            !c.is_control() && !matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
}

fn subdir_of(segments: &[&str]) -> Result<Option<String>, &'static str> {
    let parts: Vec<&str> = segments
        .iter()
        .copied()
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Ok(None);
    }
    let joined = parts.join("/");
    check_package_path(&joined).map_err(|_| "the subdirectory is not a valid relative path")?;
    Ok(Some(joined))
}

/// `github:owner/repo[/subdir][#ref]`.
fn parse_github_short(rest: &str) -> Result<SourceSpec, &'static str> {
    let (path, git_ref) = match rest.split_once('#') {
        Some((path, git_ref)) => (path, Some(git_ref)),
        None => (rest, None),
    };
    let segments: Vec<&str> = path.split('/').collect();
    let (Some(owner), Some(repo)) = (segments.first(), segments.get(1)) else {
        return Err("expected `github:owner/repo`");
    };
    if !is_github_owner(owner) {
        return Err("not a GitHub owner");
    }
    let repo = github_repo(repo).ok_or("not a GitHub repository name")?;
    let git_ref = match git_ref {
        Some(git_ref) if check_git_ref(git_ref) => Some(git_ref.to_owned()),
        Some(_) => return Err("not a git ref"),
        None => None,
    };
    Ok(SourceSpec::Github {
        host: GITHUB_HOST.to_owned(),
        owner: (*owner).to_owned(),
        repo,
        subdir: subdir_of(&segments[2..])?,
        git_ref,
    })
}

/// Splits `scheme://host/path?query#fragment` without a URL library.
struct UrlParts<'a> {
    host: &'a str,
    path: &'a str,
    fragment: Option<&'a str>,
}

fn split_url(url: &str) -> Option<UrlParts<'_>> {
    let (_, rest) = url.split_once("://")?;
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (rest, None),
    };
    let without_query = before_fragment
        .split_once('?')
        .map_or(before_fragment, |(before, _)| before);
    let (host, path) = match without_query.find('/') {
        Some(at) => (&without_query[..at], &without_query[at..]),
        None => (without_query, ""),
    };
    // Drop credentials and the port for host comparisons.
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if host.is_empty() {
        return None;
    }
    Some(UrlParts {
        host,
        path,
        fragment,
    })
}

fn is_archive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".zip") || lower.ends_with(".tgz") || lower.ends_with(".tar.gz")
}

fn parse_url(input: &str) -> Result<SourceSpec, &'static str> {
    let parts = split_url(input).ok_or("not a URL")?;
    let host_name = parts
        .host
        .split(':')
        .next()
        .unwrap_or(parts.host)
        .to_ascii_lowercase();
    let sha256 = match parts.fragment {
        Some(fragment) => match fragment.strip_prefix("sha256=") {
            Some(hex) if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                Some(hex.to_ascii_lowercase())
            }
            Some(_) => return Err("`#sha256=` needs 64 hex digits"),
            None => None,
        },
        None => None,
    };
    let url = input
        .split_once('#')
        .map_or(input, |(url, _)| url)
        .to_owned();
    if is_archive_path(parts.path) {
        return Ok(SourceSpec::Archive { url, sha256 });
    }
    let segments: Vec<&str> = parts
        .path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let github_com = host_name == GITHUB_HOST || host_name == "www.github.com";
    let tree_form = segments.len() >= 4 && segments[2] == "tree";
    if sha256.is_none() && (tree_form || (github_com && segments.len() == 2)) {
        let owner = segments[0];
        if !is_github_owner(owner) {
            return Err("not a GitHub owner");
        }
        let repo = github_repo(segments[1]).ok_or("not a GitHub repository name")?;
        let (git_ref, subdir) = if tree_form {
            // The first segment after `tree/` is the ref; a ref with `/` must
            // use the `github:owner/repo#ref` form.
            let git_ref = segments[3];
            if !check_git_ref(git_ref) {
                return Err("not a git ref");
            }
            (Some(git_ref.to_owned()), subdir_of(&segments[4..])?)
        } else {
            (None, None)
        };
        return Ok(SourceSpec::Github {
            host: if github_com {
                GITHUB_HOST.to_owned()
            } else {
                host_name
            },
            owner: owner.to_owned(),
            repo,
            subdir,
            git_ref,
        });
    }
    // Anything else on http(s) is taken for an archive; its format is told
    // from its first bytes when it arrives.
    Ok(SourceSpec::Archive { url, sha256 })
}

fn is_absolute_path(input: &str) -> bool {
    let bytes = input.as_bytes();
    input.starts_with('/')
        || input.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// Parses what the user typed in the "install extension" box or after
/// `codeg-cli extension install` (plan §10.1):
///
/// | Input | Spec |
/// |---|---|
/// | `npm:@scope/pkg`, `npm:pkg@1.2.3`, `npm:pkg@next`, or a bare package name | [`SourceSpec::Npm`] (no selector: the `latest` dist-tag; ranges are refused) |
/// | `github:owner/repo[/subdir][#ref]` | [`SourceSpec::Github`] on github.com |
/// | `https://github.com/owner/repo`, `https://<host>/owner/repo/tree/<ref>[/<subdir>]` | [`SourceSpec::Github`] (the first segment after `tree/` is the ref) |
/// | `http(s)://…` ending in `.zip`, `.tgz`, `.tar.gz`, or any other URL, optionally `#sha256=<hex>` | [`SourceSpec::Archive`] |
/// | an absolute path (`/…`, `C:\…`, `\\server\…`) | [`SourceSpec::Dir`] |
///
/// SRN items and index entries are picked in the interface and built as
/// specs directly. An `index:` input (how an index entry's spec is shown) is
/// refused with what to do instead (E2E-A S5).
pub fn parse_source_input(input: &str) -> Result<SourceSpec, SourceParseError> {
    let trimmed = input.trim();
    let fail = |reason: &'static str| SourceParseError {
        input: trimmed.chars().take(256).collect(),
        reason,
    };
    if trimmed.is_empty() {
        return Err(fail("it is empty"));
    }
    if trimmed
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("index:"))
    {
        return Err(fail(INDEX_INPUT_REASON));
    }
    if let Some(rest) = trimmed.strip_prefix("npm:") {
        let (package, selector) = parse_npm(rest).map_err(fail)?;
        return Ok(SourceSpec::Npm { package, selector });
    }
    if let Some(rest) = trimmed.strip_prefix("github:") {
        return parse_github_short(rest).map_err(fail);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return parse_url(trimmed).map_err(fail);
    }
    if is_absolute_path(trimmed) {
        return Ok(SourceSpec::Dir {
            path: trimmed.to_owned(),
        });
    }
    if trimmed.contains("://") {
        return Err(fail("only http and https URLs are supported"));
    }
    let (package, selector) = parse_npm(trimmed).map_err(|_| {
        fail("not an npm package, a github: reference, an http(s) URL or an absolute path")
    })?;
    Ok(SourceSpec::Npm { package, selector })
}

// ---------------------------------------------------------------------------
// Resolved sources
// ---------------------------------------------------------------------------

/// What a GitHub ref turned out to be.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GitRefResolution {
    /// No ref given: the default branch.
    DefaultBranch {
        /// Its name.
        name: String,
    },
    /// A branch.
    Branch {
        /// Its name.
        name: String,
    },
    /// A tag.
    Tag {
        /// Its name.
        name: String,
    },
    /// A commit SHA.
    Commit,
    /// No ref given and the latest release has a `codeg-extension.zip`.
    LatestRelease {
        /// The release's tag.
        tag: String,
    },
}

/// A release asset used instead of the source tarball.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAsset {
    /// The asset's file name (`codeg-extension.zip`).
    pub name: String,
    /// Its download URL.
    pub url: String,
    /// Its size, when the API gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// SHA-256 of the download, once fetched (recorded, then pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// What a spec resolved to: enough to download exactly this, to label it,
/// and to notice when the spec has moved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResolvedSource {
    /// An SRN item revision.
    Srn {
        /// SRN's stable item id (what `/resolve` is asked by).
        item_id: String,
        /// `publisher/name` at the time.
        item_ref: String,
        /// The revision.
        revision: u64,
        /// The version label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// The hosted archive's SHA-256.
        archive_sha256: String,
        /// `/resolve`'s `stateSha256` for this revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state_sha256: Option<String>,
    },
    /// An npm package version.
    Npm {
        /// The registry it came from.
        registry: String,
        /// The package name.
        package: String,
        /// The exact version.
        version: PackageVersion,
        /// `dist.tarball`.
        tarball: String,
        /// `dist.integrity` (SRI, e.g. `sha512-…`).
        integrity: String,
    },
    /// A GitHub commit (or a release asset).
    Github {
        /// The host.
        host: String,
        /// The owner.
        owner: String,
        /// The repository.
        repo: String,
        /// The package's subdirectory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subdir: Option<String>,
        /// What the ref was.
        git_ref: GitRefResolution,
        /// The commit SHA.
        commit: String,
        /// The release asset, when one is used instead of the source.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asset: Option<ReleaseAsset>,
    },
    /// A directory snapshot.
    Dir {
        /// The absolute path it was copied from.
        path: String,
    },
    /// An archive URL.
    Archive {
        /// The URL.
        url: String,
        /// The pinned SHA-256 (given, or computed from the first download).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
    },
    /// An index entry.
    Index {
        /// The index's URL.
        index_url: String,
        /// The entry's id.
        id: ExtensionId,
        /// The entry's version.
        version: PackageVersion,
        /// What the entry's source resolved to.
        inner: Box<ResolvedSource>,
    },
}

impl ResolvedSource {
    /// The kind of source.
    pub fn kind(&self) -> SourceKind {
        match self {
            ResolvedSource::Srn { .. } => SourceKind::Srn,
            ResolvedSource::Npm { .. } => SourceKind::Npm,
            ResolvedSource::Github { .. } => SourceKind::Github,
            ResolvedSource::Dir { .. } => SourceKind::Dir,
            ResolvedSource::Archive { .. } => SourceKind::Archive,
            ResolvedSource::Index { .. } => SourceKind::Index,
        }
    }

    /// Whether the spec this came from can point at something else later,
    /// so confirm must resolve it again and compare (plan §3.3 "可变选择器的漂移检查"):
    /// an npm dist-tag (the caller knows whether a tag was written; an npm
    /// resolution is movable unless the spec was exact), a GitHub branch,
    /// default branch or latest release, and an index entry. Directories,
    /// archive URLs and SRN commit the staged bytes and have nothing to
    /// re-resolve: an SRN preview names one revision, checked when it was
    /// staged, and confirm asks SRN nothing (SRN being down after a preview
    /// must not fail the install).
    pub fn is_movable(&self, spec: &SourceSpec) -> bool {
        match (self, spec) {
            (ResolvedSource::Srn { .. }, _) => false,
            (
                ResolvedSource::Npm { .. },
                SourceSpec::Npm {
                    selector: NpmSelector::Exact { .. },
                    ..
                },
            ) => false,
            (ResolvedSource::Npm { .. }, _) => true,
            (ResolvedSource::Github { git_ref, .. }, _) => !matches!(
                git_ref,
                GitRefResolution::Tag { .. } | GitRefResolution::Commit
            ),
            (ResolvedSource::Dir { .. } | ResolvedSource::Archive { .. }, _) => false,
            (ResolvedSource::Index { .. }, _) => true,
        }
    }

    /// Whether a fresh resolution `now` differs from this preview's: then
    /// confirm is refused and the user previews again. `self` may be the
    /// staged resolution, which carries a SHA-256 that only the download
    /// recorded (a release asset's, an archive's without `#sha256=`); a fresh
    /// resolve never has one, so such a digest is left out of the comparison.
    /// A digest both sides carry (given in advance, by an index) is compared.
    pub fn drifted(&self, now: &ResolvedSource) -> bool {
        let mut previewed = self.clone();
        previewed.forget_recorded_digests(now);
        previewed != *now
    }

    /// Drops the SHA-256 this resolution recorded from a download wherever
    /// the fresh resolution `fresh` has none.
    fn forget_recorded_digests(&mut self, fresh: &ResolvedSource) {
        match (self, fresh) {
            (
                ResolvedSource::Github {
                    asset: Some(asset), ..
                },
                ResolvedSource::Github {
                    asset: Some(fresh_asset),
                    ..
                },
            ) => {
                if fresh_asset.sha256.is_none() {
                    asset.sha256 = None;
                }
            }
            (
                ResolvedSource::Archive { sha256, .. },
                ResolvedSource::Archive { sha256: None, .. },
            ) => *sha256 = None,
            (
                ResolvedSource::Index { inner, .. },
                ResolvedSource::Index {
                    inner: fresh_inner, ..
                },
            ) => inner.forget_recorded_digests(fresh_inner),
            _ => {}
        }
    }

    /// A short label of what was resolved: a version, a commit, a revision.
    pub fn label(&self) -> String {
        match self {
            ResolvedSource::Srn {
                revision, version, ..
            } => match version {
                Some(version) => format!("{version} (r{revision})"),
                None => format!("r{revision}"),
            },
            ResolvedSource::Npm { version, .. } => version.to_string(),
            ResolvedSource::Github {
                commit, git_ref, ..
            } => {
                let short: String = commit.chars().take(7).collect();
                match git_ref {
                    GitRefResolution::Branch { name }
                    | GitRefResolution::DefaultBranch { name }
                    | GitRefResolution::Tag { name } => format!("{name} @ {short}"),
                    GitRefResolution::LatestRelease { tag } => format!("{tag} @ {short}"),
                    GitRefResolution::Commit => short,
                }
            }
            ResolvedSource::Dir { path } => path.clone(),
            ResolvedSource::Archive { url, .. } => url.clone(),
            ResolvedSource::Index { version, .. } => version.to_string(),
        }
    }
}

/// Where a package came from, as an install record keeps it: the spec, what
/// the user wrote, and what it resolved to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceProvenance {
    /// The normalized spec (what update checks follow).
    pub spec: SourceSpec,
    /// Exactly what the user typed (or the item reference picked).
    pub input: String,
    /// What it resolved to when installed.
    pub resolved: ResolvedSource,
}

impl SourceProvenance {
    /// The kind of source.
    pub fn kind(&self) -> SourceKind {
        self.spec.kind()
    }

    /// Official or self-installed.
    pub fn channel(&self) -> InstallChannel {
        self.spec.channel()
    }
}

/// How the downloaded bytes were checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Integrity {
    /// SRN: the archive matched the install info's SHA-256, and the tree hash
    /// matched SRN's `contentSha256`.
    SrnArchive {
        /// The archive's SHA-256.
        sha256: String,
    },
    /// npm: the tarball matched `dist.integrity`.
    NpmIntegrity {
        /// The SRI string checked.
        integrity: String,
    },
    /// GitHub: the source tarball of this commit (GitHub publishes no
    /// checksum; the commit pins the content).
    GitCommit {
        /// The commit SHA.
        commit: String,
    },
    /// A downloaded archive (archive URL or release asset).
    ArchiveSha256 {
        /// The download's SHA-256.
        sha256: String,
        /// Whether it was given in advance (`#sha256=`, an index entry) and
        /// matched, rather than computed from this download and pinned.
        pinned: bool,
    },
    /// A directory copied on this machine.
    LocalCopy,
}

/// A package downloaded and unpacked into a staging directory, checked and
/// hashed, waiting for the user's confirmation. Confirm commits these bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct StagedPackage {
    /// The package root (directly holds `codeg-extension.json`), inside the
    /// staging directory the installer gave the source.
    pub root: PathBuf,
    /// Its manifest, checked.
    pub manifest: Manifest,
    /// Its tree hash.
    pub content_sha256: ContentSha256,
    /// Its grant set.
    pub grants: GrantSet,
    /// Its consent fingerprint.
    pub consent_sha256: ConsentSha256,
    /// Files with an execute bit, as the archive (or the copied directory)
    /// had them; the install record keeps this list.
    pub executables: BTreeSet<String>,
    /// What the spec resolved to.
    pub resolved: ResolvedSource,
    /// How the bytes were checked.
    pub integrity: Integrity,
    /// Number of files.
    pub files: u64,
    /// Total size in bytes.
    pub bytes: u64,
    /// Manifest and package warnings.
    pub warnings: Vec<ManifestIssue>,
}

impl StagedPackage {
    /// Checks an unpacked package and computes its hash, grants and consent
    /// fingerprint: the last step of every [`Source::fetch`]. `executables`
    /// is where the execute bits come from (the unpack report's list for an
    /// archive, the disk for a copied directory on Unix). Blocking file I/O.
    pub fn inspect(
        root: &Path,
        executables: ExecutableBits<'_>,
        resolved: ResolvedSource,
        integrity: Integrity,
        host: &HostCompat,
        rules: &PackageRules,
    ) -> Result<StagedPackage, SourceError> {
        let loaded = load_package(root, executables, host, rules)?;
        let grants = loaded.manifest.grants();
        let content_sha256 = loaded.digest.content_sha256.clone();
        let consent_sha256 = consent_sha256(&grants, &content_sha256);
        Ok(StagedPackage {
            root: root.to_path_buf(),
            executables: loaded.digest.executables(),
            files: loaded.digest.files,
            bytes: loaded.digest.bytes,
            manifest: loaded.manifest,
            content_sha256,
            grants,
            consent_sha256,
            resolved,
            integrity,
            warnings: loaded.warnings,
        })
    }
}

/// What an update check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum UpdateCheck {
    /// Nothing newer.
    UpToDate,
    /// Something newer; installing it goes through preview and consent.
    Available {
        /// Its version, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<PackageVersion>,
        /// What it resolves to now.
        resolved: Box<ResolvedSource>,
    },
    /// The source is pinned (exact npm version, tag, commit, archive with a
    /// hash): no updates are offered.
    Pinned,
    /// The source cannot be checked (a directory, an archive URL).
    NotChecked,
}

/// What every source call gets.
#[derive(Debug, Clone)]
pub struct SourceContext {
    /// Cancelled when the user cancels the preview, or the app shuts down.
    pub cancel: CancellationToken,
    /// The Codeg the package must suit.
    pub host: HostCompat,
    /// The platform and, for the official channel, the size limits (the SRN
    /// source fills them in from `/config`).
    pub rules: PackageRules,
}

impl SourceContext {
    /// This Codeg, this platform, no size limits.
    pub fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            host: HostCompat::current(),
            rules: PackageRules::self_installed(),
        }
    }
}

/// Why a source could not resolve, fetch or check a package.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The spec is not one this source handles, or is malformed.
    #[error("invalid source: {message}")]
    InvalidSpec {
        /// Why.
        message: String,
    },
    /// The package, version, ref, entry or file does not exist.
    #[error("not found: {message}")]
    NotFound {
        /// What was looked for.
        message: String,
    },
    /// The network failed or the server answered with an error.
    #[error("network error: {message}")]
    Network {
        /// What happened (no credentials).
        message: String,
    },
    /// The server limits requests (GitHub without an account, …).
    #[error("rate limited: {message}")]
    RateLimited {
        /// When to retry, if the server said.
        retry_after_secs: Option<u64>,
        /// The server's explanation.
        message: String,
    },
    /// The resource needs an account (a private repository or registry).
    #[error("{host} needs an account{}", hint_suffix(.hint))]
    AuthRequired {
        /// The host.
        host: String,
        /// Where in Codeg the user gives it one (the forge settings for
        /// GitHub, "Extension sources" for an npm registry), when the source
        /// knows; shown after the message.
        hint: Option<String>,
    },
    /// Credentials could not be read.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The download does not match its checksum.
    #[error("integrity check failed: expected {expected}, got {actual}")]
    Integrity {
        /// What was expected.
        expected: String,
        /// What arrived.
        actual: String,
    },
    /// An index entry's package is not the one the entry names.
    #[error("the index entry says {expected_id} {expected_version}, the package is {actual_id} {actual_version}")]
    IndexMismatch {
        /// The entry's id.
        expected_id: String,
        /// The entry's version.
        expected_version: String,
        /// The package's id.
        actual_id: String,
        /// The package's version.
        actual_version: String,
    },
    /// A movable spec now resolves to something else than at preview.
    #[error("the source changed since the preview: {message}")]
    Drift {
        /// What changed.
        message: String,
    },
    /// The archive could not be unpacked safely.
    #[error(transparent)]
    Unpack(#[from] UnpackError),
    /// The package is not a valid extension package.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// Local file I/O failed.
    #[error("cannot access {path}: {source}")]
    Io {
        /// The path.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// This source cannot do that (e.g. update checks of a directory).
    #[error("unsupported: {message}")]
    Unsupported {
        /// What.
        message: String,
    },
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

/// `": <hint>"`, or nothing (`SourceError::AuthRequired`'s message).
fn hint_suffix(hint: &Option<String>) -> String {
    hint.as_deref()
        .map(|hint| format!(": {hint}"))
        .unwrap_or_default()
}

impl From<ExtError> for SourceError {
    fn from(error: ExtError) -> Self {
        SourceError::Ext(Box::new(error))
    }
}

impl SourceError {
    /// A stable camelCase code for the interface.
    pub fn code(&self) -> &'static str {
        match self {
            SourceError::InvalidSpec { .. } => "invalidSpec",
            SourceError::NotFound { .. } => "notFound",
            SourceError::Network { .. } => "network",
            SourceError::RateLimited { .. } => "rateLimited",
            SourceError::AuthRequired { .. } => "authRequired",
            SourceError::Credential(_) => "credential",
            SourceError::Integrity { .. } => "integrity",
            SourceError::IndexMismatch { .. } => "indexMismatch",
            SourceError::Drift { .. } => "drift",
            SourceError::Unpack(_) => "unpack",
            SourceError::Manifest(_) => "invalidPackage",
            SourceError::Io { .. } => "io",
            SourceError::Cancelled => "cancelled",
            SourceError::Unsupported { .. } => "unsupported",
            SourceError::Ext(_) => "ext",
        }
    }

    /// The index mismatch error for `expect` and the package's `manifest`.
    pub fn index_mismatch(expect: &IndexExpectation, manifest: &Manifest) -> Self {
        SourceError::IndexMismatch {
            expected_id: expect.id.to_string(),
            expected_version: expect.version.to_string(),
            actual_id: manifest.id.to_string(),
            actual_version: manifest.version.to_string(),
        }
    }
}

/// One kind of source (SRN, npm, GitHub, directory, archive, index).
/// Implementations live in `codeg-harness/harness/extensions/sources/`.
///
/// Every download goes through Codeg's proxy settings, honors
/// [`SourceContext::cancel`], and returns [`SourceError::Cancelled`] when it
/// fires. Nothing here takes the installer's locks.
#[async_trait]
pub trait Source: Send + Sync {
    /// Which specs this source handles.
    fn kind(&self) -> SourceKind;

    /// Resolves `spec` without downloading the package: for the preview's
    /// label and for the drift check at confirm.
    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError>;

    /// Downloads exactly `resolved`, checks its integrity, unpacks it into
    /// `staging` (an empty directory on the extensions root's file system,
    /// owned by the caller, who deletes it on failure or cancel), and
    /// inspects it ([`StagedPackage::inspect`]). An index source also checks
    /// the package against the entry ([`IndexExpectation::matches`]).
    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError>;

    /// Whether something newer than the installed `provenance` exists
    /// (plan §10.1 "更新检查").
    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError>;
}

/// All sources behind one entry point, dispatching on the spec's kind
/// (`codeg-harness/harness/extensions/sources/mod.rs`). The installer only
/// talks to this; an index source delegates its entry's inner spec to the
/// registry of the other sources.
#[async_trait]
pub trait SourceRegistry: Send + Sync {
    /// [`Source::resolve`] for the spec's kind.
    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError>;

    /// [`Source::fetch`] for the spec's kind.
    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError>;

    /// [`Source::check_update`] for the provenance's kind.
    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(input: &str) -> SourceSpec {
        parse_source_input(input).unwrap_or_else(|error| panic!("{input}: {error}"))
    }

    fn version(text: &str) -> PackageVersion {
        PackageVersion::parse(text).expect("version")
    }

    #[test]
    fn source_parses_npm_forms() {
        assert_eq!(
            parsed("npm:@scope/pkg"),
            SourceSpec::Npm {
                package: "@scope/pkg".to_owned(),
                selector: NpmSelector::Tag {
                    tag: "latest".to_owned()
                }
            }
        );
        assert_eq!(
            parsed("npm:@scope/pkg@1.2.3"),
            SourceSpec::Npm {
                package: "@scope/pkg".to_owned(),
                selector: NpmSelector::Exact {
                    version: version("1.2.3")
                }
            }
        );
        assert_eq!(
            parsed("npm:pkg@next"),
            SourceSpec::Npm {
                package: "pkg".to_owned(),
                selector: NpmSelector::Tag {
                    tag: "next".to_owned()
                }
            }
        );
        assert_eq!(
            parsed("  codeg-ext-board@2.0.0-beta.1 "),
            SourceSpec::Npm {
                package: "codeg-ext-board".to_owned(),
                selector: NpmSelector::Exact {
                    version: version("2.0.0-beta.1")
                }
            }
        );
        for bad in [
            "npm:",
            "npm:pkg@",
            "npm:pkg@^1.2",
            "npm:pkg@1.x",
            "npm:@scope",
            "npm:.pkg",
        ] {
            assert!(parse_source_input(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn source_parses_github_forms() {
        assert_eq!(
            parsed("github:acme/linear-board"),
            SourceSpec::Github {
                host: "github.com".to_owned(),
                owner: "acme".to_owned(),
                repo: "linear-board".to_owned(),
                subdir: None,
                git_ref: None
            }
        );
        assert_eq!(
            parsed("github:acme/exts/board/v2#v1.1.0"),
            SourceSpec::Github {
                host: "github.com".to_owned(),
                owner: "acme".to_owned(),
                repo: "exts".to_owned(),
                subdir: Some("board/v2".to_owned()),
                git_ref: Some("v1.1.0".to_owned())
            }
        );
        assert_eq!(
            parsed("https://github.com/acme/exts.git"),
            SourceSpec::Github {
                host: "github.com".to_owned(),
                owner: "acme".to_owned(),
                repo: "exts".to_owned(),
                subdir: None,
                git_ref: None
            }
        );
        assert_eq!(
            parsed("https://ghe.corp.example/acme/exts/tree/main/board"),
            SourceSpec::Github {
                host: "ghe.corp.example".to_owned(),
                owner: "acme".to_owned(),
                repo: "exts".to_owned(),
                subdir: Some("board".to_owned()),
                git_ref: Some("main".to_owned())
            }
        );
        assert!(parse_source_input("github:acme").is_err());
        assert!(parse_source_input("github:acme/exts/../x").is_err());
        assert!(parse_source_input("github:acme/exts#bad ref").is_err());
    }

    #[test]
    fn source_parses_archives_dirs_and_rejects_the_rest() {
        let hex = "ab".repeat(32);
        assert_eq!(
            parsed(&format!("https://example.com/x/1.0.0.zip#sha256={hex}")),
            SourceSpec::Archive {
                url: "https://example.com/x/1.0.0.zip".to_owned(),
                sha256: Some(hex.clone())
            }
        );
        assert_eq!(
            parsed("http://10.0.0.2/ext.tgz?token=1"),
            SourceSpec::Archive {
                url: "http://10.0.0.2/ext.tgz?token=1".to_owned(),
                sha256: None
            }
        );
        assert_eq!(
            parsed("https://github.com/acme/exts/archive/refs/tags/v1.zip"),
            SourceSpec::Archive {
                url: "https://github.com/acme/exts/archive/refs/tags/v1.zip".to_owned(),
                sha256: None
            }
        );
        assert_eq!(
            parsed("https://example.com/download?id=3"),
            SourceSpec::Archive {
                url: "https://example.com/download?id=3".to_owned(),
                sha256: None
            }
        );
        assert_eq!(
            parsed("/home/me/ext"),
            SourceSpec::Dir {
                path: "/home/me/ext".to_owned()
            }
        );
        assert_eq!(
            parsed("C:\\Users\\me\\ext"),
            SourceSpec::Dir {
                path: "C:\\Users\\me\\ext".to_owned()
            }
        );
        for bad in [
            "",
            "ftp://example.com/x.zip",
            "relative/dir",
            "https://example.com/x.zip#sha256=abc",
        ] {
            assert!(parse_source_input(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn source_index_input_is_refused_with_what_to_do() {
        // E2E-A S5: the CLI takes what the install box takes (plan §9.2);
        // an index entry's shown spec says how to install it instead.
        for input in [
            "index:https://ext.acme.dev/index.json#acme.board@1.2.0",
            "INDEX:https://ext.acme.dev/index.json",
        ] {
            let error = parse_source_input(input).expect_err("refused");
            assert_eq!(error.reason, INDEX_INPUT_REASON);
            let shown = error.to_string();
            assert!(shown.contains("discovery page"), "{shown}");
            assert!(shown.contains("npm:"), "{shown}");
        }
    }

    #[test]
    fn source_spec_display_round_trips_typed_forms() {
        for input in [
            "npm:@scope/pkg",
            "npm:pkg@1.2.3",
            "npm:pkg@next",
            "github:acme/exts/board#v1",
            "https://ghe.corp.example/acme/exts/tree/main/board",
            "/home/me/ext",
        ] {
            assert_eq!(parsed(input).to_string(), input);
            assert_eq!(parsed(&parsed(input).to_string()), parsed(input));
        }
    }

    #[test]
    fn source_spec_display_hides_an_index_url_credentials() {
        // Shown in the install preview, the extension detail and messages.
        let index = SourceSpec::Index {
            index_url: "https://me:pw@gitlab.acme.dev/codeg/index/-/raw/main/index.json?private_token=s3cret".to_owned(),
            inner: Box::new(parsed("npm:pkg@1.0.0")),
            expect: IndexExpectation {
                id: "acme.board".parse().expect("id"),
                version: version("1.0.0"),
            },
        };
        assert_eq!(
            index.to_string(),
            "index:https://gitlab.acme.dev/codeg/index/-/raw/main/index.json#acme.board@1.0.0"
        );
    }

    #[test]
    fn source_spec_serde_shapes() {
        let spec = parsed("github:acme/exts#v1");
        assert_eq!(
            serde_json::to_value(&spec).expect("serialize"),
            serde_json::json!({ "kind": "github", "host": "github.com", "owner": "acme", "repo": "exts", "ref": "v1" })
        );
        let index = SourceSpec::Index {
            index_url: "https://example.com/index.json".to_owned(),
            inner: Box::new(parsed("npm:pkg@1.0.0")),
            expect: IndexExpectation {
                id: "acme.board".parse().expect("id"),
                version: version("1.0.0"),
            },
        };
        let wire = serde_json::to_value(&index).expect("serialize");
        assert_eq!(
            wire["indexUrl"],
            serde_json::json!("https://example.com/index.json")
        );
        assert_eq!(
            wire["inner"]["selector"]["kind"],
            serde_json::json!("exact")
        );
        let back: SourceSpec = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, index);
        assert_eq!(index.kind(), SourceKind::Index);
        assert_eq!(index.channel(), InstallChannel::SelfInstalled);
        assert!(!SourceKind::Dir.uses_network());
    }

    #[test]
    fn source_movable_resolutions() {
        let npm = ResolvedSource::Npm {
            registry: "https://registry.npmjs.org".to_owned(),
            package: "pkg".to_owned(),
            version: version("1.0.0"),
            tarball: "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz".to_owned(),
            integrity: "sha512-x".to_owned(),
        };
        assert!(!npm.is_movable(&parsed("npm:pkg@1.0.0")));
        assert!(npm.is_movable(&parsed("npm:pkg")));
        let github = |git_ref: GitRefResolution| ResolvedSource::Github {
            host: "github.com".to_owned(),
            owner: "acme".to_owned(),
            repo: "exts".to_owned(),
            subdir: None,
            git_ref,
            commit: "a".repeat(40),
            asset: None,
        };
        let spec = parsed("github:acme/exts");
        assert!(github(GitRefResolution::Branch {
            name: "main".to_owned()
        })
        .is_movable(&spec));
        assert!(!github(GitRefResolution::Tag {
            name: "v1".to_owned()
        })
        .is_movable(&spec));
        assert!(!github(GitRefResolution::Commit).is_movable(&spec));
        assert!(github(GitRefResolution::LatestRelease {
            tag: "v2".to_owned()
        })
        .is_movable(&spec));
        // Functional update syntax does not apply to enum variants.
        let moved = ResolvedSource::Npm {
            registry: "https://registry.npmjs.org".to_owned(),
            package: "pkg".to_owned(),
            version: version("1.0.1"),
            tarball: "https://registry.npmjs.org/pkg/-/pkg-1.0.1.tgz".to_owned(),
            integrity: "sha512-y".to_owned(),
        };
        assert!(npm.drifted(&moved));
        assert!(!npm.drifted(&npm.clone()));
        assert_eq!(moved.label(), "1.0.1");
    }

    #[test]
    fn source_drift_ignores_digests_only_the_download_recorded() {
        let release = |url: &str, sha256: Option<&str>| ResolvedSource::Github {
            host: "github.com".to_owned(),
            owner: "acme".to_owned(),
            repo: "exts".to_owned(),
            subdir: None,
            git_ref: GitRefResolution::LatestRelease {
                tag: "v2".to_owned(),
            },
            commit: "a".repeat(40),
            asset: Some(ReleaseAsset {
                name: "codeg-extension.zip".to_owned(),
                url: url.to_owned(),
                size: Some(10),
                sha256: sha256.map(str::to_owned),
            }),
        };
        let url = "https://example.test/v2/codeg-extension.zip";
        let staged = release(url, Some("b".repeat(64).as_str()));
        // A fresh resolve has no digest yet: the same release is not drift.
        assert!(!staged.drifted(&release(url, None)));
        // A different asset is.
        assert!(staged.drifted(&release(
            "https://example.test/v3/codeg-extension.zip",
            None
        )));
        // A digest both sides carry is still compared.
        assert!(staged.drifted(&release(url, Some("c".repeat(64).as_str()))));

        let index = |sha256: Option<&str>| ResolvedSource::Index {
            index_url: "https://example.test/index.json".to_owned(),
            id: "acme.board".parse().expect("extension id"),
            version: version("1.0.0"),
            inner: Box::new(ResolvedSource::Archive {
                url: "https://example.test/board.zip".to_owned(),
                sha256: sha256.map(str::to_owned),
            }),
        };
        assert!(!index(Some("d".repeat(64).as_str())).drifted(&index(None)));
        assert!(index(Some("d".repeat(64).as_str())).drifted(&index(Some("e".repeat(64).as_str()))));
    }
}
