//! The vendors' release data, read strictly: Claude's channel file and
//! version manifest, Codex's release JSON (its own channel and GitHub's API),
//! Pi's and OpenCode's GitHub releases and `SHA256SUMS`.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::cli::Cli;
use super::error::StoreError;
use super::platform::Platform;
use super::version::shown;
use crate::agents::catalog::Version;

/// Codex tags its releases `rust-v<version>`, Pi and OpenCode `v<version>`.
pub(crate) const CODEX_TAG_PREFIX: &str = "rust-v";
pub(crate) const VERSION_TAG_PREFIX: &str = "v";
/// The two files of Pi's npm route, listed in its `SHA256SUMS`.
pub(crate) const PI_INSTALL_PACKAGE: &str = "pi-coding-agent-install-package.json";
pub(crate) const PI_INSTALL_LOCK: &str = "pi-coding-agent-install-package-lock.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactKind {
    /// The executable itself (Claude).
    Binary,
    TarGz,
    Zip,
}

/// One build to download and how to check it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Artifact {
    pub version: String,
    pub url: String,
    /// Tried when `url` fails (Codex: GitHub).
    pub fallback_url: Option<String>,
    /// Lower-case hex.
    pub sha256: String,
    pub size: Option<u64>,
    pub kind: ArtifactKind,
    /// The download's file name; for a `Binary`, the executable's.
    pub file_name: String,
}

// ---- Claude -------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeManifest {
    version: String,
    #[serde(default)]
    build_date: Option<String>,
    platforms: BTreeMap<String, ClaudeBuild>,
}

#[derive(Debug, Deserialize)]
struct ClaudeBuild {
    #[serde(default)]
    binary: Option<String>,
    checksum: String,
    #[serde(default)]
    size: Option<u64>,
}

/// The plain-text file naming a channel's current version.
pub(crate) fn claude_channel_url(base: &str, channel: &str) -> String {
    format!("{base}/{channel}")
}

pub(crate) fn claude_manifest_url(base: &str, version: &str) -> String {
    format!("{base}/{version}/manifest.json")
}

/// The detached OpenPGP signature of the manifest.
pub(crate) fn claude_signature_url(base: &str, version: &str) -> String {
    format!("{base}/{version}/manifest.json.sig")
}

/// A version written as plain text (Claude's channel files).
pub(crate) fn parse_version_text(url: &str, body: &[u8]) -> Result<String, StoreError> {
    let text = std::str::from_utf8(body)
        .map_err(|_| vendor_error(url, "not text"))?
        .trim();
    let bare = text.strip_prefix('v').unwrap_or(text);
    match Version::parse(bare) {
        Some(_) => Ok(bare.to_owned()),
        None => Err(vendor_error(
            url,
            format!("not a version: {:?}", shown(text)),
        )),
    }
}

/// This platform's build in Claude's manifest for `version`.
pub(crate) fn claude_artifact(
    base: &str,
    version: &str,
    manifest_url: &str,
    body: &[u8],
    platform: Platform,
) -> Result<Artifact, StoreError> {
    let manifest: ClaudeManifest =
        serde_json::from_slice(body).map_err(|err| vendor_error(manifest_url, err.to_string()))?;
    if manifest.version != version {
        return Err(vendor_error(
            manifest_url,
            format!("the manifest is for {}, not {version}", manifest.version),
        ));
    }
    let key = platform.claude_key();
    let build = manifest
        .platforms
        .get(&key)
        .ok_or(StoreError::UnsupportedPlatform { cli: Cli::Claude })?;
    let binary = build
        .binary
        .clone()
        .unwrap_or_else(|| platform.exe("claude"));
    if !is_plain_file_name(&binary) {
        return Err(vendor_error(
            manifest_url,
            format!("unexpected binary name {binary:?}"),
        ));
    }
    let sha256 = sha256_hex(&build.checksum)
        .ok_or_else(|| vendor_error(manifest_url, format!("bad checksum for {key}")))?;
    Ok(Artifact {
        version: version.to_owned(),
        url: format!("{base}/{version}/{key}/{binary}"),
        fallback_url: None,
        sha256,
        size: build.size,
        kind: ArtifactKind::Binary,
        file_name: binary,
    })
}

/// When the manifest says the build was made: the release time for the 24 h
/// wait.
pub(crate) fn claude_build_date(body: &[u8]) -> Option<DateTime<Utc>> {
    let manifest: ClaudeManifest = serde_json::from_slice(body).ok()?;
    parse_time(manifest.build_date.as_deref()?)
}

// ---- GitHub-shaped release JSON (Codex's own channel and GitHub's API) ---

#[derive(Debug, Deserialize)]
struct ReleaseJson {
    tag_name: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct ReleaseAsset {
    name: String,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    browser_download_url: Option<String>,
}

/// A release: its version, when it was published (GitHub says; Codex's own
/// channel doesn't) and its assets.
#[derive(Debug, Clone)]
pub(crate) struct ReleaseInfo {
    pub url: String,
    pub version: String,
    pub released_at: Option<DateTime<Utc>>,
    assets: Vec<ReleaseAsset>,
}

/// One asset of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseFile {
    /// Lower-case hex; `None` when the release lists no digest.
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub download_url: Option<String>,
}

impl ReleaseInfo {
    /// The asset `name`.
    pub fn asset(&self, name: &str) -> Result<ReleaseFile, StoreError> {
        let asset = self
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .ok_or_else(|| vendor_error(&self.url, format!("no asset {name}")))?;
        let sha256 = match asset.digest.as_deref() {
            Some(digest) => Some(sha256_hex(digest).ok_or_else(|| {
                vendor_error(&self.url, format!("bad digest for {name}: {digest:?}"))
            })?),
            None => None,
        };
        Ok(ReleaseFile {
            sha256,
            size: asset.size,
            download_url: asset.browser_download_url.clone(),
        })
    }
}

/// Reads a release whose tag is `<tag_prefix><version>`.
pub(crate) fn parse_release(
    url: &str,
    body: &[u8],
    tag_prefix: &str,
) -> Result<ReleaseInfo, StoreError> {
    let release: ReleaseJson =
        serde_json::from_slice(body).map_err(|err| vendor_error(url, err.to_string()))?;
    let version = release
        .tag_name
        .strip_prefix(tag_prefix)
        .filter(|version| Version::parse(version).is_some())
        .ok_or_else(|| vendor_error(url, format!("unexpected tag {:?}", release.tag_name)))?
        .to_owned();
    Ok(ReleaseInfo {
        url: url.to_owned(),
        version,
        released_at: release.published_at.as_deref().and_then(parse_time),
        assets: release.assets,
    })
}

/// `https://github.com/<owner>/<repo>/releases` → the API's
/// `https://api.github.com/repos/<owner>/<repo>/releases`.
pub(crate) fn github_api_releases(releases_url: &str) -> Option<String> {
    let rest = releases_url
        .trim_end_matches('/')
        .strip_prefix("https://github.com/")?;
    let repo = rest.strip_suffix("/releases")?;
    let mut parts = repo.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if owner.is_empty() || name.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("https://api.github.com/repos/{owner}/{name}/releases"))
}

/// An asset's download URL under a GitHub releases URL.
pub(crate) fn github_download_url(releases_url: &str, tag: &str, asset: &str) -> String {
    format!("{releases_url}/download/{tag}/{asset}")
}

// ---- Codex ---------------------------------------------------------------

pub(crate) fn codex_channel_url(base: &str) -> String {
    format!("{base}/channels/latest")
}

pub(crate) fn codex_release_url(base: &str, version: &str) -> String {
    format!("{base}/releases/{version}/release.json")
}

/// The package Codeg installs: the `.tar.gz` (the `.tar.zst` would need a
/// zstd decoder).
pub(crate) fn codex_asset_name(platform: Platform) -> String {
    format!("codex-package-{}.tar.gz", platform.codex_triple())
}

/// This platform's package in a Codex release read from `primary` (its own
/// channel) or from GitHub; the other source's URL is the fallback.
pub(crate) fn codex_artifact(
    release: &ReleaseInfo,
    primary: &str,
    github: Option<&str>,
    platform: Platform,
) -> Result<Artifact, StoreError> {
    let name = codex_asset_name(platform);
    let file = release.asset(&name)?;
    let sha256 = file
        .sha256
        .ok_or_else(|| vendor_error(&release.url, format!("no digest for {name}")))?;
    let version = release.version.as_str();
    let own = format!("{primary}/releases/{version}/{name}");
    let tag = format!("{CODEX_TAG_PREFIX}{version}");
    let on_github = github.map(|github| github_download_url(github, &tag, &name));
    let from_github = github.is_some_and(|github| {
        github_api_releases(github).is_some_and(|api| release.url.starts_with(&api))
    });
    let (url, fallback_url) = if from_github {
        (file.download_url.or(on_github).unwrap_or(own), None)
    } else {
        (file.download_url.unwrap_or(own), on_github)
    };
    Ok(Artifact {
        version: version.to_owned(),
        url,
        fallback_url,
        sha256,
        size: file.size,
        kind: ArtifactKind::TarGz,
        file_name: name,
    })
}

// ---- Pi and OpenCode ----------------------------------------------------

/// The checksums of the release tagged `v<version>`.
pub(crate) fn sums_url(releases_url: &str, version: &str) -> String {
    version_download_url(releases_url, version, "SHA256SUMS")
}

/// An asset of the release tagged `v<version>`.
pub(crate) fn version_download_url(releases_url: &str, version: &str, asset: &str) -> String {
    github_download_url(releases_url, &format!("{VERSION_TAG_PREFIX}{version}"), asset)
}

/// A `sha256sum` listing: file name → lower-case hex. Lines that aren't
/// `<64 hex>  <name>` (or `<hex> *<name>`) are skipped.
pub(crate) fn parse_sha256sums(text: &str) -> BTreeMap<String, String> {
    let mut sums = BTreeMap::new();
    for line in text.lines() {
        let Some((hex, name)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name).trim_end();
        let Some(hex) = sha256_hex(hex) else {
            continue;
        };
        if is_plain_file_name(name) {
            sums.insert(name.to_owned(), hex);
        }
    }
    sums
}

/// This platform's Pi build, checked against the release's `SHA256SUMS`.
pub(crate) fn pi_artifact(
    releases_url: &str,
    version: &str,
    sums_url: &str,
    sums: &BTreeMap<String, String>,
    platform: Platform,
) -> Result<Artifact, StoreError> {
    let asset = platform
        .pi_asset()
        .ok_or(StoreError::UnsupportedPlatform { cli: Cli::Pi })?;
    listed_artifact(releases_url, version, sums_url, sums, asset)
}

/// This platform's OpenCode build, checked against the release's
/// `SHA256SUMS`.
pub(crate) fn opencode_artifact(
    releases_url: &str,
    version: &str,
    sums_url: &str,
    sums: &BTreeMap<String, String>,
    platform: Platform,
    avx2: bool,
) -> Result<Artifact, StoreError> {
    let asset = platform.opencode_asset(avx2);
    listed_artifact(releases_url, version, sums_url, sums, asset)
}

/// The archive `asset` of the release tagged `v<version>`, with the checksum
/// `sums` lists for it.
fn listed_artifact(
    releases_url: &str,
    version: &str,
    sums_url: &str,
    sums: &BTreeMap<String, String>,
    asset: String,
) -> Result<Artifact, StoreError> {
    let sha256 = sums
        .get(&asset)
        .cloned()
        .ok_or_else(|| vendor_error(sums_url, format!("{asset} is not listed")))?;
    let kind = if asset.ends_with(".zip") {
        ArtifactKind::Zip
    } else {
        ArtifactKind::TarGz
    };
    Ok(Artifact {
        version: version.to_owned(),
        url: version_download_url(releases_url, version, &asset),
        fallback_url: None,
        sha256,
        size: None,
        kind,
        file_name: asset,
    })
}

// ---- Shared -------------------------------------------------------------

/// A sha256 as lower-case hex, from `<hex>` or `sha256:<hex>`.
pub(crate) fn sha256_hex(text: &str) -> Option<String> {
    let text = text.trim();
    let hex = text.strip_prefix("sha256:").unwrap_or(text);
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

/// A file name alone: nothing that could name another folder.
pub(crate) fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

pub(crate) fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text.trim())
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

pub(crate) fn vendor_error(url: &str, reason: impl Into<String>) -> StoreError {
    StoreError::Vendor {
        url: url.to_owned(),
        reason: reason.into(),
    }
}
